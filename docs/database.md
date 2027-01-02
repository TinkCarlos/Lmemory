# Lmemory 数据库与状态存储文档

## 版本记录

- `20270102-raw-transcript-search` · 2027-01-02 · 新增 · 已实现并实测上线（二进制 `72c0fb4915e5`） · `recall-rust-v6` 零表改动/零迁移；新增库外独立缓存 `${LMEMORY_CACHE_DIR:-~/.cache/lmemory}/transcripts-v1.sqlite`（4 表含 FTS5，严格零外键）并修复无 `consent` 时 `import.json` 落盘 `exclude_roots` · 来源：`REQ-25` / `REQ-27` 与 [开发设计](../.talking-us/20270102-1731-Lmemory-全Agent原对话检索-开发设计文档.md) · 代码快照：`main` `57b7407`（v2.6.0） · 实测 `7,766` 文件 / `2,974.96 MiB` 全量冷建 `41.05s`、峰值 RSS `186.7 MiB`、落盘 `231 MiB`（`8,372` sources / `6,460` turns，`FOREIGN KEY = 0`）。

- `20261229-v2-native` · 2026-12-29 13:00 +08:00 · 本地候选使用 rusqlite 0.44 和内置 SQLite 3.55.0。保留 FTS5、BM25、现有精确问句索引和表结构，不做业务库迁移，不增加外键。
  - 记忆库对应的 `live/` 目录复用单会话收件文件。`.source` 保存登记与来源身份，`.json` 保存最新事件代号、等待原因和索引确认所需的文件标识、内容摘要与条数。清单按已持久化页面核对索引，人工补录计入可查条数，模型覆盖分母只计合格机采轮次。索引和原件复核后写 `.receipt`，后续结果写 `.reflected`。原件缺失或版本变化时不沿用完成判定。
  - `turn_evidence` 增加可选 `interrupted`。旧摘要没有一致的连续前缀证明时保留原文和回执并标记 `coverage_pending`。已确认摘要关联 `digest_revision`。补提炼合并同一日的最远有效目标，保存轮次、摘要和授权版本，沿用原会话日回执。
  - 全局状态目录的 `model-usage/YYYY-MM-DD.json` 按本地日期和真实提交 ID 保存 provider、关联请求和状态。预占、已收到、未知都计占用，确认未执行才释放。旧 `host-calls.jsonl` 成功记录按提交 ID 去重兼容。不得按超时或换日清除旧未决回执。
  - 旧布尔禁采只禁止读取。明确用户清除以同一份持久标记封禁并登记待办，核对库、渠道、会话、项目、时间和目标内容摘要后清理。单独记录的项目清除授权按 `vault_removals_v1` 中的完整库标识隔离，旧排除名单无删除授权。清除中断后重验暂存文件和索引，再确认完成。
  - `assist/v1/<项目键>/history.json` 复用现有库和项目范围，绑定授权代次。会话用量、压缩代次和提醒去重使用已有扫描状态。原生安装的 `native-install/changes.json` 和同批备份用于恢复，不记录对话内容。

- `20261220-install-recovery` · 沿用本地索引与项目状态目录。`control.json` 新增默认关闭的 `enabled`，`view.json` 的 `runtime_gap` 指向待核对的原文行。`codex-pending.json` 保存本项目至多 64 个待核对的会话标识和路径，不存对话正文。后台每次检查至多 4 个旧会话，未完成或读写失败时保留重试机会。单独日封在调用模型前写 `daily_seal_started_at`，用于防止登录时重复提交。

- `20261220-skill-revision` · 已允许记录的本机项目技能读取和采纳可附带 `skill_version` 与 `source_sha256`。沿用原使用记录，不改表，不给旧记录回填版本或任务结果。旧格式内部默认版本仍供编辑使用，不能作为已验证版本归因。

- `20261220-assist-local` · D07 实施说明。沿用 recall-rust-v6 和同一份主库。仅在状态目录下按库和项目建立 assist/v1 的派生数据，不迁移主库。
  - 本版项目键是规范库摘要前 16 位、斜线和规范项目根 UTF-8 拼接的 SHA-256。取值以本机 assist status 为准。跨库 ID 无效。view.json 仅保存定位引用、任务 ID、阶段、日期、词项摘要和可追溯观察，限 2 MiB。后台全量刷新限近 30 天最多 512 个候选、保留 256 项，增量入口按已发布页更新。被撤销的证据不得继续参与推荐。
  - events-YYYYMM.jsonl 由当前授权来源派生，按事件标识去重。观察反馈没有实测分组凭据时 policy_version 为空。control.json 和不可变 policies 单独保留。pending.json 表明管理操作需对账，后续变更按 last_op 与 revision 判断结果，audit.jsonl 只记操作和版本等元数据。
  - 问答卡和技能维护分别记录 answer_cards-inflight.json、skills-inflight.json。技能游标关联请求编号。同一来源的外部结果未知时不自动重新发起。健康页与报告以本轮编号和时间互相核实，沿用历史格式的读兼容。

- `20261220-1404-proactive` · 2026-12-20 14:04 +08:00 · 本机设计稿《主动协作与自进化方案》 · D07 项目查询与派生状态，仅设计，未实施。
- `20261216-1812-mote-p0-lightweight` → `2026-12-16 19:21 +08:00` → 已本地实施并定向验证（无表结构变更，沿用 `recall-rust-v6`，严格零外键、无需迁移，未提交/未部署）：落地 Top-N `files(rel)` 主键点查回盘、写入锁序与文件级 CAS 持久化边界 → 影响 `files`/`docs_meta`/`doc_inputs`/`meta` 只读使用与 `${LMEMORY_STATE_DIR}/locks/` → 来源：本机设计稿《20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md》 → 基线：`827cfe1` + 本机工作区 → 本地定向验证通过（仅本地未发布）
- `20261215-immediate-rules` · 无需迁移。guardrail 的 when 记录日常问法；memory_facts 与 docs_meta 检查项目身份和状态，复核原页。经验卡为独立 provisional 建议，适用于字段只从通用内容取词；不进入事实召回。
- `20261214-skill-scope` · 技能沿用 Markdown 存储和版本字段，无需迁移索引或移动项目文件。仅本地。
- `20261213-recall-phase5-f` → `2026-12-13 19:31 +08:00` → 用户续办第五阶段并暂停跨语言专项。核对只读 v6 候选、会话状态和隔离快照。 工作区 `f90cfab14d0b`，见 REG-35，仅本地。
- `20261213-recall-phase5-e` → `2026-12-13 18:58 +08:00` → 用户要求续办第五阶段，仅进程内的短历史与 v6 只读复核。工作区 `f90cfab14d0b`，见 REG-34，未发布。
- `20261213-recall-phase5-d` → `2026-12-13 18:01 +08:00` → 用户要求续办第五阶段，复用原前缀索引，长问仅在查询侧补算。工作区 `f90cfab14d0b`，见 REG-33，未发布。
- `20261213-recall-phase5-c` → `2026-12-13 17:04 +08:00` → 用户要求续测协议与另一批问题，会话历史、短路径表、只读跨度与资源限制。工作区 `f90cfab14d0b`，见 REG-32，仅本地。
- `20261213-recall-phase5-b` → `2026-12-13 16:38 +08:00` → 用户续办，复用 turns_fts，v6 无变动。基于 `f90cfab14d0b` 本地工作区，见 REG-31，未部署。
- `20261213-recall-phase5` → `2026-12-13 14:50 +08:00` → 按用户第五阶段要求，本地查询和分词缓存；v6 不变。基于 `f90cfab14d0b` 本地工作区，验收见 REG-30；未部署。
- `20261213-recall-phase4` → `2026-12-13 14:06 +08:00` → 用户要求独立跨语盲测，基于 `f90cfab14d0b` 本地工作区。沿用 v6；同一 embeddings 表内新增独立 question 类型。 见 REG-29，未部署。
- `20261213-recall-phase3` → `2026-12-13 13:12 +08:00` → 本轮用户要求四项 ≥95%，基于 `f90cfab14d0b` 工作区。v6 沿用现有表；增加 lead 类型、模型完成标记及连接级向量热表。 本地验收见 REG-28，未部署。
- `20261213-recall-phase2` → `2026-12-13 12:19 +08:00` → 用户要求继续第二阶段，本地 `f90cfab14d0b` 工作区。v6 兼容增加本地答复窗口与窗口构建标记。 见 REG-27，未部署。
- `20261213-recall-phase1` → `2026-12-13 11:40 +08:00` → 用户确认的检索审查第一阶段，基于 `f90cfab14d0b` 本地工作区；沿用 recall-rust-v6，不改表、不迁移。对旧问段在召回时剥离已识别的宿主包装；已丢失的答复只能从原转录恢复，升级不会自动回填。 定向验证见 REG-26，未发布。
- `v2.3.2-dev / 20261207-auto-skill-lifecycle` → `2026-12-07 14:15 +08:00` → 对齐当前索引 Schema `recall-rust-v6` 与自动 Skill 持久化契约：`02 经验与方法/技能/` 新增 `managed: auto`、`slug: lmemory-auto-*`、`scope`、`version`、`updated_at`、`verify_cmd`、`source: lmemory-auto-skill` 字段，宿主同步目标目录通过 `.lmemory-auto-skills.json` 清单隔离托管 `lmemory-auto-*` 与聚合 `lmemory-auto-global-guardrails`；状态目录新增 `agy-reflect-<hash>.json` 节流状态与 `agy-import-*.lock` 单飞锁，增量刷新记录 `meta('embed_dirty')` → `src/extract.rs` / `src/ops.rs` / `src/import.rs` / `src/capture.rs` → 基于本仓库
- `v2.3.0-dev / 20261206-10x-halving` → `2026-12-06 19:50 +08:00` → 索引 Schema 升级为 `recall-rust-v5`（严格零外键）：新增原子段落表 `passages`、`passages_fts`（Unicode 词法 + 多语种 subword 字符 n-gram）、`embeddings`（`MultilingualE5Small` int8 量化向量，支持长度排序分批、64 段事务增量提交与 `LMEMORY_EMBED_BUDGET` 交互预算）及 `doc_terms`（docfreq 快速重建） → `src/index.rs` / `src/embed.rs` / `src/tokenize.rs` → 基于本仓库
- `v2.2.7-dev / 20261206-guardrails` → `2026-12-06 14:35 +08:00` → 索引 Schema 升级为 `recall-rust-v4`（零外键）：`docs_meta` 新增 `scope`，`memory_facts` 新增 `scope`、`fact_kind`、`occurrences` 与索引 `idx_facts_guardrail`；防错规则独立持久化于 `02 经验与方法/防错规则/{通用,项目/<proj>}/`（英文 `02 Methods/Guardrails/{Global,Projects/<proj>}/`）并按 `(fact_kind, scope, project_root)` 隔离冲突取代 → `src/index.rs` / `src/markdown.rs` / `src/ops.rs` → 基于本仓库
- `2.2.5 工作区 / 20261202-retrieval` → 2026-12-02 19:10 +08:00 → 核对完整原文、索引和评测隔离区的归属。 本地工作区验证记录见 `.closed-loop/tasks/20261202-retrieval/`。
- `v2.2.2-rust / 20261202-recall-4-tweaks-retest13` → `2026-12-02 09:45 +08:00` → 补充 `docs_meta.date` 与显式日期查询（`YYYY-MM-DD` / `M月D日` / `M月初中底`）对齐加分及 `edges(kind='supersedes')` 按显式历史日期软化降权说明（无表结构变更，仍无外键） → `src/recall.rs` / `src/associate.rs` → 基于本仓库
- `v2.2.1-rust / 20261201-cross-tool-eval-fixes` → `2026-12-01 20:25 +08:00` → 对齐 `recall-rust-v3` 索引文件命名、只读 schema 快路与按需 WAL 并发连接策略 → `src/index.rs` 与状态文件门禁 → 用户确认修复并发 `Failed to open recall index` 与评测防污染问题 → 基于本仓库
- `v2.2.0-rust / 20261201-rust-rewrite-100pct` → `2026-12-01 10:36 +08:00` → 新增基线与纯 Rust 多粒度检索索引设计 → SQLite 可重建检索缓存库与状态目录 JSON/JSONL/PSV 文件规范 → 用户确认全量纯 Rust 重写、重新设计检索算法与本地无脱敏规则 → 基于本仓库与用户记忆库 → 待实施与定向验收

---

## 1. 存储原则与硬约束

1. **Markdown 唯一真相源**：用户记忆库（如 `~/Documents/第二大脑`）内的 `.md` 与 `.psv` 文件为唯一持久化权威源；SQLite 索引库位于记忆库外部 `${LMEMORY_CACHE_DIR:-~/.cache/lmemory}/`，随时可删除并从 Markdown 毫秒级全量重建。
2. **禁止外键约束**：所有 SQLite 表严禁使用 `FOREIGN KEY` 约束；表间关联（如 `rid`、`rel`、`supersedes_id`）均使用普通整型/文本关联字段，在 Rust 索引事务内按确定性顺序增删更新以保证一致性。
3. **本地明文存储（无脱敏默认策略）**：根据用户确认的产品规则，本地记忆库导入、索引与读取默认**不执行 `<redacted>` 掩码替换、不做机密页整页禁言屏蔽**，完整保留并展示本地原始信息（仅在显式设置 `LMEMORY_REDACT=1` 时启用脱敏兼容层）。
4. **并发与事务保证**：SQLite `busy_timeout` 设为 `15000ms` 并附带最多 4 次退避重试；新建连接先只读检查 `PRAGMA journal_mode`（仅非 `wal` 时切换 WAL）并只读校验 `meta.schema == "recall-rust-v6"`（版本匹配时只在旧库缺少反查索引时补建一次 `idx_names_rel ON names(rel)`，其余连接跳过 DDL 写锁，避免并发 `refresh()` 时触发 `SQLITE_BUSY`）；增量刷新在单事务内对比 `(rel, mtime_ns, size)` 更新所有派生表（hooks 后台延迟嵌入通过 `meta('embed_dirty', '1')` 标记并在确认全量补齐后清除）；嵌入向量采用长度排序小批（`16` 条、单段截断 `480` 字符）+ 每 `64` 段独立事务提交，待嵌入数 `<=256`、`--rebuild` 或 `LMEMORY_EMBED_BUDGET=0` 时全量生成，超大库首次交互刷新默认 `128`（无文件变动且已有向量时跳过）；记忆库写入通过 `${LMEMORY_STATE_DIR}/locks/<vault_hash>.lock` 文件排他锁串行保护。

---

## 2. SQLite 检索索引库表结构（`recall-<hash>.sqlite`，`SCHEMA_VERSION = "recall-rust-v6"`）

| 表名 | 类型 | 主要字段与含义 | 用途与一致性规则 |
|---|---|---|---|
| `meta` | 普通表 | `k TEXT PRIMARY KEY, v TEXT` | 记录 `schema`、`map_sha`、`built_at`、`cocite_sig`；版本不一致时自动重建 |
| `files` | 普通表 | `rel TEXT PRIMARY KEY, mtime_ns INTEGER, size INTEGER, rid INTEGER` | 跟踪每个 `.md` 文件的修改时间与大小，驱动增量索引；删除文件时同步清理同 `rid`/`rel` 关联行 |
| `docs_meta` | 普通表 | `rid INTEGER PRIMARY KEY, rel TEXT UNIQUE, canon_rel TEXT, tier TEXT, status TEXT, doc_type TEXT, scope TEXT, date TEXT, project TEXT, project_root TEXT, session_id TEXT, title_raw TEXT, how TEXT, name_norm TEXT, kb_kind TEXT, kb_signals TEXT, source_url TEXT, is_undistilled INTEGER` | 文档元数据主表，避免每次查询回读磁盘 frontmatter；`scope` 标记 `global`/`project` |
| `docs_fts` | FTS5 虚表 | `title, triggers, body, tokenize='unicode61'`（`rowid = rid`） | 整页标题、触发词/别名与正文的混合词项 + 拉丁词 + 标识符全文索引 |
| `turns` | 普通表 | `turn_id INTEGER PRIMARY KEY, rid INTEGER, turn_idx INTEGER, day TEXT, hm TEXT, project TEXT, ask_raw TEXT, ans_raw TEXT, ask_norm TEXT, ask_line INTEGER, ans_line INTEGER, is_refusal INTEGER, is_digest INTEGER` | **问答轮次表**：将 `session-excerpt` 每轮 `(问, 答)` 拆为独立可检索单元，彻底解决多轮长会话 BM25 稀释与跨轮回答错配 |
| `turns_fts` | FTS5 虚表 | `ask_toks, ans_toks, tokenize='unicode61'`（`rowid = turn_id`） | **轮次级全文索引**：对提问文本高权重打分、回答文本辅助打分，支撑毫秒级精准轮次定位 |
| `passages` | 普通表 | `passage_id INTEGER PRIMARY KEY, rid INTEGER, unit_kind TEXT, turn_idx INTEGER, line_start INTEGER, line_end INTEGER, heading TEXT, text_raw TEXT, text_norm TEXT, is_refusal INTEGER, day TEXT, project TEXT` | **原子段落表**：将非对话页按标题/段落块、会话摘录按轮次切分为独立原子语义单元，索引 `idx_passages_rid` 加速按文档增量清理 |
| `passages_fts` | FTS5 虚表 | `heading, body, subwords, tokenize='unicode61'`（`rowid = passage_id`） | **原子段落双通道 FTS5 索引**：同时索引精确词元与多语种 subword（日/韩/德/拉丁复合词字符 n-gram），消除跨语系形态变形漏召回 |
| `embeddings` | 普通表 | `unit_kind TEXT, unit_id INTEGER, rid INTEGER, model TEXT, content_hash TEXT, dim INTEGER, vec BLOB, PRIMARY KEY(unit_kind, unit_id)` | **int8 量化语义向量表**：存储 L2 归一化后的 signed-int8 向量（每维 1 字节，`MultilingualE5Small` 384 维约 384B/段），按 `content_hash` + `model` 增量重算，索引 `idx_emb_rid` 随文档清理（无外键） |
| `doc_terms` | 普通表 | `rid INTEGER, term TEXT, in_title INTEGER, PRIMARY KEY(rid, term) WITHOUT ROWID` | 记录每个文档的规范词项归属与标题标记，驱动增量维护 `term_stats`（索引 `idx_doc_terms_term`） |
| `term_stats` | 普通表 | `term TEXT PRIMARY KEY, df INTEGER` | 全库词项文档频率统计，用于区分高信息量锚点词与通用停用词、执行库外拒答门控 |
| `memory_facts` | 普通表 | `fact_id INTEGER PRIMARY KEY AUTOINCREMENT, project_root TEXT, entity TEXT, slot TEXT, value TEXT, old_value TEXT, supersedes_id INTEGER, status TEXT, confidence TEXT, day TEXT, hm TEXT, rel TEXT, line_no INTEGER, scope TEXT, fact_kind TEXT, occurrences INTEGER, aliases TEXT` | 结构化槽位状态与防错规则索引表，按 `(fact_kind, scope, project_root)` 隔离并维护取代链，支撑 `SessionStart` 注入与防跨项目串扰 |
| `edges` | 普通表 | `rel TEXT, kind TEXT, key TEXT`（索引 `(rel)`、`(kind, key)`） | 维护 `supersedes`、`link`、`session`、`day` 关联图边 |
| `names` | 普通表 | `key TEXT, rel TEXT`（索引 `(key)`） | 页面名称与归一化键映射，用于解析 `[[wikilink]]` |
| `cocite` | 普通表 | `a TEXT, b TEXT, w REAL, PRIMARY KEY(a, b)` | 历史高置信共现强化权重 |
| `origin` | 普通表 | `rel TEXT PRIMARY KEY, dir TEXT, score REAL, why TEXT, hard TEXT` | 记录页面来源信号、判定分数与知识库判定来源 |

---

长回答按原轮次及整段正文入库，短回执可按来源行号回读。库外隔离目录 `.lmemory-evaluations/<库名>` 保存经宿主元数据确认的评测摘录。索引正常刷新时清除已移出库的页面及其派生索引。

在原 `turn` 之外，`passages.unit_kind=answer` 记录长问答的答复窗口（最多 408 字符，重叠 48；标题取清洗后的问题前 64 字符）。`rid + turn_idx` 关联原轮，多个窗口可能共享行号。只对有效、非拒答、正文非空且合并过长的会话轮次派生；窗口命中按轮聚合，不能把重叠算成多个独立来源。

`meta.answer_windows_v1` 与窗口、FTS、父轮在同一写事务提交；已有 v6 缓存首次刷新从已索引轮次补齐，后续刷新按新写入的 turn_id 范围派生。写锁内重新检查索引和磁盘的修改时间、字节数，跳过已写入的相同版及源文件已变化的陈旧解析，只统计实际写入。未完成本地向量时沿用 `embed_dirty` 和嵌入预算；新增窗口不通过远程嵌入发送。降级旧程序时使用独立的旧版缓存或从原文重建，勿让多版共写同一缓存。

三期只在本地量化配置下增加 `embeddings.unit_kind='lead'`，其 `unit_id` 对应 turns.turn_id；原有 `passage` 对应 passages.passage_id。正文先取预算；不向远程嵌入发送额外答复通道。量化模型的批次会影响结果，两个通道分别按输入长度组批。编辑单页时，在同一事务内按页内输入字节和类型复用仍有效的向量，不能只依赖重新分配的数字 ID。向量更新提交时使 `meta.vector_profile` 失效，完成后再登记；远程与本地按来源类型隔离，并对远程地址取摘要以区分同名模型。

MCP 单连接在同一读事务中刷新并使用 `temp.hot_vectors`，由 SQLite data_version 与 total_changes 检测外部和本连接变动。64 MiB 为估计向量载荷上限，不是进程内存上限；超出则回到普通查询。临时表不写回 Markdown。缓存目录不可供新旧版或多个模型交替共写。

四期仅在明确启用本地问句编码器时给 session-excerpt 中的有效、有回答、非摘要、非知识库的用户轮次派生问句向量（去掉现有传输包装，最多 192 字符、96 模型 token）。`unit_kind='question'`，`unit_id=turn_id`，768 维量化向量，和 lead、passage 按类型隔离。问句与原通道独立组批，原通道先用增量预算。页面更新时，问题文本未变的有效问句向量可复用，不要求答复开头也相同。配置指纹含问句模型；问句只用本地权重，远程嵌入路径不传问句向量请求。初次补齐受预算约束，测试用独立缓存和全额预算。

五期沿用 v6，无迁移。Unix 常驻 MCP 连接尝试将 SQLite `mmap_size` 设为 512 MiB（映射上限，不是预分配）。本地单问推理以通道和输入摘要缓存至多 256 条向量，索引批处理与远程调用不使用它。分词集合按输入内容摘要、分词方式重用，不按文件名或行号取旧词；单项估算超过 1 MiB 或线程内合计将超过 96 MiB 时不再插入。仅进程内缓存，不写库。排名、权限、纠正关系和引文每次重新判定。切换权重需重启进程并使用匹配的索引。

五期续测：对尚未提炼的会话判断“只问未答”时，按 `turns.turn_id = turns_fts.rowid` 读取现有 `ask_toks`、`ans_toks`。前者移除索引时添加的项目词前缀，避免把项目名当成原问；词流缺失则按原文分词。只读复用，不新增表、列或索引，不要求数据迁移。提示中并列页面按路径稳定排序。

LD1 不改 v6、无需重建索引。服务端只在本地 stdio 会话保留最近 1024 个可复用行的摘要；客户端同序保存 32–8192 UTF-8 字节的行（包含命中行），以及首次调用时与 RPC 同步启动目录扫描建立的短键到 Markdown 相对路径映射。冲突键不可用，退回明文。跨度解析仅在根目录内、常规 .md 文件且不超过 1 MiB 时使用；开启脱敏时服务端不生成原文跨度。字典、路径表和编号映射均不写入记忆库。连接、库或信任边界变化时更换会话。不把本地路径索引扫描、原文读取或第二推理会话当作零成本。

REG-33：不改 v6 索引结构和入库算法。以实际查询的摘要区分 intent 与原始单问向量，使用同一有界进程缓存。长问多窗只补算查询，不重建存量 192 字符 / 96 模型 token 的前缀问句索引。同问合组沿用 turns 与 docs_meta 的状态、作用域及原文。前问摘要不写表；必要时以相同 rid 和前一 turn_idx 只读复核项目、前问与有效答复。模型侧视图不修改原文、引用映射或 LD1 字典。

REG-34 复用 v6。客户端会话仅保留当前会话键、项目、最近三个用户问题的 SHA-256 摘要、可用日期和最近一次展开所需元数据，不在会话连续性状态中保存命中页和回答。LD1 传输字典独立，不能提供检索提示。服务端请求内按 `rid` 和递减 `turn_idx` 核对相邻先前提问；日期比对 `docs_meta.date`，项目按实际名称或根目录核实。候选缺失、拒答、时间不符、跨项目和并列歧义均不强制连线。无增表、回填或新索引。

REG-35 不改表。当前主题仅在 DeltaSession 中保存上一明确主体的单向指纹集合，语义连续时与最多三条问句摘要分开管理；不持久化、不传给引擎。语义近邻只在原分数门槛内消歧，逐字候选走 `idx_turns_ask_norm`；超过 32 条不裁断选胜。针对历史摘要不另建答案、会话 ID 倒排索引。942 回归复用 2841 页旧快照；另在隔离副本本地导入 233 个未用会话，新增 240 页，原页无变化。增量索引同步至无 embed_dirty；确认 3454 条问句向量，不回填正式库。

## 3. 状态目录与库内控制文件

- `${LMEMORY_STATE_DIR:-~/.local/state/lmemory}`（本机配置常用 `~/.local/state/krouter`）：
  - `import.json` / `import-claude-mem.json`：会话导入授权、排除根目录与蒸馏进度快照。
  - `queries.jsonl`：查询日志（设置 `LMEMORY_NO_QUERY_LOG=1` 时严禁写入）。
  - `recalled.jsonl` & `recalled/*.json`：提问钩子下意识推送历史与会话内去重游标（设置 `LMEMORY_NO_QUERY_LOG=1`、`LMEMORY_NO_CAPTURE=1` 或 `ZEROGROK_CHILD_RUN=1` 时跳过追加 `recalled.jsonl`）。
  - `host-calls.jsonl` & `cli-circuit.json`：外部模型通道每日配额计数与连续失败熔断状态。
- 记忆库内控制文件与持久化目录：`lmemory-zones.psv`、`lmemory-settings.psv`、`lmemory-kb.txt`、`90 系统文件/canonical_sources.psv`、`90 系统文件/自动化/记忆变更记录.md`、`90 系统文件/自动化/团队变更.jsonl`、`02 经验与方法/防错规则/{通用,项目/<项目名>}/`（独立防错规则页）、`02 经验与方法/技能/`（含 `managed: auto` 对话后自维护 Skill 页）。
- 项目自动技能按非空 `project_root` 精确匹配。没有根目录的历史项目技能留在库里，可用 `skills show <id>` 查看。全局宿主只收到流程正文，来源和更新历史留在原页。
- 状态目录与宿主同步清单补充：`guardrails-extract-<vault_hash12>.json` 记录离线防错规则提取游标；`agy-reflect-<hash16>.json` 记录 Antigravity `agy-hook stop` 反思节流状态；`locks/agy-import-<hash16>.lock` 为 Antigravity 后台导入单飞锁；各宿主同步目标目录（受 `LMEMORY_AUTO_SKILL_SYNC` / `LMEMORY_SKILL_SYNC_DIRS` 控制）以 `.lmemory-auto-skills.json` 隔离追踪自动同步的 `lmemory-auto-*` 子目录。
- 模型与嵌入环境变量：
  - `LMEMORY_MODEL_DIR`：本地 ONNX 模型缓存目录（默认 `~/.cache/lmemory/models`），与 `LMEMORY_CACHE_DIR` 隔离存放，支持在隔离评测中复用已缓存的 `multilingual-e5-small`。
  - `LMEMORY_EMBED`：`0`/`false`/`off`/`no` 关闭嵌入并退回纯词法/subword/FTS5 离线模式（单元测试默认关闭）；其余值开启。
  - `LMEMORY_EMBED_BUDGET`：单次刷新嵌入段落数上限（默认 `--rebuild` 或待嵌入 `<=256` 时全量，超大库首次交互刷新默认 `128`；设 `0` 可显式全量），未改动库若已有向量则自动跳过以免阻塞重复查询。

---

## 4. Mote P0 轻量改造存储与持久化边界（`20261216-1812-mote-p0-lightweight`，已本地实现，无 Schema 迁移）

来源：本机设计稿《20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md》（REQ-01 / REQ-03 / REQ-04，未提交/未部署）：

1. **零表变更与零外键**：未修改 `src/index.rs` 与 `recall-rust-v6` 任何表/列/索引，`rg "FOREIGN KEY" src/index.rs` 为 0 命中，不触发存量缓存重建。
2. **新增只读查询路径与执行计划依据**：
   - Top-N 回盘核验仅对最终候选（`<=12` 顺延上限）按 `files.rel` 主键点查 `SELECT mtime_ns, size FROM files WHERE rel = ?1`（命中主键索引 `sqlite_autoindex_files_1`），仅磁盘 `(mtime_ns, size)` 漂移时才读单页重校验并同步刷新 `status`/`tier`/`how`/`title`/`source_url`（guardrail 漂移亦置 `stale_index_detected`），在 MCP `CachedConn` 置 `needs_refresh=true` 延后至下次请求增量刷新（不污染当前只读快照事务）。
   - `doctor --json` 以 `SQLITE_OPEN_READ_ONLY` 只读打开健康缓存库检查 `meta(schema, embed_dirty, vector_profile)`、`PRAGMA quick_check(1)` 与 `docs_meta` 计数，缓存不存在或损坏时走内存 `index::preview_snapshot(v)` + `execute_route_lexical` 且绝不新建 `.sqlite` 文件或下载模型。
   - `why::exclusions` 通过 `LEFT JOIN doc_inputs i ON i.rel = d.rel` 一次统计 `validity_window` 与 `project_context_unknown` 排除计数，零 N+1。
3. **文件锁序与磁盘持久化边界（已本地落地）**：
   - 全局锁严格遵循单向层次，禁止反向重入与在持 `vault_lock` 时调 LLM：`外层作业锁 (nightly-<vault_hash16> / import / auto-skill-sync)` → `vault_lock (<vault_hash16>)` → `内层日志锁 (team-<vault_hash16>)`；`cli_nightly`/`cli_daily_evolution` 在入口顶部（模型探测与健康页写入前）即获取非阻塞 `nightly-<v>`。
   - `atomic_write` 已增加进程内 `AtomicU64` 序号 + `create_new(true)` + `sync_all()` + 父目录 `fsync`；新增 `cas_write_file`（拒写 symlink，macOS `renamex_np(RENAME_SWAP)` / Linux glibc `renameat2(RENAME_EXCHANGE)` 核验被换出旧字节 SHA-256，并发外部改动落盘 `0600` `.recovery` / `.recovery2` 保留且如实返回 `restored: bool`；Windows/不支持 FS 回退持锁二次核对 + `rename`）。

---

## D07 项目查询与派生状态

**20261220-1404-proactive · 2026-12-20 14:04 +08:00 · 待实施**。对应 REQ-07 至 REQ-14。现状读自 `src/index.rs:37-53,208-217`、`src/markdown.rs:493-500`、`src/config.rs:94-110` 及本机缓存。保持 `recall-rust-v6`，不增表、不建外键、不做全库回填。

### C. 现库约束与查询计划

2026-12-20，系统 SQLite 3.54.0，以 `sqlite3 -readonly`、`query_only` 和读事务核对真实派生索引。`docs_meta` 4,055 行，`memory_facts` 3,681 行来自 1,096 页。以下取自 `sqlite_master`，仅列参与本轮查询的两表。SQLite 以此取代 SHOW CREATE TABLE。

~~~sql
CREATE TABLE docs_meta (
 rid INTEGER PRIMARY KEY, rel TEXT NOT NULL UNIQUE, canon_rel TEXT NOT NULL,
 tier TEXT NOT NULL, status TEXT NOT NULL, doc_type TEXT NOT NULL, scope TEXT NOT NULL,
 date TEXT NOT NULL, project TEXT NOT NULL, project_root TEXT NOT NULL, session_id TEXT NOT NULL,
 title_raw TEXT NOT NULL, how TEXT NOT NULL, name_norm TEXT NOT NULL,
 kb_kind TEXT NOT NULL, kb_signals TEXT NOT NULL, source_url TEXT NOT NULL, is_undistilled INTEGER NOT NULL
);
CREATE TABLE memory_facts (
 fact_id INTEGER PRIMARY KEY AUTOINCREMENT, project_root TEXT NOT NULL, entity TEXT NOT NULL,
 slot TEXT NOT NULL, value TEXT NOT NULL, old_value TEXT NOT NULL,
 supersedes_id INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, confidence TEXT NOT NULL,
 day TEXT NOT NULL, hm TEXT NOT NULL, rel TEXT NOT NULL, line_no INTEGER NOT NULL,
 scope TEXT NOT NULL DEFAULT 'project', fact_kind TEXT NOT NULL DEFAULT 'fact',
 occurrences INTEGER NOT NULL DEFAULT 1, aliases TEXT NOT NULL DEFAULT ''
);
CREATE INDEX idx_facts_proj ON memory_facts(project_root, status, day DESC);
CREATE INDEX idx_facts_guardrail ON memory_facts(fact_kind, scope, project_root, status);
~~~

`rel` 在 docs_meta 唯一，在 memory_facts 不唯一。`fact_id` 仅用于当前索引内确定顺序，不能跨重建引用。业务去重按规范库、项目根、来源页、行号和原文版本，继承会话另按源任务去重。正常增量刷新后重算受影响的派生项。

~~~sql
SELECT f.rel,f.entity,f.project_root,f.value,f.line_no,d.date,d.title_raw
FROM memory_facts f JOIN docs_meta d ON d.rel=f.rel
WHERE f.fact_kind='guardrail' AND f.scope='project'
  AND f.project_root IN (?1,'') AND f.status='active'
  AND d.status='active' AND d.doc_type='guardrail' AND d.scope='project';
~~~

| EXPLAIN QUERY PLAN 实查 | 访问路径 | 限制与方案 |
|---|---|---|
| 原 `src/recall.rs:1366` | `SEARCH f USING INDEX idx_facts_guardrail (fact_kind=? AND scope=?)`，按 rel 查 d 的唯一索引，`USE TEMP B-TREE FOR ORDER BY` | 当前符合连接条件 527 条。范围过滤在 Rust 中，不能把 527 当作实际读盘数 |
| 上述建议 SQL | `SEARCH f USING INDEX idx_facts_guardrail (fact_kind=? AND scope=? AND project_root=? AND status=?)`，`SEARCH d USING INDEX sqlite_autoindex_docs_meta_1 (rel=?)` | 57 条同根、70 条无根，后者中 3 条项目名相同。无根数据仍经 matches_rule 和文件验证。仅对通过的结果按原 slot 长度、日期、fact_id 降序排序，空根不能获得新增个人推断 |
| 现有近期事实 `src/capture.rs:129` | `SEARCH memory_facts USING INDEX idx_facts_proj (project_root=? AND status=?)`，有临时排序 | 现有优先级不能随意删除。候选视图在后台按项目构建，热路径不得重跑全库 |
| 候选分页 `day>=?2 ORDER BY day DESC LIMIT ?3` | 同一索引可带 `day>?`，无临时排序 | 不能直接替换原查询。日期缺失、同日多条和纠正优先需要独立处理，未证明等价前保留现有生成逻辑 |

计划来自系统 SQLite，仍需用 Rust 自带 SQLite 重测。上述根路径筛选只适用能保证路径比较等价的平台。Windows 大小写、旧路径别名与无根项目名场景若不能等价，继续走原分支。别名、状态、原页类型、有效期、密钥与软链检查保留，禁止提前 LIMIT 导致有效规则消失。性能验证要分列 SQL 行数、实际回盘页数、解析次数和锁等待。

### 拟议的本地状态

放在 `vault_state_dir(vault)/assist/v1/<project_key>/`。沿用规范路径与库隔离，项目键来自已核对根目录的摘要，摘要只用于分区，不能代替访问校验。目录仅限当前用户，拒绝软链与路径逃逸。控制记录和可重建缓存分开存放，不写入可检索 Markdown，不进入知识库或宿主同步。

| 记录 | 字段及中文含义 | 更新与保留 |
|---|---|---|
| `view.json` | `revision` 视图代次、`source_refs` 来源页/行/版本、`task_id` 任务、`stage` 阶段、`checked_at` 核验时间、`candidate_id` 建议、`support/contra` 支持与反例引用 | 每项目一个派生视图，仅保存引用及必要元数据。源页撤销、删除、排除或版本不符立刻拒用，下一轮重建。无可靠身份不归并 |
| `events-YYYYMM.jsonl` | `event_id` 去重键、`task_id`、`turn_id`、`subject_id`、`subject_version`、`kind`、`observed_at`、`evidence_ref`、`policy_version`、`result`。证据缺失为 unknown | 仅允许的导入路径产生学习事件。按原始任务、源轮次、事项版本、事件种类和证据版本算键，重放只计一次。建议原始学习事件保留 30 天，过期删除或源撤销时重算，禁记原问原答 |
| `control.json` | `revision`、`active_version` 当前策略、`previous_version` 旧版、`dismissed` 明确停用的逻辑建议 ID、`last_op` 最近一次管理请求与结果 | 明确停用跨重建生效，以项目、任务场景与建议逻辑身份匹配，文案变更不恢复。不可读取时停止派生建议。用户明确要求遗忘时清理相关引用及内容，只在获准范围保留最小排除标记 |
| `policies/<version>.json` | `parent` 父版、`change` 白名单参数差异、`evaluation_ref` 评估凭据、`approved_scope` 允许范围 | 不可原地改写。不含可执行脚本。先写新版本再原子替换控制指针，保留上版，切换失败沿用旧版 |

**身份与重试。** 任务 ID 取有可信来源的任务标识。无该标识时使用项目、宿主、原始会话和开始轮次的本地稳定键。跨宿主只有同一原任务或明确的续接关系才合并，不能单凭关键词。来源撤销需通过反向引用同步失效，旧快照失效检查优先于读取。因重新索引变化的行号不得复用旧引用。

写入沿用 `auto-skill-sync/导入/夜间作业锁 → vault_lock → 内层日志锁`。同级作业锁不嵌套。模型请求、回放、生成快照在锁外，锁内重查许可和来源版本、去重、短写与原子替换。提议事件只在后台写。新增控制操作以期望 revision 比较后写入，先持久化脱敏意图，再写控制状态，最后补终态。意图失败不切换。终态失败重查 last_op，在未对账前阻止后续切换，禁止盲重试。坏尾行隔离并报告，不推进对应游标。迁移是首次按需生成独立目录，旧二进制忽略，回滚保留用户停用记录。

---

## 库外原对话索引存储：`transcripts-v1.sqlite`（`20270102-raw-transcript-search`）

**2027-01-02 · 已实现并实测验收**。现有 `recall-rust-v6` 17 张表**零改动、零迁移**；原对话索引独立存放于 `${LMEMORY_CACHE_DIR:-~/.cache/lmemory}/transcripts-v1.sqlite`（WAL、`busy_timeout=15000`，严格零 `FOREIGN KEY`，可随时删除重建）：

| 表名 | 键与索引 | 用途与一致性规则 |
|---|---|---|
| `meta` | `k PK` | 存 `schema='transcripts-v1'`、`opencode_max_updated`（毫秒水位）、`exclude_sig`、`last_scan_at`（3s 防抖）、`sync_incomplete` |
| `sources` | `source_id PK`、`source_key UNIQUE`；索引 `(project_root, agent)` / `(agent, session_id)` / `(path)` / `(blocked)` | 7 端源文件或 OpenCode 会话（`opencode:<session_id>`）；`blocked=1` 表示命中 `#不记`/退采/`exclude_roots`/评测目录并已清空正文 |
| `raw_turns` | `turn_id PK`、`UNIQUE(source_id, turn_idx)`；索引 `(source_id)` / `(project_root, day DESC)` / `(ask_norm)` | 剥离包装后的提问、助手回答（无思维链）与关键工具动作摘要（无冗长输出） |
| `raw_turns_fts` | FTS5 虚表（`unicode61`，`rowid = raw_turns.turn_id`） | 索引 `ask_toks, ans_toks, actions_toks, subwords`，复用 `src/tokenize.rs` |

- **增量与并发**：OpenCode 比对 `.db` 与 `.db-wal` 联合 `(mtime_ns, size)` 后仅拉取 `time_updated >= watermark` 变更会话（v1 `session` 先查 `PRAGMA table_info(session)` 确认存在 `time_updated`，否则回退 `MAX(m.time_created)` 或全量扫描）；批量同步每 `16–32` 文件短事务提交，流式单行上限 `4 MiB`；独立文件锁 `${LMEMORY_STATE_DIR}/locks/transcripts-sync.lock` 严禁与 `vault_lock`/`import.lock`/`capture-policy` 嵌套持有。
- **隐私即时清零**：每次查询前比对 `exclude_sig`（`exclude_roots` + 退采集合摘要），变化即单事务删除匹配 `raw_turns_fts` 与 `raw_turns` 并置 `sources.blocked=1`；`exclude_roots` 非空时 `cwd.is_empty()` 保守排除；`read_import_state()` 返回 `Err` 时原对话检索 fail-closed。已修复 `src/import.rs` 与 `src/import/privacy.rs`（`ImportState::is_exclusion_only()` 与无 `consent` 仅传 `--exclude-root` 的 `exclusions_only` 提前返回，零未授权扫描/写库），区分排除专用记录（`!consent && at.is_empty()`）与真实撤回（`!consent && !at.is_empty()`），使无 `consent` 时 `--exclude-root` 亦可持久化且不隐藏旧摘录、不拦纠正候选、不误伤单次 `--distill` 与 `--if-not-revoked`。
