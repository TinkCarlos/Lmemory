//! Local history stores, independent of the MCP or model providers configured for each host.
use super::*;

pub(super) fn discover() -> Vec<(&'static str, PathBuf)> {
    let home = home_dir();
    let mut sources = Vec::new();
    let db = opencode_path();
    if !db.as_os_str().is_empty() && !matches!(db.try_exists(), Ok(false)) {
        sources.push(("opencode", db));
    }
    let roots = match env::var("LMEMORY_GEMINI_TMP") {
        Ok(s) if s.trim().is_empty() => Vec::new(),
        Ok(s) => vec![expand_tilde(&s)],
        Err(_) => vec![home.join(".gemini/tmp"), home.join(".cache/.gemini/tmp")],
    };
    for root in roots {
        if matches!(root.try_exists(), Ok(false)) {
            continue;
        }
        let entries = WalkDir::new(&root)
            .follow_root_links(false)
            .max_depth(3)
            .into_iter()
            .filter_entry(|e| e.depth() < 2 || !e.file_type().is_dir() || e.file_name() == "chats");
        for entry in entries {
            match entry {
                Ok(e)
                    if e.file_type().is_file()
                        && e.path().parent().and_then(Path::file_name).is_some_and(|dir| dir == "chats")
                        && e.file_name().to_str().is_some_and(|s| {
                            s.starts_with("session-") && (s.ends_with(".json") || s.ends_with(".jsonl"))
                        }) =>
                {
                    sources.push(("gemini-cli", e.into_path()))
                }
                // Pass inaccessible paths through to read() for the import failure receipt.
                Err(e) => sources.push(("gemini-cli", e.path().unwrap_or(&root).to_path_buf())),
                _ => {}
            }
        }
    }
    sources
}

pub(super) fn read(agent: &str, path: &Path) -> Result<Vec<RawSession>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("expected a regular history file".into());
    }
    match agent {
        "opencode" => read_opencode(path, None).map_err(|e| format!("OpenCode: {e}")),
        "gemini-cli" => read_gemini(path).map_err(|e| format!("Gemini CLI: {e}")),
        _ => Err("unsupported history source".into()),
    }
}

fn session(agent: &str, id: &str, cwd: &str) -> Result<RawSession, String> {
    if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return Err("invalid session id".into());
    }
    if cwd.contains(['\r', '\n']) || (!cwd.is_empty() && !Path::new(cwd).is_absolute()) {
        return Err("invalid project directory".into());
    }
    Ok(RawSession {
        agent: agent.into(),
        session_id: id.into(),
        cwd: cwd.into(),
        project_hint: String::new(),
        custom_title: String::new(),
        turns: Vec::new(),
        marker:CaptureMark::None,
    })
}

fn user_message(s: &mut RawSession, parts: &[String], ts: &str) -> Result<bool, String> {
    let (asks,_)=s.marker.parse(parts);
    if asks.is_empty() || s.marker.blocked() {
        return Ok(false);
    }
    let timestamp = DateTime::parse_from_rfc3339(ts).map_err(|_| "invalid user message timestamp")?;
    let ts = timestamp.with_timezone(&Utc).to_rfc3339();
    let (day, hm) = parse_ts_local(&ts, timestamp.date_naive());
    s.turns.push(RawTurn { ts, day, hm, ask: asks.join("\n"), answer: String::new(), actions: Vec::new(),outcomes:Vec::new(),complete:true, prior_answers: Vec::new() });
    Ok(true)
}

// Only completed actions are evidence. Never forward attachments, reasoning or tool results.
fn action(t: &mut RawTurn, name: &str, args: &Value) {
    let name = match name {
        "run_shell_command" => "shell_command",
        "read" => "read_file",
        other => other,
    };
    let payload = if matches!(name, "edit" | "write" | "read_file" | "write_file" | "edit_file") {
        let Some(path) = ["path", "file_path", "filePath", "target_file"].iter().find_map(|&k| args[k].as_str()) else {
            return;
        };
        serde_json::json!({"path":path}).to_string()
    } else {
        args.to_string()
    };
    push_turn_action(&mut t.actions, summarize_tool_action(name, &payload, ActionFormat::Current), ActionFormat::Current);
}

pub(crate) fn read_opencode(path: &Path, only: Option<&str>) -> Result<Vec<RawSession>, String> {
    read_opencode_rows(path,only,false)
}
fn check_opencode_regular(path: &Path) -> Result<(), String> {
    if !fs::symlink_metadata(path).map_err(|e| e.to_string())?.is_file() {
        return Err("expected a regular database file".into());
    }
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    match fs::symlink_metadata(&wal) {
        Ok(meta) if !meta.is_file() => Err("expected a regular WAL file".into()),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenCodeChanged {
    pub(crate) session_id: String,
    pub(crate) updated_ms: i64,
}
pub(crate) fn list_opencode_changed_sessions(
    path: &Path,
    watermark_ms: i64,
) -> Result<(Vec<OpenCodeChanged>, i64, HashSet<String>), String> {
    check_opencode_regular(path)?;
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
    db.busy_timeout(std::time::Duration::from_millis(5_000)).map_err(|e| e.to_string())?;
    db.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY; BEGIN")
        .map_err(|e| e.to_string())?;
    let v2: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='session_v2')", [], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    let table = if v2 { "session_v2" } else { "session" };
    let has_updated = {
        let mut stmt = db.prepare(&format!("PRAGMA table_info({table})")).map_err(|e| e.to_string())?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1)).map_err(|e| e.to_string())?;
        let mut found = false;
        for c in cols {
            if c.map_err(|e| e.to_string())? == "time_updated" {
                found = true;
                break;
            }
        }
        found
    };
    let sql = if has_updated {
        format!("SELECT id, COALESCE(time_updated, 0) AS u FROM {table} WHERE parent_id IS NULL ORDER BY u DESC")
    } else {
        let msg_table = if v2 { "session_message" } else { "message" };
        format!(
            "SELECT s.id, COALESCE((SELECT MAX(m.time_created) FROM {msg_table} m WHERE m.session_id = s.id), 0) AS u FROM {table} s WHERE s.parent_id IS NULL ORDER BY u DESC"
        )
    };
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(|e| e.to_string())?;
    let mut changed = Vec::new();
    let mut max_updated = 0i64;
    let mut all_ids = HashSet::new();
    for row in rows {
        let (session_id, updated_ms) = row.map_err(|e| e.to_string())?;
        if updated_ms > max_updated {
            max_updated = updated_ms;
        }
        if watermark_ms <= 0 || updated_ms >= watermark_ms {
            changed.push(OpenCodeChanged { session_id: session_id.clone(), updated_ms });
        }
        all_ids.insert(session_id);
    }
    Ok((changed, max_updated, all_ids))
}
pub(super) fn read_opencode_rows(path:&Path,only:Option<&str>,final_only:bool)->Result<Vec<RawSession>,String>{
    check_opencode_regular(path)?;
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
    db.busy_timeout(std::time::Duration::from_millis(5_000)).map_err(|e| e.to_string())?;
    db.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY; BEGIN")
        .map_err(|e| e.to_string())?;
    let v2: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='session_v2')", [], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    // V2 stores finalized content on the message; session_part is its incremental fallback.
    // Use the message sequence index as outer loop to avoid sorting all transcript bodies.
    let sql = if v2 {
        "SELECT s.id, s.directory, m.type, m.time_created, m.data, m.id, s.revert,
           CASE WHEN m.type='user' AND json_type(m.data,'$.text')='text'
                   OR json_array_length(m.data,'$.content')>0 THEN '[]'
             ELSE (SELECT json_group_array(json(p.data) ORDER BY p.ordinal)
                     FROM session_part p WHERE p.session_id=s.id AND p.message_id=m.id
                       AND p.type IN ('text','tool')) END
         FROM session_message m CROSS JOIN session_v2 s ON s.id=m.session_id
         WHERE s.parent_id IS NULL AND m.type IN ('user','assistant','synthetic')
         ORDER BY m.session_id,m.seq"
    } else {
        "SELECT s.id, s.directory, json_extract(m.data,'$.role'), m.time_created, m.data, m.id, s.revert,
           (SELECT json_group_array(json(p.data) ORDER BY p.id)
              FROM part p WHERE p.session_id=s.id AND p.message_id=m.id
                AND json_extract(p.data,'$.type') IN ('text','tool'))
         FROM message m CROSS JOIN session s ON s.id=m.session_id
         WHERE s.parent_id IS NULL
         ORDER BY m.session_id,m.time_created,m.id"
    };
    // Queue workers replay one source session. Use the message session index instead of rescanning the DB.
    let single;
    let sql = if only.is_some() {
        single = sql.replace("WHERE s.parent_id IS NULL", "WHERE m.session_id=?1 AND s.parent_id IS NULL");
        single.as_str()
    } else {
        sql
    };
    let mut query = db.prepare(sql).map_err(|e| e.to_string())?;
    let rows = query
        .query_map(rusqlite::params_from_iter(only), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, String>(7)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut sessions: Vec<RawSession> = Vec::new();
    let mut accepting = false;
    let mut reverted = false;
    for row in rows {
        let (id, cwd, role, millis, raw, message_id, revert, fallback) = row.map_err(|e| e.to_string())?;
        if sessions.last().is_none_or(|s| s.session_id != id) {
            sessions.push(session("opencode", &id, &cwd)?);
            accepting = false;
            reverted = false;
        }
        let s = sessions.last_mut().expect("session inserted for this message");
        if let Some(revert) = revert {
            let info: Value = serde_json::from_str(&revert).map_err(|_| "invalid undo boundary")?;
            let stop = info["messageID"]
                .as_str()
                .or_else(|| info["messageId"].as_str())
                .ok_or("unrecognized undo boundary")?;
            reverted |= message_id == stop;
        }
        let msg: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let fallback: Vec<Value> = serde_json::from_str(&fallback).map_err(|e| e.to_string())?;
        let parts = msg["content"].as_array().filter(|a| !a.is_empty()).unwrap_or(&fallback);
        let mut texts: Vec<String> = parts
            .iter()
            .filter(|p| p["type"] == "text" && p["synthetic"] != true && p["ignored"] != true)
            .filter_map(|p| p["text"].as_str().map(String::from))
            .collect();
        if role == "user" {
            let display = msg["metadata"]["displayText"].as_str().filter(|s| !s.trim().is_empty());
            if let Some(raw) = msg["text"].as_str() {
                s.marker.parse(&[raw]);
                texts = vec![display.unwrap_or(raw).into()];
            }
            if reverted {
                s.marker.parse(&texts);
                continue;
            }
            let ts = DateTime::<Utc>::from_timestamp_millis(millis).ok_or("invalid message time")?;
            accepting = user_message(s, &texts, &ts.to_rfc3339())?;
        } else if role=="synthetic" && msg["metadata"]["notice"]=="restart" {
            // OpenCode resumes the outstanding human request after a service restart.
            continue;
        } else if role != "assistant" || msg["summary"] == true {
            accepting = false;
        } else if !reverted && accepting && msg["error"].is_null() {
            if let Some(t) = s.turns.last_mut() {
                // A failed or unfinished retry must not erase an earlier completed answer.
                if !texts.is_empty() && (!final_only || msg["finish"]=="stop") {
                    t.answer = texts.join("\n");
                }
                for p in parts.iter().filter(|p| p["type"] == "tool" && p["state"]["status"] == "completed") {
                    if let Some(name) = p["name"].as_str().or_else(|| p["tool"].as_str()) {
                        action(t, name, &p["state"]["input"]);
                    }
                }
            }
        }
    }
    sessions.retain(|s| s.marker.blocked() || !s.turns.is_empty());
    Ok(sessions)
}

fn gemini_parts(v: &Value) -> Vec<String> {
    if let Some(parts) = v.as_array() {
        parts
            .iter()
            .filter(|p| p["thought"] != true)
            .filter_map(|p| p.as_str().or_else(|| p["text"].as_str()).map(String::from))
            .collect()
    } else if v["thought"] == true {
        Vec::new()
    } else {
        v.as_str().or_else(|| v["text"].as_str()).map(String::from).into_iter().collect()
    }
}


// The registry owner, not a directory mentioned in an assistant reply, identifies the project.
fn gemini_cwd(path: &Path, hash: &str) -> Result<String, String> {
    if !path.parent().and_then(Path::file_name).is_some_and(|n| n == "chats") {
        return Ok(String::new());
    }
    let Some(dir) = path.parent().and_then(Path::parent) else {
        return Ok(String::new());
    };
    let marker = dir.join(".project_root");
    if marker.is_symlink() {
        return Err("linked project marker".into());
    }
    let mut owner = match fs::read_to_string(marker) {
        Ok(raw) => raw.trim().to_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    if owner.is_empty() {
        if let Some(root) = dir.parent().and_then(Path::parent) {
            let registry = root.join("projects.json");
            if registry.is_symlink() {
                return Err("linked project registry".into());
            }
            if registry.try_exists().map_err(|e| e.to_string())? {
                let raw = fs::read(registry).map_err(|e| e.to_string())?;
                let v: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
                for (path, slug) in v["projects"].as_object().ok_or("invalid projects.json")? {
                    if slug.as_str().is_some_and(|s| Some(s) == dir.file_name().and_then(|n| n.to_str()))
                        || crate::config::sha256_hex(path.as_bytes()) == hash
                    {
                        if !owner.is_empty() && owner != *path {
                            return Err("ambiguous project owner".into());
                        }
                        owner = path.clone();
                    }
                }
            }
        }
    }
    if !owner.is_empty() && !hash.is_empty() && crate::config::sha256_hex(owner.as_bytes()) != hash {
        return Err("session project hash mismatch".into());
    }
    Ok(owner)
}

// Gemini CLI journals revisions, rewinds and metadata changes in the same JSONL stream.
// Apply them before extracting any turns so that a removed message cannot reappear.
#[derive(Default)]
struct GeminiLog {
    id: String,
    hash: String,
    order: Vec<String>,
    messages: HashMap<String, Value>,
    marker:CaptureMark,
    subagent: bool,
}

impl GeminiLog {
    fn message(&mut self, msg: Value) -> Result<(), String> {
        let id = msg["id"].as_str().ok_or("missing message id")?.to_owned();
        if msg["type"] == "user" {
            self.marker.parse(&gemini_parts(&msg["content"]));
            self.marker.parse(&gemini_parts(&msg["displayContent"]));
        }
        if self.messages.insert(id.clone(), msg).is_none() {
            self.order.push(id);
        }
        Ok(())
    }

    fn record(&mut self, mut row: Value) -> Result<(), String> {
        if let Some(rewind) = row.get("$rewindTo") {
            let id = rewind.as_str().ok_or("invalid rewind")?;
            let idx = self.order.iter().position(|k| k == id).unwrap_or(0);
            for k in self.order.drain(idx..) {
                self.messages.remove(&k);
            }
        } else if let Some(patch) = row.get("$patch") {
            if !patch.is_object() {
                return Err("invalid message patch".into());
            }
            for update in std::iter::once(patch).chain(patch["updates"].as_array().into_iter().flatten()) {
                let Some(id) = update["id"].as_str() else {
                    continue;
                };
                if let (Some(msg), Some(content)) = (self.messages.get_mut(id), update.get("content")) {
                    if msg["type"]=="user"{self.marker.parse(&gemini_parts(content));}
                    msg["content"] = content.clone();
                }
            }
            if patch.get("removeIds").is_none() && patch.get("orderIds").is_none() {
                return Ok(());
            }
            for id in patch["removeIds"].as_array().into_iter().flatten() {
                self.messages.remove(id.as_str().ok_or("invalid message removal")?);
            }
            let mut tail = Vec::new();
            for id in patch["orderIds"].as_array().into_iter().flatten() {
                let k = id.as_str().ok_or("invalid message order")?;
                if self.messages.contains_key(k) {
                    tail.push(k.to_owned());
                }
            }
            let moved: HashSet<&str> = tail.iter().map(String::as_str).collect();
            if moved.len() != tail.len() {
                return Err("duplicate ids in message order".into());
            }
            self.order.retain(|k| self.messages.contains_key(k) && !moved.contains(k.as_str()));
            self.order.extend(tail);
        } else if row.get("id").is_some() {
            self.message(row)?;
        } else {
            if row.get("$set").is_some() {
                row = row["$set"].take();
            }
            self.subagent |= row["kind"] == "subagent" || !row["subagentMetadata"].is_null();
            if let Some(id) = row["sessionId"].as_str() {
                if !self.id.is_empty() && self.id != id {
                    return Err("mixed session identifiers".into());
                }
                self.id = id.into();
            }
            if let Some(hash) = row["projectHash"].as_str() {
                if !self.hash.is_empty() && self.hash != hash {
                    return Err("mixed project identifiers".into());
                }
                self.hash = hash.into();
            }
            if let Some(messages) = row.get_mut("messages") {
                self.order.clear();
                self.messages.clear();
                for msg in messages.as_array_mut().ok_or("invalid messages")? {
                    self.message(msg.take())?;
                }
            }
        }
        Ok(())
    }
}

fn read_gemini(path: &Path) -> Result<Vec<RawSession>, String> {
    read_gemini_opts(path, false)
}

pub(crate) fn read_gemini_tolerant(path: &Path) -> Result<Vec<RawSession>, String> {
    read_gemini_opts(path, true)
}

fn read_gemini_opts(path: &Path, tolerant: bool) -> Result<Vec<RawSession>, String> {
    let mut log = GeminiLog::default();
    let file = open_regular_nofollow(path).ok_or_else(|| "cannot open regular history file".to_string())?;
    let mut reader = BufReader::new(file);
    if path.extension().is_some_and(|e| e == "jsonl") {
        let mut buf = Vec::new();
        loop {
            let line = match read_line_bounded(&mut reader, &mut buf, MAX_TRANSCRIPT_LINE_BYTES) {
                Ok(BoundedLine::Eof) => break,
                Ok(BoundedLine::TooLong) => continue,
                Ok(BoundedLine::Line(line)) => line,
                Err(e) if tolerant && e.kind() == std::io::ErrorKind::InvalidData => continue,
                Err(_) if tolerant => break,
                Err(e) => return Err(e.to_string()),
            };
            if !line.trim().is_empty() {
                match serde_json::from_str(&line) {
                    Ok(row) => {
                        if let Err(e) = log.record(row) {
                            if !tolerant { return Err(e); }
                        }
                    }
                    Err(e) if !tolerant => return Err(e.to_string()),
                    Err(_) => continue,
                }
            }
        }
    } else {
        log.record(serde_json::from_reader(reader).map_err(|e| e.to_string())?)?;
    }
    if log.subagent {
        return Ok(Vec::new());
    }
    let mut s = session("gemini-cli", &log.id, &gemini_cwd(path, &log.hash)?)?;
    if log.marker.blocked(){
        s.marker=log.marker;
        return Ok(vec![s]);
    }
    let mut accepting = false;
    for id in log.order {
        let m = log.messages.get(&id).ok_or("missing ordered message")?;
        match m["type"].as_str() {
            Some("user") => {
                let mut parts = gemini_parts(&m["displayContent"]);
                if parts.is_empty() {
                    parts = gemini_parts(&m["content"]);
                }
                accepting = user_message(&mut s, &parts, m["timestamp"].as_str().unwrap_or(""))?;
            }
            Some("gemini") if accepting => {
                if let Some(t) = s.turns.last_mut() {
                    let body = gemini_parts(&m["content"]).join("\n");
                    if !body.trim().is_empty() {
                        t.answer = body;
                    }
                    for tool in m["toolCalls"].as_array().into_iter().flatten() {
                        if tool["status"] == "success" {
                            if let Some(name) = tool["name"].as_str() {
                                action(t, name, &tool["args"]);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if s.marker.blocked() || !s.turns.is_empty() {
        Ok(vec![s])
    } else {
        Ok(Vec::new())
    }
}

pub(crate) fn opencode_path() -> PathBuf {
    env::var("LMEMORY_OPENCODE_DB").map(|s| expand_tilde(&s)).unwrap_or_else(|_| {
        env::var("XDG_DATA_HOME")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| expand_tilde(&v))
            .unwrap_or_else(|| home_dir().join(".local/share"))
            .join("opencode/opencode.db")
    })
}
