# Lmemory 接口文档（CLI / MCP / HTTP / Hooks）

## 版本记录
- `v2.3.2-dev / 20261207-auto-skill-lifecycle` → `2026-12-07 14:15 +08:00` → 对话后反思升级为分层自动 Skill 生命周期（[SKILL_REFLECTION.md](file:///Users/libo/projects/Lmemory/docs/SKILL_REFLECTION.md)）：`reflect_from_turns_llm` 输出 `MemoryItem` + 强类型 `SkillAction`（`noop|create|update|merge|retire`）；`lmemory skills sync [--dest DIR]` 与 `LMEMORY_AUTO_SKILL_SYNC` / `LMEMORY_SKILL_SYNC_DIRS` 双锁同步 `lmemory-auto-*`（含聚合 `lmemory-auto-global-guardrails`）；`import --file` 输出新增 `"skills"` 字段；`agy-hook stop` 默认本地同步并按纠错线索或 `LMEMORY_AGY_STOP_MIN_TURNS`/`LMEMORY_AGY_STOP_COOLDOWN_SECS` 节流触发反思 → 基于本仓库
- `v2.2.7-dev / 20261206-guardrails` → `2026-12-06 14:35 +08:00` → 新增独立防错规则子系统与三层作用域隔离召回：`02 经验与方法/防错规则/{通用,项目/<proj>}/`（英文 `02 Methods/Guardrails/{Global,Projects/<proj>}/`）、`lmemory guardrails <list|add|extract|promote>`、增强 `correct apply` / `ask` / `recall` 作用域参数、`MCP lmemory_correct`（`scope`/`project`/`when`/`category`）与 `lmemory_ask`（`project`）且紧凑 Schema 保持 `<=1500` 字节、`nightly` 扩至 12 步（新增 `extract_guardrails`） → 基于本仓库
- `2.2.5 工作区 / 20261202-retrieval` → 2026-12-02 19:10 +08:00 → 补充历史直答的项目、日期校验和多标识逐项证据。 本地工作区验证记录见 `.closed-loop/tasks/20261202-retrieval/`。
- `v2.2.6-dev / 20261202-npx-live-progress` → `2026-12-02 18:43 +08:00` → 为 `bin/lmemory-install.mjs`、Rust `cli_import` 与 Python `import_sessions.py` 补齐分阶段实时进度与 `LMEMORY_PROGRESS=1` 流式 `stderr` 计数（`stdout` 保持单行 JSON）；`import_sessions.py` 补全 `--all`/`--all-history` 与 `--distill-max 0`（不限）并打通安装器 `--cli` 透传、Python `recall_index.py --rebuild` 及 `tryDownloadRustBinary` 超时控制与动态蒸馏超时清理 → `npx dsh-lmemory` / `import` → 基于本仓库
- `v2.2.5-dev / 20261202-npx-auto-host-vault` → `2026-12-02 15:35 +08:00` → 更新 `bin/lmemory-install.mjs`：取消交互式记忆库目录提问，改为自动在首个选中工具安装根目录创建 `lmemory` 真库（Pi `~/.pi/agent/lmemory`、Codex `~/.codex/lmemory`、Antigravity `~/.gemini/lmemory`、Claude `~/.claude/lmemory`、Cursor `~/.cursor/lmemory`）并在其余选中工具根目录建共享目录软链（保护已有非空目录；本机已有记忆库（`~/.config/lmemory/vault` 指向的现存非空目录）时直接沿用且不建软链、不灌模板，优先级 `--vault` > `LMEMORY_VAULT` > 沿用已有 > 自动创建；同步备份并更新 `~/.config/lmemory/vault`） → `npx dsh-lmemory` → 基于本仓库
- `v2.2.4-dev / 20261202-npx-interactive-installer` → `2026-12-02 12:36 +08:00` → 新增零依赖 Node ESM 交互式 `npx` 安装入口 `bin/lmemory-install.mjs`（`package.json` 注册 `dsh-lmemory` / `lmemory-install`），支持 Pi/Codex/Antigravity/Claude/Cursor 探测多选、记忆库初始化、Rust 二进制复用/下载校验/Python 回退、全量导入及提炼模型策略（`auto` / `cli` / `api`） → `npx dsh-lmemory` → 基于本仓库
- `v2.2.3-rust / 20261202-pi-codex-agy-full-import-distill` → `2026-12-02 11:15 +08:00` → 补齐 `lmemory import` 全量历史参数（`--all`/`--all-history`/`--days 0`、`--agent`/`--agents`、`--distill-max 0`）与 `pi-backfill` 统一管道，打通 `pi`/`codex`/`agy`（Antigravity）宿主机 CLI 探活、无工具/只读调用、防污染注入、错误输出识别及多通道自动回退 → `import` / `pi-backfill` / `llm` / `doctor` → 基于本仓库
- `v2.2.2-rust / 20261202-recall-4-tweaks-retest13` → `2026-12-02 09:45 +08:00` → 为 MCP `lmemory_ask` 增加 `question` 参数别名（兼容客户端无 `required:["query"]` 前置拦截及 HTTP `q_sha256` 日志哈希，保持紧凑 Schema 全组合 `<=1500` 字节）并同步 `recall_note` 泛词过滤说明 → `mcp` / `recall` → 用户确认实施 4 项检索与 MCP 微调 → 基于本仓库
- `v2.2.1-rust / 20261201-cross-tool-eval-fixes` → `2026-12-01 20:25 +08:00` → 同步紧凑回执 `open_page` 回读指引、紧凑 MCP Schema 提示与钩子防污染环境变量门禁 → `route` / `mcp` / `capture` / `agy-hook` → 用户确认修复跨工具 2,000 题实测发现的全部问题 → 基于本仓库
- `v2.2.0-rust / 20261201-rust-rewrite-100pct` → `2026-12-01 10:36 +08:00` → 新增基线与纯 Rust 全量重写待实施契约 → 统一 CLI、MCP（stdio + Streamable HTTP）、只读 Viewer HTTP API、多宿主 Hooks 接口 → 用户确认采用全量纯 Rust 100% 重写并重新设计检索算法与本地无脱敏数据规则 → 基于本仓库（`98179d4` 基线）与本机环境 → 待实施与定向验收

---

## 1. 顶层统一 CLI 入口（`lmemory` 单二进制）

全局参数：`lmemory [--version] [--vault <PATH>] <subcommand> ...`（未传 `--vault` 时按 `LMEMORY_VAULT` > `OBSIDIAN_VAULT` > `${LMEMORY_VAULT_FILE:-~/.config/lmemory/vault}` 解析）。

### 1.1 用户与宿主高频子命令
- `lmemory ask <question> [--route {search,preference,correction,memory,project,suggest}] [--project P|--cwd DIR] [--compact]`：执行检索路由并输出标准回执（CLI 默认完整回执，`--compact` 或 `LMEMORY_COMPACT=1` 输出紧凑回执；传 `--project`/`--cwd` 时严格隔离其他项目的防错规则）。
- `lmemory status`：输出记忆库与夜间任务健康状态回执。
- `lmemory doctor`：执行只读自检（记忆库目录、首页、实时查询、别名表、模型通道、知识库、定时任务、已连接宿主），输出 `ok / note / FAIL` 与 `结论：OK` / `verdict: OK`（退出码 `0` 或 `1`）。
- `lmemory why <question> [--lang {en,zh}] [--json]`：只读输出 8 段检索解释或结构化 JSON（不写查询日志）。
- `lmemory view [--port 0] [--open] [--demo] [--lang {en,zh}] [--verbose]`：仅绑定 `127.0.0.1` 的只读可视化 HTTP 服务。
- `lmemory note <text> [--kind {decision,correction,note}]`：写入当日 `agent 记下.md`、记录变更台账并提交 Git `[lmemory-run <rid>]`。
- `lmemory kb <list|add|remove|mine|unmine|suggest|import> ...`：管理 `lmemory-kb.txt` 参考资料目录与外部文档导入。
- `lmemory demo [--lang {en,zh}] [--keep]`：在临时目录构建演示记忆库并验证决策、纠错取代与诚实拒答。
- `lmemory mcp [--http HOST:PORT] [--token-file FILE] [--allow-origin ORIGIN] [--label LABEL] [--log-queries] [--allow-write] [--workers N] [--refresh-every SEC] [--bank NAME=PATH] [--bank-token NAME=FILE] [--users FILE]`：运行 MCP 服务（stdio 或 Streamable HTTP）。

### 1.2 全量运维、钩子与夜间维护子命令（替代原 36 个 Python 脚本）
- `lmemory route [--compact] <route> [query]`：兼容 `route_knowledge.sh` / `.py` 调用契约。
- `lmemory recall [--vault V] [--query Q] [--scope S] [--project P|--cwd DIR] [--limit 5] [--lines 1] [--json] [--rebuild] [--stats]`：索引刷新、统计与 JSON 检索输出（支持按项目上下文过滤防错规则）。
- `lmemory lookup --map <PATH> --vault <PATH> [--query Q] [--suggest] [--explain] [--limit 5]`：别名锁精确查询与冲突检测。
- `lmemory zones <real|install-path|lang> <VAULT> [REL]`：中英文目录映射解析。
- `lmemory import [--vault V] [--days N|--all|--all-history] [--yesterday] [--agents LIST] [--distill] [--dry-run] [--consent] [--revoke] [--nightly] [--intraday] [--file PATH] [--local] [--overlap {link,skip}] [--exclude-root PATH] [--distill-max N] [--undo RUN_ID] [--cli PATH] [--model NAME]`：支持 Claude Code、Codex、Cursor、Antigravity、Pi 的全项目历史会话导入（`--all` / `--days 0` 扫全部历史；`--agents` 逗号分隔或重复过滤，自动归一化 `agy`→`antigravity`、`claude`→`claude-code`；`--distill-max 0` 不限提炼上限；返回新增 `distill_failed` 字段；`--file` 单文件反思模式返回新增 `guardrails` 与 `skills` 变更计数，受 `LMEMORY_SESSION_REFLECT=auto|local|off` 控制）与宿主匹配模型通道增量断点蒸馏。
- `lmemory import-claude-mem ...` / `lmemory pi-backfill [--dry-run] [--distill] ...`：兼容 `claude-mem` SQLite 导入；`pi-backfill` 复用 `import` 统一管道（默认 `--all --agents pi` 解析 Pi v3 tree JSONL 并支持大模型提炼）。
- `lmemory capture <start|prompt|turn|end> [--agent {claude,codex,cursor,antigravity}]` & `lmemory agy-hook <start|prompt|stop|import-bg> ...` & `lmemory exec-gate`：全宿主生命周期钩子与执行门禁（stdin JSON -> stdout JSON，异常兜底退出码 `0`；在 `LMEMORY_NO_QUERY_LOG=1`、`LMEMORY_NO_CAPTURE=1`、`ZEROGROK_CHILD_RUN=1` 或 `/tmp`、`/var/folders` 等临时/评测目录下自动短路会话采集与纠错候选写入；`agy-hook stop` 仅在命中纠错线索或满足 `LMEMORY_AGY_STOP_MIN_TURNS`/`LMEMORY_AGY_STOP_COOLDOWN_SECS` 时触发大模型反思，其余轮次走快速本地摘录同步）。
- `lmemory recollect [--vault V] [--routes ...] [--json] <text>`：提问钩子下意识触发词与高置信召回。
- `lmemory correct [--vault V] apply --new <text> [--old <text>] [--page <rel>] [--scope {global,project}] [--project <name_or_path>] [--project-root <path>] [--when <text>] [--category <cat>] [--commit]`：当场防错规则落盘（写入 `02 经验与方法/防错规则/{通用,项目/<proj>}/`），支持同作用域合并计数与取代旧规则，并兼容旧页 `superseded` / `⚠ 已改` 标记。
- `lmemory guardrails <list|add|extract|promote> [--vault V] ...`：独立防错规则管理与离线提取（`extract [--days N] [--all] [--dry-run] [--no-llm]` 从会话摘录与 `纠正候选.md` 增量提取人工纠正防错规则，默认启用大模型甄别且失败批次不降级写入；`promote <rel>` 将项目级防错规则提升为通用级）。
- `lmemory experience [--vault V] [digest|learn|suggest] ...` & `lmemory skills [--vault V] [nightly|list|show|export|sync|undo] ...`：经验卡与技能生命周期管理（`sync [--dest DIR]` 将 `active` 自动 Skill 与全局防错汇总按 `.lmemory-auto-skills.json` 双锁同步到宿主目录并自动清理已退役的 `lmemory-auto-*` 目录；`undo <run>` 回滚指定运行提交）。
- `lmemory nightly [--vault V] [--cli C] [--model M] [--steps ...] [--dry-run]`：12 步夜间自进化总编排（`import_sessions`、`import_claude_mem`、`extract_guardrails`、`compile_subconscious`、`learn_mentions`、`reconsolidate`、`consolidate_topics`、`answer_cards`、`skills`、`checkup`、`cocite`、`backup`，同时兼容连字符步名），并提供 `daily-evolution`、`hot`、`propose-aliases`、`daily-seal` 运维入口。
- `lmemory team <user-add|user-remove|changes> ...` & `lmemory backup [run|init|saved|verify|restore|status] ...` & `lmemory product ...`：团队权限审计、加密备份校验与产品问题台账。

---

## 2. MCP 协议接口（JSON-RPC 2.0 over Stdio & Streamable HTTP）

- 支持协议版本：`2025-11-25`、`2025-06-18`、`2025-03-26`、`2024-11-05`。
- 默认紧凑 Schema 预算：stdio 默认核心工具下（`LMEMORY_FULL_SCHEMA != "1"`）`len(instructions) + len(json.dumps(tools)) <= 1500`（启用 `--http` / `LMEMORY_TOPICS=1` 附加工具时除外）。
- 工具集：`lmemory_ask`（支持 `query` 及回退别名 `question`，两者均空白时返回 `query is required`，支持可选 `project`/`cwd` 过滤项目防错规则）、`lmemory_status`、`lmemory_note`、`lmemory_correct`（支持可选 `scope`/`project`/`when`/`category` 写入防错规则目录）、`lmemory_learn`、`lmemory_skill`、`lmemory_changes`（HTTP 写/多用户模式）、`lmemory_topics`（`LMEMORY_TOPICS=1`）；核心工具数与紧凑 Schema 字节预算严格保持 `<= 1500` 字节。
- 回执首行状态契约：
  - `memory: direct`：仅用于 `canonical_lookup` 别名锁命中或单条已验证历史轮次直中。
  - `memory: related`：用于常规排序召回命中（紧凑模式同步输出 `open_page:` 指引，提示客户端在片段不完整时读取列出的原文件核实后再决定是否拒答）；当 `LMEMORY_STRICT=1` 时折叠为 `memory: none` + `recall: none` + `related_pages: ...`，同时保留 `knowledge_base:` 参考资料块。
  - `memory: none`：库外或低于证据门槛时诚实拒答。
- 带明确项目和日期的历史原话直答须核对对应轮次的日期和项目。分别查询多个大写配置标识时，回执以 `identifier:` 标注各项来源，以 `missing_identifiers:` 列出缺失项。完整证据可从返回的页面和行号回读。
- Streamable HTTP 端点与安全门控：
  - 非回环地址绑定未配置鉴权时拒绝启动（退出码 `2`）；Token 长度须 `>= 16`。
  - `GET /healthz`（`200`/`503`）、`GET /metrics`（`200`/`401` Prometheus 文本）、`POST /mcp` 或 `POST /mcp/<bank>`（校验 Origin `403`、Bearer `401/403`、`MCP-Protocol-Version` `400`、Body `<= 1MB` `413`、`Content-Type: application/json` `415`、JSON 解析 `400`、通知 `202`、正常响应 `200`）；`GET /mcp` 与 `DELETE` 返回 `405 Allow: POST`。

---

## 3. 只读 Viewer HTTP 接口（`lmemory view`）

- 严格绑定 `127.0.0.1:<port>`，校验 `Host` 头（非本机回环返回 `403`），仅允许 `GET/HEAD`（其余返回 `405`），全部响应携带严格离线 `Content-Security-Policy`。
- 静态与数据路由：`/`、`/app.js`、`/app.css`、`/favicon.ico`、`/api/config`、`/api/stats`、`/api/pages`、`/api/page`、`/api/graph`、`/api/experience`、`/api/recalled`、`/api/nightly`、`/api/why`。
