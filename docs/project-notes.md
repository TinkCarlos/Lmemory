# Lmemory 项目重大注意事项

## 版本记录

- `20261217-global-rules-and-engine` → `2026-12-17` → 本地实施两层改动约束（未提交、未推送、未改本机真实宿主全局规则及 `~/.local/bin/lmemory`）：托管块（`LMEMORY_PROACTIVE_START/END`）遵守 CommonMark 围栏边界、CRLF 与原文件权限保留、Claude `@` 引用多行注释与大小写归一化去重；`uninstall.sh` 在 `LMEMORY_NO_MCP=1/0` 均经 `bootstrap.py --remove-global-rules` 单次清理且跳过非 UTF-8 报错不中断；`src/extract.rs` 拆分显式规则短语与裸作用域词，禁止裸作用域词拦截 `lmemory_learn` 或污染全局 `SKILL.md`；`record_user_rule` 写 `global` 后无锁调用 `sync_auto_skills_to_hosts` 并按实际落盘如实回报 `host_sync`（次要同步失败不推翻主写入） → 本地定向验证通过（仅本地未发布）
- `20261216-1812-mote-p0-lightweight` → `2026-12-16 19:21 +08:00` → 已本地实施并定向验证改造约束（未提交、未替换 `~/.local/bin/lmemory`）：写入锁全局锁序与防 `.ok()` 吞锁、绝对化独立 `GIT_INDEX_FILE` 隔离提交与 `GIT_LITERAL_PATHSPECS=1` / 操作围栏、文件 CAS 平台边界、`doctor` 词法只读防下载与中英文零串语，以及 `intraday_capture` 历史壁钟槽位漂移说明 → 影响架构/写入/诊断/日内定时 → 来源：[20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md](../.talking-us/20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md) → 基线：`827cfe1` + 本机工作区 → 本地定向验证通过（仅本地未发布）
- `20261215-immediate-rules` · 项目要求由宿主核实语义后本轮执行 correct；ask 只提示，不把一次性改进任务或文档引用直接持久化。手工纠正规则与通用建议分开；失败分别报告。未切换本机运行版本。
- `20261214-skill-scope` · 项目 Skill 随会话加载，复用和精简规则见 [Skill 生命周期](SKILL_REFLECTION.md)，本地验证见 REG-36。仅本地。
- `20261213-recall-phase5-f` → `2026-12-13 19:31 +08:00` → 用户续办第五阶段并暂停跨语言专项。补充分组防泄露与严格首答解释。 工作区 `f90cfab14d0b`，见 REG-35，仅本地。
- `20261213-recall-phase5-e` → `2026-12-13 18:58 +08:00` → 用户要求续办第五阶段，独立单问与用户输入流隔离。工作区 `f90cfab14d0b`，见 REG-34，未发布。
- `20261213-recall-phase5-d` → `2026-12-13 18:01 +08:00` → 用户要求续办第五阶段，区分实际模型输入、传输量与独立盲测。工作区 `f90cfab14d0b`，见 REG-33，未发布。
- `20261213-recall-phase5-c` → `2026-12-13 17:04 +08:00` → 用户要求续测协议与另一批问题，同库要求、还原成本与并行重排开关。工作区 `f90cfab14d0b`，见 REG-32，仅本地。
- `20261213-recall-phase5-b` → `2026-12-13 16:38 +08:00` → 用户续办，盲测隔离、预算配置验证范围及当前限制。基于 `f90cfab14d0b` 本地工作区，见 REG-31，未部署。
- `20261213-recall-phase5` → `2026-12-13 14:50 +08:00` → 按用户第五阶段要求，对照与计量边界。基于 `f90cfab14d0b` 本地工作区，验收见 REG-30；未部署。
- `20261213-recall-phase4` → `2026-12-13 14:06 +08:00` → 用户要求独立跨语盲测，基于 `f90cfab14d0b` 本地工作区。三期失败案例按原记录及当前重放分列；未改正式库或安装版。 见 REG-29，未部署。
- `20261213-recall-phase3` → `2026-12-13 13:12 +08:00` → 本轮用户要求四项 ≥95%，基于 `f90cfab14d0b` 工作区。保留二期入口及历史，核对本地模型来源与离线成本。 本地验收见 REG-28，未部署。
- `20261213-recall-phase2` → `2026-12-13 12:19 +08:00` → 用户要求继续第二阶段，本地 `f90cfab14d0b` 工作区。保留第一阶段 Markdown 与回执，分开核对热查询和向量补建成本。 见 REG-27，未部署。
- `20261213-recall-phase1` → `2026-12-13 11:40 +08:00` → 用户确认的检索审查第一阶段，基于 `f90cfab14d0b` 本地工作区；复用固定快照做前后回放，范围仅限本地，历史恢复和正式安装均需另行授权。 定向验证见 REG-26，未发布。
- `v2.3.2-dev / 20261207-auto-skill-lifecycle` → `2026-12-07 14:15 +08:00` → 对话后反思升级为分层自动 Skill 生命周期（[docs/SKILL_REFLECTION.md](file:///Users/libo/projects/Lmemory/docs/SKILL_REFLECTION.md)）：区分多步骤可执行 Skill（`managed: auto`、`lmemory-auto-*`、`draft` 采纳 1 次或高置信转正）与聚合防错规则，支持每轮增量更新/合并/退役并按 `.lmemory-auto-skills.json` 双锁同步清理宿主目录（严格零接触手工 Skill）；加入定时 SOP 模板过滤、`global` 路径漏出硬降级、非 Git 容器父目录屏蔽、`agy-hook stop` 节流；本轮仅在工作区构建并通过隔离临时库/宿主目录单测与 E2E，未擅自覆盖 `~/.local/bin/lmemory` → 基于 `/Users/libo/projects/Lmemory`
- `v2.2.7-dev / 20261206-guardrails` → `2026-12-06 14:35 +08:00` → 新增独立防错规则子系统：所有经人工指导/纠正的防错规则独立落盘于 `02 经验与方法/防错规则/{通用,项目/<项目名>}/`，未显式指定且拿不准作用域时保守归为 `project`（防跨项目串扰，可经 `lmemory guardrails promote` 提升为通用）；项目级防错规则细节不写入共享的 `纠错与取代记录.md`，确保 `route=correction` / `SessionStart` / `UserPromptSubmit` / `lmemory_ask` 三层严格隔离；本轮仅在工作区构建与临时隔离库验收，未擅自覆盖 `~/.local/bin/lmemory` → 基于 `/Users/libo/projects/Lmemory`
- `2.2.5 工作区 / 20261202-retrieval` → 2026-12-02 19:10 +08:00 → 记录可逆的库外评测隔离、留出题规则和临时索引。 本地工作区验证记录见 `.closed-loop/tasks/20261202-retrieval/`。
- `v2.2.6-dev / 20261202-npx-live-progress` → `2026-12-02 18:43 +08:00` → 安装器与 Rust/Python 导入管道约定 `LMEMORY_PROGRESS=1` 下统一向 `stderr` 输出 `[progress] ...`、保持 `stdout` 单行 JSON；`import_sessions.py` 与 Rust 对齐 `--all`、`--distill-max 0` 不限及安装器 `--cli`/索引重建与流式 `stderr` 防覆写原则 → 基于 `/Users/libo/projects/Lmemory`
- `v2.2.5-dev / 20261202-npx-auto-host-vault` → `2026-12-02 15:35 +08:00` → `bin/lmemory-install.mjs` 取消目录提问并改用首个选中宿主根下 `lmemory` 真库 + 其余选中宿主 `lmemory` 软链跨端共享（Antigravity 为 `~/.gemini/lmemory` 区分配置目录 `~/.gemini/config`），非空已有目录不删数据，已有记忆库直接沿用（不建空库、不建软链、不灌模板），`--vault` / `LMEMORY_VAULT` 最高优先级覆盖且更新 `~/.config/lmemory/vault` 前做 `.lmemory-bak` 备份 → 基于 `/Users/libo/projects/Lmemory`
- `v2.2.4-dev / 20261202-npx-interactive-installer` → `2026-12-02 12:36 +08:00` → 新增 `bin/lmemory-install.mjs` 零依赖 `npx` 交互安装入口（`package.json` 注册 `bin` 与 `peerDependenciesMeta`），持久化路径绝不指向 `_npx` 临时缓存，非 `darwin-arm64` 平台未附带原生二进制时平滑回退 Python 入口 → 基于 `/Users/libo/projects/Lmemory`
- `v2.2.3-rust / 20261202-pi-codex-agy-full-import-distill` → `2026-12-02 11:15 +08:00` → 记录 Pi / Codex / Antigravity 全量历史导入（`--all` / `--agents`）与 `pi`/`codex`/`agy` 无头只读模型通道防污染注入、错误输出拦截及多通道自动回退约束 → 基于 `/Users/libo/projects/Lmemory`
- `v2.2.2-rust / 20261202-recall-4-tweaks-retest13` → `2026-12-02 09:45 +08:00` → 记录 4 项检索/MCP 微调后的二进制重装校验（`uv tool` 入口与 `~/.local/bin/lmemory` SHA-256 对齐）及评测多轮会话标准答案须对齐终稿而非中间选项单的基准原则 → 基于 `/Users/libo/projects/Lmemory`
- `v2.2.1-rust / 20261201-cross-tool-eval-fixes` → `2026-12-01 20:25 +08:00` → 明确现网独立 `lmemory-agy.py` 经 `uv tool` 导入 `lmemory_router` 模块短路评测污染的兼容机制及 `antigravity-cli` `WorkspaceURIs` 过滤规则 → 基于 `/Users/libo/projects/Lmemory`
- `v2.2.0-rust / 20261201-rust-rewrite-100pct` → `2026-12-01 10:36 +08:00` → 建立项目重大注意事项基线与纯 Rust 重写约束 → 架构、宿主接入、本地明文策略、测试隔离与安全边界 → 用户确认全量纯 Rust 重写及 4 项数据与验收规则 → 基于 `/Users/libo/projects/Lmemory` 与 macOS 宿主环境 → 待实施与定向验收

---

## 1. 四份项目权威文档路径

1. 接口文档：[docs/api.md](file:///Users/libo/projects/Lmemory/docs/api.md)
2. 数据库文档：[docs/database.md](file:///Users/libo/projects/Lmemory/docs/database.md)
3. 项目重大注意事项：[docs/project-notes.md](file:///Users/libo/projects/Lmemory/docs/project-notes.md)
4. 现有功能与回归清单：[docs/features-and-regressions.md](file:///Users/libo/projects/Lmemory/docs/features-and-regressions.md)

仓库顶层概览参考 [README.md](file:///Users/libo/projects/Lmemory/README.md) 与 [PROTOCOL.md](file:///Users/libo/projects/Lmemory/PROTOCOL.md)。

---

## 2. 核心架构与本机运行入口

- **唯一主仓库**：`/Users/libo/projects/Lmemory`。
- **全局可执行入口**：`/Users/libo/.local/bin/lmemory`（Codex `~/.codex/config.toml` 与 Antigravity `~/.gemini/config/mcp_config.json` 均直接调用 `/Users/libo/.local/bin/lmemory --vault /Users/libo/Documents/第二大脑 mcp`，环境变量 `LMEMORY_STATE_DIR=/Users/libo/.local/state/krouter`）。
- **宿主钩子兼容要求（不可破坏）**：
  - 本机 `~/.codex/hooks.json` 对钩子命令做 SHA-256 信任哈希校验，直接调用 `/Users/libo/.local/share/uv/tools/lmemory/bin/python .../lmemory_router/lmemory_capture.py ...`；`~/.gemini/config/hooks.json` 调用 `~/.gemini/config/hooks/lmemory-agy.py`。
  - 因此严禁擅自改动仓库外的宿主钩子配置文件；仓库内 `skill/lmemory/scripts/` 与 `sdk/lmemory/` 保留极薄兼容转发壳（内部直接 `exec` 调用原生 Rust `lmemory` 二进制），并通过非可编辑模式 `uv tool install --force --reinstall --python 3.12 /Users/libo/projects/Lmemory` 同步后将编译好的 Release Rust 二进制部署至 `/Users/libo/.local/bin/lmemory`（及包内内置二进制路径），确保 CLI、MCP、Hook、JS SDK、Python SDK 100% 走纯 Rust 引擎且零宿主报错。

---

检索兼容性：工具交接、自动评审、标题生成和真人追问不是同一类证据。回放时同时核对实际引用轮次及原文，不以命中文件或更新日期替代有效决定。旧缓存仍可能含机器文字；禁止直接批量覆盖原摘录或按页面整体作废局部被纠正的事实。

二期使用本地 E5 的原始和去通用问句方向两组排序信号；FTS、父轮与答复窗口分别取候选。向量只在模型标识和维度一致时参加比较。对本地已有索引的首次升级，窗口切分和向量补建可能远慢于平时检索。使用独立缓存做升级前后对照；不能用热查询中位数代表首次升级。更换模型、恢复历史和正式安装均不是本次本地验证的一部分。

三期权重不随代码分发。验证用两套本地 ONNX：Xenova/multilingual-e5-small（修订 761b726d）与 onnx-community/bge-reranker-v2-m3-ONNX（6f5ff652），分别放在模型根目录下的 `multilingual-e5-small-int8/`、`bge-reranker-v2-m3-int8/`，每个目录包含 onnx/model_quantized.onnx、config.json、tokenizer.json、special_tokens_map.json、tokenizer_config.json。核对模型卡、来源修订和文件摘要后再用；模型缓存及私有评测集不提交。多语评测须区分看过的回归问题、按完整会话留出的独立题与真实宿主最终回答。复排可能显著增加 CPU 尾延迟，不能用短问替代长尾数据。

四期对齐模型来自 Xenova/LaBSE（修订 147002d501fc76ec），采用本地量化 ONNX 的归一化 CLS 表示，不是附加 dense 投影后的 sentence-transformers 成品向量。目录 labse-int8 的文件布局与三期嵌入模型一致。运行环境、模型来源和摘要须一起核对；不得发布私人语料或据留出集排名改写问题、预期页、拒答规则或评分程序。译文核验需对照对象、时态、方向、条件和否定；双向蕴含检查只作辅助，不能把中性当作等价证明。

五期的低延迟配置与紧凑证据视图分别可选。基准使用未换题的 394 问和按完整会话排除旧样本的独立盲测。首轮预算版在独立盲测中出现次位证据损失（REG-30）；续测已修复该项，旧 474 问只作回归，另行封存 80 问（REG-31）。常驻检索质量与 P95 过线不代表 Token 目标、冷启动、全部展开或真实宿主端到端验收通过。仍不改变默认配置。第五阶段的回放成本沿用输入问题、完整 MCP 请求/响应与固定原页核实；发生展开还要加上展开请求和响应。不能拿短回执、缓存重复查询或低拒答之外的筛选子集冒充端到端成绩；预热、P99、可答题 none 与负例误报另列。

第五阶段 LD1 仅供有本地同库读取权限的受信客户端。新旧协议先比对原回执、原页回读及实际展开回执的 SHA-256，再对照原始评分；本地字典不能代替强制核实。衡量通信量、展示给模型的内容、通信与展示都计费、还原全文再次输入四种场景时分别列账。短引用本身不能回答问题。启用并行重排可能增加进程内存和 CPU 负载，必须用协议和并行的独立消融区分 P99 收益。数据和模型不随代码公开。

REG-33：事实视图只减少交给模型的重复材料，不能把内容压成模型不可见的引用再声称节省。固定问题和证据后对两种输入做真实离线预填；核对每次 prompt_tokens，并独立报告回读、检索时延和生成模型执行时间。仅加载来源可核验的本机可信权重，不把私有问答交给远程模型。100 个新会话按完整会话与此前 385 个会话隔离，双译为 200 题；现在均已曝光，下轮只能作为回归。没有把正确来源、原文上一问或项目名传入正式盲测。

REG-34 以独立问题回归和新留出集为质量与时延主口径。自动继承必须另用按实际顺序记录的用户提问验证；客户端会话键仅限本地分组，严禁从标准答案、目标页面、命中记录或题号生成检索提示。不能把历史链接数计作首答改进。所有已曝光的 942 个样本仅作回归；原快照按本轮规则已用完符合条件的新会话，下一次独立盲测应另取未参与开发的真实数据。

REG-35 使用原始用户消息按先后组成窗口，输入侧的项目来自历史工作区。每组末轮与标签一一对应，不将孤立单问和有项目上下文的自动模式直接相减作结论；主对照保持项目与前序请求相同，仅关闭会话继承。另与上一版本已开启继承的结果对照。首位页、首条答复命中原轮、完整证据和历史引用分列；历史引用不计正确。首批 60 与后续剩余 25 个中文会话分别披露，今后仅能作回归。完整重复回放不能扩充样本量。独立中文无英文分母，原 942 题按原标签照常计分。不能将两条方向相反的延迟门槛静默改成 200 ms 上限。

## 3. 不可违背的数据、安全与测试红线

1. **本地无脱敏原则（已由用户确认）**：所有记忆与会话数据仅保存在本地，导入、存储、索引、检索与查看默认**不脱敏（不替换为 `<redacted>`）、不对任何页面做 `secret page: path only` 禁言**；仅保留可选环境变量 `LMEMORY_REDACT=1` 供旧脱敏单测按需验证。
2. **保护 `Clippings` 与手工笔记**：会话导入仅覆盖更新带有 `source: lmemory-import`（或历史 `krouter-import`）标记的自动导入摘录页，严禁覆盖或删除用户手写规则页、主题页及 `Clippings/` 目录；重导时必须保留原有的 `## 补录原对话` 段落与已生成的模型提炼摘要。
3. **评测零污染硬隔离**：运行 2,000 题或任何无头评测/子代理委托任务时，必须设置 `LMEMORY_NO_QUERY_LOG=1`（及 `LMEMORY_NO_CAPTURE=1`）并使用临时工作目录；`lmemory_capture`、`import_sessions`、`recollect` 与 Rust `import`/`capture` 均自动拦截上述环境变量、`ZEROGROK_CHILD_RUN=1` 及 `/tmp`、`/var/folders` 临时目录（含 `antigravity-cli/cache/conversation_metadata.json` 中的 `WorkspaceURIs`），严禁将评测或批处理会话反向导入 `/Users/libo/Documents/第二大脑`。
4. **数据库无外键、测试不跑全量旧慢套件**：SQLite 索引表严禁使用 `FOREIGN KEY`；只运行本次改动及受影响入口的定向测试与真实端到端验收；清理任何临时 `uv.lock`，未经明确授权不执行 `git commit` 或 `git push`。
5. 已有评测摘录通过 `skill/lmemory/scripts/isolate_evaluations.py --vault <路径>` 预览，核实清单后用 `--apply` 移入库外隔离区。回滚用 `--restore --apply`。正常测试用独立库快照、状态与缓存，保留集按完整会话划分，暴露给开发者的一批只可作为回归集。

---

## 4. Mote P0 轻量改造架构与兼容约束（`20261216-1812-mote-p0-lightweight`，已本地实现，未部署）

来源：[20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md](../.talking-us/20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md)（本轮已在工作区 `target/debug/lmemory` 实施并通过 3 轮独立 `/code-review`，未提交 Git、未替换 `/Users/libo/.local/bin/lmemory`）：

1. **写入锁序与禁吞锁**：严禁对 `acquire_vault_lock` 使用 `.ok()` 忽略锁错；`team_record` 使用独立内层锁 `team-<v>`（因 `note_now` 持 `vault_lock` 调用 `team_record`，重入同一锁会自死锁）；`nightly`/`daily-evolution` 在入口顶部即获取非阻塞 `nightly-<v>` 锁且严禁在 LLM 网络调用期间长持 `vault_lock`。
2. **隔离 Git 提交**：自动提交使用经 `rev-parse --absolute-git-dir` 绝对化的独立临时 `GIT_INDEX_FILE` plumbing + `GIT_LITERAL_PATHSPECS=1` + `update-ref` CAS + `git reset --quiet HEAD -- <uniq>` 同步本轮路径，确保相对路径 `--vault`、含 `[draft]` 通配符文件名与无关暂存区均不受损；遇 `MERGE_HEAD`/`rebase-merge` 等进行中 Git 操作跳过提交并如实落账。
3. **文件 CAS 平台保证边界**：macOS APFS/HFS+ 与 Linux glibc 主流 FS 通过 `renamex_np(RENAME_SWAP)` / `renameat2(RENAME_EXCHANGE)` 消除外部编辑覆盖窗口并留 `0600` `.recovery`/`.recovery2`（二次冲突时绝不吞错删除 `tmp` 且如实返回 `restored: false`）；Windows 与不支持原子交换的 FS 退化为持锁预检 + `fs::rename`（本机仅在 macOS APFS 实测，Linux/Windows 分支仅做编译与静态核查）。
4. **只读诊断与既有基线漂移说明**：`doctor` 内部查询走 `execute_route_lexical`（`use_models=false`）且只读打开健康缓存或走内存快照，确保 `LMEMORY_EMBED=1`/`LMEMORY_NEAREST=1` 下绝不建 `.sqlite` 或触发 HuggingFace 模型下载；文本行严守中英文零串语（`tests/test_doctor_lang.py`）。另记：`2146b73` 精简 Python shim 引发的 `tests/test_why.py`（`sdk/lmemory/why.py` 无 `explain`）、`tests/test_mcp_server.py` 3 项旧断言、`tests/test_team_concurrency.py`（`bench/team/load.py` 调用已移除 `team.add_user`）与 `tests/test_intraday_capture.py` 属基线既有漂移，本轮未篡改既有基线文件。
