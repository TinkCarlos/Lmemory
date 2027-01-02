# Lmemory 现有功能与回归清单

## 版本记录

- `20270102-raw-transcript-search` · 2027-01-02 · 新增 · 已实现、隔离实测并按 S0554 上线本机（二进制 `72c0fb4915e5`） · 完成 `REG-63`–`REG-67` 验收（`REG-63`–`REG-66` 全通过；`REG-67` 完成 `2.97 GiB` 冷建/热查与 `942` 题对照，`G1.3` 全零违例，热查 P50 `59.02ms`/P95 `158.45ms` 获用户确认接受，路径 A 未归档真库盲样 `n=2` 待独立未导入快照补足 `n=40`） · 来源：[需求文档](../.talking-us/20270102-1731-Lmemory-全Agent原对话检索-详细需求文档.md) / [开发设计](../.talking-us/20270102-1731-Lmemory-全Agent原对话检索-开发设计文档.md) · 代码快照：`main` `57b7407`（v2.6.0）。

- `20261229-v2-native` · 2026-12-29 13:00 +08:00 · 延续 REG-46 至 REG-48。以下为本地候选新增验收范围，逐项实测结果以交付报告为准。
  - **REG-52** 对照已批准的真实记录、旧页和索引。分别验证部分覆盖、跨日、无新增、迟到终态、旧中断问答与人工补录。仅有工具动作或过程说明的轮次不计入覆盖分母。
  - **REG-53** 分别核对禁采、明确清除、项目排除、同项目跨库切换、源文件改写、授权变化与中断恢复。恢复只完成未确认步骤。测试时保留无关文件摘要和数据库复查结果。
  - **REG-54** 冷启动后并发提交十个会话，分别记录空闲和维护重叠的中位数、P95、最大时延、扫描次数、等待原因和失败数。独立检查最后一次额度、进程中断、已收未发布、撤权窗口与同日连续覆盖。
  - **REG-55** 同一问题经 CLI、stdio 验证规则、已归档问答和来源回查。原文最多 3 个来源、合计 2 MiB、附加预算 200 毫秒。验证 noLog、严格、私密、权限与项目隔离。用真实续办核对交接卡、压缩代次与 200K、300K、400K 档位，禁止据触发次数推算费用。
  - **REG-56** 以实际归档和镜像验收原生安装、修复、离线查找、备份恢复、卸载，分别核对共享服务旧新客户端、初始化、重号、通知、忙拒绝、排空和重启。容器、Compose、Kubernetes 和 systemd 分别核对探活、业务鉴权、错误令牌与库隔离。

- `20261220-install-recovery` · REG-46 至 REG-48 追加本机安装验收。对 Codex 自动续办保留同一用户请求下的最终答复，忽略自动指令。缺少结束事件时从同项目已登记的文件中恢复已确认完成的轮次。回放时逐条核对最终答复、原件版本、重复进入、子会话排除、严格模式、关闭后静默和服务切换。夜间恢复分别记录原页、卡片、技能草稿、延期及未核实的请求。

- `20261220-skill-revision` · REG-50 只读部分已在隔离副本核对。7 份当前项目技能和 3 份同 ID 旧版原件通过 `bench/real_questions/check_skill_revisions.py` 回放。当前标识均可读回原文，旧标识均未被当作当前版本。关闭、影子、严格三种模式不带版本标识。没有采纳或修改真实技能，执行与验收结果的联合归因仍待实证。

- `20261220-ranking-recheck` · 本地复建文件 fba2184815fe 与下述候选在链接编辑区域之前逐字节相同。交付文件重新回放 942 题，正确轮次首位 849/892（95.18%）。本次为已知集回归，不计入独立跨语言或试用成绩。

- `20261220-source-ranking` · REG-44、REG-45 追加复测。候选 38cccdf2820e 优先同一会话重复问答的原始出处，并在当前状态查询中辨别同项目较新的完整原问。保留显式条件、旧证据及先前验收记录。固定 942 题首位轮次 847 → 849/892，前五 861、完整 855、英文完整 331/346、证据标记 2231 均保持。模型总输入 900748 → 900756 Token，同条件串行 SDK P95 70.01 → 70.38 ms。既有三组真实回归的严格首位保持 84/85、37/37、111/116。详见本地 `.closed-loop/tasks/20261220-proactive/evidence-ranking.json`。独立盲测和线上试用未验收。

- `20261220-assist-local` · REG-44 至 REG-51 已有本地候选，保留原计划作为验收依据。实测分项、失败场景和无法执行的分支以本轮验收报告为准。未取得真实试用数据，不能将定向回放和后台比较作为业务效果通过。
  - 2026-12-20，a7d1765 对 e1b2d01b10b2，Python SDK 72e13207c6b8。固定 942 题的 892 个可答项，正确轮次首位 847、前五 861、完整 855、英文完整 331/346、有效标记 2231 均未改变，逐题无标记损失。85 个中文连续会话开启继承时严格首答 84/85。实际模型输入 900876 → 900748 Token。串行 SDK P95 70.15 → 69.68 ms，P99 539.66 → 554.22 ms，不宣称稳定提速。
  - 另按真实会话提问末轮与回答起始行定位。两批首次留出分别为 35/37 和 104/116，曝光后只作回归，修订后的自动继承为 37/37、111/116。试用、独立跨语与并发故障样本不足，21 个组合项仅 6 PASS、15 BLOCKED。本地证据为 `.closed-loop/tasks/20261220-proactive/{report.md,evidence.json}`，未发布。

- `20261220-1404-proactive` · 2026-12-20 14:04 +08:00 · 本机设计稿《主动协作与自进化方案》 · REG-44 至 REG-51 主动协作与自进化验收清单，仅设计，未实施。
- `20261217-global-rules-and-engine` → `2026-12-17` → 本地完成安装/卸载层托管全局规则块（`LMEMORY_PROACTIVE_START/END`、Claude `@` 去重、`--dry-run`/`--no-global-rules`、`extras/cursor/lmemory.mdc`、`plugin/skills/lmemory/SKILL.md`、`scripts/uninstall.sh` 删块恢复）与 Rust 引擎层（`src/mcp.rs`、`src/extract.rs`、`src/ops.rs`）两层改动与定向回归（未提交、未部署）
- `20261216-1812-mote-p0-lightweight` → `2026-12-16 19:21 +08:00` → 已在本地工作区完成 P0 轻量改造与 2 处现网钩子修复（REQ-01~REQ-06）并通过 `REG-38`~`REG-43` 定向验证与 3 轮独立 `/code-review`（未提交 Git、未替换 `~/.local/bin/lmemory`）→ 影响 `F01/F02/F05/F06/F07/F08` → 来源：本机设计稿《20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md》 → 基线：`827cfe1` + 本机工作区 → 本地定向验证通过（仅本地未发布）
- `20261215-immediate-rules` · REG-37：`python3 tests/test_immediate_rules.py` 使用独立 HOME、状态和索引执行 Rust CLI 与 MCP，覆盖项目短指令、热读进程、跨会话、作用域、候选排除和非强制建议。
- `20261214-skill-scope` · F07 增加项目隔离、重复流程复用和有版本校验的精简，见 REG-36。仅本地。
- `20261213-recall-phase5-f` → `2026-12-13 19:31 +08:00` → 用户续办第五阶段并暂停跨语言专项。942 问原回归与中文上一版、关闭、自动三组对照。 工作区 `f90cfab14d0b`，见 REG-35，仅本地。
- `20261213-recall-phase5-e` → `2026-12-13 18:58 +08:00` → 用户要求续办第五阶段，REG-34 自动继承、跨语短问与模型输入。工作区 `f90cfab14d0b`，见 REG-34，未发布。
- `20261213-recall-phase5-d` → `2026-12-13 18:01 +08:00` → 用户要求续办第五阶段，REG-33 多窗、同问冲突、事实视图及真实预填。工作区 `f90cfab14d0b`，见 REG-33，未发布。
- `20261213-recall-phase5-c` → `2026-12-13 17:15 +08:00` → 用户要求沿用 554 题、换题并实测协议，新增 REG-32，本地 `f90cfab14d0b` 工作区，未部署。
- `20261213-recall-phase5-b` → `2026-12-13 16:38 +08:00` → 用户续办，新增 REG-31：跨语续测、保真与 SDK 调用。基于 `f90cfab14d0b` 本地工作区，见 REG-31，未部署。
- `20261213-recall-phase5` → `2026-12-13 14:50 +08:00` → 按用户第五阶段要求，新增 REG-30 逐题证据、延迟和成本核对。基于 `f90cfab14d0b` 本地工作区，验收见 REG-30；未部署。
- `20261213-recall-phase4` → `2026-12-13 14:06 +08:00` → 用户要求独立跨语盲测，基于 `f90cfab14d0b` 本地工作区。新增 REG-29：问句对齐、失效候选回退、语义核对和盲评。 见 REG-29，未部署。
- `20261213-recall-phase3` → `2026-12-13 13:12 +08:00` → 本轮用户要求四项 ≥95%，基于 `f90cfab14d0b` 工作区。新增 REG-28：跨语言检索、增量复用、缓存失效和全链路成本。 本地验收见 REG-28，未部署。
- `20261213-recall-phase2` → `2026-12-13 12:19 +08:00` → 用户要求继续第二阶段，本地 `f90cfab14d0b` 工作区。新增 REG-27：二期多语与长答融合、原问与时态、复合查询和独立盲测。 见 REG-27，未部署。
- `20261213-recall-phase1` → `2026-12-13 11:40 +08:00` → 用户确认的检索审查第一阶段，基于 `f90cfab14d0b` 本地工作区；补充 REG-26：自动消息边界、语义候选、日期与同会话更正，固定输入回放。 定向验证见 REG-26，未发布。
- `v2.3.2-dev / 20261207-auto-skill-lifecycle` → `2026-12-07 14:15 +08:00` → 新增 `REG-25`（对话后分层自动 Skill 生命周期：强类型 `SkillAction` 创建/更新/合并/退役、`.lmemory-auto-skills.json` + `lmemory-auto-*` 双锁宿主安全同步、定时 SOP 模板过滤、全局路径漏出硬降级、容器父目录过滤、近义防错规则合并与 `agy-hook stop` 节流） → 基于本仓库
- `v2.3.1-dev / 20261207-coreml-leak-and-hook-singleflight` → `2026-12-07 11:58 +08:00` → 新增 `REG-24`（固定 `fastembed` 为 `AutoDevicePolicy::PreferCPU` 阻止 macOS CoreML 向 `$TMPDIR` 泄露 `onnxruntime-*` 临时文件，并为 `agy-hook stop` / `import-bg` 增加单飞非阻塞锁及跳过短生命周期本地向量构建与 `embed_dirty` 延迟补齐） → 基于本仓库
- `v2.3.1-dev / 20261206-real-vault-bugfixes` → `2026-12-06 20:32 +08:00` → 新增 `REG-23`（修复 `resolve_top_conflict` 对无关跨日期页面误触发 `conflict=newer` 排名对调、紧凑模式下 MCP 6 工具 `json.dumps` 超 1500B 阈值及单测用假桩漏检问题，并更新 `~/.local/bin/lmemory` 与隔离真库验收） → 基于本仓库
- `v2.3.0-dev / 20261206-10x-halving` → `2026-12-06 20:15 +08:00` → 新增 `REG-22`（升级 `recall-rust-v5` 多语种 `MultilingualE5Small` int8 向量 + 全文 subword/词法混合检索、原子段落索引、12 语种结构化防错线索 + 多语种 LLM 提取、`skill`/`sdk`/`extras` 精简委托重构与 `cargo test` 23/23、`seal-A` 11/12 命中 / 10/12 完整、16 语种探针 16/16、产品代码总行数减至 20,297 行 `-68.9%`） → 基于本仓库
- `v2.2.7-dev / 20261206-guardrails` → `2026-12-06 14:35 +08:00` → 新增 `REG-21`（独立防错规则存储、保守项目归类与提升、同作用域去重合并/取代、`import --distill`/`guardrails extract`/`nightly` 离线提取、三层跨项目隔离与无 30 天过期限制） → 基于本仓库
- `2.2.5 工作区 / 20261202-retrieval` → 2026-12-02 19:10 +08:00 → 补充双百分比验收和真实库隔离回归。 本地工作区验证记录见 `.closed-loop/tasks/20261202-retrieval/`。
- `v2.2.6-dev / 20261202-npx-live-progress` → `2026-12-02 18:43 +08:00` → 新增 `REG-19`（`npx dsh-lmemory` 7 阶段实时进度与 `spawn` 异步流式 `stderr` 读取、Python `import_sessions.py` `--all`/`--distill-max 0`/`--cli`/`recall_index.py --rebuild` 对齐及超时清理） → 基于本仓库
- `v2.2.5-dev / 20261202-npx-auto-host-vault` → `2026-12-02 15:35 +08:00` → 新增 `REG-18`（`npx dsh-lmemory` 移除记忆库目录提问，改为首个选中工具根目录自动建 `lmemory` 真库、其余选中工具根目录建共享软链，非空目录零破坏与 `LMEMORY_VAULT`/`--vault` 专属覆盖） → 基于本仓库
- `v2.2.4-dev / 20261202-npx-interactive-installer` → `2026-12-02 12:36 +08:00` → 新增 `REG-17`（零依赖 `npx` 安装器 `bin/lmemory-install.mjs`，覆盖 `realpath` 软链入口、5 端探测多选与 `.lmemory-bak` 备份、管道/TTY 交互输入、`chmod 600` 密钥合并与隔离 `HOME` 实测） → 基于本仓库
- `v2.2.3-rust / 20261202-pi-codex-agy-full-import-distill` → `2026-12-02 11:15 +08:00` → 新增 `REG-15`–`REG-16`（Pi v3 tree JSONL 解析与 `--all`/`--agents` 全量导入及 `pi`/`codex`/`agy` 无工具只读探活、402/ConnectionRefused 错误拦截与自动回退；补全 `read_antigravity_transcript` 末尾 turn 先 flush 再检 `is_eval_prompt_text`） → 基于本仓库
- `v2.2.2-rust / 20261202-recall-4-tweaks-retest13` → `2026-12-02 09:45 +08:00` → 新增 `REG-11`–`REG-14`（`strong_count>=6` 口语追问 Stage C 救援、显式历史日期对齐与 `supersedes` 软降权、`recall_note` 泛时间/疑问词及跨词桥接伪双字过滤、`lmemory_ask` `question` 参数别名）及 `Q0326` 题库终稿对齐 → 基于本仓库
- `v2.2.1-rust / 20261201-cross-tool-eval-fixes` → `2026-12-01 20:25 +08:00` → 新增跨工具实测暴露的 `REG-07`–`REG-10`（并发连接锁、无头评测防污染、多轮回答技术锚点加权、紧凑回执 `open_page` 指引）修复与回归记录 → 基于本仓库
- `v2.2.0-rust / 20261201-rust-rewrite-100pct` → `2026-12-01 10:36 +08:00` → 建立现有功能矩阵、历史缺陷与 100% 准确率回归基线 → 覆盖 F01–F09 全部核心模块与回归断言 → 用户确认全量纯 Rust 重写、算法重做与 `/test-case` 2,000 题验收 → 基于本仓库（`98179d4` + 未提交修复） → 待实施与定向验收

---

## 1. 功能清单与当前状态

| 功能 ID | 模块与入口 | 核心业务规则与状态说明 | 当前状态 |
|---|---|---|---|
| `F01` | 检索路由与别名锁（`ask` / `route` / `lookup`） | 先匹配 `canonical_sources.psv` 有效锚点锁（`memory: direct`），未锁时走 `E5` 向量 + `subword` + `FTS5` 多粒度混合召回（`memory: related` 或 `memory: none`），作用域无命中自动扩至全库（`scope_widened: vault`），支持 `LMEMORY_STRICT=1` 折叠与 `knowledge_base:` 隔离 | 已实现并本地验证（纯 Rust） |
| `F02` | 多粒度混合检索与拒答门控（`recall`） | `MultilingualE5Small` int8 语义向量 + 原子段落 `passages_fts`（含 subword n-gram）+ 问答轮次 `turns_fts` + 标识符/路径硬锚点 + 新旧冲突/同会话显式覆盖 + `history_subject` 剥离对齐 + 多语种诚实拒答门控；`--compact` 下 Rank #1 完整展开匹配轮次（`3600` 字） | 已实现并本地验证（纯 Rust） |
| `F03` | 本地无脱敏存储与读取 | 默认关闭 `<redacted>` 掩码与机密页路径禁言，完整保存并展示本地对话与笔记原文（`LMEMORY_REDACT=1` 可选兼容开关） | 已实现并本地验证（纯 Rust） |
| `F04` | 多端历史会话导入（`import` / `import-claude-mem` / `pi-backfill`） | 原生解析 Claude Code、Codex、Cursor、Antigravity、Pi 转录与 `claude-mem`；剥离 `# Files mentioned` / `<USER_REQUEST>` 包装头，过滤机器噪声；支持 `#不记` 清理、分叉会话去重、长回答保留与断点蒸馏 | 已实现并本地验证（纯 Rust） |
| `F05` | MCP 服务（`mcp` stdio & Streamable HTTP） | 支持 `lmemory_ask`（含 `project`/`cwd`）、`lmemory_status`、`lmemory_note`、`lmemory_correct`（含 `scope`/`project`/`when`/`category`）、`lmemory_learn`、`lmemory_skill`、`lmemory_changes`、`lmemory_topics`；紧凑 Schema `<=1500` 字节；HTTP 支持 Bearer/多用户分库、`/healthz`、`/metrics` | 已实现并本地验证（纯 Rust） |
| `F06` | 宿主生命周期钩子（`capture` / `agy-hook` / `exec-gate` / `recollect`） | 会话启动优先注入当前项目 + 通用高频防错规则（无 30 天过期）、项目过滤后的技能列表及 `memory_facts`、提问前按 `cwd` 作用域防错提醒与纠正候选捕获、上下文压缩自动重注入、`agy-hook stop` 默认本地同步并按纠错线索/冷却阈值节流反思、`Clippings` 与 Obsidian 进程保护 | 已实现并本地验证（纯 Rust） |
| `F07` | 纠错、防错规则、笔记、经验卡与技能（`correct` / `guardrails` / `note` / `experience` / `skills`） | 当场与对话后分层沉淀：防错规则落盘至 `02 经验与方法/防错规则/{通用,项目/<proj>}/`（含近义合并、路径硬降级与全局汇总），可复用多步骤流程通过 `SkillAction`（`create|update|merge|retire`）在 `02 经验与方法/技能/` 全生命周期维护。项目流程按根目录提供，全局流程通过 `lmemory-auto-*` + `.lmemory-auto-skills.json` 双锁同步至宿主目录，全程支持 `[lmemory-run]` 一键回滚 | 已实现并本地验证（纯 Rust） |
| `F08` | 只读可视化、诊断与演示（`view` / `why` / `doctor` / `demo` / `kb`） | `127.0.0.1` 只读 Web 界面（含 CSP 与 Host 校验）、8 段中英文检索解释、环境自检、无依赖演示与参考资料库管理 | 已实现并本地验证（纯 Rust） |
| `F09` | 模型通道与夜间 12 步维护（`llm` / `nightly`） | 支持 21 家 HTTP API 与已登录本地 CLI（配额上限 + 连续 2 次失败 15 分钟熔断）、钥匙页自动迁移、夜间 12 步（含 `extract_guardrails`）串联及桌面通知、OpenSSL 加密备份与恢复校验 | 已实现并本地验证（纯 Rust） |

---

## 2. 历史缺陷与必验回归清单

- HTTP 用户文件删除、空文件或无有效记录：未认证 `/mcp`、`/metrics` 保持 401；恢复合法用户文件后原令牌可用。
- 本地采集同意但未同意模型提炼：不调用模型，本地摘录照常保存；单次文件导入的授权预演不持久化。
- `nightly`、`daily-evolution` 和仅从 `PATH` 找到二进制的 `run.sh`：预演前后记忆库、密钥、状态、缓存快照一致，仍返回非空估算。
- 发布包干净安装：`scripts/release_pack.sh` 从真实候选附件安装，未预设 `LMEMORY_RUST_BIN`。一键安装、npm 压缩包和 MCPB 均应完成 MCP 握手和查询；缺少引擎或校验失败不得先写 MCP 配置或记忆库。

| 回归 ID | 历史缺陷现象 | 根因 | 回归验证命令 / 断言 |
|---|---|---|---|
| `REG-01` | `Q1612`/`Q0994`/`Q0711` 含完整回答的未提炼摘录被误判为 `asked_only` 拒答 | 仅检查回答是否重复提问词 | 实测三题不再触发 `you asked this before`，返回原页与完整回答 |
| `REG-02` | `722` 道首位命中题在 `--compact` 下要点缺失（覆盖率 `<0.6`） | `_extract_answer_block` 限 `320` 字且遇空行提前截断、多轮单行打分错配 | Rank #1 按整轮匹配展开完整回答（`1000–1200` 字），不因空行截断 |
| `REG-03` | `317` 道库内题被短规则页或 `# Files mentioned` 模板页挤下第 1 位 | 缺少问答轮次级 `turns_fts` 加权且未剥离 IDE 包装头 | 剥离包装头 + 轮次级混合打分，源会话排位升至 Rank #1 |
| `REG-04` | `148` 道 Antigravity/近期 Codex 对话物理不在库内；`28` 道含 `Secret`/`apikey` 标题会话被禁言 | `import_sessions` 缺 Antigravity 支持；机密名整页屏蔽与 `<redacted>` 掩码 | 补齐 Antigravity 无脱敏 `--local` 同步，取消本地掩码与禁言 |
| `REG-05` | JS SDK / HTTP 严格模式与 `kb=` 文件名解析回归 | `memory: related` 折叠、端口 `0` JSON 监听行、`API port kb=kb=reference.md` | `node --test sdk/js/test/*.test.js` 7/7 全绿 |
| `REG-06` | 诚实拒答边界与纠错因果链回退 | 放宽召回导致库外问题瞎编或旧规则排在新纠正前 | `heldout` 诚实度基准通过，且 `/test-case` 2,000 题实测准确率达 **100%** |
| `REG-07` | 多进程并发查询与 `refresh()` 重合时报 `Failed to open recall index` | `index::connect` 每次连接无条件执行 `PRAGMA journal_mode=WAL` 与 15 条建表 DDL 争抢写锁 | `concurrent_connect_and_query_during_refresh_zero_busy_errors` 通过，跨工具并发重跑零锁错 |
| `REG-08` | 无头 `agy -p` 评测/批量改写/子代理会话反向导入污染第二大脑 | Stop 钩子未在 `LMEMORY_NO_QUERY_LOG=1`、`LMEMORY_NO_CAPTURE=1`、`ZEROGROK_CHILD_RUN=1` 及临时目录/`conversation_metadata.json` `WorkspaceURIs` 下短路 | 评测重跑后 `05 时间日志/会话摘录/` 新增污染文件为 `0` |
| `REG-09` | 贴图短问多轮会话（如 `Q0021`）选错轮次，或含英文锚点的自然口语提问被误拒答 | `ask_cov < 0.55` 时未给回答技术锚点加权，且 CJK 未见词门控忽略了 `top.anchor_hits` | `screenshot_short_ask_selects_turn_with_answer_anchors` 通过，`Q0021` 首位命中第 1 轮 `[hooks.state]` |
| `REG-10` | 紧凑 MCP 回执抑制轻量模型回读原文件导致提前拒答 | `compact` 模式首行仅要求引用片段且省略了 `open_page:` | 紧凑模式保留 `open_page:` 且紧凑 Schema 全组合严格 `<= 1500` 字节 |
| `REG-11` | 长句口语追问（`Q0299`、`Q0636`）在目标页高分命中（`strong>=6`）时被 Stage C 清空为 `recall: none` | 口语追问词计入未见词拉低 `idf_cov` 触发硬拒答 | `strong_count >= 6 && unseen_latin.is_empty() && !asked_lead && top.score >= 30.0 * scale` 时救援并钳制 `confidence="low"`，库外拉丁专名仍诚实拒答 |
| `REG-12` | 显式日期追问历史会话（`Q0382` `2026-11-28`）被次日 `纠正` 页 `supersedes` 强降权挤出紧凑模式 Top 3 | `supersedes` 无条件置 `tier="dead"` 且未对齐 `docs_meta.date` | 解析显式日期（含中文无空格紧邻 ISO 日期与月初/中旬/月底）对齐加分，命中被取代摘录历史日时保留最新纠正排第 1 并将原摘录留在 Top 3，`resolve_top_conflict` 过滤 `DEAD_STATUSES` |
| `REG-13` | `recall_note` 将泛时间词（`月底`）、疑问词（`哪个/几部`）及跨词桥接伪双字（`相关内容`→`关内`）报为“未提到”误导轻量模型拒答 | `unseen_note` 未过滤口语回溯/疑问词、纯数字与已覆盖双字交界伪词 | `stage_c_rescues_strong6_retrospective_as_low_and_filters_colloquial_unseen_note` 通过，13 题真库回执零误导告警 |
| `REG-14` | 懒加载 MCP 客户端传 `{"question": "..."}` 调用 `lmemory_ask` 报 `query is required` | `lmemory_ask` 仅读取 `query` 且 Schema 强绑 `required:["query"]` | `lmemory_ask_accepts_question_alias_and_rejects_blank` 通过，HTTP `q_sha256` 同步兼容且紧凑预算 `<=1500` |
| `REG-15` | Rust `pi-backfill` 无法解析 Pi v3 tree JSONL 且 `import` 不含 Pi、缺全量历史参数 | 按顶层 `role` 读取且 `discover_all_transcript_files` 漏 Pi、`days<=0` 退化为仅当天 | `test_read_pi_transcript_v3_tree_and_filters` 与 `test_cli_import_all_history_pi_and_agents_filter` 通过，临时库实测导入 374 页/1366 轮 |
| `REG-16` | `pi`/`agy` CLI 探活错用 `login status`、缺只读/无工具限制且 402/`ConnectionRefused` 退出码 0 导致提炼静默跳过 | `pi`/`antigravity` 被判 `unconfined`、未检 CLI 报错输出、单轮失效未预置备用通道 | `test_pi_and_agy_probe_and_confinement`、`test_pi_models_parser_and_error_detector` 通过；隔离实测 `pi` 402 自动切换、Codex 熔断回退 `pi` 与 `agy` 提炼均零失败 |
| `REG-17` | 缺少一条 `npx` 命令的多端交互安装与历史初始化入口；Node 多段 `readline` 管道读取会丢失后续交互行 | `package.json` 未注册 `bin` 与 `optional` `peerDependenciesMeta`；每题新建并关闭 `readline` 耗尽管道缓冲区 | `node --test tests/test_npx_installer.mjs` 4/4 全绿，`npx --yes --package . dsh-lmemory --yes --dry-run` 与 `scripts/release_pack.sh` 通过 |
| `REG-18` | `npx dsh-lmemory` 选完工具后仍向用户提问记忆库路径，且未在各工具根目录自动建库/跨端软链；覆盖安装时若不认已有记忆库，会新建空库并把各工具指过去 | `defaultVaultPath()` 回退 `OBSIDIAN_VAULT` / `~/.config/lmemory/vault` / `~/Documents/第二大脑` 且调用 `promptText(t.vaultPrompt)` | `node --test tests/test_npx_installer.mjs` 全绿，隔离 `HOME` 实测交互模式（无目录提问、`.pi/agent/lmemory` 真库、`.codex/lmemory` 软链）、`--yes --dry-run` 以及已有记忆库时沿用（不建空库/软链、不灌模板）测试通过 |
| `REG-19` | `npx dsh-lmemory` 选完策略后终端长时空白无进度（尤其 Python 回退提炼 100 条或 `0` 不限时无反馈、600s 硬超时，且 `0` 会被切片为 `[:0]` 提炼 0 条） | `bin/lmemory-install.mjs` 无阶段提示且用阻塞 `spawnSync` 吞掉子进程输出；`src/import.rs` 与 `import_sessions.py` 无 `[progress]` 流式输出；Python 缺 `--all`/`--cli`/`recall_index.py --rebuild` 与 `--distill-max 0` 支持 | `node --test tests/test_npx_installer.mjs` 6/6 全绿、`cargo test` 定向通过、Rust 与打包后 Python 回退双链路隔离 `HOME` 实测实时打印 `[1/7]`–`[7/7]` 与 `[progress]` 细项并正常退出 `0` |
| `REG-20` | 错项目或错年份曾被判为直接依据，跨页查询漏项，长回答尾部和归档漏检，评测会话进入真实记忆 | 检查完整日期、项目、来源及同轮证据，完整保留原文，分开标注多项查询并隔离有宿主证据的评测摘录 | 用已封存且未参与调优的真实题从正常 MCP 入口逐题核验，分别记录回执和按出处回读的覆盖率，错误、未核实或缺事实均不能满分 |
| `REG-21` | AI 改错代码、建议不对、漏跑测试等人工纠正混在普通会话摘录里，跨项目易串扰且 `SessionStart` 30 天后过期 | 缺少独立防错规则目录、缺少 `scope` 隔离过滤及离线抽取流水线，项目级纠错写入共享台账导致跨项目泄露 | `test_guardrails_three_mistakes_scope_isolation_and_lifecycle`、`test_guardrails_offline_extract_from_excerpts_and_candidates` 与 `./target/release/lmemory` CLI/MCP stdio 实跑全部通过（独立落盘、去重取代、三层跨项目隔离、通用规则无 30 天过期、紧凑 Schema `<=1500B`） |
| `REG-22` | 跨语种/跨脚本改写零重叠漏召回、同会话后续无关箭头/疑问误劫持、历史日期+项目提问权重被稀释，以及大库（4,684 篇）首次全量嵌入阻塞 | 仅靠词法双字难以跨越中/英/日/韩/德/法/西/阿/俄语系差异；`find_intra_session_override` 对答案 `→` 过宽；`history_subject` 仅用于片段裁剪未同步权重与门控；`sync_missing_embeddings` 全量阻塞提交 | `cargo test` 23/23、`sdk/js/test` 7/7、`test_npx_installer.mjs` 6/6、`pytest` 28/28、16 语种探针 `E5_ONNX` 16/16（`OFFLINE` 12/16）及隔离 `seal-A.jsonl` 盲测 `11/12` 来源命中 / `10/12` 完整（对比 `v1-A` 7/12）；产品代码总行数 `65,359 -> 20,297`（`-68.9%`） |
| `REG-23` | 真库未传项目查询 `"SQLite 外键约束怎么处理"` 时无关 `2026-12-06` 防错规则被误换为 Rank #1，且含 `skills`/`learn` 6 工具的 MCP 紧凑 Schema `json.dumps` 达 `1,576B`（超 `1,500B`） | `resolve_top_conflict` 仅凭分数比与日期差对调，未校显式取代/双页主题重叠及新版查询命中；`mcp.rs` 单测用假 `lmemory_skill` 桩且仅测无空格 JSON，实际 `instructions` 与 `lmemory_learn` 属性超出预算 | `cargo test` 24/24（含 `resolve_top_conflict_ignores_unrelated_newer_guardrail_and_swaps_same_topic` 与真实 `build_tools_list` 双编码 `<=1500B`）、`sdk/js/test` 7/7、`test_view.py` 16/16、`test_mcp_server.py` 9/9 通过；真库隔离实测 `2026-11-23` 外键正解稳居 Rank #1（`why`/`mcp` 无新旧冲突），MCP 6 工具实测 `wire=1,321B` / `json.dumps=1,435B` |
| `REG-24` | macOS 上 `lmemory agy-hook import-bg` 与 `recall` 每次冷启动向 `$TMPDIR` 持续泄露成对 ~366.3 MB `onnxruntime-*.model.mlmodel`/`.mlmodelc` 临时文件，且 `agy-hook stop` 每轮无去重派发导致数十 GB 磁盘与 VM 交换暴涨 | `fastembed` `TextInitOptions`/`RerankInitOptions` 默认 `AutoDevicePolicy::MaxEfficiency` 自动路由 CoreML 且未缓存；`agy-hook stop` 无单飞去重且 `import-bg` 每次冷启动触发全量/增量向量嵌入 | 定向单测 `embed::tests`、`try_acquire_named_lock`、`agy_import_lock`、`refresh_with_embed_false`、`import::tests` 共 10 项全绿；安装 `/Users/libo/.local/bin/lmemory` 后清理残留并连续实测 2 次 `agy-hook import-bg` + 1 次默认 `recall --query`，`$TMPDIR/onnxruntime-*` 增量为 `0` 且真库召回正常 |
| `REG-25` | 对话后反思仅写静态规则未驱动可执行 Skill 维护，且定时 SOP 提示词被反复误抽、近义规则不合并、带路径规则误标 `global`、`projects` 父目录被误归类、每轮 `agy-hook stop` 频繁空跑模型 | 反思输出缺少既有 Skill 上下文与 `SkillAction` 闭环；未过滤定时 SOP 模板；全局标定缺路径漏出二次强拦截；`resolve_proj_pair` 未识别非 Git 容器父目录；`corr_jaccard` 漏掉换词近义句；`agy-hook stop` 与 `end` 共用无节流路径 | 定向单测 `import::tests`（7/7）、`capture::tests`（2/2）、`test_guardrails`（2/2）、`mcp::tests`（2/2）全绿，隔离临时库与宿主目录真实二进制 E2E（创建/更新/合并/退役/同步/手工零误伤/`skills undo`）全通过 |
| `REG-26` | 末尾 OK、桥接消息误认原问、日期分数压过语义、撤回后仍引用旧决定 | 按显式轮次保留 Antigravity 已完成的正文；先剥宿主包装再选问答；日期只用于明确时间匹配及同分排序，邻近纠正按话题核对，带日期原话可追溯 | 隔离导入转录对照及 `cargo test --bin lmemory -- recall::tests:: import::tests::automated_questions redact::tests::bridge_envelopes`；固定快照使用下方命令单独跑新、旧版本，分别核对页、轮、正文标记、拒答、耗时和 Token。 |
| `REG-27` | 长答后半段未进入语义输入、候选重叠挤占、原问降序和跨项目补证缺失 | 保留完整父轮，问答窗口独立召回并按轮去重；原始精确问题优先时照常标明冲突，当前决定不改为旧口径。分开统计原页、轮次、事实、负例及耗时 | 同一份冻结库，以一期和二期各自预热完成的隔离索引运行下方回放；检查原 162 题、按完整会话隔离的独立留出集、长答后段和跨项目两问。验证并发旧索引升级、重复刷新、增量更新及每个窗口行号和内容。 |
| `REG-28` | 首位与完整证据目标分开计算；避免多语言通道相互改变批次、更新丢向量、重排错误放大和精简丢证据 | 未改动的向量可按同一输入复用；原问和显式标识符优先，困难查询按需重排；按同一快照及完整标签重放各配置 | 在 REG-27 回放命令后加 `--models <模型根目录>`；消融另加 `--no-rerank`。同时报告空缓存全额构建、热查询、固定回读后的 P50/P95、输入/请求/响应/核实读取 Token、none 数和负例 direct 数。用同一 MCP 进程检查另一个进程增删真实摘录时的缓存失效。 |
| `REG-29` | 译文失真、跨语候选遗漏、命中同页错误轮次、过度拒答及高延迟 | 原问→原问的对齐与原问→答复的语义召回分开；按候选间隔和文字系统判断是否需要慢重排；更新仍按原引用和纠正时序核对 | 在 REG-28 的本地参数后加 `--align`，核对正式查询中有实际问句搜索，初始化和推理错误不得默认为成功；对照三期及关闭交叉重排。既有 314 题与独立核验集分母分开，单列英文、证据回退、可答题 none、P50/P95 和回读 Token。 |
| `REG-30` | 重排尾延迟、问句缓存穿透、上下文折叠丢证据、展开漏计 | 沿用 REG-29，加 `--budget --evidence`，还原上下文另跑 `--expand-all`，校验普通次选来源和行、复合问句首位稳定及展开前无评分证据损失，旧版本用旧参数 | 同快照、同权重和输入哈希逐题比较；每题评分仍只读首次响应，检查已命中标记、答复轮次、可答题拒答与负例 direct；四期盲集与独立盲集分报首位、前五、完整、英文完整。拆分 o200k_base 输入、请求、响应、核实和展开成本；首次查询与重复命中分列。不用均值或全组合计代替端到端 P95。 |

REG-30 本机结果（2026-12-13，四期 46f91a443dc8 / 五期 bce99a6206c9）：未通过。保留 auto、切换 evidence 后，394 问同库 P95 810.96→633.84 ms，平均端到端 1555.26→1286.48 Token；与四期逐题对比，两组共 474 问的页排名、答复排名、标记、完整性及状态一致。四期跨语四项 80/80、80/80、79/80、39/40；新增独立 80 问两版均为 76/80、77/80、74/80、38/40，完整证据 92.5%，未达标。

budget + evidence 在 394 问的 P95 为 88.18 / 89.01 ms（两个新进程），P99 首轮 1219.47 ms；但新盲测英文第 39 题（整集编号）答复降至第二位，少两个标记，完整 73/80、英文 37/40。不采用该配置的速度作为达标结果。强制展开全部待展开项时，原 394 问 P95 156.28 ms，均耗 2198.73 Token。19 项定向 Rust 测试和 Ruff 通过。私有清单与逐题记录见隔离目录 `reports/recall-phase5-20261213/`，今后只可作回归，另抽独立盲样。

### REG-31 · 五期续测（本地，未发布）

同一份隔离的 v6 快照、权重、评分与固定回读，四期 `46f91a443dc8` 对照本轮 `f3e5e59fdd16`。旧 474 问重新整批运行，首位答案和回读分开记账，强制展开只作压力对照；新增 40 个独立中文会话，各译成英文及法语或西班牙语，先封来源、程序和译题，出分后不调整。首位、前五、完整、英文完整按组验收。原四期 80 问为 80/80、80/80、80/80、40/40；上轮 80 问为 79/80、79/80、78/80、40/40；新增 80 问为 79/80、79/80、76/80、39/40。上轮第 39 题恢复首位及全部标记。两组共 554 题逐题无评分证据损失，无新增拒答，负例 direct 为 0。

474 问 P95 718.77→86.74 ms（复跑 80.25），平均 1565.76→1215.69 Token，未达到 1/10。新增盲测 P95 182.41→61.72 ms（复跑 60.17），平均 1645.76→1273.09 Token。预热、初始化摊销、固定回读和全部展开明细在本机私有目录 `reports/recall-phase5-20261213/followup/`。只使用 `--align --budget --evidence` 以及独立 `--expand-all` 复跑；无评分函数改动。JS/TS 以 `tsc --noEmit --strict --target es2022 --module nodenext` 检查实际调用，在 `sdk/js/test/lmemory.test.js` 定向验证本地 stdio 和团队 HTTP 的 evidence 与普通查询对应关系。

### REG-32 · LD1 与并行成对重排（本地实验，未完全达标）

在 REG-31 的 `--align --budget --evidence` 和相同权重、快照、样本上分别传 `--delta`、`--parallel-rerank`、两者同开；`--expand-all` 为另跑的重负载对照。执行 `tests/test_mcp_server.py::test_local_delta_roundtrip_reset_and_http_isolation` 验证接入、复用、不同库明文回退与 HTTP 不协商。关键断言：新协议客户端先还原再交原评分器，检查原回执、核实记录、展开回执三种摘要和每题结果；编号引文及增量核实分别逆变换。不得拿还原全文再次送模型却只计算帧的费用。

旧 f3e5e59fdd16、新 fca4e7bd1a5b；执行机 macOS arm64，CPU 常驻单进程。原 554 题另加 80 道跨语言盲测和 40 道独立中文问题。三组去重计 674，原回执逐字节一致，可答题均 598/624 完整、9 次拒答，负例 38 none / 12 related / 0 direct。旧三组跨语均保留原四项 ≥95%。新跨语 70/80 首位、73/80 前五、72/80 完整、37/40 英文完整，两版均未达标。另换中文首位 40/40、完整 39/40；纯原问不触发问句模型，独立进程先跑这批再跑 80 道译题来保留原实测探针，中文只取前 40 题并负担该进程全部启动成本。

合并主测 P95 77.94→83.29 ms，P99 1201.69→879.77 ms。另换中文 40 题的 P99 为最大值，64.30→89.92 ms。全展开压力对照合并 P95 147.31→139.58 ms。固有波动：原 554 题预试中明文串行与新协议并行均出现过 P95 超限，详见消融记录。P99 收益主要来自双会话，不归因于短码。

Token 按 o200k_base，计请求、响应、问题、固定核实、实际展开、握手分摊；`end_tokens` 保留原口径。合并均值 1179.70→414.05；新协议同时计算传输、短引用展示及增量核实（`transport.wire_plus_increment` 加握手）为 1104.16。同时计算帧和还原全文为 1332.54。短引用上下文（不含 RPC 外壳）由 1059.52 降至 831.14。客户端额外读取 1115 个文件次，约 25.6 MiB；首问并行目录建表、解码、视图复原和实际回退均计时。不是线上模型账单。原 1/10 目标仍未达到。冻结后只改本地目录扫描，不按盲题调排序。数据、消融与复跑记录仅保留在忽略目录 `reports/recall-phase5-20261213/transport/`，本次曝光样本以后只作回归。

### REG-33 · 独立 100 会话与实际模型输入（本地，未整体达标）

沿用 REG-32 新协议及并行参数 `--align --budget --evidence --delta --parallel-rerank`，候选增加 `--intent --facts`。按程序、输入和模型散列核对，冲突、原有标记及引文子句不因压缩消失。批量对比保持 measure、resolve、readback、summarize、request 和 ask 判据不变，只按第一份回执评分。另加 `--expand-all` 核对展开；在有 MLX-LM 的独立环境另跑 `--local-mlx <受信本地模型目录>`，事实视图和同一检索结果的常规视图各做一次有真实 prompt 预填的单 Token 生成。生成计量和常驻检索延时须分列。

基线 fca4e7bd1a5b、候选 9e6f5238ffb1。674 回归完整 598→610/624；上轮跨语从 72→79/80。200 新盲测完整 162→175/200，首位 179/200、前五 179/200、英文完整 89/100。两个题组逐题无原有标记丢失，没有新增可答题拒答；新盲测未过 95%。常驻主测 P95 分别为 90.89、77.09 ms；盲测全展开 P95 133.44 ms，不能承诺全场景低于 100 ms。874 次实际模型输入共 771708→724351 Token，同一新版检索结果不压缩为 768530。未部署；详见本机私有目录 `reports/recall-phase5-20261213/facts/` 的审计与逐题结果。

### REG-35 · 942 问原回归与 85 个独立中文会话（本地，时延口径未通过）

按 REG-34 选项重新运行 `bench/real_questions/replay_evidence.py`。隔离快照不变，题目指纹 2e3541ace33a，旧程序 3136b3f91eed，新程序 bfea7ab8570d。892 个可答题的首位 860、前五 868、完整 865，英文完整 339/346；50 负例 38 none、12 related。逐题计分、回执、核实哈希无变动。MLX-LM 原模板预填 758710 → 757847 Token。最终常驻 P95 70.22 ms，未满足用户最新字面下限 200 ms，不加等待。初次全展开独立压力 P95 126.55 ms。

`bench/real_questions/replay_dialogue.py --vault <隔离副本> --index <v6索引> --models <本地模型目录> --binary <候选> --streams <原始输入.jsonl> --labels <独立评分.jsonl> --mode single|control|auto`。分别启动进程，另用 `--expand` 查展开、`--local-mlx <本地模型>` 查真实输入。每个输入只含项目和按时间连续的用户问题，计末轮，另记前序开销。真实项目由原始输入目录确定；独立标签通过原题哈希和答复行号核实。单问不传项目；对照与自动都重放真实上文并给同一项目，只有自动携带历史摘要。中文逐字命中可绕过问句编码。

首批 60 个与余下 25 个不同会话分别验收。严格首答要求首页第一条回答即目标轮，单问 82/85、关继承 83/85、开继承 84/85。后 25 的开关均为 25/25。相较关闭净增 1、无退步；与上一版开启相同，不能仅因历史引用从 9 增至 22 就声称改善。两批都已曝光。中文无英文分母；依用户要求暂停跨语言专项，不改原回归。前 60 的最终 SDK 复测与冻结版回执和模型正文逐条一致。另用 `tests/test_mcp_server.py` 的 local_delta、dialogue_date 两项覆盖三次省略主体后改名、相对日期、会话与项目切换，原 10 项 Rust recall::tests 通过。证据在忽略目录 `reports/recall-phase5-20261213/topic/`。

### REG-34 · 874 问回归与 34 个独立新会话（本地，未整体达标）

在 REG-33 的全部本地选项上增加 `--dialogue`，每条评测请求仍为独立单问；用 `--expand-all` 单独跑压力验证，`--local-mlx` 另跑同模型预填。基线 9e6f5238ffb1、候选 3136b3f91eed；复用同一冻结快照及评分。先核对 39 道失败，其中未进前五但有相关页 18、拒答 13、轮次错 8。原问不超过 15 字符的 119 题从 18 道不完整降至 8 道。874 回归首位 798/824、前五 806/824、完整 803/824、英文完整 307/312；对比旧版增加 18 道完整，未丢已有计分证据。上轮 200 题的完整率 175/200→191/200。P95 两次 67.51 / 67.62 ms。

另取完整会话互斥的 34 个真实中文会话，英 34、法 17、西 17；首次译问出分前已封存。两版均 62/68 首位、前五与完整，英文完整 32/34；候选 P95 102.06 / 115.17 ms。独立样本的质量与时延未过线。合并 942 题的实际 MLX 输入 770249→758710 Token，不能替代独立验收。历史输入流另外验证 30 个对话中 62 条续问：33 条带出历史行号，首答匹配无净变化。证据保存于忽略目录 `reports/recall-phase5-20261213/dialogue/`。CI 定向入口 `tests/test_mcp_server.py::test_local_delta_roundtrip_reset_and_http_isolation` 涵盖日期继承、换日、换项目、换会话、重置及 HTTP 明文隔离。

### REG-36 · 自动技能范围与精简（本地）

旧版把项目流程和项目防错汇总同步到全局，且重复创建可能覆盖原步骤。14 项定向测试通过，覆盖项目采纳、跨项目拒绝、改名复用、精简与过期版本、合并时保留校验顺序、手工技能保护和 MCP 字节预算。用同一份技能和规则副本运行 `skills sync --dest`，全局目录从 89 个变为 3 个，重复同步内容不变。15 个项目根及空目录参数的 `capture start` 均未提供其他项目的自动技能，MCP 按相同范围完成 32 次读取核对。在隔离目录中拒绝删除已导出的项目副本时，`sync` 和 `export` 均返回错误、保留原清单，恢复写权限后重试成功。同轮还新增全局技能时，先登记新旧两代目录，再清理过期副本。显式目标和默认目录均经权限恢复、重试及后续撤回验证。此结果只验证分发与受控动作，未评估真实模型长期新增率。

### REG-57 · 同项目历史与连续追问（本地候选，未发布）

- 同一冻结库对比原版与候选。分别记录未指定项目、当前根、其他根与规则路由的前五、正确问答轮引用和所属项目。检查间接结果不能覆盖已经直接命中的同项目原答。只有来源明确且访问范围有效的历史报告可以给出回读提示。
- 使用有序 `DeltaSession.ask` 实跑同题单问、连续追问、换会话、换项目、仍携带前问摘要的换题，以及保留三条前问后的同题展开。共享工作进程的普通请求保持独立。共享与冷启提示分列，核查正确项目的原段回读和缺省、错误项目的拒绝。
- 定向验证入口为 `cargo test --offline --locked --bin lmemory -- recall:: capture::tests::cold_prompt_hook capture::tests::guardrail_when mcp::tests::reg39`，以及 `tests/test_mcp_server.py` 的 `local_delta` 和 `dialogue_date`。真人会话仅在本机私有报告内回放。原句定位、截取原句片段和自然改写分开计分，已查看的样本只作回归。

### REG-58 · 自然改写与同页回答轮次（本地候选，未发布）

- 使用隔离的旧索引验证首问、部分补算、并发刷新、完整补算和再次打开。核对原段落向量及用户问答不变。仅在问句索引完整、同项目候选相对背景突出且领先时优先选轮。近似并列时需有唯一匹配的相邻上文，否则保留原排序。核对显式数值、符号、日期、项目、纠正与拒答。
- 只问能否采用另一方案时，保留已有回答。明确更正原结论时仍回传更新。直接选中的轮次、回执最终引用行与后续更正分别核查。首位和前五按原始回答行及连续引文评分，有页无目标回答单列。
- 复用 REG-57 的定向验证，追加 `index::tests::refresh_with_embed_false`、`embed::tests::quantize` 和真实引擎回放。全新盲测按完整会话和问题去重，封存题目与标签。候选冻结后只依据用户发言改写，先封存改写再配对回放，披露每次退步。真实语料和回执仅留本机。

### REG-59 · 相似会话的上文消歧与回答完整性（本地候选，未发布）

- 沿用 REG-57、REG-58 的定向命令与隔离要求。在同一组真实会话中分别比较单问、前问原话加末问改写、前后两问都改写。记录正确轮首位、前五、原页前五和每次回退。相似来源有冲突时，核对独立命中的另一页是否保留。前问带限定值时不得仅靠向量相近消歧。
- 验证跨线程、跨项目、无元数据、切换话题后再追问、已有日期、同题展开和三条前问窗口。独立会话与共享进程不能沿用其他请求，单步相邻关联不得把旧话题带到第三问。
- 核对实际客户端引用行与原回答散列。分别统计已命中、两版共同命中及全文覆盖，复核每个被替代的更正。用客户端还原后的全文计算可见 Token 并记录耗时，不将传输压缩计作证据节省。

### REG-60 · 极短问、错误上文和模型自主检索（本地候选，未发布）

- 继承前几期的原问、改写及完整引文回放。新增极短问、同项目另一会话的前问干扰。按相同题目分别统计首位、前五和错误前问造成的退步。独立真题中原本极短的问句和人工缩短的问句分开计量。
- 计时用同一快照、同条件交错顺序的实际 RPC 及有序 SDK，逐条核对输出。定向运行 `recall::tests::term_cache_retains_new_inputs_within_its_limit` 和 `mcp::tests::compact_schema_budget_within_1500_all_combinations`，验证两类缓存与工具目录预算。
- 模型端使用真实工具定义、工具调用与最终生成，提示中不得加入标签和标准答案。原问与改写分别报告自主发起、有效调用、取回正确轮及最终事实正确率。主动检索、直接供证和 Hook 注入独立列出，模型输出按同一事实口径验收。

### REG-61 · 主动召回与历史执行状态（本地候选，未发布）

- 用未参加旧评测的完整真实会话，先冻结候选、问题和判分方法，再根据用户原话写回顾式追问。按相同模型、原生工具说明和项目目录分别测原话、追问、共享 Hook、直接供证。另验展示反思工具时的调用决策。模型自己生成的参数按原样记录，禁止用标准答案修补工具调用。
- 对照实际前五和诊断前十，在回执中核对来源、回答行和连续原文。对版本与输入组隐藏的结果按事前事实逐题判定，分开记录工具调用、正确轮证据、模型对条件的理解和最终回答。核对正文省略之前与之后的有效引文及模型实际输入 Token。
- 运行 `recall::project::tests::reported_result_needs_an_affirmative_answer`，验证否定、条件、后续撤回和反向复测。在真实原答上另核对同时提到成功、另一对象失败、在途任务、只给出计划及缺少验收条件的情况。
- 回归项目省略、同名根目录、错接上文、资源回读和过期证据。确认冷启不加载嵌入，核对反思开启与关闭时的紧凑工具目录预算。任何状态标签都不得替代原文，历史问题不得触发实际业务操作。

### REG-62 · 跨项目证据、工具调用与错误断言（本地候选，未发布）

- 用 `recall::project::tests::foreign_history_requires_a_distinguishable_request` 覆盖同名目录、项目名前后缀、其他项目的绝对路径和工具名称。在原业务的同项目、其他项目和省略项目请求上测量首条来源与实际返回正文。检查过滤后的失效页、关联来源和权限，不将候选排名等同于最终回执。
- 用 `recall::project::tests::reported_result_needs_an_affirmative_answer` 回归全部通过、部分通过、零分母、条件、后续复测和撤回。另核计划误报、较早失败和不同对象的成功结论。使用 SDK 的实际 evidence 回执验证引文可还原且保留紧凑视图。
- 固定真实模型、话题、计算预算、原生目录和项目，分别测共享提示、普通自主调用、反思目录及原样供证。核对误传文件路径的次数、实际有效调用、证据、严格答对和错误断言。既有题目只能回归，新增真实会话全组冻结并盲判。无效、截断与未确认都保留，模型输入量和查询延迟分别比较。

### 真实问答证据回放

`python3 bench/real_questions/replay_evidence.py --vault <冻结副本> --index <对应的v6索引副本> --cases <私有cases.jsonl> --binary <本地可执行文件>`。使用本机缓存的 E5 和 tiktoken / o200k_base，离线运行，正式库、密钥和远程嵌入不要传给回放进程。输入为只读、稳定的同一库与同一索引，脚本将索引复制到临时缓存。会话原问从索引按页面哈希、问行及原问哈希定位；标注变化时报错，不丢题。机器试验不能冒充盲测，标记命中不等于大模型回答正确。私有清单和结果留在忽略的 `reports/`，不纳入 Git。

---

## 3. Mote P0 轻量改造回归项（`20261216-1812-mote-p0-lightweight`，已本地验证 / 未提交 / 未部署）

来源：本机设计稿《20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md》（关联现有功能 `F01/F02/F05/F06/F07/F08`）：

| 回归 ID | 对应 REQ / 缺口 | 定向验收命令与实测结果（`target/debug/lmemory`，`LMEMORY_EMBED=0` 或隔离模型目录） | 状态 |
|---|---|---|---|
| `REG-38` | `REQ-01`（`F01/F02`）冷却期普通页未回盘核验 & `project_ctx == None` 跨项目泄露项目防错规则 | `cargo test --bin lmemory -- recall::tests::reg38` 通过、`python3 tests/test_immediate_rules.py` 13/13 通过、常驻 `mcp --refresh-every 60` 实跑改写即时重读/删除即时拒答 + 非 Git 目录 `ask --route correction` 输出无正文 `scope_note: project_context_unknown` | 已实现并本地定向验证（未部署） |
| `REG-39` | `REQ-02`（`F05`）MCP 缺分页回读能力且需守住紧凑 Schema `<=1500B` | `cargo test --bin lmemory -- mcp::tests:: markdown::tests::` 全部通过（含 `reg39`、`compact_schema_budget_within_1500_all_combinations` 全组合 `wire<=1340B`/`spaced<=1463B`）、`sdk/js/test/lmemory.test.js` 7/7 通过、Streamable HTTP 多 bank 越界 `-32003` 与 105KB UTF-8 单行 `view=lines` 4 跳无损重拼通过；`tests/test_mcp_server.py` 受影响 8/8 通过（另 3 条属 `2146b73` 既有基线漂移） | 已实现并本地定向验证（未部署） |
| `REG-40` | `REQ-03`（`F07`）`git add` 污染暂存区、4 处 `.ok()` 吞锁/无锁写、无文件 CAS 防并发外部覆盖 | `cargo test --bin lmemory -- config::tests:: ops::tests:: nightly::tests::` 全部通过（含相对 `--vault ./my-vault`、通配文件名 `[draft]`、Unborn HEAD、`MERGE_HEAD` 围栏与 `RENAME_SWAP` `.recovery`/`.recovery2`）、10 进程并发 `lmemory note` 10/10 写入且无关 `keep_me.md` 暂存完好、`nightly`/`daily-evolution` 持锁 0 写盘秒跳（`tests/test_team_concurrency.py` 因既有 `bench/team/load.py` 调用已移除 `team.add_user` 未跑通，已由 10 进程 CLI + 多线程 HTTP 探针补验） | 已实现并本地定向验证（未部署） |
| `REG-41` | `REQ-04`（`F08`）`doctor` 缺 `--json` 与派生状态体检、`why` 拒答码过粗且漏报向量/重排得分 | `cargo test --bin lmemory -- doctor::tests:: why::tests::` 通过、`tests/test_doctor_lang.py` 2/2 与直调新二进制中英 12/12 行零串语通过、`LMEMORY_EMBED=1 LMEMORY_NEAREST=1` 0.07s 返回且对 mock `HF_ENDPOINT` 零请求、真实 `~/.cache/lmemory/models` 深度 3 检出 `OK`、Git 目录内 `why --json` 保 `dead`/`gone` 并透传 12 种 `gate_code` + `score_breakdown`、`tests/test_view.py::test_try_a_sentence_shows_what_why_shows` 通过（`tests/test_why.py` 属 `2146b73` 精简 `sdk/lmemory/why.py` 既有基线漂移） | 已实现并本地定向验证（未部署） |
| `REG-42` | `REQ-05`（`F06`）`extras/antigravity/lmemory-agy.py:178` 漏传 `"stop"` 绕过节流与单飞锁 | `python3 -m unittest tests.test_antigravity_hook.TestAntigravityHook.test_cmd_stop_uses_recollect_state_dir tests.test_antigravity_hook.TestAntigravityHook.test_agy_hook_stop_throttles_and_singleflights_on_real_binary` 2/2 通过，真实二进制确认第 4 参数 `"stop"`、普通单轮零模型调用与单飞持锁跳过（外部 `~/.gemini/config/hooks.json` 零修改） | 已实现并本地定向验证（未部署） |
| `REG-43` | `REQ-06`（`F06`）`extras/host-daily-evolution/intraday_capture.py:9` 漏传 `--intraday` 绕过同意与 2 天窗口门禁 | `python3 tests/test_intraday_wrapper.py -v` 2/2 通过：未同意返回 `{"import":"off","reason":"no consent recorded"}` 且零写盘；已同意 `--dry-run` 不重复叠加 `--intraday` 并过滤 5 天前旧会话仅保留 2 天窗口内会话 | 已实现并本地定向验证（未部署） |

---

## REG-44 至 REG-51 主动协作与自进化验收清单

**20261220-1404-proactive · 2026-12-20 14:04 +08:00 · 全部待实施、待验收**。F10 为按任务主动补充证据与进度，F11 为按真实结果评估建议和策略。新增能力对应 A07、D07、N07，原 REG-01 至 REG-43 不改变。

| 回归与需求 | 使用什么入口 | 正向、反向及失败断言 | 证据与定向验证位置 |
|---|---|---|---|
| REG-44 / REQ-07 | 本地 MCP、CLI ask、why、确认有效的历史页和同主题规则 | 共存不报冲突。明确取代只选有效结论。按历史时点还原。未解决冲突标未知。第三条包含新决定时也要核实。只读无写入 | 原回执与来源版本，`src/associate.rs`、`src/recall.rs`、`tests/test_why.py` |
| REG-45 / REQ-08 | 同一项目真实改述，单问、真实连续输入、切换项目及同名目录 | 核对首条原文与完整证据。旧无根记录按旧约束处理。纯泛词和异项目不能激活。只改正常增量路径也要生效 | `tests/test_immediate_rules.py`、`tests/test_mcp_server.py`、`bench/real_questions/replay_dialogue.py` |
| REG-46 / REQ-09 | 读已授权的历史作业日志，隔离后验 nightly / daily-evolution / checkup | 区分待处理页和写入卡数。成功不重复，改源重判，失败不假成功，无配额不换通道。重跑只取未完成，重启可恢复，dry-run 无副作用 | 原页版本、批次、游标、前后哈希、各阶段真实状态，`src/nightly.rs`、`src/ops.rs` |
| REG-47 / REQ-10 | 会话开始、逐轮提示、本机共享 MCP 与独占 stdio、HTTP 只读与写入角色 | 单次请求给出必要提示，证据不减。严格模式、无关、排除、错库无新增提示。旧客户端可解析，禁止跨身份和敏感路径展开 | `tests/test_prompt_recall.py`、`test_mcp_server.py`、`test_mcp_banks.py`、`test_mcp_http.py`、实际模型输入 |
| REG-48 / REQ-11 | 同任务跨客户端切换，压缩、关闭、重进、完成、取消、两个任务交错 | 上次完成点可核对，缺证不猜，两个任务只问关键歧义。更换环境就重查。新客户端没拿到进度时不得称已同步 | 宿主事件顺序、项目与任务键、证据时间、`sdk/lmemory/delta.py`、`extras/shared-mcp/shared.py` |
| REG-49 / REQ-12 | 可授权的真人纠正、一次性要求、相同会话多次导入、停用后重启 | 规则回读生效，临时偏好不晋升。相同任务只计一次，反例和撤销更新视图。排除项目和不记标志不进入派生存储 | `tests/test_capture_exclusion.py`、`test_correction_capture.py`、`src/import.rs`，比较源页与 D07 状态 |
| REG-50 / REQ-13 | Skill 读取、采纳、实际执行、失败后更正、合并、手工技能及旧版宿主 | 采纳与失败均保留。提及不计成功，错误版本不归因。手工文件未改，禁用自动同步后不外写 | `tests/test_skills.py`、`src/ops.rs`，核对技能版本、执行凭据与用户反馈 |
| REG-51 / REQ-14 | 隔离回放、后台观察、获准项目试用和回退 | 冻结评分，未知样本不算成功，比较组不串样。过期版本、并发回退、写后丢响应、恢复后新纠正不丢。关键失败切回旧版 | `bench/real_questions/replay_evidence.py` 与 `replay_dialogue.py` 加独立的建议效果评估，留对照分母、回退前后版本与完整性证据 |

**授权与条件。** 仅用授权的本地真实样本，分离 HOME、状态、缓存和库快照，评测关闭采集与查询日志。写路径在另行允许的隔离环境验证，不关闭真实库保护。造数、Mock、故障注入、真实外发与付费调用均待单独许可。表中脚本为相关位置，实施时按用例过滤，不宣称已存在所有断言。复杂验收先按 test-case 核实入口、编用例、逐条实跑并校验。未执行、缺样本、未知、失败分别记账。

**既有证据边界。** REG-35 的 942 问和 85 个中文会话只作回归。按源会话整体隔离，不能用题号、来源页、标准答案或未来追问构造检索提示。完整证据不能通过放大拒答来换取。协议、客户端展开、模型实际阅读、主路径和完整往返分别出数。

---

## REG-63 至 REG-67 全 Agent 原对话兜底与显式追查回归清单

**20270102-raw-transcript-search · 2027-01-02 · 已实现并完成隔离+在线验收（本机二进制 `72c0fb4915e5`）**。对应 `REQ-24`–`REQ-28`（详见 [需求文档](../.talking-us/20270102-1731-Lmemory-全Agent原对话检索-详细需求文档.md) 与 [开发设计](../.talking-us/20270102-1731-Lmemory-全Agent原对话检索-开发设计文档.md)），原 `REG-01`–`REG-62` 不变。

| 回归与需求 | 入口与样本 | 关键正向、反向与失败断言 | 状态 |
|---|---|---|---|
| `REG-63` / `REQ-24`、`AC-24` | 隔离库 + CLI `ask`/`route` + stdio `lmemory_ask`（`compact` & `full_schema`） | 路径 A 无命中升级 `memory: related`；路径 B `route=raw` 绕过旧高分摘要直查原对话；别名锁/有效 `guardrail`（含 `present_rule_supplement()`）不触发路径 A；虚构词诚实 `none`；预算满必显 `history: partial`；64 组合紧凑 Schema 全 `<= 1500B` | 已通过（`route::tests` 8/8、`mcp::tests::reg6` 6/6、64 组合紧凑 Schema 全 `<=1494B`，在线共享 MCP `route=raw` 端到端通过） |
| `REG-64` / `REQ-25`、`AC-25` | 7 端真实格式样本（含 `.jsonl.zst`、OpenCode WAL、Gemini JSON/JSONL、Pi v3 tree + `10 MiB` base64 行、半行 Codex、软链 Claude） | 7 端全命中；>90 天已归档旧会话遗漏细节可补查；`thinking`/冗长工具输出/`subagents` 零命中；增量同步、容错跳过、软链拒读与删库自动重建通过；`FOREIGN KEY = 0`；记忆库 Markdown 与 `recall-<hash>.sqlite` 零改动 | 已通过（`transcripts::tests` 5/5、`import::tests` 覆盖 7 端格式/`10 MiB` 大行桥接/半行容错/软链拒读/自会话跳过/删库重建，`FOREIGN KEY=0`，记忆库零修改） |
| `REG-65` / `REQ-26`、`AC-26` | 项目 A/B/无项目跨端样本 + 含 `/Users/...` 与代码块的回答 | 带 `project=A` 先仅返 A；A 无命中自动扩全项目并标注 `scope_widened: all_agents` 与 Agent/项目；默认完整保留路径与代码块，`LMEMORY_REDACT=1` 恢复脱敏；永不标 `direct`、不改规则 | 已通过（同项目优先与自动扩全项目 `scope_widened: all_agents`、默认保留路径与代码块、`LMEMORY_REDACT=1` 脱敏、永不标 `direct`） |
| `REG-66` / `REQ-27`、`AC-27` | 干净无 `consent` 环境 + `#不记`/`--exclude-root`/`session_opt_out`/`/tmp` + HTTP/`doctor`/共享桥 `_meta["lmemory/noLog"]`/`LMEMORY_STRICT=1`/`LMEMORY_RAW_HISTORY=0` | 默认开启可命中，关闭开关后零原对话返回；无 `consent` 时 `--exclude-root` 持久化且不误伤单次 `--distill`；4 类排除路径 A/B 命中均 `= 0`（含入库后追加即时清零）；HTTP/`doctor`/noLog/strict 零泄露零建库 | 已通过（`import::tests::reg6` 3/3、`import::privacy::tests` 2/2；无 `consent` 仅 `--exclude-root` 提前返回 `exclusions_only` 零写库；HTTP/`doctor`/`noLog`/`strict`/`raw_history=0` 五入口零泄露零建库；`exclude_sig` 跨项目即时清零 0 残留） |
| `REG-67` / `REQ-28`、`AC-28` | 隔离代表性/3.0 GiB 副本 + 既有 942 题（`noLog` 与常规命中） | 实测记录 `G1.1` 召回率、`G1.2` 常规/热查/冷启动 P50/P95（冻结阈值）及 `G1.3` 全零违例；无真实样本项继续标 `待测` | 已实测并获准上线（`7,766` 文件/`2,974.96 MiB` 隔离快照：冷启有界 Path A `732.78ms`/Path B `561.16ms` 均含 `history: partial`；全量冷建 `41.05s`、峰值 RSS `186.7 MiB`、DB `231 MiB`、`errors=0`；热查 v2 合并 P50 `59.02ms`/P95 `158.45ms`、防抖后重扫 P50 `279.49ms`/P95 `585.36ms`，高于原 `<20ms` 设计估标并经用户确认接受；755 精确集与 940/942 `noLog` 均 `diffs=0`，`cand-raw` 高置信 858 题零回退、负例 50 题 `direct=0`；`G1.1` `route=raw` 40/40 命中/38 精确、虚构负例双路由 30/30 `none`；路径 A 未归档真库样本仅抽得 `n=2` [1/1 antigravity]，`n=40` 待独立未导入快照补测） |
