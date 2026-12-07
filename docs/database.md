# Lmemory 数据库与状态存储文档

## 版本记录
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
4. **并发与事务保证**：SQLite `busy_timeout` 设为 `15000ms` 并附带最多 4 次退避重试；新建连接先只读检查 `PRAGMA journal_mode`（仅非 `wal` 时切换 WAL）并只读校验 `meta.schema == "recall-rust-v6"`（版本匹配时跳过全部建表/索引 DDL 写锁，避免并发 `refresh()` 时触发 `SQLITE_BUSY`）；增量刷新在单事务内对比 `(rel, mtime_ns, size)` 更新所有派生表（hooks 后台延迟嵌入通过 `meta('embed_dirty', '1')` 标记并在确认全量补齐后清除）；嵌入向量采用长度排序小批（`16` 条、单段截断 `480` 字符）+ 每 `64` 段独立事务提交，待嵌入数 `<=256`、`--rebuild` 或 `LMEMORY_EMBED_BUDGET=0` 时全量生成，超大库首次交互刷新默认 `128`（无文件变动且已有向量时跳过）；记忆库写入通过 `${LMEMORY_STATE_DIR}/locks/<vault_hash>.lock` 文件排他锁串行保护。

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

## 3. 状态目录与库内控制文件

- `${LMEMORY_STATE_DIR:-~/.local/state/lmemory}`（本机配置常用 `~/.local/state/krouter`）：
  - `import.json` / `import-claude-mem.json`：会话导入授权、排除根目录与蒸馏进度快照。
  - `queries.jsonl`：查询日志（设置 `LMEMORY_NO_QUERY_LOG=1` 时严禁写入）。
  - `recalled.jsonl` & `recalled/*.json`：提问钩子下意识推送历史与会话内去重游标（设置 `LMEMORY_NO_QUERY_LOG=1`、`LMEMORY_NO_CAPTURE=1` 或 `ZEROGROK_CHILD_RUN=1` 时跳过追加 `recalled.jsonl`）。
  - `host-calls.jsonl` & `cli-circuit.json`：外部模型通道每日配额计数与连续失败熔断状态。
- 记忆库内控制文件与持久化目录：`lmemory-zones.psv`、`lmemory-settings.psv`、`lmemory-kb.txt`、`90 系统文件/canonical_sources.psv`、`90 系统文件/自动化/记忆变更记录.md`、`90 系统文件/自动化/团队变更.jsonl`、`02 经验与方法/防错规则/{通用,项目/<项目名>}/`（独立防错规则页）、`02 经验与方法/技能/`（含 `managed: auto` 对话后自维护 Skill 页）。
- 状态目录与宿主同步清单补充：`guardrails-extract-<vault_hash12>.json` 记录离线防错规则提取游标；`agy-reflect-<hash16>.json` 记录 Antigravity `agy-hook stop` 反思节流状态；`locks/agy-import-<hash16>.lock` 为 Antigravity 后台导入单飞锁；各宿主同步目标目录（受 `LMEMORY_AUTO_SKILL_SYNC` / `LMEMORY_SKILL_SYNC_DIRS` 控制）以 `.lmemory-auto-skills.json` 隔离追踪自动同步的 `lmemory-auto-*` 子目录。
- 模型与嵌入环境变量：
  - `LMEMORY_MODEL_DIR`：本地 ONNX 模型缓存目录（默认 `~/.cache/lmemory/models`），与 `LMEMORY_CACHE_DIR` 隔离存放，支持在隔离评测中复用已缓存的 `multilingual-e5-small`。
  - `LMEMORY_EMBED`：`0`/`false`/`off`/`no` 关闭嵌入并退回纯词法/subword/FTS5 离线模式（单元测试默认关闭）；其余值开启。
  - `LMEMORY_EMBED_BUDGET`：单次刷新嵌入段落数上限（默认 `--rebuild` 或待嵌入 `<=256` 时全量，超大库首次交互刷新默认 `128`；设 `0` 可显式全量），未改动库若已有向量则自动跳过以免阻塞重复查询。
