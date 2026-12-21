// The host, not a copy of its hashing algorithm, decides whether each command will run.
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

pub(super) fn inspect(source: &Path) -> Result<Value, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut child = Command::new("codex")
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let (send, recv) = mpsc::channel();
    let out = child.stdout.take().expect("piped stdout");
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Ok(msg) = serde_json::from_str::<Value>(&line) {
                if msg["id"] == 2 {
                    let _ = send.send(msg);
                    break;
                }
            }
        }
    });
    let result = (|| {
        let input = child.stdin.as_mut().ok_or("no stdin")?;
        for request in [
            json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"lmemory_doctor","version":crate::config::VERSION},"capabilities":{"experimentalApi":true}}}),
            json!({"method":"initialized"}),
            json!({"id":2,"method":"hooks/list","params":{"cwds":[cwd]}}),
        ] {
            writeln!(input, "{request}").map_err(|e| e.to_string())?;
        }
        let reply = recv
            .recv_timeout(Duration::from_secs(6))
            .map_err(|e| e.to_string())?;
        let row = &reply["result"]["data"][0];
        if row["errors"].as_array().is_some_and(|v| !v.is_empty()) {
            return Err("hook configuration errors".into());
        }
        let mut statuses = json!({});
        for h in row["hooks"].as_array().ok_or("hooks/list unavailable")? {
            if h["sourcePath"].as_str().map(Path::new) != Some(source) {
                continue;
            }
            let Some(event) = h["eventName"].as_str() else {
                continue;
            };
            let cmd = h["command"].as_str().unwrap_or_default();
            if !cmd.contains("lmemory")
                || !cmd.contains(" capture ")
                || !cmd.contains("--agent codex")
            {
                continue;
            }
            let status = if h["enabled"] == true {
                h["trustStatus"].as_str().unwrap_or("unknown")
            } else {
                "disabled"
            };
            if statuses[event].is_null() || status != "trusted" {
                statuses[event] = json!(status);
            }
        }
        Ok(statuses)
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}
