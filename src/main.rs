pub mod associate;
pub mod canonical;
pub mod capture;
pub mod config;
pub mod demo;
pub mod doctor;
pub mod import;
pub mod index;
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
  ask <question> [--route <route>] [--compact]   Query memory vault
  why <question> [--lang en|zh] [--json]         Explain how a lookup ranked & gated
  view [--port 0] [--open] [--demo] [--lang ..]  Read-only loopback web viewer (127.0.0.1)
  status                                         Vault & nightly upkeep health receipt
  doctor                                         One-verdict environment & lookup check
  note <text> [--kind decision|correction|note]  Record a 1-line note with git audit trail
  kb <list|add|remove|mine|unmine|suggest|import> Manage reference knowledge-base folders
  demo [--lang en|zh] [--keep]                   Run throwaway decision/correction/refusal demo
  mcp [--http HOST:PORT] [--token-file FILE] ..  Run MCP server (stdio or Streamable HTTP)

OPERATIONS, HOOKS & NIGHTLY SUBCOMMANDS:
  import [--days N|--all] [--agents LIST] [--distill] ... Import Claude/Codex/Cursor/Antigravity/Pi sessions
  import-claude-mem ...                          Import claude-mem observations
  pi-backfill [--dry-run] [--distill] ...        Backfill Pi coding agent sessions (full history)
  route [--compact] <route> [query]              Direct router receipt entrypoint
  recall [--query Q] [--json] [--rebuild] ...    Direct index refresh / JSON recall
  lookup --vault V [--query Q] [--suggest] ...   Canonical alias lock lookup
  zones <real|install-path|lang> <VAULT> [REL]   Zone prefix mapping resolver
  capture <start|prompt|turn|end> [--agent ...]  Claude/Codex/Cursor lifecycle hook
  agy-hook <start|prompt|stop|import-bg> ...     Antigravity lifecycle hook
  exec-gate                                      Pre-tool Clippings & Obsidian safety gate
  recollect [--json] <text>                      Prompt-time subconscious recollection
  correct apply --new <text> [--old ..] [--page] Immediate correction & supersede writer
  experience [digest|learn|suggest] ...          Experience card manager
  skills [nightly|list|show|export|undo] ...     Skill lifecycle & exporter
  nightly [--steps ...] [--dry-run]              11-step nightly self-evolution runner
  daily-evolution [--dry-run]                    Daily seal + nightly runner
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
        "ask" => {
            let mut route_name = "search".to_string();
            let mut compact = env::var("LMEMORY_COMPACT").ok().as_deref() == Some("1");
            let mut vault = global_vault.clone();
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
                    "--compact" => {
                        compact = true;
                        j += 1;
                    }
                    "--help" | "-h" => {
                        println!("usage: lmemory [--vault V] ask <question> [--route search|preference|correction|memory|project|suggest] [--compact]");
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
            let Ok(mut con) = index::connect(&index::cache_path(&v)) else {
                eprintln!("failed to open recall index");
                return 1;
            };
            match route::execute_route(&v, &mut con, &route_name, &question, compact) {
                Ok(out) => {
                    println!("{out}");
                    0
                }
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
            let mut lang_opt: Option<String> = None;
            let mut as_json = false;
            let mut vault = global_vault.clone();
            let mut q_parts = Vec::new();
            let mut j = 0;
            while j < rest.len() {
                match rest[j].as_str() {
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
            why::cli_why(vault.as_deref(), &q_parts.join(" "), lang_opt.as_deref(), as_json)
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
            let mut j = 0;
            while j < rest.len() {
                if rest[j] == "--vault" && j + 1 < rest.len() {
                    vault = Some(expand_tilde(&rest[j + 1]));
                    j += 2;
                } else {
                    j += 1;
                }
            }
            doctor::cli_doctor(vault.as_deref())
        }
        "demo" => {
            let mut lang = env_lang().to_string();
            let mut keep = false;
            let mut j = 0;
            while j < rest.len() {
                match rest[j].as_str() {
                    "--lang" if j + 1 < rest.len() => {
                        lang = rest[j + 1].clone();
                        j += 2;
                    }
                    "--keep" => {
                        keep = true;
                        j += 1;
                    }
                    _ => j += 1,
                }
            }
            demo::cli_demo(&lang, keep)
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
        "route" => route::cli_route(v_ref, rest),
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
            eprintln!("unknown subcommand: {other}");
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

    #[test]
    fn test_turn_level_recall_full_rank1_and_honest_refusal() {
        let tmp = env::temp_dir().join(format!(
            "lmemory-rust-unit-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)
        ));
        let vault = tmp.join("vault");
        let cache = tmp.join("cache");
        let state = tmp.join("state");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(vault.join("02 经验与方法/Research")).unwrap();
        env::set_var("LMEMORY_CACHE_DIR", &cache);
        env::set_var("LMEMORY_STATE_DIR", &state);
        env::set_var("LMEMORY_NO_QUERY_LOG", "1");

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
        let (compact_b, full_b) = mcp::compact_schema_budget_check(true, true);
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
}
