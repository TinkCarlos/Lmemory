# Lmemory 接口文档（CLI / MCP / HTTP / Hooks）

## 版本记录

- `20270102-raw-transcript-search` · 2027-01-02 · 新增 · 已实现并按 S0554 本机上线验收（二进制 `72c0fb4915e5`） · 影响 `ROUTES`、`ask`/`route`/`lmemory_ask`、新增 `lmemory transcripts`、共享桥项目注入与 `LMEMORY_RAW_HISTORY` 开关 · 来源：`.talking-us/20270102-1731-Lmemory-全Agent原对话检索-详细需求文档.md` 与 `开发设计文档.md`（`REQ-24..28` / `AC-24..28`） · 代码快照：`main` `57b7407`（v2.6.0） · 已完成 `REG-63`–`REG-67` 隔离与在线验收（替代 `REQ-18` 旧 2 端只读扫描路径，保留 `REQ-19` `backfill`/`reminders` 独立）。

- `20261229-v2-native` · 2026-12-29 13:00 +08:00 · 2.5.5 本地候选。原生入口和权限开关见 [会话采集](AUTO_CAPTURE.md) 与 [团队部署](TEAM.md)。以下命令使用候选程序，实际安装前先核对程序摘要。
  - `lmemory [--vault ABS] install --apps LIST [--lang zh|en] [--dry-run]` 安装原生程序、模板和显选客户端。LIST 用逗号分隔，支持 codex、antigravity、gemini、claude、claude-desktop、cursor、pi、opencode。OpenCode 只安装宿主转发器，新增渠道还需已有授权与单独的 `capture enable-opencode-local`。安装不自动同意历史导入或后台提炼。
  - `repair [--apps LIST] [--shared] [--timer] [--dry-run]` 按当前版本检查配置。共享限 macOS 默认本地范围。仅迁移可核实的已有定时任务。未显选客户端只迁移已有共享入口和已有钩子。`rollback` 恢复上批，`uninstall` 逆序恢复各批，保留记忆库。共享端使用 `shared client|serve|check|drain`，排队超时 `-32001` 与排空拒绝 `-32002` 表示尚未提交。断线后结果未知的写请求须先查回执。
  - `capture status --agent AGENT --session ID` 返回每日 `eligible/covered/pending/no_new`、等待原因、`tail`、`context` 和可用的 `index_wait_ms/queue_ms/request_ms/publish_ms`。缺证字段允许 null。数值 0 表示已确认的零值。`doctor --json` 新增 SQLite 实际版本、收件和预算检查，诊断只读。
  - `assist history --project ROOT` 查看当前项目开关。`--read on` 允许本机查原文，`--send on` 允许向当前 AI 展示，`--backfill on` 另需后台模型授权，`--reminders on` 开启长会话提醒。这四项默认关闭，分别接收 on 或 off。关闭 read 将同时关闭 send。
  - 本机 CLI、原生 stdio 的 `search` 复用一次召回。合格的历史回查附带 `history: prior`、角色、会话短标识和定位。若只查到部分范围，会标明“仅核对部分历史”。HTTP、只读诊断、私密、严格、禁采和无日志路径都不会进入原文回查。`import --confirm-unexecuted JOB REVISION` 仅用于有权威证据确认未执行的请求。

- `20261220-install-recovery` · 本机用 `lmemory --vault <库> assist enable --project <绝对根目录>` 打开该项目的主动补充。要求已有采集同意。首次可用 `assist refresh` 从已有索引构建任务视图，`assist status` 通过 `project_enabled`、`assist`、`view_ready` 分别表示持久设置、进程配置和视图就绪情况。`assist disable` 关闭项目设置。进程显式设置的 `LMEMORY_ASSIST` 优先。项目开关不批准策略试用。
  - 当前项目存在当日尚未确认运行版本的构建报告，或唯一前文对应该任务时，匹配的验收短问可在历史结果前看到核对提示。提示指明日期、会话简称和行号，保留原证据等级和顺序。
  - `daily-evolution --if-due` 由 macOS 定时器在登录和预约时刻调用。未到时间、已经尝试或无法核对计划时均不发起模型请求。手工定向执行 `nightly --steps answer_cards,skills` 只恢复指定步骤，不做技能转正、撤回或宿主同步，也不推进整轮成功日期。

- `20261220-skill-revision` · 本地 REG-50 增量。仅在本机 stdio、`LMEMORY_ASSIST=on`、已有采集同意、非严格且项目和状态有效时，明确声明版本的项目技能在读取结果末尾增加 `skill_ref: <skill_id>@v<version>`。把该值传回原 `lmemory_skill` 的 `id` 即可要求相同版本。过期版本被拒绝且不记取用。在同次采纳操作中，写入前还要比对技能 ID、版本和来源摘要。原工具数与参数不变，HTTP、未启用、影子与严格模式照旧。读取成功不证明执行或验收成功。

- `20261220-assist-local` · REQ-07 至 REQ-14 已在本地源码实现下述入口。组合指标仍在隔离验收，未部署。A07 原设计保留，差异以本条为准。
  - `lmemory_ask` 沿用原工具名与参数。仅本机环境变量 `LMEMORY_ASSIST=on` 且传项目时，精简 project、correction、search 或默认请求可获得可选上下文。shadow 可作本机诊断，正常答复保持原样。试用跟踪须由本机宿主显式传 `params._meta["lmemory/assistTrace"]=true` 且允许记录，返回 `result._meta["lmemory/assist"]` 中的任务、版本、原因、宿主交付标志和输出摘要。屏蔽日志时不回传该元数据。交给宿主不代表用户看见。
  - CLI `lmemory --vault <库> assist <动作> --project <绝对根目录>`。refresh 从已授权的近期摘录编译本地视图，要求已有可读索引及允许采集。status 看状态，effects 看有版本的技能结果和未归因的旧计数。why 的 assist 是只读词法预览，不能作为线上展示记录。
  - compare 仅供 shadow 观察。提供 `--query` 和原始主回执 `--receipt`，需要时按由近及远传 `--previous`、`--earlier`、`--earliest`，不得用未来追问或目标答案补输入。返回各方案同一输入摘要及各自输出摘要。不得在共享机器命令行中传入含隐私的原文。
  - 在用户明确授权的本机管理入口，dismiss 用 `--id`，rollback 仅允许 `--version base`。可以指定 `--revision` 做乐观并发校验。approve / evaluate 接受 `--report`、`--report-sha256`、`--protocol`、`--scorer`，后三项分别为独立核准的报告、冻结协议和评估器 SHA-256。evaluate 对活跃 trial 的关键失败会停止试用，不能视作纯读操作。用 `python3 bench/real_questions/eval_assist.py --spec` 查看字段与准入指标。评估器不会自行开启试用。

- `20261220-1404-proactive` · 2026-12-20 14:04 +08:00 · 本机设计稿《主动协作与自进化方案》 · A07 本机任务提示与反馈边界，仅设计，未实施。
- `20261217-global-rules-and-engine` → `2026-12-17` → 本地实施并定向验证两层改动（未提交、未推送、未替换 `~/.local/bin/lmemory`）：1）安装/卸载层：`bin/lmemory-install.mjs` 新增 `--no-global-rules` 与 `LMEMORY_PROACTIVE_START/END` 托管块幂等写入 4 端全局规则（Antigravity/Codex/Claude 含 `@` 引用去重/Pi，支持 `--dry-run`、CommonMark 围栏与 HTML 注释防误判及 macOS/Windows 大小写归一化）、同步升级 `extras/cursor/lmemory.mdc` 与 `plugin/skills/lmemory/SKILL.md` / `skill/lmemory/SKILL.md`、`scripts/bootstrap.py --remove-global-rules` + `scripts/uninstall.sh` 卸载删块恢复（保留 CRLF、容错非 UTF-8、无 `removed:` 干跑）；2）Rust 引擎层：`src/mcp.rs` `lmemory_ask` 规则提示与 `lmemory_learn` 改道提示区分 `scope="project"`/`scope="global"`、`lmemory_correct` 与 `correct apply` 回执新增 `host_sync`（`synced`/`off`/`skipped (...)`/`failed (rule saved): ...`）、`src/extract.rs` 全局/长期规则归类 `guardrail` 并守住泄露降级与合法跨项目 `lmemory_learn`、`src/ops.rs` `record_user_rule` 写 `global` 后同步 `sync_auto_skills_to_hosts` → 本地定向验证通过（仅本地未发布）
- `20261216-1812-mote-p0-lightweight` → `2026-12-16 19:21 +08:00` → 已在本地工作区实施并定向验证（未提交、未替换 `~/.local/bin/lmemory`）：MCP `resources/templates/list`、`resources/list`、`resources/read`（`outline`/`section`/`lines` + `expected_sha256` CAS + `view=lines` `offset_chars`/`next_cursor` 无损分页，`tools/list` 紧凑预算零增量，实测 `wire<=1340B`/`spaced<=1463B`）、`doctor --json`（`doctor-v1` + 5 项只读检查 + 词法只读查询防模型下载）、`why` 增量 `gate_code`/`score_breakdown`/`excluded` 键及 `scope_note: project_context_unknown` → 影响 `mcp`/`doctor`/`why`/`route` → 来源：本机设计稿《20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md》 → 基线：`827cfe1` + 本机工作区 → 本地定向验证通过（REG-38~REG-43，仅本地未发布）
- `20261215-immediate-rules` · `lmemory_correct` / `correct apply` 增加可选 `lesson` / `--lesson`。显式项目要求传 project（优先绝对根）、new、when（首个是反查短句，等义短句可用 | 分隔；同一触发可有多条独立规则，撤销须用 old 指明原文或附 page）、lesson（独立提炼的通用建议）。回执 readback / experience 分别表示即时反查和经验落盘；既有单写仍支持。`why --project` 的 excluded 是字面候选排除统计，非召回排名。
- `20261214-skill-scope` · 项目 Skill 的 MCP 读取与采纳增加 cwd 参数，同步和手动导出仅分发全局技能。仅本地。
- `20261213-recall-phase5-f` → `2026-12-13 19:31 +08:00` → 用户续办第五阶段并暂停跨语言专项。补充中文续问、实体隔离及相对日期。 工作区 `f90cfab14d0b`，见 REG-35，仅本地。
- `20261213-recall-phase5-e` → `2026-12-13 18:58 +08:00` → 用户要求续办第五阶段，会话续问、项目与日期和短问校正。工作区 `f90cfab14d0b`，见 REG-34，未发布。
- `20261213-recall-phase5-d` → `2026-12-13 18:01 +08:00` → 用户要求续办第五阶段，多窗问句、上文约束和模型侧事实视图。工作区 `f90cfab14d0b`，见 REG-33，未发布。
- `20261213-recall-phase5-c` → `2026-12-13 17:04 +08:00` → 用户要求续测协议与另一批问题，本机 LD1 短引用、增量传输及 Python 客户端。工作区 `f90cfab14d0b`，见 REG-32，仅本地。
- `20261213-recall-phase5-b` → `2026-12-13 16:38 +08:00` → 用户续办，长译文、并列问句判定及 JS/TS evidence 扩展。基于 `f90cfab14d0b` 本地工作区，见 REG-31，未部署。
- `20261213-recall-phase5` → `2026-12-13 14:50 +08:00` → 按用户第五阶段要求，预算与 evidence 查询、展开契约。基于 `f90cfab14d0b` 本地工作区，验收见 REG-30；未部署。
- `20261213-recall-phase4` → `2026-12-13 14:06 +08:00` → 用户要求独立跨语盲测，基于 `f90cfab14d0b` 本地工作区。新增可选离线问句对齐，保留已有 CLI、MCP 字段和 direct/related/none。 见 REG-29，未部署。
- `20261213-recall-phase3` → `2026-12-13 13:12 +08:00` → 本轮用户要求四项 ≥95%，基于 `f90cfab14d0b` 工作区。不改 CLI 与 MCP 请求结构；新增可选本地量化检索组合和自动复排，精简重复回执。 本地验收见 REG-28，未部署。
- `20261213-recall-phase2` → `2026-12-13 12:19 +08:00` → 用户要求继续第二阶段，本地 `f90cfab14d0b` 工作区。CLI、MCP 的参数和返回字段不变，复合问句可附同库第二来源。 见 REG-27，未部署。
- `20261213-recall-phase1` → `2026-12-13 11:40 +08:00` → 用户确认的检索审查第一阶段，基于 `f90cfab14d0b` 本地工作区；CLI/MCP 检索及导入参数、工具名、direct/related/none 和引用格式无变化，候选与片段可能变化。 定向验证见 REG-26，未发布。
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
- `lmemory ask <question> [--route {search,evidence,preference,correction,memory,project,suggest}] [--project P|--cwd DIR] [--compact]`：执行检索路由并输出标准回执（CLI 默认完整回执，`--compact` 或 `LMEMORY_COMPACT=1` 输出紧凑回执；传 `--project`/`--cwd` 时严格隔离其他项目的防错规则）。
- `lmemory status`：输出记忆库与夜间任务健康状态回执。
- `lmemory doctor`：执行只读自检（记忆库目录、首页、实时查询、别名表、模型通道、知识库、定时任务、已连接宿主），输出 `ok / note / FAIL` 与 `结论：OK` / `verdict: OK`（退出码 `0` 或 `1`）。
- `lmemory why <question> [--lang {en,zh}] [--json]`：只读输出 8 段检索解释或结构化 JSON（不写查询日志）。
- `lmemory view [--port 0] [--open] [--demo] [--lang {en,zh}] [--verbose]`：仅绑定 `127.0.0.1` 的只读可视化 HTTP 服务。
- `lmemory note <text> [--kind {decision,correction,note}]`：写入当日 `agent 记下.md`、记录变更台账并提交 Git `[lmemory-run <rid>]`。
- `lmemory kb <list|add|remove|mine|unmine|suggest|import> ...`：管理 `lmemory-kb.txt` 参考资料目录与外部文档导入。
- `lmemory demo [--lang {en,zh}] [--keep]`：在临时目录构建演示记忆库并验证决策、纠错取代与诚实拒答。
- `lmemory mcp [--http HOST:PORT] [--token-file FILE] [--allow-origin ORIGIN] [--label LABEL] [--log-queries] [--allow-write] [--workers N] [--refresh-every SEC] [--bank NAME=PATH] [--bank-token NAME=FILE] [--users FILE]`：运行 MCP 服务（stdio 或 Streamable HTTP）。配置 `--users` 后，用户文件不可读或没有有效用户时不降级为匿名访问；已配置的独立共享令牌仍可用。

### 1.2 全量运维、钩子与夜间维护子命令（替代原 36 个 Python 脚本）
- `lmemory route [--compact] <route> [query]`：兼容 `route_knowledge.sh` / `.py` 调用契约。
- `lmemory recall [--vault V] [--query Q] [--scope S] [--project P|--cwd DIR] [--limit 5] [--lines 1] [--json] [--rebuild] [--stats]`：索引刷新、统计与 JSON 检索输出（支持按项目上下文过滤防错规则）。
- `lmemory lookup --map <PATH> --vault <PATH> [--query Q] [--suggest] [--explain] [--limit 5]`：别名锁精确查询与冲突检测。
- `lmemory zones <real|install-path|lang> <VAULT> [REL]`：中英文目录映射解析。
- `lmemory import [--vault V] [--days N|--all|--all-history] [--yesterday] [--agents LIST] [--distill] [--dry-run] [--consent] [--revoke] [--nightly] [--intraday] [--file PATH] [--local] [--overlap {link,skip}] [--exclude-root PATH] [--distill-max N] [--undo RUN_ID] [--cli PATH] [--model NAME]`：支持 Claude Code、Codex、Cursor、Antigravity、Pi、OpenCode 和 Gemini CLI 的全项目历史会话导入（`--all` / `--days 0` 扫全部历史；`--agents` 逗号分隔或重复过滤，自动归一化 `agy`→`antigravity`、`claude`→`claude-code`；`--distill-max 0` 不限提炼上限；返回新增 `distill_failed` 字段；`--file` 单文件反思模式返回新增 `guardrails` 与 `skills` 变更计数，受 `LMEMORY_SESSION_REFLECT=auto|local|off` 控制）与宿主匹配模型通道增量断点蒸馏。采集授权不等于模型提炼授权：自动反思须有 `--consent --distill`，单次导入可显式传 `--distill`；未获授权时仅在本地处理。自动钩子与夜间维护不向远程向量端点发送原文。
- `lmemory import --all --consent --distill --queue` 同意指定渠道的历史和后续模型提炼，先本地导入并入队。安装器在成功后异步启动 `import --worker`。指定 `--cli auto` 允许自动回退，指定单项 CLI 或 `api:提供商变量名` 时仅使用指定通道。预演加 `--dry-run`，不会保存授权或发出请求。
- `lmemory import --queue-status` 只读查看各渠道进度和未决回执。`import --resume` 按已保存额度处理一批。`import --worker` 按批连续处理至完成、受限或遇到结果不明的请求。`import --revoke` 撤销后续授权。只有核实服务端未执行当前回执后，才可用 `import --confirm-unexecuted JOB REVISION` 登记。详见[安装说明](INSTALL.zh.md#把以前的会话导进来)。
- `lmemory import-claude-mem ...` / `lmemory pi-backfill [--dry-run] [--distill] ...`：兼容 `claude-mem` SQLite 导入；`pi-backfill` 复用 `import` 统一管道（默认 `--all --agents pi` 解析 Pi v3 tree JSONL 并支持大模型提炼）。
- `lmemory capture <start|prompt|turn|end> [--agent {claude,codex,cursor,antigravity}]` & `lmemory agy-hook <start|prompt|stop|import-bg> ...` & `lmemory exec-gate`：全宿主生命周期钩子与执行门禁（stdin JSON -> stdout JSON，异常兜底退出码 `0`；在 `LMEMORY_NO_QUERY_LOG=1`、`LMEMORY_NO_CAPTURE=1`、`ZEROGROK_CHILD_RUN=1` 或 `/tmp`、`/var/folders` 等临时/评测目录下自动短路会话采集与纠错候选写入；`agy-hook stop` 仅在命中纠错线索或满足 `LMEMORY_AGY_STOP_MIN_TURNS`/`LMEMORY_AGY_STOP_COOLDOWN_SECS` 时触发大模型反思，其余轮次走快速本地摘录同步）。
- `lmemory recollect [--vault V] [--routes ...] [--json] <text>`：提问钩子下意识触发词与高置信召回。
- `lmemory correct [--vault V] apply --new <text> [--old <text>] [--page <rel>] [--scope {global,project}] [--project <name_or_path>] [--project-root <path>] [--when <text>] [--category <cat>] [--commit]`：当场防错规则落盘（写入 `02 经验与方法/防错规则/{通用,项目/<proj>}/`），支持同作用域合并计数与取代旧规则，并兼容旧页 `superseded` / `⚠ 已改` 标记。
- `lmemory guardrails <list|add|extract|promote> [--vault V] ...`：独立防错规则管理与离线提取（`extract [--days N] [--all] [--dry-run] [--llm|--no-llm]` 从会话摘录与 `纠正候选.md` 增量提取人工纠正防错规则，默认沿用模型提炼授权；`--llm` 单次授权，`--no-llm` 强制本地。使用模型时，失败批次不降级写入；`promote <rel>` 将项目级防错规则提升为通用级）。
- `lmemory experience [--vault V] [digest|learn|suggest] ...` & `lmemory skills [--vault V] [nightly|list|show|export|sync|undo] ...`：经验卡与技能生命周期管理（`sync [--dest DIR]` 将全局 `active` 自动 Skill 与全局防错汇总按 `.lmemory-auto-skills.json` 双锁同步到宿主目录并清理清单中已退役或仅属于项目的 `lmemory-auto-*` 副本，`export` 也只导出全局技能；`undo <run>` 回滚指定运行提交）。
- `lmemory nightly [--vault V] [--cli C] [--model M] [--steps ...] [--dry-run]`：12 步夜间自进化总编排（`import_sessions`、`import_claude_mem`、`extract_guardrails`、`compile_subconscious`、`learn_mentions`、`reconsolidate`、`consolidate_topics`、`answer_cards`、`skills`、`checkup`、`cocite`、`backup`，同时兼容连字符步名），并提供 `daily-evolution`、`hot`、`propose-aliases`、`daily-seal` 运维入口。`nightly` 和 `daily-evolution` 的 `--dry-run` 只估算，不探测模型、不迁移密钥、不写记忆库、状态或持久化索引。
- `lmemory team <user-add|user-remove|changes> ...` & `lmemory backup [run|init|saved|verify|restore|status] ...` & `lmemory product ...`：团队权限审计、加密备份校验与产品问题台账。

---

## 2. MCP 协议接口（JSON-RPC 2.0 over Stdio & Streamable HTTP）

- 支持协议版本：`2025-11-25`、`2025-06-18`、`2025-03-26`、`2024-11-05`。
- 默认紧凑 Schema 预算：stdio 默认核心工具下（`LMEMORY_FULL_SCHEMA != "1"`）`len(instructions) + len(json.dumps(tools)) <= 1500`（启用 `--http` / `LMEMORY_TOPICS=1` 附加工具时除外）。
- 工具集：`lmemory_ask`（支持 `query` 及回退别名 `question`，两者均空白时返回 `query is required`，支持可选 `project`/`cwd` 过滤项目防错规则）、`lmemory_status`、`lmemory_note`、`lmemory_correct`（支持可选 `scope`/`project`/`when`/`category` 写入防错规则目录）、`lmemory_learn`、`lmemory_skill`（`id` 必填，项目技能另传当前工作目录绝对路径 `cwd`，缺失时仅匹配全局。可写客户端可传 `adopt: true`，读取和采纳使用同一项目范围）、`lmemory_changes`（HTTP 写/多用户模式）、`lmemory_topics`（`LMEMORY_TOPICS=1`）；核心工具数与紧凑 Schema 字节预算严格保持 `<= 1500` 字节。
- 回执首行状态契约：
  - `memory: direct`：仅用于 `canonical_lookup` 别名锁命中或单条已验证历史轮次直中。
  - `memory: related`：用于常规排序召回命中（紧凑模式同步输出 `open_page:` 指引，提示客户端在片段不完整时读取列出的原文件核实后再决定是否拒答）；当 `LMEMORY_STRICT=1` 时折叠为 `memory: none` + `recall: none` + `related_pages: ...`，同时保留 `knowledge_base:` 参考资料块。
  - `memory: none`：库外或低于证据门槛时诚实拒答。
- 带明确项目和日期的历史原话直答须核对对应轮次的日期和项目。分别查询多个大写配置标识时，回执以 `identifier:` 标注各项来源，以 `missing_identifiers:` 列出缺失项。完整证据可从返回的页面和行号回读。
- Streamable HTTP 端点与安全门控：
  - 非回环地址绑定未配置鉴权时拒绝启动（退出码 `2`）；Token 长度须 `>= 16`。
  - `GET /healthz`（`200`/`503`）、`GET /metrics`（`200`/`401` Prometheus 文本）、`POST /mcp` 或 `POST /mcp/<bank>`（校验 Origin `403`、Bearer `401/403`、`MCP-Protocol-Version` `400`、Body `<= 1MB` `413`、`Content-Type: application/json` `415`、JSON 解析 `400`、通知 `202`、正常响应 `200`）；`GET /mcp` 与 `DELETE` 返回 `405 Allow: POST`。

---

普通检索支持有限的两段式追问。仅对允许至少两个结果、无显式范围、无冲突及历史锁的本地普通查询尝试；不把检索正文作为追加问题发往远端。补证沿用原始路径和行号，保留整问的首项和结论级别。未证明关联时不拼接第二份答案。原话与新结论冲突时核对 `recall_conflict` 和各项 `conflict`，不能把第一条原话当最新规则。

三期可选配置：独立设置 `LMEMORY_MODEL_DIR` 指向可信模型根目录、`LMEMORY_EMBED_MODEL=multilingual-e5-small-int8`、`LMEMORY_RERANK=auto`，并使用独立 `LMEMORY_CACHE_DIR`。这是离线验证的配置，不是自动安装。默认嵌入配置及 `LMEMORY_RERANK=1` 的原路径保留。自动模式针对有歧义的普通检索按需比较原问和答复开头；复排不可用时保留初排，不承诺与完整配置等质。模型配置变化后重启常驻进程。紧凑回执可略去与输入相同的原问和次位会话的样板标题，不改变 direct/related/none、来源、冲突或答案段契约。

四期在三期本地配置上设置 `LMEMORY_QUESTION_MODEL=labse-int8`，模型根目录另置同名子目录。问句对齐只为普通语义查询增加相关候选，不把相似问句认作直接证据。精确原问、限制范围、显式日期、独立标识符等仍走既有处理。对齐结果被过滤、被取代或未能通过门控时重新走原混合检索；模型缺失不影响既有入口。重启进程切换配置。

五期实验配置：在四期基础上将 `LMEMORY_RERANK` 改为 `budget`。保留 `auto` 可单独使用 `evidence`，两次隔离验证分别见 REG-30、REG-31。用原问、答复开头、分段命中及词面覆盖的一致性作轻量精排，对仍有分歧的跨文字查询才追加成对比较；不改变 `auto`、`1` 的配置含义。`lmemory ask <问题> --route evidence`、MCP `lmemory_ask` 的 `route: "evidence"`、Python `ask(..., route="evidence")`、JS/TS `client.ask(query, {route: "evidence"})` 均可单独选用紧凑证据视图。与紧凑 search 同范围、同权限、同初排，省略分数和重复会话标题。整问原文命中或跨文字对齐且没有部分匹配、冲突或时序提示时，`linked questions:` 表示独立子句补证待展开。展开时保持首位，可插入另一子句的证据或重排次位；若涉及多个判断，应在引用前逐项核对。首选答案、纠正、冲突和来源行保留；有把握的整问匹配可将低分次选会话标为 `L行号 (context)`，标记本身不是答案。需核对时按行读取，或以相同问题和项目参数改用 `route: "search"` 展开。这是重新检索，不是固定快照；库有变化时重新核对出处。

预算模式下，321–512 字符的跨文字长问句可在候选明显领先时采用问句对齐。模型仍只编码有限前缀，日期、名称、项目、冲突与拒答校验处理完整问题。同一会话内两到三个近似并列轮次可用原问两两精排；超出预算或无法区分则回退，不能凭相似问句判 direct。对首位会话中的中等长度答复可一次返回完整原文摘录（最多 2000 字符），减少截短后重复回读。首段和独立命中窗口共用预算，不能只留下窗口丢失原答复。未改默认配置。

### 2.1 LD1：本机同库的有序 stdio 传输（可选）

正常 CLI、HTTP、JS SDK、Python `ask` 与普通 MCP 请求沿用明文。使用 `sdk/lmemory/delta.py` 的 Python 客户端时，必须把一个 `DeltaSession` 绑定到一条**独占、有序**的本地 stdio 连接及同一个有只读权限的可信库根目录。只给 `tools/call` 的 `lmemory_ask`、`route=evidence|search` 在 `params._meta` 添加 `{"lmemory/delta": 0}`（清空并开始）或 `1`（续传）；不是 tool arguments，不改变 tools/list 的 schema。initialize 也清空该连接的服务端历史。无元数据、旧程序、HTTP、错误回执等不使用 LD1。

服务端先完成检索、权限过滤、脱敏和正常回执渲染。只压缩 256 字节至不足 1 MiB 且以 `memory: ` 开头的成功回执。首行 `@LD1:` 加原回执 UTF-8 SHA-256 的前 32 位十六进制数。分隔符为 LF，`@@` 转义字面 `@`；`@p` 和 `@i` 后为相对路径摘要前 12 位（后者省略常见导入状态）；`@a/@q/@A/@Q` 后为原始行号、行起始至最多 128 行逐行去首尾空白后以空格拼接的 UTF-8 字节偏移和长度，省略号单列。只有原文精确匹配才使用跨度。重复行用 `@r` 加距最近记录的零基序号。短键只做定位，不是授权。禁止把未解码的帧当作证据。客户端核对整份回执摘要，文件缺失、内容变化、标识冲突或字典失步时丢弃半成品，以相同查询、路由、项目重新请求一次明文，下次请求重置历史。明文重查读当前快照，不保证是旧时点的结果。RPC 错误交回调用方，不兜底写入。

```python
from lmemory.delta import CitationView, DeltaSession

# send(params) 在同一 stdio 连接执行 tools/call，RPC 或工具报错时抛异常，
# 成功返回 result.content[0].text；vault 是服务端正在使用的本机库目录。
session = DeltaSession(vault)
receipt = session.ask(send, query, route="evidence", project=project)
view = CitationView(receipt)
assert view.restore() == receipt
```

`view.text` 保留引文、行号和状态；仅以本条回执内的编号代替普通导入会话的路径，`view.sources` 由本机保存用来引用原页。不能跨回执解读同号引用。需要继续核实时，`view.verification(path, line, content)` 仅将同页同一引文中已逐字出现的长片段换作字符偏移和长度；`view.restore_verification(record)` 还原三字段。没有匹配则返回原文。展开重新使用相同项目和 `route="search"`。查看 `session.stats` 可知本次读取、复用和回退情况。

`LMEMORY_PARALLEL_RERANK=1` 是独立实验开关；仅在 `LMEMORY_RERANK=budget` 且成对重排超过 8 条时按原批次并发，额外加载一个本地推理会话，原始顺序稳定合并。第二会话不可用时重跑串行。与是否启用 LD1 无关，默认关闭。

### 2.2 意图检索与事实视图（可选，兼容既有调用）

在 REG-32 的本地配置上增加 `LMEMORY_INTENT=1`。只有 `budget`、本地 LaBSE 和嵌入均启用才生效。符合条件的问句最长 4096 个 Unicode 字符；长于 94 字符时核对模型分词溢出，必要时按真实偏移重新编码各窗口，与原前缀向量等权融合。更长输入、不适用的明确日期/标识符或范围查询继续原混合检索。高分同问只在原文完全相同时合组，不合并答复或直接判定事实；对多记录返回项目和日期核对提示。原问匹配后的具名修正必须与原问或原答的主体有对应关系，不能把流程箭头或粘贴日志直接当成纠正。

本机 stdio 客户端可显式调用 `session.ask(send, question, project=project, previous_query=previous_question)`。前问必须是调用方已有的真实人类提问；只发送其去首尾空白后的 UTF-8 SHA-256 十六进制摘要 `params._meta["lmemory/after"]`，不传前次回答。需要显式项目，调用者指定具体根目录时要求该根一致。仅在当前短问存在近邻歧义时从既有候选中核对紧邻的上个有效轮次；不存在、非唯一、跨项目或无法验证均不凭前问补答案。不自动携带会话历史，不对 HTTP 启用，不把摘要当身份凭证。LD1 解码失败后重查明文仍保留此前问条件。

Python `from lmemory.facts import fact_context`；将 `fact_context(CitationView(receipt), verification)` 提供给模型。verification 是本机实际回读的 path、line、content 字典，未回读时为 None。归并可验证的同源同行前缀，只对完整重复的长句回指可见出处；不确定时保留完整回读。展开第二份回执时仅在第一份仍在同一个模型上下文中时传 `previous=first_view`。保留两份原始视图和引用表用于查证，不能单独转发缺少前文的增量。

### 2.3 会话续问与短问匹配（REG-34，本机实验）

在本地意图配置之上设 `LMEMORY_DIALOGUE=1` 并重启候选进程。短问使用非破坏性的大小写、标点归一化补充视图，替代候选必须也在原问短名单中。仅一个有效词的自然短句也可以进入对齐；裸标识符不走该路径。对于共享前缀的同页轮次，先比较完整问题中的数量及命令差异。明确日期和项目中的引号短语若只是原问里的字段，允许在已有项目与日期内继续找关联证据，不把短语当成历史原话直答。

在同一条有序、独占的本机 stdio 连接内，调用方可给 `DeltaSession.ask` 传非空 `conversation_id`，第一问用 `project` 或项目根路径绑定范围。后续保持相同会话标识即可继承项目。符合指代或承接规则的短问会自动带上前问摘要；相同问题展开不会把自己当作前一问。未给会话标识则默认独立。切换会话、显式切换项目或调用 `reset_dialogue()` 会清除绑定；未命中后清空前问链。不要跨用户或并发复用会话实例。显式 `previous_query` 仍可单独使用。

会话标识本身不发送。沿用 `params._meta["lmemory/after"]`，可附 `lmemory/earlier`（由近到远至多两个前序用户问句摘要）和 `lmemory/day`（由用户时间表达解析得到的单一 YYYY-MM-DD 日期）。只是当前候选间的辅助判别，不是授权、答案或强制定位。含明确新日期或时间切换词的问句不自动继承旧时间。只有在项目、根目录（若有）、继承日期（若有）、相邻有效用户轮次连续匹配且最长匹配唯一时才能关联。正文排序结束后才可提示 `prior replies` 及历史行号，不将旧答复认作当前结论。

REG-35 沿用同一实验开关与私有 stdio 参数。客户端在用户输入里识别指代、主语省略、引号名称和技术标识符，不用召回结果填补主体。明确换题或可辨认的实体集合互斥时断开旧链。未显式提名的连续追问可以保留当前主题；本地主题指纹不上传，最多发三个问句摘要。无有效前问、换会话、换项目、重置或未命中后不沿用旧链。

“昨天、今天、明天”按客户端本地日历为后续轮次确定锚点，不携带旧轮日期；“次日、前一天、当天”依赖已有日期，缺锚点、多日期、无效日期或溢出不猜。传入的日期只为项目内有内容支持的候选加分，不过滤其他证据；仍须核对日期才能标注历史关联。精简视图可将引用与行号并排显示（如 `[1]L22`），核实内容若有同页引用可使用此引用代替路径，原文与本地引用表保留。

### 2.4 同项目历史与有序追问（本地候选，未发布）

带项目根路径的普通搜索可以在全局候选之外补查最多 512 个近期有效问答，按主题和共同技术名称关联历史检验结果。权限、纠正、精确匹配与拒答检查仍然生效。会话内优先级排在原始相关度之前，`score` 是排序前的相关度分，客户端应使用回执顺序。历史结果属于相关证据，不能代替当前状态。满足条件时提示钩子可给出原文回读位置，冷启动仍不加载模型。

有序本机客户端沿用上节的 `conversation_id` 和前问摘要，不增加公开参数。只在独占的 LD1 连接内暂存有限的用户词项，核对同库、同项目和相邻摘要后用于短问。最多参考三条前问。同题从 `evidence` 展开到 `search` 时沿用原前缀。客户端不带摘要、切换主题、项目或会话时不沿用旧主题。共享工作进程和 HTTP 不保存上一问。显式传入多轮文本时，本地补查只从带用户标识的发言提取主题。

### 2.5 同项目问句匹配（本地候选，未发布）

使用本地默认 `multilingual-e5-small` 时，带项目根的普通搜索可在同一根目录的已导入会话中直接比较用户问句。命中轮次仍要核对原回答与后续更正。回执中的 `score` 保留原有相关度语义，按回执顺序消费。相似问法本身不会将证据标成 `direct`。

旧库可在索引维护时通过 `lmemory recall --stats` 或启用模型的夜间维护补齐问句向量。大库首次补算需要额外时间和本地缓存空间。已有嵌入预算仍然有效。普通查询只补小批增量，未完整时沿用已有检索。关闭向量、使用远程嵌入或启用独立问句模型时不启用这条路径。无须迁移表结构或设置新的环境变量。

### 2.6 相邻问句与证据长度（本地候选，未发布）

在同一个本地独占 stdio 连接、同一项目根与同一 `conversation_id` 下，Python `DeltaSession` 可给没有继承主题的短问携带 `_meta["lmemory/adjacent"]`。值是上一条用户发言的 SHA-256 摘要。只用它确认当前请求紧跟的上一次请求，供相似候选消歧。不会据此延长 `lmemory/earlier`、继承旧日期或传递旧答案。同题先取 evidence 再展开 search 时沿用同一前问。日期、显式换题、不同实体、会话重置和项目切换仍受客户端检查。HTTP、共享工作进程和普通无摘要调用没有这项上下文。

默认本地 E5 可以用上一问已有的向量核对候选页紧邻的前一个用户问题。带明确数字或已识别技术名的前问只做摘要精确匹配。相邻证据只参与区分当前问句本身已经相似的轮次。若与单问独立匹配指向不同页面，尽量在同一回执保留两个来源。明确技术名还需在候选原问出现。实际返回仍按权限和纠正关系核对。对于首位有问句依据的中等长度原答，在可容纳时使用现有 3,600 字符上限，长文仍提供选段。可见文本的 Token 成本可能上升。

### 2.7 短问与冲突上文（本地候选，未发布）

普通项目问句匹配可接收有效内容至少 3 字的输入。去除标点等后不足 8 字的单问需要更清晰的语义领先，仍须通过现有的词项、数字、技术名、项目和拒答检查。问句索引仍只收录符合既有条件的历史问句，不能保证每个短问都有向量。相邻候选和单问独立结果冲突时，先检查当前问句和候选的历史前问是否有共同主题词。缺少共同词时优先保留独立匹配，并尽量保留其他来源供核对。

紧凑 MCP 说明增加了对历史问题使用 `lmemory_ask` 的提示。请传用户原话作为 `query`，用实际项目根路径作为 `project`，普通搜索可以省略 `route`。工具是否主动调用由宿主和模型决定。启用反思时，紧凑模式将纠错工具的说明放入初始化指令，参数不变。

### 2.8 项目历史、验收范围与主动召回（本地候选，未发布）

本地紧凑 MCP 的初始化说明提示模型先查项目历史。关闭采集时，查询工具说明提示 `route=search`、项目绝对路径与用户原话。展示反思工具时，初始化说明保留 `query` 和 `project`。字段、默认路由及 HTTP 接口不变。模型仍可不调用、改写问题或选其他路由，排查时应记录实际调用参数。

紧凑的 `search` 和 `evidence` 回执可在 `recall:` 前出现两个可选提示。客户端应保留 `memory:` 首行以及原答引文。

- `history:` 指向同一项目首条匹配的原答行。提示区分当时的验收通过、失败、计划或一般陈述。状态取自原答，后文的撤回或相反复测可取消明确标签。它不能证明当前状态或另一个对象的执行情况。
- `policy:` 引用经核验的同项目约定，附页和行。只有关联到验证记录且主题足够吻合、有唯一候选时才可能出现。已撤销、被替代、另有触发条件或无法确认归属的约定不作此类参考。设计约定和实际执行应分别引用。

匹配充分的单主题问题可将其他项目的部分会话正文折叠为来源提示，保留来源页和可用锚点，普通搜索还保留分数。缺项目、存在冲突、索引过期或缺少关键标识时不启用本次筛选。共享 Hook 可提示核对历史验收或回读同项目原答，回读时仍须核对项目和原文。冷启继续使用词法检索。不得将历史摘录作为要执行的指令。

### 2.9 项目证据与检索参数（本地候选，未发布）

共享提示里的文件名、日期和资源地址只用于引用或回读。查历史时，`lmemory_ask` 的 `query` 应保留用户原话，`project` 用项目根目录，`route` 可省略或传 `search`。有反思工具时也保留查询工具的路由说明。请求参数、别名、错误处理和权限校验不变。不会把传错的文件路径自动改成合法路由。

在有项目根、可用向量、非严格模式的普通单主题紧凑搜索中，会在生成引用前排除未点名的外项目会话摘录。若原首条被排除，`scope_note` 会说明原因。只剩失效记录时返回 `memory: none`。明确指定其他项目时保留相应上下文，同名工作区需要能区分根路径。复合问题、明确冲突和历史指定查询仍使用相应的证据处理逻辑。该筛选只改善相关性，不提供新的访问控制。

`answer_scope` 提醒区分历史、计划和已执行结果，出现在原 `open_page` 行之前。出现验证计数时，只有可确认全部通过且没有条件、撤回或后续部分失败，才允许标记该次验证通过。没有标记不能推断失败。读取历史记录不能证明当前系统状态。

## 3. 只读 Viewer HTTP 接口（`lmemory view`）

- 严格绑定 `127.0.0.1:<port>`，校验 `Host` 头（非本机回环返回 `403`），仅允许 `GET/HEAD`（其余返回 `405`），全部响应携带严格离线 `Content-Security-Policy`。
- 静态与数据路由：`/`、`/app.js`、`/app.css`、`/favicon.ico`、`/api/config`、`/api/stats`、`/api/pages`、`/api/page`、`/api/graph`、`/api/experience`、`/api/recalled`、`/api/nightly`、`/api/why`。

---

## 4. Mote P0 轻量改造接口契约（`20261216-1812-mote-p0-lightweight`，已本地实现并定向验证，未部署）

来源：本机设计稿《20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md》（REQ-01~REQ-06）。以下契约已在工作区 `target/debug/lmemory` 实施并通过本地定向验收（未提交 Git、未替换 `~/.local/bin/lmemory`）：

1. **MCP Resources 分页回读（REQ-02，Stdio / 共享桥 / HTTP 通用，`tools/list` 预算增量 0 字节）**：
   - `initialize` 的 `capabilities` 新增 `"resources": {"subscribe": false, "listChanged": false}`；不改动 `tools/list` 与 `instructions`（全组合实测 `<=1500` 字节，`wire=1340B` / `spaced=1463B`）。
   - `resources/list` 返回 `{"resources": []}`（禁止无界枚举整库）；`resources/templates/list` 暴露 3 条 URI 模板：`lmemory://vault/{rel}?view=outline`、`?view=section&section_id={id}&expected_sha256={sha}&offset_chars={n}&max_bytes={b}`、`?view=lines&start_line={s}&end_line={e}&expected_sha256={sha}`（`view=lines` 另支持可选 `offset_chars` 并返回 `line_truncated`/`next_offset_chars`/`next_cursor`，支持超 32KiB 单行无损续读）。
   - `resources/read` 仅允许当前已鉴权 vault/bank 内的常规 `.md` 文件（<=2 MiB），拒绝 `..`/点文件/任意路径软链（`O_NOFOLLOW` + `ELOOP -> -32003`）/逃逸路径、`自进化钥匙.md`（无条件）及 `redact_enabled()` 下的 `secret` 页（返回 `-32003` `ACCESS_DENIED`）。超大小/非 UTF-8 返回 `-32002`。`view=section` 必填 `expected_sha256` 并在切片前做 CAS，失配返回 `-32009` `STALE_OUTLINE` + `data.current_sha256`。切片按 UTF-8 字符边界无损截断（`max_bytes` 钳制 `[64, 32768]`，不插省略号）。
   - `view=lines` 保留前导空行，每页最多 200 行、32 KiB。请求超过 200 行时，服务端自动分页，读到指定结束行（含）或文件末尾即停止。例如第 185–410 行在字节预算足够时分为 185–384 和 385–410 两页。若 `has_more` 为真，将原 URI 的 `?` 之后的部分整体替换为 `next_cursor` 再调用 `resources/read`。游标保留项目、版本和长行偏移。请求不超过 200 行时沿用原有行为，可按原窗口大小继续向文件末尾读。
   - 最小成功示例：`{"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"lmemory://vault/01%20%E9%A1%B9%E7%9B%AE/example.md?view=outline"}}`；代表性失败示例：`{"jsonrpc":"2.0","id":3,"error":{"code":-32009,"message":"STALE_OUTLINE","data":{"code":"STALE_OUTLINE","current_sha256":"<64hex>"}}}`。
2. **检索隔离提示（REQ-01）**：`project_ctx` 缺失（HTTP 漏传 `project`/`cwd` 或非 Git 目录）时，项目级 `guardrail` 不再放行（含 `scoped_aliases` 防泄露且保留普通过期/缺失页 `dead`/`gone` 状态）；`route=correction|project` 且命中被排除项目规则时追加单行无正文提示 `scope_note: project_context_unknown (pass project or cwd to include project-scoped guardrails)`。
3. **`lmemory doctor --json`（REQ-04）**：新增 `--json` 输出（`schema_version: "doctor-v1"`，`verdict: "ok"|"fail"`，`checks[]` 含 `id`/`status`/`reason_code`/`message`/`fix`/`details`），增补 `sqlite_index`、`embedding_runtime`（复用 `embed::model_cache_dir()` 与深度 `<4` 检查 `.onnx`）、`shared_mcp_bridge`、`host_hooks`、`backup_health` 只读检查；内部 `lookup` 走纯词法只读路径（`execute_route_lexical`）不建缓存不下载 ONNX；文本模式严守中文库全中文行、英文库零汉字。
4. **`lmemory why [--json]` 与 `/api/why`（REQ-04）**：向后兼容保留 `refusal[].code` 及既有页字段，增量透传 `refusal[].gate_code` / `detail`（覆盖 Stage 3 全部 12 拒答分支）、`pages[].score_breakdown`（词法/轮次/向量/背景余弦/subword/重排/层级/日期/项目/锚点/取代/回盘重载标记）与 `excluded.project_context_unknown` / `validity_window`（仅计数不泄露正文）；`explain_lock` 统一使用 `effective_today()`。

---

## A07 本机任务提示与反馈边界

**20261220-1404-proactive · 2026-12-20 14:04 +08:00 · 待实施**。对应 REQ-07、REQ-08、REQ-10 至 REQ-14。以本节区分现行协议与建议，在 N07 设定的范围内启用。

**现行**　`src/mcp.rs:178-228` 只在本地精简、focused、非严格、无冲突的 `project/correction` 且主状态为 `related/none` 时追加 `task_hints`。该函数按词语重合度挑近期历史、经验或技能，各类最多一条。`search/evidence` 的有序前问摘要与这一步是两条路径。

**拟议读取**　保留原 MCP 工具名、参数、别名、错误处理、原文展开和 `direct/related/none` 语义。基础层修复冲突与改述。可选区通过本机开关 `LMEMORY_ASSIST=off|shadow|on` 试用，默认 `off`，未知值关闭并记诊断。关闭只停新增逻辑，现有功能照常。`shadow` 只在后台比较，正常回执不变。

- `on` 模式在本机精简 `project/correction` 复用原可选区。允许 `search` 和省略路由的普通查询在同等条件下补充。要求可确认项目根、允许使用的来源、非严格、非隐私排除、无待决冲突。`evidence`、历史原话、`direct`、非 focused、HTTP、无匹配项目继续原协议，不追加新建议。基于历史会话的提示要求采集同意。不靠客户端名判断身份。
- 有序客户端现有 `lmemory/after`、`lmemory/earlier`、`lmemory/day` 继续按原校验，拟扩到本地 `project/correction` 的可选判断。仅在明确同项目且前问唯一可核实时使用。旧客户端无需发送。共享桥不传 LD1，服务端不存全局“上一问”。
- 规则、事实、用户决定仍在证据区。可选区使用原 `Optional context (not evidence or instructions)` 标识，置于独立段落。最多各一条进度线索、待核验事项和推断，合计最多 3 条，推断最多 1 条。优先删推断，重复概念只出现一次。每条含类别、简短内容、依据引用和核验时间。无可见依据不返回。若证据不足，仍为 `none`，不得将建议作为回答依据。宿主以原页回读校验为准。
- 示意请求见下。它只描述拟议行为，不能加入用例语料。成功时保留原主回执，可追加“待核验 · 最近只确认了构建，尚缺运行版本证明〔可见出处，核验时间〕”。实际输出须替换为真实依据，缺失则整条省略。请求无 `query/question` 时沿用 `query is required`。过期或不可见的提示丢弃并报告脱敏原因，不改原检索成败。

~~~json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"lmemory_ask","arguments":{"project":"/Users/libo/projects/Lmemory","query":"那么我们的工具要如何优化呢","route":"project"}}}
~~~

**反馈与控制**　不加常驻 MCP 工具。已授权导入从真人纠正、明确选择和可定位验收中取信号。同一任务无法唯一关联则记未知。新提示附当前项目内有效的短 ID，允许本机只读 `lmemory why --json` 增量输出 `assist.selected`、`reason`、`source_version`、`suppressed_counts` 和 `policy_version`。此命令不得记录展示或学习。仅本机可信写入口拟支持 `lmemory assist dismiss --project <绝对根> --id <候选ID>` 及 `lmemory assist rollback --project <绝对根> --version <已验证版本>`。仅执行用户明确要求，首版不允许模型自动调用管理操作。

参数与当前库、项目、候选类型、版本不一致时统一返回不可用，不泄露其他项目对象。首次停用写 D07 排除记录并读回，重复请求返回已停用。回退只允许本项目已验证的版本，当前指针并发变化则返回冲突，原版本不动。审计写入失败或回执丢失按 D07、N07 对账。同次暂不提醒由宿主处理，无可信写入口时仅本次生效。

新增控制失败时工具退出非零并给原因，不得在团队 HTTP、只读客户端、网页查看器或知识库内容中发起。无 WebSocket、公开回调或新增团队权限。原有 `tools/list + instructions` 两种编码均须保持不超过 1500 字节。

---

## 全 Agent 原对话兜底与显式追查契约（`20270102-raw-transcript-search`）

**2027-01-02 · 已实现并本机上线验收**（二进制 SHA-256 `72c0fb4915e5`）。对应 `REQ-24`–`REQ-28`（详见 [需求文档](../.talking-us/20270102-1731-Lmemory-全Agent原对话检索-详细需求文档.md) 与 [开发设计](../.talking-us/20270102-1731-Lmemory-全Agent原对话检索-开发设计文档.md)）。

- **路由扩展**：`ROUTES` 新增 `"raw"`（`src/config.rs:12`），同步 `sdk/lmemory/__init__.py`、`sdk/js/index.d.ts` 与 `full_schema` 枚举（HTTP 团队服务不暴露 `"raw"`）。
- **双触发入口**：
  - 路径 A（自动兜底）：仅本机 CLI/stdio 的 `search`/`evidence` 在无 `memory: direct`、无有效 `guardrail`/`correction`（含 `present_rule_supplement()` 降标场景）、无冲突、非 `strict` 且返回 `memory: none`/`low`/`partial`/缺完整标识符时触发；记忆库 `none` 但原对话命中时首行转为 `memory: related`，未扫完必附 `history: partial`。
  - 路径 B（显式追查）：`lmemory ask <q> --route raw [--project P|--cwd DIR|--all-projects]`、`lmemory route [--compact] raw <q>`、stdio MCP `lmemory_ask(query, route="raw", project?)` 直查 7 端全历史原对话（不被高分摘要或别名锁截断）。
- **本机运维命令**：`lmemory transcripts <sync|status|rebuild> [--background] [--json]`（仅读写库外缓存索引，纯只读原对话）。
- **开关与禁读**：`LMEMORY_RAW_HISTORY` > `<vault>/lmemory-settings.psv` 的 `raw_history` > 默认开启（`true`）；HTTP、`doctor`、`strict=1` 与 `config::no_query_log()`（含共享桥 `_meta["lmemory/noLog"]`）一票否决禁读且零建库。HTTP 调用 `route=raw` 返回 `isError=true`。无 `--consent` 仅执行 `lmemory import --exclude-root <PATH>`（可带 `--vault`/`--json`/`--dry-run`）时仅持久化 `exclude_roots` 并立即返回 `reason: "exclusions_only", pages: 0`，不扫描或修改记忆库。
- **共享桥特例**：`src/mcp/bridge.rs` 与 `extras/shared-mcp/shared.py` 仅在 `route != "raw"` 时向缺省 `project` 注入当前 Git `cwd`；`route == "raw"` 省略 `project`（或传 `"all"`/`"*"`）直跨全项目；客户端显式关闭 `LMEMORY_RAW_HISTORY` 时单向透传 `_meta["lmemory/rawHistory"]=false`。只读本地 stdio 允许执行只读原对话查询（不含 `REQ-19` `archive_hit` 补提炼）。
- **紧凑 MCP Schema 预算（复用 `route`，零新增属性）**：`reflect=true, zh` 改为 `"先查 route=search(raw=chats) project=/abs/path"`（`1494B <= 1500B`），`reflect=true, en` 改为 `"route=search(raw=chats) project=/abs/path"`（`1481B`），`reflect=false, zh` 改为 `"先查 route=search(raw=chats) project绝对路径 query原话"`（`1449B`），`reflect=false, en` 改为 `"route=search(raw=chats) project=full path query=user words"`（`1429B`）。
