# Lmemory 现有功能与回归清单

## 版本记录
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
| `F07` | 纠错、防错规则、笔记、经验卡与技能（`correct` / `guardrails` / `note` / `experience` / `skills`） | 当场与对话后分层沉淀：防错规则落盘至 `02 经验与方法/防错规则/{通用,项目/<proj>}/`（含近义合并、路径硬降级与全局汇总），可复用多步骤流程通过 `SkillAction`（`create|update|merge|retire`）在 `02 经验与方法/技能/` 全生命周期维护，并通过 `lmemory-auto-*` + `.lmemory-auto-skills.json` 双锁安全同步/删除至宿主目录，全程支持 `[lmemory-run]` 一键回滚 | 已实现并本地验证（纯 Rust） |
| `F08` | 只读可视化、诊断与演示（`view` / `why` / `doctor` / `demo` / `kb`） | `127.0.0.1` 只读 Web 界面（含 CSP 与 Host 校验）、8 段中英文检索解释、环境自检、无依赖演示与参考资料库管理 | 已实现并本地验证（纯 Rust） |
| `F09` | 模型通道与夜间 12 步维护（`llm` / `nightly`） | 支持 21 家 HTTP API 与已登录本地 CLI（配额上限 + 连续 2 次失败 15 分钟熔断）、钥匙页自动迁移、夜间 12 步（含 `extract_guardrails`）串联及桌面通知、OpenSSL 加密备份与恢复校验 | 已实现并本地验证（纯 Rust） |

---

## 2. 历史缺陷与必验回归清单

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
