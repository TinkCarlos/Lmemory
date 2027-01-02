//! One private Unix socket per user. Only a verified worker response completes a call.
use super::*;
use crate::config::{self, home_dir};
use std::os::fd::AsRawFd;
use std::os::unix::{
    fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    net::{UnixListener, UnixStream},
};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar};
use std::thread;

const LIMIT: usize = 8 * 1024 * 1024;
const STATUS: &str = "lmemory/bridgeStatus";
const DRAIN: &str = "lmemory/drain";
const PUBLIC: [&str; 6] = [
    "server/discover",
    "initialize",
    "tools/list",
    "resources/list",
    "resources/templates/list",
    "ping",
];
fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
pub(crate) fn root() -> PathBuf {
    home_dir().join(".local/share/lmemory-shared")
}
pub(crate) fn verify_scope(v: &Path) -> io::Result<()> {
    let home = home_dir().canonicalize()?;
    if !v.is_dir()
        || v.canonicalize()? != home.join(".pi/agent/lmemory").canonicalize()?
        || config::state_dir() != home_dir().join(".local/state/lmemory")
        || config::cache_dir() != home_dir().join(".cache/lmemory")
        || env::var_os("LMEMORY_SHARED_SOCKET").is_some()
        || home.metadata()?.uid() != unsafe { libc::geteuid() }
    {
        return Err(invalid(
            "shared MCP requires the user's Pi vault and default local state and cache",
        ));
    }
    Ok(())
}
fn secure(path: &Path, sock: bool) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if (if sock {
        !m.file_type().is_socket()
    } else {
        !m.is_dir()
    }) || m.mode() & 0o077 != 0
        || m.uid() != unsafe { libc::geteuid() }
    {
        return Err(invalid("unsafe shared socket or directory"));
    }
    Ok(())
}
fn peer(s: &UnixStream) -> io::Result<()> {
    let (mut uid, mut gid) = (0, 0);
    // Both handles and output pointers are live for the duration of getpeereid.
    if unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) != 0 || uid != libc::geteuid() }
    {
        return Err(invalid("unexpected socket peer"));
    }
    Ok(())
}
// Permission to read history is tied to the native client process, not a JSON project string.
fn native_peer(s: &UnixStream) -> bool {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let mut pid: libc::pid_t = 0;
    let mut size = std::mem::size_of_val(&pid) as libc::socklen_t;
    let mut bytes = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // The kernel fills the peer PID and bounded executable path in these live buffers.
    let count = unsafe {
        if libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut size,
        ) != 0
            || pid <= 1
        {
            return false;
        }
        libc::proc_pidpath(pid, bytes.as_mut_ptr().cast(), bytes.len() as u32)
    };
    count > 0
        && env::current_exe()
            .is_ok_and(|exe| exe == Path::new(OsStr::from_bytes(&bytes[..count as usize])))
}

fn disconnected(s: &UnixStream) -> bool {
    let mut byte = 0u8;
    let n = unsafe {
        libc::recv(
            s.as_raw_fd(),
            (&mut byte as *mut u8).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    n == 0 || n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::WouldBlock
}
fn read_frame(r: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut line = Vec::new();
    let n = r.take((LIMIT + 1) as u64).read_until(b'\n', &mut line)?;
    if n == 0 {
        return Ok(None);
    }
    if n > LIMIT || line.last() != Some(&b'\n') {
        return Err(invalid("partial or oversized MCP frame"));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|_| invalid("invalid MCP frame"))
}
fn encode(v: &Value) -> io::Result<Vec<u8>> {
    let mut data = serde_json::to_vec(v)?;
    data.push(b'\n');
    if data.len() > LIMIT {
        return Err(invalid("MCP frame too large"));
    }
    Ok(data)
}
fn exchange(req: &Value, timeout: Duration) -> io::Result<Value> {
    let packet = encode(req)?;
    let path = root().join("mcp.sock");
    secure(&root(), false)?;
    let start = Instant::now();
    let mut s = loop {
        match secure(&path, true).and_then(|()| UnixStream::connect(&path)) {
            Ok(s) => break s,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) && start.elapsed() < timeout.min(Duration::from_secs(6)) =>
            {
                thread::sleep(Duration::from_millis(80))
            }
            Err(e) => return Err(e),
        }
    };
    peer(&s)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    s.write_all(&packet)?;
    read_frame(&mut io::BufReader::new(s))?.ok_or_else(|| invalid("no worker response"))
}
pub(crate) fn control(drain: bool) -> io::Result<Value> {
    let response = exchange(
        &json!({"id":1,"method":if drain{DRAIN}else{STATUS}}),
        Duration::from_secs(2),
    )?;
    let result = &response["result"];
    if response["id"] != 1
        || result["drain_version"] != 1
        || result["service"].as_u64().is_none()
        || result["pid"].as_u64().is_none()
        || result["sha256"].as_str().is_none_or(|h| h.len() != 64)
    {
        return Err(invalid("invalid or obsolete shared process"));
    }
    Ok(result.clone())
}
fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn reject(req: &Value, code: i32, message: &str) -> Value {
    if let Some(batch) = req.as_array() {
        Value::Array(
            batch
                .iter()
                .filter(|r| !r["id"].is_null())
                .map(|r| error(&r["id"], code, message))
                .collect(),
        )
    } else {
        error(&req["id"], code, message)
    }
}

fn prepare_call(r: &mut Value) -> io::Result<()> {
    let params = r
        .get_mut("params")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("missing tool parameters"))?;
    let ask = params.get("name").is_some_and(|s| s == "lmemory_ask");
    let args = params
        .entry("arguments")
        .or_insert(json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid("invalid arguments"))?;
    let cwd = env::current_dir()?;
    for k in ["cwd", "project"] {
        let Some(p) = args
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !p.starts_with(['~', '/']) && (k == "cwd" || p.contains('/') || matches!(p, "." | ".."))
        {
            args.insert(k.into(), json!(std::path::absolute(p)?));
        }
    }
    if ask
        && args.get("route").and_then(Value::as_str) != Some("raw")
        && !["project", "cwd"].iter().any(|k| {
            args.get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
        && cwd
            .ancestors()
            .find(|p| p.join(".git").exists())
            .is_some_and(|p| p != home_dir().join("projects"))
    {
        args.insert("project".into(), json!(cwd));
    }
    let meta = params
        .entry("_meta")
        .or_insert(json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid("invalid metadata"))?;
    meta.remove("lmemory/delta");
    meta.insert(
        "lmemory/nativeRoot".into(),
        json!(config::project_root(&cwd.to_string_lossy())),
    );
    if [
        "LMEMORY_NO_CAPTURE",
        "LMEMORY_NO_QUERY_LOG",
        "ZEROGROK_CHILD_RUN",
    ]
    .iter()
    .any(|k| env_flag_on(k, false))
    {
        meta.insert("lmemory/noLog".into(), json!(true));
    }
    if matches!(
        env::var("LMEMORY_RAW_HISTORY")
            .ok()
            .map(|s| s.trim().to_lowercase())
            .as_deref(),
        Some("0" | "off" | "false" | "no")
    ) {
        meta.insert("lmemory/rawHistory".into(), json!(false));
    }
    Ok(())
}

fn dispatch(mut req: Value, init: &mut Option<Value>) -> Option<Value> {
    let id = req.get("id")?.clone();
    if id.is_null() {
        return None;
    }
    let method = req["method"].as_str()?.to_string();
    if matches!(method.as_str(), DRAIN | STATUS) {
        return Some(error(&id, -32601, "private method"));
    }
    let call = method == "tools/call";
    let packet = if call {
        let Some(handshake) = init.as_ref() else {
            return Some(error(&id, -32600, "initialize first"));
        };
        if prepare_call(&mut req).is_err() {
            return Some(error(&id, -32602, "invalid arguments"));
        }
        json!([handshake, req])
    } else {
        req.clone()
    };
    if method == "initialize" {
        *init = None;
    }
    if encode(&packet).is_err() {
        return Some(error(&id, -32600, "request too large, not submitted"));
    }
    let response = exchange(&packet, Duration::from_secs(135))
        .ok()
        .and_then(|mut value| {
            if call {
                let answers = value.as_array_mut()?;
                if answers.len() != 2
                    || answers[0]["id"] != packet[0]["id"]
                    || (answers[0].get("result").is_none()
                        && !matches!(answers[1]["error"]["code"].as_i64(), Some(-32001 | -32002)))
                {
                    return None;
                }
                value = answers.pop()?;
            }
            (value["id"] == id).then_some(value)
        })
        .unwrap_or_else(|| {
            error(
                &id,
                -32603,
                "shared transport lost; outcome unknown, verify before retrying writes",
            )
        });
    if method == "initialize"
        && (response.get("result").is_some()
            || matches!(response["error"]["code"].as_i64(), Some(-32001 | -32002)))
    {
        *init = Some(req);
    }
    Some(response)
}
fn client() -> io::Result<()> {
    let mut init = None;
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    while let Some(req) = read_frame(&mut input)? {
        let reply = if let Value::Array(batch) = req {
            let replies: Vec<_> = batch
                .into_iter()
                .filter_map(|r| dispatch(r, &mut init))
                .collect();
            if replies.is_empty() {
                continue;
            }
            Value::Array(replies)
        } else if let Some(reply) = dispatch(req, &mut init) {
            reply
        } else {
            continue;
        };
        out.write_all(&encode(&reply)?)?;
        out.flush()?;
    }
    Ok(())
}

type Submit = (Vec<u8>, mpsc::SyncSender<io::Result<Value>>);
#[derive(Default)]
struct Gate {
    active: bool,
    waiting: usize,
    drain: Option<Instant>,
}
struct Bridge {
    pid: u32,
    sha: String,
    submit: mpsc::SyncSender<Submit>,
    retired: Arc<AtomicBool>,
    public: HashMap<String, Value>,
    gate: Mutex<Gate>,
    ready: Condvar,
}
impl Bridge {
    fn roundtrip(&self, req: &Value) -> io::Result<Value> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.submit
            .send((encode(req)?, tx))
            .map_err(|_| invalid("retired pipeline"))?;
        let reply = rx
            .recv_timeout(Duration::from_secs(110))
            .map_err(|_| invalid("worker timeout"))??;
        let ok = if let Some(batch) = req.as_array() {
            reply.as_array().is_some_and(|rows| {
                batch
                    .iter()
                    .filter(|f| !f["id"].is_null())
                    .map(|f| &f["id"])
                    .eq(rows.iter().map(|r| &r["id"]))
            })
        } else {
            !req["id"].is_null() && reply["id"] == req["id"]
        };
        if !ok {
            return Err(invalid("worker protocol mismatch"));
        }
        Ok(reply)
    }
    fn process(&self, stream: Option<&UnixStream>, req: &Value) -> io::Result<Value> {
        let method = req["method"].as_str().unwrap_or("");
        let control = matches!(method, DRAIN | STATUS);
        let deadline = Instant::now()
            + Duration::from_secs(if method == "lmemory/recollect" { 1 } else { 15 });
        let mut g = self.gate.lock().map_err(|_| invalid("retired gate"))?;
        if self.retired.load(Ordering::Acquire) {
            return Err(invalid("retired worker"));
        }
        if control && (g.active || g.waiting > 0) {
            return Ok(
                json!({"id":req["id"],"result":{"pid":self.pid,"service":std::process::id(),"sha256":self.sha,
                "busy":true,"foreground_busy":true,"acquired":false,"draining":false,"drain_version":1}}),
            );
        }
        if !control {
            if g.drain.is_some_and(|until| until > Instant::now()) {
                return Ok(reject(
                    req,
                    -32002,
                    "Lmemory restarting; request not submitted",
                ));
            }
            if g.active {
                if let Some(mut cached) = self.public.get(method).cloned() {
                    cached["id"] = req["id"].clone();
                    if method == "initialize"
                        && req["params"]["protocolVersion"]
                            .as_str()
                            .is_some_and(|ver| PROTOCOLS.contains(&ver))
                    {
                        cached["result"]["protocolVersion"] =
                            req["params"]["protocolVersion"].clone();
                    }
                    return Ok(cached);
                }
            }
        }
        while g.active {
            g.waiting += 1;
            let (mut next, timeout) = self
                .ready
                .wait_timeout(g, deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| invalid("retired gate"))?;
            next.waiting -= 1;
            g = next;
            if timeout.timed_out() || Instant::now() >= deadline {
                return Ok(reject(
                    req,
                    -32001,
                    "Lmemory queue timeout; request not submitted",
                ));
            }
        }
        if self.retired.load(Ordering::Acquire) || stream.is_some_and(disconnected) {
            return Err(invalid("connection gone"));
        }
        if !control && g.drain.is_some_and(|until| until > Instant::now()) {
            return Ok(reject(
                req,
                -32002,
                "Lmemory restarting; request not submitted",
            ));
        }
        g.active = true;
        drop(g);
        let reply = self.roundtrip(req).and_then(|mut rep| {
            if control {
                let state = &mut rep["result"];
                if state["pid"] != self.pid || state["drain_version"] != 1 {
                    return Err(invalid("invalid worker ownership"));
                }
                state["service"] = json!(std::process::id());
                state["sha256"] = json!(self.sha);
                state["foreground_busy"] = json!(false);
            }
            Ok(rep)
        });
        let mut g = self.gate.lock().map_err(|_| invalid("retired gate"))?;
        if let Ok(value) = &reply {
            if control {
                g.drain = value["result"]["remaining_ms"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .map(|ms| Instant::now() + Duration::from_millis(ms + 1));
            }
        } else {
            self.retired.store(true, Ordering::Release);
        }
        g.active = false;
        self.ready.notify_all();
        reply
    }
    fn handle(&self, mut s: UnixStream) -> io::Result<()> {
        peer(&s)?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut reader = io::BufReader::new(&s);
        let Some(mut req) = read_frame(&mut reader)? else {
            return Ok(());
        };
        if !reader.buffer().is_empty()
            || req
                .as_array()
                .map_or(req["id"].is_null(), |a| a.iter().all(|r| r["id"].is_null()))
        {
            return Err(invalid("expected a single request frame"));
        }
        if !native_peer(&s) {
            fn strip(r: &mut Value) {
                if let Some(meta) = r
                    .pointer_mut("/params/_meta")
                    .and_then(Value::as_object_mut)
                {
                    meta.remove("lmemory/nativeRoot");
                }
            }
            if let Some(batch) = req.as_array_mut() {
                batch.iter_mut().for_each(strip);
            } else {
                strip(&mut req);
            }
        }
        let reply = self.process(Some(&s), &req)?;
        s.write_all(&encode(&reply)?)
    }
}

fn serve(vault: &Path) -> io::Result<()> {
    let dir = root();
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)?;
    secure(&dir, false)?;
    let owner = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("owner.lock"))?;
    fs2::FileExt::try_lock_exclusive(&owner)?;
    let socket = dir.join("mcp.sock");
    match fs::symlink_metadata(&socket) {
        Ok(_) => {
            secure(&socket, true)?;
            if UnixStream::connect(&socket).is_ok() {
                return Err(invalid("socket has a live owner"));
            }
            fs::remove_file(&socket)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let exe = env::current_exe()?;
    let sha = sha256_hex(&fs::read(&exe)?);
    let mut child = Command::new(&exe)
        .arg("mcp")
        .arg("--vault")
        .arg(vault)
        .current_dir("/")
        .env("LMEMORY_SHARED_WORKER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or_else(|| invalid("worker input"))?;
    let mut output = io::BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| invalid("worker output"))?,
    );
    let (tx, rx) = mpsc::sync_channel::<Submit>(1);
    let retired = Arc::new(AtomicBool::new(false));
    let stop = retired.clone();
    let pump = thread::spawn(move || {
        while let Ok((packet, return_to)) = rx.recv() {
            let result = input
                .write_all(&packet)
                .and_then(|_| input.flush())
                .and_then(|_| {
                    read_frame(&mut output)?.ok_or_else(|| invalid("worker disconnected"))
                });
            let failed = result.is_err();
            if return_to.send(result).is_err() || failed || stop.load(Ordering::Acquire) {
                break;
            }
        }
        drop(input);
        let _ = io::copy(&mut output, &mut io::sink());
    });
    let mut server = Bridge {
        pid: child.id(),
        sha,
        submit: tx,
        retired,
        public: HashMap::new(),
        gate: Mutex::new(Gate::default()),
        ready: Condvar::new(),
    };
    server.process(None, &json!({"method":STATUS,"id":0}))?;
    let probes: Vec<_> = PUBLIC.iter().map(|m| json!({"id":m,"method":m})).collect();
    let answers = server.process(None, &Value::Array(probes))?;
    for (name, r) in PUBLIC.iter().zip(
        answers
            .as_array()
            .ok_or_else(|| invalid("missing discovery"))?,
    ) {
        if !r.get("result").is_some()
            && !(*name == "server/discover" && r["error"]["code"] == -32601)
        {
            return Err(invalid("discovery failed"));
        }
        server.public.insert(name.to_string(), r.clone());
    }
    let server = Arc::new(server);
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let pending = Arc::new(AtomicUsize::new(0));
    while !server.retired.load(Ordering::Acquire) && child.try_wait()?.is_none() {
        let (stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(8));
                continue;
            }
            Err(e) => return Err(e),
        };
        if pending.load(Ordering::Relaxed) >= 64 {
            continue;
        }
        pending.fetch_add(1, Ordering::Relaxed);
        let (s, pending) = (server.clone(), pending.clone());
        thread::Builder::new().spawn(move || {
            if let Err(e) = s.handle(stream) {
                eprintln!("shared transport: {:?}", e.kind());
            }
            pending.fetch_sub(1, Ordering::Relaxed);
        })?;
    }
    drop(listener);
    drop(server);
    pump.join()
        .map_err(|_| invalid("worker pipeline stopped"))?;
    child.wait()?;
    Err(invalid("shared worker retired"))
}

pub(crate) fn cli(v: Option<&Path>, args: &[String]) -> i32 {
    let result = (|| -> io::Result<()> {
        let vault = v
            .map(Path::to_owned)
            .or_else(|| config::vault_path(None))
            .unwrap_or_else(|| home_dir().join(".pi/agent/lmemory"));
        verify_scope(&vault)?;
        match args {
            [cmd] if cmd == "serve" => serve(&vault),
            [cmd] if cmd == "client" => client(),
            [cmd] if cmd == "check" || cmd == "drain" => {
                let state = control(cmd == "drain")?;
                if state["sha256"] != sha256_hex(&fs::read(env::current_exe()?)?) {
                    return Err(invalid("shared binary mismatch"));
                }
                println!("{state}");
                Ok(())
            }
            _ => Err(invalid("usage: lmemory shared client|serve|check|drain")),
        }
    })();
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("lmemory shared: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CwdGuard(PathBuf);
    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = env::set_current_dir(&self.0);
        }
    }

    #[test]
    fn prepare_call_skips_cwd_injection_for_raw_and_tightens_raw_history_one_way() {
        let _lock = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let orig_cwd = env::current_dir().unwrap();
        let _cwd = CwdGuard(orig_cwd);

        let base = env::temp_dir().join(format!(
            "lmemory-bridge-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(1)
        ));
        let _ = fs::remove_dir_all(&base);
        let home = base.join("home");
        let repo = base.join("repo");
        let non_git = base.join("plain");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&non_git).unwrap();
        _env.set("HOME", &home);
        _env.remove("LMEMORY_RAW_HISTORY");

        // Git dir assertions
        env::set_current_dir(&repo).unwrap();
        let canon_repo = env::current_dir().unwrap();

        let mut search_req = json!({"params": {"name": "lmemory_ask", "arguments": {"route": "search", "query": "q"}}});
        prepare_call(&mut search_req).unwrap();
        assert_eq!(search_req["params"]["arguments"]["project"], json!(canon_repo));

        let mut raw_missing = json!({"params": {"name": "lmemory_ask", "arguments": {"route": "raw", "query": "q"}}});
        prepare_call(&mut raw_missing).unwrap();
        assert!(raw_missing["params"]["arguments"].get("project").is_none());

        let mut raw_explicit = json!({"params": {"name": "lmemory_ask", "arguments": {"route": "raw", "query": "q", "project": "/work/explicit"}}});
        prepare_call(&mut raw_explicit).unwrap();
        assert_eq!(raw_explicit["params"]["arguments"]["project"], json!("/work/explicit"));

        _env.set("LMEMORY_RAW_HISTORY", "0");
        let mut raw_off = json!({"params": {"name": "lmemory_ask", "arguments": {"route": "raw", "query": "q"}}});
        prepare_call(&mut raw_off).unwrap();
        assert_eq!(raw_off["params"]["_meta"]["lmemory/rawHistory"], json!(false));

        _env.set("LMEMORY_RAW_HISTORY", "1");
        let mut raw_on = json!({"params": {"name": "lmemory_ask", "arguments": {"route": "raw", "query": "q"}}});
        prepare_call(&mut raw_on).unwrap();
        assert!(raw_on["params"]["_meta"].get("lmemory/rawHistory").is_none());

        // Non-Git dir assertions (only when no ancestor happens to contain .git)
        env::set_current_dir(&non_git).unwrap();
        let plain_cwd = env::current_dir().unwrap();
        if plain_cwd.ancestors().all(|p| !p.join(".git").exists()) {
            let mut plain_search = json!({"params": {"name": "lmemory_ask", "arguments": {"route": "search", "query": "q"}}});
            prepare_call(&mut plain_search).unwrap();
            assert!(plain_search["params"]["arguments"].get("project").is_none());

            let mut plain_raw = json!({"params": {"name": "lmemory_ask", "arguments": {"route": "raw", "query": "q"}}});
            prepare_call(&mut plain_raw).unwrap();
            assert!(plain_raw["params"]["arguments"].get("project").is_none());
        }

        let _ = fs::remove_dir_all(&base);
    }
}
