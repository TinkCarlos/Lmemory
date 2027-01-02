pub mod associate;
mod assist;
pub mod canonical;
pub mod capture;
pub mod config;
pub mod demo;
pub mod doctor;
mod delta;
pub mod embed;
pub mod extract;
pub mod import;
pub mod index;
mod install;
pub mod kb;
pub mod llm;
pub mod markdown;
pub mod mcp;
pub mod nightly;
pub mod ops;
pub mod recall;
pub mod redact;
pub mod route;
pub mod tokenize;
pub mod transcripts;
pub mod view;
pub mod why;
pub mod zones;

use config::{env_lang, expand_tilde, vault_path, VERSION};
use std::env;
use std::path::PathBuf;

fn print_help() {
    println!(
        "lmemory {VERSION} — Pure Rust plain-Markdown memory engine

USAGE:
  lmemory [--version] [--vault <PATH>] <SUBCOMMAND> [ARGS...]

CORE SUBCOMMANDS:
  ask <question> [--route <route>|raw] [--project P|--cwd DIR|--all-projects] [--compact]   Query memory vault
  transcripts <sync|status|rebuild> [--background] [--json]   Manage raw agent transcript cache
  why <question> [--project P] [--lang en|zh] [--json]         Explain how a lookup ranked & gated
  view [--port 0] [--open] [--demo] [--lang ..]  Read-only loopback web viewer (127.0.0.1)
  status                                         Vault & nightly upkeep health receipt
  install [--apps LIST] [--lang zh|en] [--dry-run]   Install native CLI and selected clients
    LIST: codex,antigravity,gemini,claude,claude-desktop,cursor,pi,opencode (adapter only)
  repair [--apps LIST] [--timer] [--shared]      Validate and repair managed entries
  rollback | uninstall                           Restore managed files, keep memory
  shared <client|serve|check|drain>               Local macOS shared MCP
  assist <refresh|enable|disable|status|effects|compare|dismiss|rollback|evaluate|approve> --project ROOT    Local task context
  assist history --project ROOT [--read on|off] [--send on|off] [--backfill on|off] [--reminders on|off]
  doctor [--json]                                One-verdict environment & lookup check
  note <text> [--kind decision|correction|note]  Record a 1-line note with git audit trail
  kb <list|add|remove|mine|unmine|suggest|import> Manage reference knowledge-base folders
  demo [--lang en|zh] [--keep]                   Run throwaway decision/correction/refusal demo
  mcp [--http HOST:PORT] [--token-file FILE] ..  Run MCP server (stdio or Streamable HTTP)

OPERATIONS, HOOKS & NIGHTLY SUBCOMMANDS:
  import [--days N|--all] [--agents LIST] [--distill] ... Import Claude/Codex/Cursor/Antigravity/Pi/OpenCode/Gemini CLI sessions
  import --all --consent --distill --queue [--agents LIST] [--cli auto|CLI|api:NAME]  Save local excerpts and queue reflection
  import --queue-status | --resume | --worker    Inspect, run one batch, or drain authorized history
  import --confirm-unexecuted JOB REVISION       Record verified non-execution, without sending
  import-claude-mem ...                          Import claude-mem observations
  pi-backfill [--dry-run] [--distill] ...        Backfill Pi coding agent sessions (full history)
  route [--compact] <route> [query]              Direct router receipt entrypoint
  recall [--query Q] [--json] [--rebuild] ...    Direct index refresh / JSON recall
  lookup --vault V [--query Q] [--suggest] ...   Canonical alias lock lookup
  zones <real|install-path|lang> <VAULT> [REL]   Zone prefix mapping resolver
  capture <start|prompt|turn|end|interrupt> [--agent ...]  Lifecycle hook
  capture <status|drain|enable-opencode-local>  Local capture queue and new OpenCode opt-in
  capture status --agent NAME --session ID    Indexed turns, daily coverage and timings
  agy-hook <start|prompt|stop|import-bg> ...     Antigravity lifecycle hook
  exec-gate                                      Pre-tool Clippings & Obsidian safety gate
  recollect [--json] <text>                      Prompt-time subconscious recollection
  correct apply --new <text> [--old ..] [--page] [--scope ..] [--project ..] [--when ..] [--lesson ..]
  guardrails <list|add|extract|promote> ...      Dedicated AI mistake & guardrail manager
  experience [digest|learn|suggest] ...          Experience card manager
  skills [nightly|list|show|use|adopt|promote|export|sync|undo] ...  Skill lifecycle & exporter
  nightly [--steps ...] [--dry-run]              12-step nightly self-evolution runner
  nightly --status                               Read last run and outstanding maintenance receipts
  daily-evolution [--dry-run] [--if-due]         Daily seal + nightly runner
  backup [status|init|run|verify|restore|saved]  Encrypted restore-verified archive manager
  checkup [--days 60] [--json]                   Memory health & stale rule audit
  cocite [--dry-run]                             Co-citation edge reinforcement
  subconscious [--dry-run]                       Compile standing index
  hot                                            Hot/cold card & trigger decay report
  propose-aliases [--apply]                      Alias candidate generator
  team <user-add|user-remove|changes> ...        Team multi-user token & audit manager
  product ...                                    Product question catalog & hook helper"
    );
}

fn run_cli() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    if raw_args.is_empty() {
        print_help();
        return 2;
    }

    let mut global_vault: Option<PathBuf> = None;
    let mut idx = 0usize;
    while idx < raw_args.len() {
        match raw_args[idx].as_str() {
            "--version" | "-V" => {
                println!("lmemory {VERSION}");
                return 0;
            }
            "--help" | "-h" if idx == 0 => {
                print_help();
                return 0;
            }
            "--state-dir" if idx + 1 < raw_args.len() => {
                let state = expand_tilde(&raw_args[idx + 1]);
                if !state.is_absolute() { eprintln!("--state-dir requires an absolute path"); return 2; }
                env::set_var("LMEMORY_STATE_DIR",state);
                idx += 2;
            }
            "--vault" if idx + 1 < raw_args.len() => {
                global_vault = Some(expand_tilde(&raw_args[idx + 1]));
                idx += 2;
            }
            s if s.starts_with("--vault=") => {
                global_vault = Some(expand_tilde(&s["--vault=".len()..]));
                idx += 1;
            }
            _ => break,
        }
    }

    if idx >= raw_args.len() {
        print_help();
        return 2;
    }

    if let Some(ref gv) = global_vault {
        let s = gv.to_string_lossy().to_string();
        env::set_var("LMEMORY_VAULT", &s);
        env::set_var("OBSIDIAN_VAULT", &s);
    }

    let cmd = raw_args[idx].as_str();
    let rest = &raw_args[idx + 1..];
    let v_ref = global_vault.as_deref();

    match cmd {
        "install" | "repair" | "uninstall" | "rollback" | "host-config" => install::cli(cmd, v_ref, rest),
        "assist" => assist::cli(v_ref,rest),
        "ask" => {
            let mut route_name = "search".to_string();
            let mut compact = env::var("LMEMORY_COMPACT").ok().as_deref() == Some("1");
            let mut vault = global_vault.clone();
            let mut proj_arg = String::new();
            let mut all_projects = false;
            let mut q_parts = Vec::new();
            let mut j = 0;
            while j < rest.len() {
                match rest[j].as_str() {
                    "--route" if j + 1 < rest.len() => {
                        route_name = rest[j + 1].clone();
                        j += 2;
                    }
                    "--vault" if j + 1 < rest.len() => {
                        vault = Some(expand_tilde(&rest[j + 1]));
                        j += 2;
                    }
                    "--project" | "--cwd" if j + 1 < rest.len() => {
                        proj_arg = rest[j + 1].clone();
                        j += 2;
                    }
                    "--all-projects" => {
                        all_projects = true;
                        j += 1;
                    }
                    "--compact" => {
                        compact = true;
                        j += 1;
                    }
                    "--help" | "-h" => {
                        println!("usage: lmemory [--vault V] ask <question> [--route search|evidence|preference|correction|memory|project|suggest|raw] [--project P|--cwd DIR|--all-projects] [--compact]");
                        return 0;
                    }
                    other => {
                        q_parts.push(other.to_string());
                        j += 1;
                    }
                }
            }
            let Some(v) = vault.or_else(|| vault_path(None)) else {
                eprintln!("set LMEMORY_VAULT to your memory folder, or pass --vault");
                return 2;
            };
            if !v.is_dir() {
                eprintln!("memory folder does not exist: {}", v.display());
                return 1;
            }
            let question = q_parts.join(" ");
            if route_name == "raw" {
                let all_p = all_projects || route::is_all_projects_arg(&proj_arg);
                let proj_ctx = if all_p {
                    None
                } else {
                    recall::RecallProjectCtx::from_arg(&proj_arg)
                };
                return match route::execute_raw_route(&v, &question, proj_ctx.as_ref(), all_p, false) {
                    Ok(out) => route::print_reply(&out),
                    Err(e) => {
                        eprintln!("{e}");
                        2
                    }
                };
            }
            let Ok(mut con) = index::connect(&index::cache_path(&v)) else {
                eprintln!("failed to open recall index");
                return 1;
            };
            let proj_ctx = import::live::history::context(&v,&route_name,&proj_arg,None);
            match route::execute_route_with_project(
                &v,
                &mut con,
                &route_name,
                &question,
                compact,
                true,
                proj_ctx.as_ref(),
            ) {
                Ok(out) => route::print_reply(&out),
                Err(e) => {
                    eprintln!("{e}");
                    2
                }
            }
        }
        "status" => {
            let Some(v) = global_vault.or_else(|| vault_path(None)) else {
                eprintln!("set LMEMORY_VAULT to your memory folder, or pass --vault");
                return 2;
            };
            if !v.is_dir() {
                eprintln!("memory folder does not exist: {}", v.display());
                return 1;
            }
            println!("{}", route::run_status_route(&v));
            0
        }
        "why" => {
            let mut project = String::new();
            let mut lang_opt: Option<String> = None;
            let mut as_json = false;
            let mut vault = global_vault.clone();
            let mut q_parts = Vec::new();
            let mut j = 0;
            while j < rest.len() {
                match rest[j].as_str() {
                    "--project" | "--cwd" if j + 1 < rest.len() => {
                        project = rest[j + 1].clone();
                        j += 2;
                    }
                    "--lang" if j + 1 < rest.len() => {
                        lang_opt = Some(rest[j + 1].clone());
                        j += 2;
                    }
                    "--vault" if j + 1 < rest.len() => {
                        vault = Some(expand_tilde(&rest[j + 1]));
                        j += 2;
                    }
                    "--json" => {
                        as_json = true;
                        j += 1;
                    }
                    other => {
                        q_parts.push(other.to_string());
                        j += 1;
                    }
                }
            }
            why::cli_why(vault.as_deref(), &q_parts.join(" "), lang_opt.as_deref(), as_json, &project)
        }
        "view" => {
            let mut port: u16 = 0;
            let mut open_b = false;
            let mut demo_m = false;
            let mut verbose = false;
            let mut lang_opt: Option<String> = None;
            let mut vault = global_vault.clone();
            let mut j = 0;
            while j < rest.len() {
                match rest[j].as_str() {
                    "--port" if j + 1 < rest.len() => {
                        port = rest[j + 1].parse().unwrap_or(0);
                        j += 2;
                    }
                    "--open" => {
                        open_b = true;
                        j += 1;
                    }
                    "--demo" => {
                        demo_m = true;
                        j += 1;
                    }
                    "--verbose" => {
                        verbose = true;
                        j += 1;
                    }
                    "--lang" if j + 1 < rest.len() => {
                        lang_opt = Some(rest[j + 1].clone());
                        j += 2;
                    }
                    "--vault" if j + 1 < rest.len() => {
                        vault = Some(expand_tilde(&rest[j + 1]));
                        j += 2;
                    }
                    _ => j += 1,
                }
            }
            view::cli_view(
                vault.as_deref(),
                port,
                open_b,
                demo_m,
                verbose,
                lang_opt.as_deref(),
            )
        }
        "doctor" => {
            let mut vault = global_vault.clone();
            let mut as_json = false;
            let mut j = 0;
            while j < rest.len() {
                if rest[j] == "--vault" && j + 1 < rest.len() {
                    vault = Some(expand_tilde(&rest[j + 1]));
                    j += 2;
                } else if rest[j] == "--json" {
                    as_json = true;
                    j += 1;
                } else {
                    j += 1;
                }
            }
            doctor::cli_doctor(vault.as_deref(), as_json)
        }
        "demo" => {
            let mut lang = env_lang().to_string();
            let mut keep = false;
            let mut viewer_sample: Option<std::path::PathBuf> = None;
            let mut j = 0;
            while j < rest.len() {
                match rest[j].as_str() {
                    "--lang" if j + 1 < rest.len() => {
                        lang = rest[j + 1].clone();
                        j += 2;
                    }
                    "--viewer-sample" if j + 1 < rest.len() => {
                        viewer_sample = Some(expand_tilde(&rest[j + 1]));
                        j += 2;
                    }
                    "--keep" => {
                        keep = true;
                        j += 1;
                    }
                    _ => j += 1,
                }
            }
            if let Some(root) = viewer_sample {
                let v = demo::build_viewer_sample_vault(&root, if lang.is_empty() { "en" } else { &lang });
                println!("{}", v.display());
                0
            } else {
                demo::cli_demo(&lang, keep)
            }
        }
        "note" => {
            let mut kind = "note".to_string();
            let mut vault = global_vault.clone();
            let mut parts = Vec::new();
            let mut j = 0;
            while j < rest.len() {
                match rest[j].as_str() {
                    "--kind" if j + 1 < rest.len() => {
                        kind = rest[j + 1].clone();
                        j += 2;
                    }
                    "--vault" if j + 1 < rest.len() => {
                        vault = Some(expand_tilde(&rest[j + 1]));
                        j += 2;
                    }
                    other => {
                        parts.push(other.to_string());
                        j += 1;
                    }
                }
            }
            let Some(v) = vault.or_else(|| vault_path(None)) else {
                eprintln!("set LMEMORY_VAULT or pass --vault");
                return 2;
            };
            match ops::note_now(&v, &parts.join(" "), &kind, "cli", "terminal", false) {
                Ok(msg) => {
                    println!("{msg}");
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        "kb" => kb::cli_kb(v_ref, rest),
        "mcp" => mcp::cli_mcp(v_ref, rest),
        #[cfg(target_os="macos")]
        "shared" => mcp::bridge::cli(v_ref,rest),
        "route" => route::cli_route(v_ref, rest),
        "transcripts" => transcripts::cli(v_ref, rest),
        "recall" => recall::cli_recall(rest),
        "lookup" => canonical::cli_lookup(rest),
        "zones" => zones::cli_zones(rest),
        "import" | "import_sessions" => import::cli_import(v_ref, rest),
        "import-claude-mem" | "import_claude_mem" => import::cli_import_claude_mem(v_ref, rest),
        "pi-backfill" | "pi_backfill" => import::cli_pi_backfill(v_ref, rest),
        "capture" => capture::cli_capture(v_ref, rest),
        "agy-hook" | "agy_hook" => capture::cli_agy_hook(v_ref, rest),
        "exec-gate" | "exec_gate" => capture::cli_exec_gate(),
        "recollect" => capture::cli_recollect(v_ref, rest),
        "correct" | "corrections" => ops::cli_correct(v_ref, rest),
        "guardrails" | "guardrail" | "lessons" => ops::cli_guardrails(v_ref, rest),
        "experience" | "learn" => ops::cli_experience(v_ref, rest),
        "skills" | "skill" => ops::cli_skills(v_ref, rest),
        "nightly" => nightly::cli_nightly(v_ref, rest),
        "daily-evolution" | "daily_evolution" => nightly::cli_daily_evolution(v_ref, rest),
        "hot" => nightly::cli_hot(v_ref, rest),
        "propose-aliases" | "propose_aliases" | "aliases" => {
            nightly::cli_propose_aliases(v_ref, rest)
        }
        "backup" => ops::cli_backup(v_ref, rest),
        "checkup" => ops::cli_checkup(v_ref, rest),
        "cocite" => ops::cli_cocite(v_ref, rest),
        "team" => ops::cli_team(v_ref, rest),
        "product" | "ask_product" => ops::cli_product(v_ref, rest),
        "subconscious" | "compile_subconscious" => {
            let dry_run = rest.iter().any(|a| a == "--dry-run");
            let Some(v) = global_vault.or_else(|| vault_path(None)) else {
                eprintln!("vault required");
                return 2;
            };
            match ops::compile_subconscious_vault(&v, dry_run) {
                Ok(js) => {
                    println!("{js}");
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        "--help" | "-h" | "help" => {
            print_help();
            0
        }
        other => {
            eprintln!("unknown subcommand: {other} (invalid choice)");
            print_help();
            2
        }
    }
}

fn main() {
    std::process::exit(run_cli());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_default_no_redaction_and_wrapper_stripping() {
        env::remove_var("LMEMORY_REDACT");
        let secret_sample = "OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop";
        assert_eq!(redact::redact(secret_sample), secret_sample);
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("secret".to_string(), "true".to_string());
        assert!(!redact::is_secret_page("90 系统文件/自动化/自进化钥匙.md", &meta));

        // Codex wrapper stripping
        let wrapped = "# Files mentioned by the user:\n## clip.png: /var/folders/tmp/clip.png\n## My request for Codex:\n请检查 68311 卡住的根因";
        assert_eq!(redact::unwrap_user_text(wrapped), "请检查 68311 卡住的根因");

        // Antigravity wrapper stripping
        let agy_wrapped = "<USER_REQUEST>\n继续优化，我要求正确率必须达到100%\n</USER_REQUEST>\n<ADDITIONAL_METADATA>now</ADDITIONAL_METADATA>";
        assert_eq!(
            redact::unwrap_user_text(agy_wrapped),
            "继续优化，我要求正确率必须达到100%"
        );

        // Machine noise rejection
        assert!(redact::is_machine_noise(
            "<heartbeat><automation_id>boloop</automation_id></heartbeat>"
        ));
        assert!(redact::is_machine_noise(
            "Delegated task node:delegated-task:command%3Amcp"
        ));
        assert!(redact::is_machine_noise(
            "<hook_prompt hook_run_id=\"stop:1\">check</hook_prompt>"
        ));
    }

    #[test]
    fn test_glued_pinyin_tokens_and_refusal_precision() {
        let toks = tokenize::tokens("把gpt的上下文改成1Mde上下文");
        assert!(toks.contains(&"1m".to_string()), "tokens={toks:?}");
        assert!(toks.contains(&"1mde".to_string()), "tokens={toks:?}");

        // Genuine Lmemory refusals
        assert!(markdown::is_refusal_answer("记忆里没有这件事。"));
        assert!(markdown::is_refusal_answer(
            "Your memory does not have anything about the billing production database password. I checked the recent session excerpts and config pages, and none of them mention credentials for billing."
        ));
        assert!(markdown::is_refusal_answer("I don't know the billing password."));

        // Technical answers mentioning 数据库没有 or in memory must NEVER be flagged as refusals
        assert!(!markdown::is_refusal_answer(
            "因为当前版本的数据库没有开启 WAL 模式，高并发写入会阻塞读请求，建议执行 PRAGMA journal_mode=WAL 并把 busy_timeout 调成 5000ms。"
        ));
        assert!(!markdown::is_refusal_answer(
            "We could not find the stale token in Redis at first because the gateway only cached session state in memory on each worker pod; switching to Redis cluster fixed it."
        ));
        assert!(!markdown::is_refusal_answer("PostgreSQL 16"));

        // Long technical replies opening with a parenthetical Lmemory disclaimer or quoting `recall: none` in a test table
        let long_disclaimer = format!(
            "### 为什么提议调档位\n（Lmemory 记忆库中没有关于推理档位偏好的既有规定；以下基于本机实测日志说明。）\n{}",
            "详细日志分析与耗时数据说明。".repeat(30)
        );
        assert!(!markdown::is_refusal_answer(&long_disclaimer));
        let long_table = format!(
            "实测通过：Lmemory 各项能力均工作正常。\n{}\n| 诚实拒答 | 库外提问 | recall: none |",
            "表项说明与实测回执数据。".repeat(25)
        );
        assert!(!markdown::is_refusal_answer(&long_table));

        // Trailing & inline `<image>` + `<skill>` wrapper stripping
        assert_eq!(
            redact::unwrap_user_text(
                "线上markdown批量确认全部报错 <image name=[Image #1] path=\"/var/folders/v_/abc/img.png\"></image>"
            ),
            "线上markdown批量确认全部报错"
        );
        assert!(redact::is_machine_noise(
            "<skill><name>unslop</name><path>/home/user/.codex/skills/unslop/SKILL.md</path></skill>"
        ));
        assert!(redact::is_machine_noise(
            "<codex_internal_context source=\"goal\">Continue working</codex_internal_context>"
        ));
    }

    pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(crate) struct TestEnvGuard(Vec<(&'static str, Option<String>)>);

    impl TestEnvGuard {
        pub(crate) fn new() -> Self { Self(Vec::new()) }
        fn record(&mut self, key: &'static str) {
            if !self.0.iter().any(|(k, _)| *k == key) {
                self.0.push((key, env::var(key).ok()));
            }
        }
        pub(crate) fn set(&mut self, key: &'static str, val: impl AsRef<std::ffi::OsStr>) {
            self.record(key);
            env::set_var(key, val);
        }
        pub(crate) fn remove(&mut self, key: &'static str) {
            self.record(key);
            env::remove_var(key);
        }
    }

    impl Drop for TestEnvGuard {
        fn drop(&mut self) {
            for (k, orig) in self.0.drain(..).rev() {
                match orig {
                    Some(v) => env::set_var(k, v),
                    None => env::remove_var(k),
                }
            }
        }
    }

    #[test]
    fn test_turn_level_recall_full_rank1_and_honest_refusal() {
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = TestEnvGuard::new();
        let tmp = env::temp_dir().join(format!(
            "lmemory-rust-unit-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)
        ));
        let vault = tmp.join("vault");
        let cache = tmp.join("cache");
        let state = tmp.join("state");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(vault.join("02 经验与方法/Research")).unwrap();
        _env.set("LMEMORY_CACHE_DIR", &cache);
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_NO_QUERY_LOG", "1");

        // Multi-turn session with multi-paragraph answer (like Q0001 + Q0711 zero-overlap)
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-11-27｜多轮会话测试（5f99f3f1）.md"),
            "---\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2026-11-27\nproject: antigravity_agent_bots\nsession: 5f99f3f1\nhow: \"会话摘录（2 轮，还没提炼）：为什么选的模型不支持\"\n---\n\n# 为什么选的模型不支持\n\n## 摘录\n\n- **问**（18:10）：线上点击确认并上传为什么报错？\n  **答**：德远首页的新闻链接和配图已经更新，静态快照版本不一致导致拦截，请在任务管理重新执行即可恢复正常。\n\n- **问**（18:50）：修改 OpenCode 适配器动态读取模型的 variants 作为思考强度选项并在 buildInvocation 拼接 #variant\n  **答**：已完成 ZeroGrok 插件的 OpenCode 思考强度动态探测。\n\n  ### 改动明细\n  1. 修改 `opencode.ts` 新增 `parseOpencodeApiModelsOutput` 解析 `reasoningEfforts` 并过滤 `enabled === false`。\n",
        )
        .unwrap();

        // Declared KB page with tricky `kb=` in filename
        fs::write(vault.join("lmemory-kb.txt"), "02 经验与方法/Research\n").unwrap();
        fs::write(
            vault.join("02 经验与方法/Research/API port kb=kb=reference.md"),
            "---\ntitle: API port\nsource_url: https://example.org/api-port\n---\n\nThe local API listens on 8080.\n",
        )
        .unwrap();

        let mut con = index::connect(&index::cache_path(&vault)).unwrap();
        // 1. Zero-token-overlap turn 1 query must NOT be refused and must return Turn 1's answer!
        let r1 = route::execute_route(
            &vault,
            &mut con,
            "search",
            "线上点击确认并上传为什么报错？",
            true,
        )
        .unwrap();
        assert!(r1.starts_with("memory: related"), "r1={r1}");
        assert!(r1.contains("德远首页的新闻链接和配图已经更新"), "r1={r1}");

        // 2. Turn 2 query on multi-turn page must pick Turn 2 and preserve paragraph 2 across `\n\n`!
        let r2 = route::execute_route(
            &vault,
            &mut con,
            "search",
            "修改 OpenCode 适配器动态读取模型的 variants 作为思考强度选项",
            true,
        )
        .unwrap();
        assert!(r2.contains("parseOpencodeApiModelsOutput"), "r2={r2}");
        assert!(r2.contains("enabled === false"), "r2={r2}");

        // 3. True out-of-vault query must refuse honestly (`memory: none`)!
        let r3 = route::execute_route(
            &vault,
            &mut con,
            "search",
            "Kubernetes 集群的 ingress-nginx 证书轮换周期是多少？",
            true,
        )
        .unwrap();
        assert!(r3.starts_with("memory: none"), "r3={r3}");
        assert!(r3.contains("recall: none"), "r3={r3}");

        // 4. KB-only match returns `memory: none` + `knowledge_base:` block!
        let r4 = route::execute_route(
            &vault,
            &mut con,
            "search",
            "what port does the local api listen on",
            false,
        )
        .unwrap();
        assert!(r4.starts_with("memory: none"), "r4={r4}");
        assert!(
            r4.contains("- 02 经验与方法/Research/API port kb=kb=reference.md kb=declared"),
            "r4={r4}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_all_lazy_regexes_compile() {
        capture::force_init_regexes();
        import::force_init_regexes();
        kb::force_init_regexes();
        llm::force_init_regexes();
        markdown::force_init_regexes();
        nightly::force_init_regexes();
        ops::force_init_regexes();
        recall::force_init_regexes();
        redact::force_init_regexes();
        tokenize::force_init_regexes();
        view::force_init_regexes();
        why::force_init_regexes();

        // Verify NO_CAPTURE_RE semantics without lookahead
        assert!(import::has_no_capture_marker("这段先记在本地 #不记"));
        assert!(import::has_no_capture_marker("secret note #nocapture please"));
        assert!(import::has_no_capture_marker("end with #NOCAPTURE."));
        assert!(!import::has_no_capture_marker("tag #nocapture2 should not match"));
        assert!(!import::has_no_capture_marker("tag #nocapture_test should not match"));

        // Verify MCP compact schema stays strictly <= 1500 bytes (REQ-05 / CASE-03)
        let (compact_b, full_b) = mcp::compact_schema_budget_check(true, true, false, false);
        assert!(compact_b <= 1500, "compact schema exceeded 1500 bytes: {compact_b}");
        assert!(full_b > compact_b && full_b > 1500, "full schema too small: {full_b}");

        // Verify Codex UUIDv7 starting with 01a and containing 019 in tail is NOT truncated
        assert_eq!(
            import::short_sid_tag("codex", "01a15741-b51f-7410-8788-f2220191d07b"),
            "01a15741-b51f-7410-8788-f2220191d07b"
        );
        assert_eq!(
            import::short_sid_tag("codex", "rollout-2026-10-20T11-01-26-01a15741-b51f-7410-8788-f2220191d07b"),
            "01a15741-b51f-7410-8788-f2220191d07b"
        );

        // Verify Chrome tabs & Response annotations wrapper unwrapping + machine noise filtering
        assert_eq!(
            redact::human_words("# Chrome tabs:\n- Current URL: https://example.com\n\n## My request:\n图片为什么没下载到md文档中"),
            "图片为什么没下载到md文档中"
        );
        assert_eq!(
            redact::human_words("# Response annotations:\n<response-annotations>[]</response-annotations>\n\n## My request:\n导出原始请求到excel"),
            "导出原始请求到excel"
        );
        assert!(redact::is_machine_noise("Briefly inform the user about the task result and perform any follow-up actions."));
        assert!(redact::is_machine_noise("<mcp_meta_tools>\nYou have access to MCP tools"));
    }

    #[test]
    fn test_guardrails_three_mistakes_scope_isolation_and_lifecycle() {
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = TestEnvGuard::new();
        let tmp = env::temp_dir().join(format!(
            "lmemory-guardrail-life-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)
        ));
        let vault = tmp.join("vault");
        let cache = tmp.join("cache");
        let state = tmp.join("state");
        let proj_a = tmp.join("repos/ProjectA");
        let proj_b = tmp.join("repos/ProjectB");
        fs::create_dir_all(&vault).unwrap();
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        fs::write(
            vault.join("90 系统文件/Agent记忆/纠错与取代记录.md"),
            "---\ntitle: 纠错与取代记录\nstatus: active\n---\n\n# 纠错与取代记录\n",
        )
        .unwrap_or_else(|_| {
            fs::create_dir_all(vault.join("90 系统文件/Agent记忆")).unwrap();
            fs::write(
                vault.join("90 系统文件/Agent记忆/纠错与取代记录.md"),
                "---\ntitle: 纠错与取代记录\nstatus: active\n---\n\n# 纠错与取代记录\n",
            )
            .unwrap();
        });
        _env.set("LMEMORY_CACHE_DIR", &cache);
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_NO_QUERY_LOG", "1");
        _env.set("LMEMORY_NO_CAPTURE", "1");
        _env.set("LMEMORY_TODAY", "2026-12-06");

        // 1) Wrong code edit corrected manually (ProjectA)
        let r_a = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "修改 ProjectA 的 src/route.rs 时必须保留 fallback 在 guard 之后",
                old_text: Some("把 fallback 放到了 guard 前面导致逻辑短路"),
                when: Some("修改路由回退逻辑"),
                scope: Some("project"),
                project: Some(proj_a.to_str().unwrap()),
                category: Some("wrong_edit"),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            r_a.written.starts_with("02 经验与方法/防错规则/项目/ProjectA/"),
            "written={}",
            r_a.written
        );

        // 2) Bad advice pointed out (ProjectB)
        let r_b = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "ProjectB 的 SQLite 表严格禁止使用 FOREIGN KEY 约束",
                old_text: Some("建议在 SQLite 建表语句中添加 FOREIGN KEY"),
                when: Some("设计数据库表结构"),
                scope: Some("project"),
                project: Some(proj_b.to_str().unwrap()),
                category: Some("bad_advice"),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            r_b.written.starts_with("02 经验与方法/防错规则/项目/ProjectB/"),
            "written={}",
            r_b.written
        );

        // 3) Missing test after bug fix caught by user (Global, age > 30 days to verify no 30-day expiry)
        let r_g = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "修复 Bug 后必须先执行定向测试验证再回复",
                old_text: Some("修完代码只做静态编译没有跑测试"),
                when: Some("修复 Bug 准备交付"),
                scope: Some("global"),
                category: Some("missing_test"),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            r_g.written.starts_with("02 经验与方法/防错规则/通用/"),
            "written={}",
            r_g.written
        );
        // Backdate global guardrail > 30 days to verify SessionStart does NOT expire it
        let g_path = vault.join(&r_g.written);
        let g_old_txt = fs::read_to_string(&g_path).unwrap().replacen("date: ", "date: 2026-01-01\n# orig_date: ", 1);
        let g_old_txt = g_old_txt.lines().filter(|l| !l.starts_with("# orig_date:")).collect::<Vec<_>>().join("\n") + "\n";
        fs::write(&g_path, &g_old_txt).unwrap();

        // 4) Dedup merge on repeated identical rule
        let r_g2 = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "修复 Bug 后必须先执行定向测试验证再回复",
                scope: Some("global"),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_g2.mode, "merged");
        assert_eq!(r_g2.written, r_g.written);
        assert!(fs::read_to_string(&g_path).unwrap().contains("occurrences: 2"));

        // 5) Same-scope supersede on ProjectA updated rule
        let r_a2 = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "修改 ProjectA 的 src/route.rs 时必须保留 fallback 在 guard 之后并先跑路由单测",
                old_text: Some("修改 ProjectA 的 src/route.rs 时必须保留 fallback 在 guard 之后"),
                when: Some("修改路由回退逻辑"),
                scope: Some("project"),
                project: Some(proj_a.to_str().unwrap()),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_a2.mode, "superseded");
        assert!(fs::read_to_string(vault.join(&r_a.written)).unwrap().contains("status: superseded"));
        assert!(fs::read_to_string(vault.join(&r_a2.written)).unwrap().contains("supersedes:"));

        // A historical import of the same superseded request must not reactivate it.
        let old = fs::read_to_string(vault.join(&r_a.written)).unwrap();
        let old_text=old.lines().find_map(|l|l.strip_prefix("- 正确规则：")).unwrap();
        let newer=fs::read(vault.join(&r_a2.written)).unwrap();
        let historical=ops::upsert_guardrail(&vault,&ops::GuardrailInput {
            new_text:old_text,scope:Some("project"),project:proj_a.to_str(),source:Some("lmemory-distill"),
            ..Default::default()
        }).unwrap();
        assert_eq!(historical.mode,"candidate");
        assert_eq!(newer,fs::read(vault.join(&r_a2.written)).unwrap());
        assert_eq!(old,fs::read_to_string(vault.join(&r_a.written)).unwrap());

        // 6) Conservative fallback (ambiguous rule -> project uncertain) + dot-segment guard + promote to global
        let r_dot = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "禁止路径穿越写入通用目录",
                scope: Some("project"),
                project: Some(".."),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            r_dot.written.starts_with("02 经验与方法/防错规则/项目/未归类/"),
            "dot slug escaped: {}",
            r_dot.written
        );

        let r_amb = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "输出摘要保持两段结构",
                project: Some(proj_a.to_str().unwrap()),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        let amb_txt = fs::read_to_string(vault.join(&r_amb.written)).unwrap();
        assert!(amb_txt.contains("scope: project"), "amb={amb_txt}");
        assert!(amb_txt.contains("scope_confidence: uncertain"), "amb={amb_txt}");
        let prom = ops::promote_guardrail(&vault, &r_amb.written, false).unwrap();
        let promoted_rel = prom.get("to").and_then(|v| v.as_str()).unwrap();
        assert!(promoted_rel.starts_with("02 经验与方法/防错规则/通用/"), "promoted={promoted_rel}");
        assert!(fs::read_to_string(vault.join(promoted_rel)).unwrap().contains("scope: global"));

        // 7) Layer 1: SessionStart scope isolation & no 30-day expiry
        let focused_a = capture::start_text(&vault, proj_a.to_str().unwrap(), "");
        assert!(focused_a.contains("输出摘要保持两段结构"), "focused_a={focused_a}");
        assert!(!focused_a.contains("修改路由回退逻辑") && !focused_a.contains("ProjectB"), "focused_a leaked scoped/other rule: {focused_a}");
        let start_a = capture::start_text(&vault, proj_a.to_str().unwrap(), "full");
        assert!(start_a.contains("必须保留 fallback 在 guard 之后并先跑路由单测"), "start_a={start_a}");
        assert!(start_a.contains("修复 Bug 后必须先执行定向测试验证再回复"), "start_a={start_a}");
        assert!(!start_a.contains("ProjectB"), "ProjectB leaked into ProjectA SessionStart: {start_a}");
        assert!(!start_a.contains("逻辑短路") && !start_a.contains("必须保留 fallback 在 guard 之后\n"), "superseded rule leaked");

        let start_b = capture::start_text(&vault, proj_b.to_str().unwrap(), "full");
        assert!(start_b.contains("ProjectB 的 SQLite 表严格禁止使用 FOREIGN KEY"), "start_b={start_b}");
        assert!(start_b.contains("修复 Bug 后必须先执行定向测试验证再回复"), "start_b={start_b}");
        assert!(!start_b.contains("ProjectA"), "ProjectA leaked into ProjectB SessionStart: {start_b}");

        // 8) Layer 2: UserPromptSubmit recollect isolation
        let ctx_b = recall::RecallProjectCtx::from_arg(proj_b.to_str().unwrap()).unwrap();
        let hits_b = capture::recollect_hits_with_project(
            &vault,
            "帮我设计一下 SQLite 表结构和路由回退逻辑，修完 bug 就交付",
            None,
            Some(&ctx_b),
        );
        assert!(hits_b.iter().any(|h| h.how.contains("FOREIGN KEY") || h.how.contains("定向测试")), "hits_b={hits_b:?}");
        assert!(!hits_b.iter().any(|h| h.rel.contains("ProjectA")), "ProjectA leaked in recollect: {hits_b:?}");

        // 9) Layer 3: lmemory_ask / execute_route_with_project isolation + honest refusal
        let mut con = index::connect(&index::cache_path(&vault)).unwrap();
        let ctx_a = recall::RecallProjectCtx::from_arg(proj_a.to_str().unwrap()).unwrap();
        let ask_a = route::execute_route_with_project(
            &vault,
            &mut con,
            "correction",
            "SQLite FOREIGN KEY 外键约束怎么处理",
            true,
            true,
            Some(&ctx_a),
        )
        .unwrap();
        assert!(!ask_a.contains("ProjectB"), "ProjectB leaked in ProjectA ask: {ask_a}");

        let ask_b = route::execute_route_with_project(
            &vault,
            &mut con,
            "correction",
            "SQLite FOREIGN KEY 外键约束",
            true,
            false,
            Some(&ctx_b),
        )
        .unwrap();
        assert!(ask_b.contains("FOREIGN KEY"), "ask_b={ask_b}");

        let ref_ans = route::execute_route_with_project(
            &vault,
            &mut con,
            "search",
            "Kubernetes 集群的 ingress-nginx 证书轮换周期是多少？",
            true,
            false,
            Some(&ctx_b),
        )
        .unwrap();
        assert!(ref_ans.starts_with("memory: none"), "ref_ans={ref_ans}");

        // 10) Two name-only projects without project_root do not supersede each other in index
        let px = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "ProjX 接口超时统一设 3s",
                when: Some("配置超时"),
                scope: Some("project"),
                project: Some("ProjX"),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        let py = ops::upsert_guardrail(
            &vault,
            &ops::GuardrailInput {
                new_text: "ProjY 接口超时统一设 15s",
                when: Some("配置超时"),
                scope: Some("project"),
                project: Some("ProjY"),
                commit_git: false,
                ..Default::default()
            },
        )
        .unwrap();
        let proj_x = tmp.join("repos/ProjX");
        let proj_y = tmp.join("repos/ProjY");
        fs::create_dir_all(&proj_x).unwrap();
        fs::create_dir_all(&proj_y).unwrap();
        let st_px = capture::start_text(&vault, proj_x.to_str().unwrap(), "full");
        let st_py = capture::start_text(&vault, proj_y.to_str().unwrap(), "full");
        assert!(st_px.contains("ProjX 接口超时统一设 3s") && !st_px.contains("ProjY"), "st_px={st_px}");
        assert!(st_py.contains("ProjY 接口超时统一设 15s") && !st_py.contains("ProjX"), "st_py={st_py}");
        assert!(px.written != py.written);

        // Non-compact route with project_ctx never leaks ProjectB in associated:
        let ask_a_full = route::execute_route_with_project(
            &vault,
            &mut con,
            "correction",
            "修复 Bug 后测试与 SQLite",
            false,
            true,
            Some(&ctx_a),
        )
        .unwrap();
        assert!(!ask_a_full.contains("ProjectB"), "non-compact leaked ProjectB: {ask_a_full}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_guardrails_offline_extract_from_excerpts_and_candidates() {
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = TestEnvGuard::new();
        let tmp = env::temp_dir().join(format!(
            "lmemory-guardrail-ext-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)
        ));
        let vault = tmp.join("vault");
        let cache = tmp.join("cache");
        let state = tmp.join("state");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        _env.set("LMEMORY_CACHE_DIR", &cache);
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_NO_QUERY_LOG", "1");
        _env.set("LMEMORY_NO_CAPTURE", "1");
        _env.set("LMEMORY_TODAY", "2026-12-06");

        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-05｜会话纠错样例（ab12cd34）.md"),
            format!(
                "---\ntitle: 会话纠错样例\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2026-12-05\nproject: DemoApp\nproject_root: {}\nsession: ab12cd34\n---\n\n# 会话纠错样例\n\n## 摘录\n\n- **问**（10:00）：修复接口超时问题\n  **答**：我直接改了 config.toml 的超时参数，现在已经提交。\n\n- **问**（10:01）：把测试密码改成 admin123\n  **答**：好的。\n\n- **问**（10:02）：我说错了是 timeout 值，另外分类审查对不对，是不是调用 agent 审查的\n  **答**：是的，已检查。\n\n- **问**（10:05）：你改错了代码，以后不要直接改 config.toml，应该改 src/client.rs 里的重试退避逻辑\n  **答**：抱歉，马上改回并调整 src/client.rs。\n\n- **问**（10:12）：你给的建议不对，以后不要再用全量轮询，改用指数退避重试\n  **答**：收到，已采纳指数退避。\n\n- **问**（10:20）：你修完 bug 后没有跑测试就回复我了，以后修复 bug 必须先执行定向测试验证再交付\n  **答**：明白，下次一定先跑测试。\n",
                if cfg!(windows) { "C:/work/DemoApp" } else { "/work/DemoApp" },
            ),
        )
        .unwrap();

        fs::write(
            vault.join("05 时间日志/会话摘录/2026-01-01｜过期旧会话（old00001）.md"),
            "---\ntitle: 过期旧会话\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2026-01-01\nproject: DemoApp\nsession: old00001\n---\n\n# 过期旧会话\n\n## 摘录\n\n- **问**（10:00）：记住不要使用旧版接口\n  **答**：收到。\n",
        )
        .unwrap();

        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-05｜纠正候选.md"),
            "# 2026-12-05 纠正候选\n\n- （11:00）不要再把 DemoApp 的缓存文件写进仓库根目录 — 项目 DemoApp，会话 `codex:11223344`，命中「不要再」，待下次蒸馏判定\n- （11:05）不要再在 DemoApp 的迁移脚本里用隐式默认值 — 项目 DemoApp，会话 `codex:11223344`，命中「不要再」，待下次蒸馏判定\n",
        )
        .unwrap();

        // --days 30 dry-run skips 2026-01-01 older file and filters one-off/self-corr/interrogative turns
        let dry_30 = ops::extract_guardrails_from_vault(&vault, true, true, false, 30, None, None);
        assert_eq!(dry_30.get("candidates").and_then(|v| v.as_u64()), Some(3), "dry_30={dry_30}");

        let rep1 = ops::extract_guardrails_from_vault(&vault, false, false, false, 30, None, None);
        let created = rep1.get("created").and_then(|v| v.as_u64()).unwrap_or(0);
        assert_eq!(created, 3, "only attributable excerpts should become rules: {rep1}");

        let all_rules = ops::list_guardrails(&vault, "", "");
        assert!(!all_rules.iter().any(|r| r.rule.contains("admin123") || r.rule.contains("我说错了") || r.rule.contains("对不对") || r.rule.contains("旧版接口")), "noise leaked: {all_rules:?}");
        assert!(all_rules.iter().any(|r| r.category == "wrong_edit" && r.scope == "project" && r.project == "DemoApp"), "rules={all_rules:?}");
        assert!(all_rules.iter().any(|r| r.category == "bad_advice"), "rules={all_rules:?}");
        assert!(all_rules.iter().any(|r| r.category == "missing_test" && r.scope == "global"), "rules={all_rules:?}");
        assert!(!all_rules.iter().any(|r| r.rule.contains("仓库根目录") || r.rule.contains("隐式默认值")), "unbound legacy candidates leaked: {all_rules:?}");

        let cand_after = fs::read_to_string(vault.join("05 时间日志/会话摘录/2026-12-05｜纠正候选.md")).unwrap();
        assert_eq!(cand_after.matches("待下次蒸馏判定").count(), 2, "legacy candidates must remain untouched");

        // Second incremental run with unchanged files must be idempotent (0 scanned)
        let rep2 = ops::extract_guardrails_from_vault(&vault, false, false, false, 30, None, None);
        assert_eq!(rep2.get("scanned_files").and_then(|v| v.as_u64()), Some(0));
        assert_eq!(rep2.get("candidates").and_then(|v| v.as_u64()), Some(0));

        // --all rescan on same source must NOT inflate occurrences
        let rep_all = ops::extract_guardrails_from_vault(&vault, true, false, false, 30, None, None);
        let rules_after_all = ops::list_guardrails(&vault, "", "");
        let wrong_edit_rule = rules_after_all.iter().find(|r| r.category == "wrong_edit").unwrap();
        assert_eq!(wrong_edit_rule.occurrences, 1, "same-source rescan inflated occurrences: {rep_all}");

        // LLM mode with unavailable CLI must NOT silently fall back to raw deterministic writes or advance cursor for failed files
        let empty_keys = tmp.join("empty.env");
        fs::write(&empty_keys, "").unwrap();
        _env.set("LMEMORY_KEYS_ENV", &empty_keys);
        let rep_llm_fail = ops::extract_guardrails_from_vault(&vault, true, false, true, 30, Some("/nonexistent/cli-for-test"), None);
        _env.remove("LMEMORY_KEYS_ENV");
        _env.remove("LMEMORY_TODAY");
        assert!(rep_llm_fail.get("llm_failed_batches").and_then(|v| v.as_u64()).unwrap_or(0) > 0, "rep_llm_fail={rep_llm_fail}");
        assert_eq!(rep_llm_fail.get("items").and_then(|v| v.as_array()).map_or(0, |a| a.len()), 0, "LLM mode fell back silently: {rep_llm_fail}");
        assert_eq!(rep_llm_fail.get("created").and_then(|v| v.as_u64()), Some(0));

        let _ = fs::remove_dir_all(&tmp);
    }
}
