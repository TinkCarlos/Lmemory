# Lmemory 数据库与状态存储文档

## 版本记录

- `20261216-1812-mote-p0-lightweight` → `2026-12-16 19:21 +08:00` → 已本地实施并定向验证（无表结构变更，沿用 `recall-rust-v6`，严格零外键、无需迁移，未提交/未部署）：落地 Top-N `files(rel)` 主键点查回盘、写入锁序与文件级 CAS 持久化边界 → 影响 `files`/`docs_meta`/`doc_inputs`/`meta` 只读使用与 `${LMEMORY_STATE_DIR}/locks/` → 来源：[20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md](../.talking-us/20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md) → 基线：`827cfe1` + 本机工作区 → 本地定向验证通过（仅本地未发布）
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

来源：[20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md](../.talking-us/20261216-1812-Lmemory-Mote借鉴P0轻量改造开发设计文档.md)（REQ-01 / REQ-03 / REQ-04，未提交/未部署）：

1. **零表变更与零外键**：未修改 `src/index.rs` 与 `recall-rust-v6` 任何表/列/索引，`rg "FOREIGN KEY" src/index.rs` 为 0 命中，不触发存量缓存重建。
2. **新增只读查询路径与执行计划依据**：
   - Top-N 回盘核验仅对最终候选（`<=12` 顺延上限）按 `files.rel` 主键点查 `SELECT mtime_ns, size FROM files WHERE rel = ?1`（命中主键索引 `sqlite_autoindex_files_1`），仅磁盘 `(mtime_ns, size)` 漂移时才读单页重校验并同步刷新 `status`/`tier`/`how`/`title`/`source_url`（guardrail 漂移亦置 `stale_index_detected`），在 MCP `CachedConn` 置 `needs_refresh=true` 延后至下次请求增量刷新（不污染当前只读快照事务）。
   - `doctor --json` 以 `SQLITE_OPEN_READ_ONLY` 只读打开健康缓存库检查 `meta(schema, embed_dirty, vector_profile)`、`PRAGMA quick_check(1)` 与 `docs_meta` 计数，缓存不存在或损坏时走内存 `index::preview_snapshot(v)` + `execute_route_lexical` 且绝不新建 `.sqlite` 文件或下载模型。
   - `why::exclusions` 通过 `LEFT JOIN doc_inputs i ON i.rel = d.rel` 一次统计 `validity_window` 与 `project_context_unknown` 排除计数，零 N+1。
3. **文件锁序与磁盘持久化边界（已本地落地）**：
   - 全局锁严格遵循单向层次，禁止反向重入与在持 `vault_lock` 时调 LLM：`外层作业锁 (nightly-<vault_hash16> / import / auto-skill-sync)` → `vault_lock (<vault_hash16>)` → `内层日志锁 (team-<vault_hash16>)`；`cli_nightly`/`cli_daily_evolution` 在入口顶部（模型探测与健康页写入前）即获取非阻塞 `nightly-<v>`。
   - `atomic_write` 已增加进程内 `AtomicU64` 序号 + `create_new(true)` + `sync_all()` + 父目录 `fsync`；新增 `cas_write_file`（拒写 symlink，macOS `renamex_np(RENAME_SWAP)` / Linux glibc `renameat2(RENAME_EXCHANGE)` 核验被换出旧字节 SHA-256，并发外部改动落盘 `0600` `.recovery` / `.recovery2` 保留且如实返回 `restored: bool`；Windows/不支持 FS 回退持锁二次核对 + `rename`）。
