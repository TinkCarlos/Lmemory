//! Pure host-file edits. Both installers use the same checks before touching disk.
use super::*;
use serde_json::{json, Value};
use toml_edit::{value, Array, DocumentMut, Table};

pub(super) const HOSTS: &[&str] = &[
    "codex",
    "antigravity",
    "gemini",
    "claude",
    "cursor",
    "pi",
    "claude-desktop",
];

pub(super) fn paths(host: &str) -> Result<(PathBuf, Option<PathBuf>)> {
    let home = config::home_dir();
    let root = |var: &str, sub: &str| {
        env::var(var)
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| config::expand_tilde(&v))
            .unwrap_or_else(|| home.join(sub))
    };
    let pair = |dir: PathBuf, name: &str| (dir.join(name), Some(dir.join("hooks.json")));
    Ok(match host {
        "codex" => pair(root("CODEX_HOME", ".codex"), "config.toml"),
        "antigravity" => pair(home.join(".gemini/config"), "mcp_config.json"),
        "cursor" => pair(home.join(".cursor"), "mcp.json"),
        "gemini" => (home.join(".gemini/settings.json"), None),
        "claude" => (
            home.join(".claude.json"),
            Some(home.join(".claude/settings.json")),
        ),
        "claude-desktop" => (
            crate::doctor::claude_desktop_dir(&home).join("claude_desktop_config.json"),
            None,
        ),
        "pi" => (
            root("PI_CODING_AGENT_DIR", ".pi/agent").join("mcp.json"),
            None,
        ),
        _ => return Err(format!("unknown app {host}").into()),
    })
}

pub(super) fn registered(app: &str, raw: &str) -> Result<bool> {
    if !raw.contains("lmemory") {
        return Ok(false);
    }
    let (root, pointer): (Value, &str) = if app == "codex" {
        (
            toml_edit::de::from_str(raw).map_err(|_| "invalid Codex TOML")?,
            "/mcp_servers/lmemory",
        )
    } else {
        (serde_json::from_str(raw)?, "/mcpServers/lmemory")
    };
    let Some(entry) = root.pointer(pointer) else {
        return Ok(false);
    };
    // Preserve explicitly standalone clients during a shared service upgrade.
    let shared = config::home_dir().join(".local/share/lmemory-shared/shared.py");
    Ok(entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| Path::new(c) == shared)
        || entry["args"] == json!(["shared", "client"]))
}

fn python(command: &str) -> bool {
    let name = Path::new(command)
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .trim_end_matches(".exe");
    name.strip_prefix("python")
        .is_some_and(|s| s.chars().all(|c| c == '.' || c.is_ascii_digit()))
}

fn script(path: &str, name: &str) -> bool {
    let home = config::home_dir();
    let root = env::var_os("LMEMORY_SKILL_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".agents/skills/lmemory"));
    let p = config::expand_tilde(path);
    p == root.join("scripts").join(name)
        || p == home
            .join(".agents/skills/lmemory-obsidian/scripts")
            .join(name)
        || name == "lmemory-agy.py" && p == home.join(".gemini/config/hooks").join(name)
}

pub(super) struct Target {
    pub bin: PathBuf,
    pub vault: PathBuf,
    pub state: PathBuf,
    pub shared: bool,
    pub previous: Option<PathBuf>,
}

impl Target {
    fn binding(&self, key: &str, raw: &str) -> Result<()> {
        let actual = config::expand_tilde(raw);
        if key == "LMEMORY_AUTO_SKILL_SYNC" {
            if !matches!(raw, "0" | "1") {
                return Err("unrecognized custom environment".into());
            }
            return Ok(());
        }
        if key == "LMEMORY_RUST_BIN" {
            if !self.engine(raw) {
                return Err("separate engine binding".into());
            }
            return Ok(());
        }
        if !actual.is_absolute() {
            return Err(format!("unresolved {key} binding").into());
        }
        let state = key == "LMEMORY_STATE_DIR";
        let expected = if state { &self.state } else { &self.vault };
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        if real(&actual) != real(expected)
            && (state
                || !self
                    .previous
                    .as_ref()
                    .is_some_and(|p| real(&actual) == real(p)))
        {
            return Err(format!("existing {key} has a separate target").into());
        }
        Ok(())
    }
    fn engine(&self, s: &str) -> bool {
        let p = config::expand_tilde(s);
        p == self.bin
            || p == installed_bin()
            || p == config::home_dir()
                .join(".local/share/lmemory/bin")
                .join(exe_name())
    }
    fn validate(&self, entry: &Value) -> Result<()> {
        let cmd = entry["command"]
            .as_str()
            .ok_or("unknown lmemory MCP entry")?;
        let args: Vec<String> = match entry.get("args") {
            Some(v) => serde_json::from_value(v.clone())?,
            None => Vec::new(),
        };
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let via_bridge = (config::home_dir().join(".local/share/lmemory-shared/shared.py")
            == Path::new(cmd)
            && args.is_empty())
            || self.engine(cmd) && args == ["shared", "client"];
        if via_bridge {
            if !self.shared {
                return Err("shared MCP unavailable; repair with --shared".into());
            }
        } else {
            let explicit = match args.as_slice() {
                ["mcp"] if self.engine(cmd) => None,
                ["--vault", v, "mcp"] | ["mcp", "--vault", v] if self.engine(cmd) => Some(*v),
                [p] if python(cmd) && script(p, "mcp_server.py") => None,
                [p, "--vault", v] if python(cmd) && script(p, "mcp_server.py") => Some(*v),
                _ => return Err("unrecognized MCP entry named lmemory, preserved".into()),
            };
            if let Some(v) = explicit {
                self.binding("--vault", v)?;
            }
        }
        if entry.get("env_vars").is_some() {
            return Err("cannot safely migrate inherited environment".into());
        }
        if let Some(env) = entry.get("env") {
            for (key, val) in env.as_object().ok_or("invalid MCP environment")? {
                match key.as_str() {
                    "LMEMORY_STATE_DIR"
                    | "LMEMORY_VAULT"
                    | "OBSIDIAN_VAULT"
                    | "LMEMORY_AUTO_SKILL_SYNC" => {
                        self.binding(key, val.as_str().ok_or("invalid MCP environment value")?)?
                    }
                    _ if self.shared => {
                        return Err("shared worker cannot inherit custom environment".into())
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
    fn args(&self) -> Vec<String> {
        if self.shared {
            vec!["shared".into(), "client".into()]
        } else {
            vec![
                "--vault".into(),
                self.vault.to_string_lossy().into_owned(),
                "mcp".into(),
            ]
        }
    }
    fn mcp(&self, root: &mut Value) -> Result<()> {
        let servers = root
            .as_object_mut()
            .ok_or("invalid MCP root")?
            .entry("mcpServers")
            .or_insert(json!({}))
            .as_object_mut()
            .ok_or("invalid mcpServers")?;
        if let Some(old) = servers.get("lmemory") {
            self.validate(old)?;
        }
        let entry = servers.entry("lmemory").or_insert(json!({}));
        entry["command"] = json!(self.bin);
        entry["args"] = json!(self.args());
        entry["env"]["LMEMORY_STATE_DIR"] = json!(self.state);
        // Never leave an obsolete vault in the environment when the command switches.
        for key in ["LMEMORY_VAULT", "OBSIDIAN_VAULT"] {
            if entry["env"].get(key).is_some() {
                entry["env"][key] = json!(self.vault);
            }
        }
        Ok(())
    }
    pub(super) fn toml(&self, raw: &str) -> Result<String> {
        let original: Value = toml_edit::de::from_str(raw).map_err(|_| "invalid Codex TOML")?;
        if let Some(old) = original.pointer("/mcp_servers/lmemory") {
            self.validate(old)?;
        }
        let mut doc = raw
            .parse::<DocumentMut>()
            .map_err(|_| "invalid Codex TOML")?;
        let servers = doc
            .as_table_mut()
            .entry("mcp_servers")
            .or_insert_with(|| {
                let mut table = Table::new();
                table.set_implicit(true);
                toml_edit::Item::Table(table)
            })
            .as_table_mut()
            .ok_or("cannot safely edit inline MCP servers")?;
        let lm = servers
            .entry("lmemory")
            .or_insert(toml_edit::Item::Table(Table::new()))
            .as_table_mut()
            .ok_or("unexpected MCP server type")?;
        lm["command"] = value(self.bin.to_str().ok_or("non UTF-8 engine")?);
        lm["args"] = value(self.args().iter().map(String::as_str).collect::<Array>());
        if self.state != config::home_dir().join(".local/state/lmemory") || lm.contains_key("env") {
            let vars = lm
                .entry("env")
                .or_insert(toml_edit::Item::Table(Table::new()))
                .as_table_like_mut()
                .ok_or("invalid Codex environment")?;
            vars.insert(
                "LMEMORY_STATE_DIR",
                value(self.state.to_str().ok_or("non UTF-8 state")?),
            );
            for key in ["LMEMORY_VAULT", "OBSIDIAN_VAULT"] {
                if vars.contains_key(key) {
                    vars.insert(key, value(self.vault.to_str().ok_or("non UTF-8 vault")?));
                }
            }
        }
        let edited = doc.to_string();
        let parsed: Value =
            toml_edit::de::from_str(&edited).map_err(|_| "cannot read updated Codex TOML")?;
        self.validate(&parsed["mcp_servers"]["lmemory"])?;
        Ok(edited)
    }
    pub(super) fn owns_hook(&self, command: &str, agent: &str) -> Result<bool> {
        if !command.contains("lmemory") {
            return Ok(false);
        }
        let mut words = shlex::split(command).ok_or("malformed hook command")?;
        if words.first().is_some_and(|s| s == "env") {
            words.remove(0);
        }
        let mut bindings = Vec::new();
        while words
            .first()
            .is_some_and(|s| s.starts_with("LMEMORY_") || s.starts_with("OBSIDIAN_VAULT="))
        {
            let item = words.remove(0);
            let Some((k, v)) = item.split_once('=') else {
                return Ok(false);
            };
            if !matches!(
                k,
                "LMEMORY_VAULT"
                    | "OBSIDIAN_VAULT"
                    | "LMEMORY_RUST_BIN"
                    | "LMEMORY_STATE_DIR"
                    | "LMEMORY_AUTO_SKILL_SYNC"
            ) {
                return Ok(false);
            }
            bindings.push((k.to_string(), v.to_string()));
        }
        let agy = agent == "antigravity";
        if !agy {
            if words.len() >= 2
                && words[words.len() - 2] == "--agent"
                && *words.last().unwrap() == agent
            {
                words.truncate(words.len() - 2);
            } else if agent != "claude" {
                return Ok(false);
            }
        }
        let Some(sub) = words.pop() else {
            return Ok(false);
        };
        if !(if agy {
            matches!(sub.as_str(), "start" | "prompt" | "stop")
        } else {
            matches!(sub.as_str(), "start" | "prompt" | "turn" | "end")
        }) {
            return Ok(false);
        }
        match words.as_slice() {
            [py, p]
                if python(py)
                    && script(
                        p,
                        if agy {
                            "lmemory-agy.py"
                        } else {
                            "lmemory_capture.py"
                        },
                    ) => {}
            [bin, rest @ ..] if self.engine(bin) => {
                let Some((action, mut options)) = rest.split_last() else {
                    return Ok(false);
                };
                if action != if agy { "agy-hook" } else { "capture" } {
                    return Ok(false);
                }
                while let [k, v, tail @ ..] = options {
                    match k.as_str() {
                        "--vault" => self.binding(k, v)?,
                        "--state-dir" => self.binding("LMEMORY_STATE_DIR", v)?,
                        _ => return Ok(false),
                    }
                    options = tail;
                }
                if !options.is_empty() {
                    return Ok(false);
                }
            }
            _ => return Ok(false),
        }
        for (k, v) in bindings {
            self.binding(&k, &v)?;
        }
        Ok(true)
    }
    fn hook_command(&self, agent: &str, sub: &str) -> Result<String> {
        let mut words = vec![
            self.bin.to_str().ok_or("non UTF-8 engine")?,
            "--vault",
            self.vault.to_str().ok_or("non UTF-8 vault")?,
        ];
        if self.state != config::home_dir().join(".local/state/lmemory") {
            words.extend(["--state-dir", self.state.to_str().ok_or("non UTF-8 state")?]);
        }
        if agent == "antigravity" {
            words.extend(["agy-hook", sub]);
        } else {
            words.extend(["capture", sub, "--agent", agent]);
        }
        if words.iter().any(|s| s.contains(['\n', '\r', '\0'])) {
            return Err("invalid control character in hook".into());
        }
        if cfg!(windows) {
            if words.iter().any(|s| s.contains(['"', '%', '!'])) {
                return Err("unsafe Windows hook path".into());
            }
            return Ok(words
                .into_iter()
                .map(|s| {
                    if s.contains([' ', '&', '|', '\\', '(', ')']) {
                        format!("\"{s}\"")
                    } else {
                        s.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(" "));
        }
        Ok(shlex::try_join(words)?)
    }
    fn hooks(&self, root: &mut Value, agent: &str, add: bool) -> Result<()> {
        let agy = agent == "antigravity";
        let nested = matches!(agent, "claude" | "codex");
        let key = if agy { "lmemory" } else { "hooks" };
        if agent == "codex"
            && root
                .as_object()
                .ok_or("expected object")?
                .keys()
                .any(|k| !matches!(k.as_str(), "description" | "hooks"))
        {
            return Err("incompatible codex hooks document".into());
        }
        if !add && root.get(key).is_none() {
            return Ok(());
        }
        if add && agent == "cursor" && root.get("version").is_none() {
            root["version"] = json!(1);
        }
        let groups = root
            .as_object_mut()
            .ok_or("expected object")?
            .entry(key)
            .or_insert(json!({}))
            .as_object_mut()
            .ok_or("invalid hooks configuration")?;
        let events: &[(&str, &str, u32)] = match agent {
            "antigravity" => &[
                ("SessionStart", "start", 10),
                ("PreInvocation", "prompt", 10),
                ("Stop", "stop", 5),
            ],
            "cursor" => &[
                ("sessionStart", "start", 10),
                ("beforeSubmitPrompt", "prompt", 10),
                ("stop", "turn", 5),
                ("sessionEnd", "end", 5),
            ],
            "claude" => &[
                ("SessionStart", "start", 10),
                ("SessionEnd", "end", 10),
                ("UserPromptSubmit", "prompt", 10),
                ("Stop", "turn", 10),
                ("PreCompact", "end", 10),
            ],
            _ => &[
                ("SessionStart", "start", 10),
                ("UserPromptSubmit", "prompt", 10),
                ("Stop", "turn", 5),
                ("SessionEnd", "end", 3),
            ],
        };
        if agy
            && groups
                .keys()
                .any(|ev| !events.iter().any(|(name, _, _)| name == ev))
        {
            return Err("unrecognized Antigravity group".into());
        }
        for &(ev, sub, timeout) in events {
            if !add && !groups.contains_key(ev) {
                continue;
            }
            let items = groups
                .entry(ev)
                .or_insert(json!([]))
                .as_array_mut()
                .ok_or("invalid hooks event")?;
            let mut found = false;
            let mut adapt = |hook: &mut Value| -> Result<()> {
                let old = hook["command"].as_str().unwrap_or("");
                if self.owns_hook(old, agent)? {
                    let words = shlex::split(old).ok_or("invalid lifecycle hook")?;
                    if !words.iter().any(|w| w == sub) {
                        return Err("custom hook event preserved".into());
                    }
                    let mut replacement = self.hook_command(agent, sub)?;
                    if let Some(flag) = words
                        .iter()
                        .find(|w| w.starts_with("LMEMORY_AUTO_SKILL_SYNC="))
                    {
                        if cfg!(windows) {
                            return Err("custom hook environment preserved".into());
                        }
                        replacement = format!("{flag} {replacement}");
                    }
                    hook["command"] = json!(replacement);
                    found = true;
                } else if agy
                    || old.contains("lmemory")
                        && (old.contains("capture")
                            || old.contains("agy-hook")
                            || old.contains("lmemory-agy"))
                {
                    return Err("custom or restricted Lmemory hook preserved".into());
                }
                Ok(())
            };
            for item in items.iter_mut() {
                if nested && item.get("hooks").is_some() {
                    for inner in item["hooks"].as_array_mut().ok_or("invalid nested hooks")? {
                        adapt(inner)?;
                    }
                } else {
                    adapt(item)?;
                }
            }
            if found || !add {
                continue;
            }
            let mut hook = json!({"command":self.hook_command(agent,sub)?,"timeout":timeout});
            if agent != "cursor" {
                hook["type"] = json!("command");
            }
            if nested {
                hook = json!({"hooks":[hook]});
            }
            if agent == "claude" && sub == "start" {
                hook["matcher"] = json!("startup|clear|compact");
            }
            items.push(hook);
        }
        Ok(())
    }
    pub(super) fn render(&self, raw: &str, agent: &str, hooks: bool, add: bool) -> Result<String> {
        if !hooks && !add && !registered(agent, raw)? {
            return Ok(raw.to_owned());
        }
        if !hooks && agent == "codex" {
            return self.toml(raw);
        }
        let mut root: Value = if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(raw)?
        };
        if !root.is_object() {
            return Err("configuration must be an object".into());
        }
        if hooks {
            let prior = (!add).then(|| root.clone());
            self.hooks(&mut root, agent, add)?;
            if prior.as_ref() == Some(&root) {
                return Ok(raw.to_owned());
            }
        } else {
            self.mcp(&mut root)?;
        }
        Ok(serde_json::to_string_pretty(&root)? + "\n")
    }
    pub(super) fn preflight(&self, apps: &[String]) -> Result<()> {
        for &host in HOSTS {
            if apps.iter().any(|a| a == host) {
                continue;
            }
            let (mcp, hooks) = paths(host)?;
            for p in [Some(mcp), hooks].into_iter().flatten() {
                if p.try_exists()? && fs::read_to_string(&p)?.contains("lmemory") {
                    return Err(format!("Cannot switch vaults while {host} is excluded").into());
                }
            }
        }
        let providers = config::home_dir().join(".t3/userdata/providers/antigravity");
        if providers.try_exists()? && !apps.iter().any(|s| s == "antigravity") {
            for d in fs::read_dir(providers)? {
                for name in ["mcp_config.json", "hooks.json"] {
                    let p = d
                        .as_ref()
                        .map_err(|e| e.to_string())?
                        .path()
                        .join("config")
                        .join(name);
                    if p.try_exists()? && fs::read_to_string(p)?.contains("lmemory") {
                        return Err("Cannot switch vaults while Antigravity is excluded".into());
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn from_stdin() -> Result<()> {
    let data: Value = serde_json::from_reader(std::io::stdin().lock())?;
    let path = |k: &str| data[k].as_str().map(config::expand_tilde);
    let target = Target {
        vault: path("vault").ok_or("missing vault")?,
        bin: path("engine").ok_or("missing engine")?,
        state: path("state").unwrap_or_else(config::state_dir),
        shared: data["shared"] == true,
        previous: path("previous"),
    };
    if let Some(hosts) = data.get("hosts") {
        return target.preflight(&serde_json::from_value::<Vec<String>>(hosts.clone())?);
    }
    let app = data["agent"].as_str().ok_or("missing agent")?;
    print!(
        "{}",
        target.render(
            data["raw"].as_str().ok_or("missing configuration")?,
            app,
            data["hooks"] == true,
            true
        )?
    );
    Ok(())
}
