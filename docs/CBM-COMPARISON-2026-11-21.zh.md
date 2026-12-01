# Codebase Memory MCP、CodeGraph 与 Lmemory 实测对比

2026-11-21 · 本机 Apple M5 · 同一份已提交的 KRouter 源码及公开记忆题集

## 结论

**长期记忆继续用 Lmemory，日常查代码继续用现有 CodeGraph。CBM 可作为跨仓库、部署拓扑和变更影响分析的候选。** 同一份 KRouter 快照里，两个代码图都找到 **10/12** 条已知调用边，也漏掉相同的两条。CBM 目前可见的优势是可查询的关系类型、文档与部署节点、索引覆盖回执和跨项目拓扑，这一轮没有证明它能让日常代码问答更准确。Lmemory 在长期记忆题上的主要优势是会对证据不足返回 `none`，并且较少把旧决定当作当前决定。

## 版本与输入

- CBM 正式版 **v0.12.1** 于北京时间 **2026-10-17 07:35:48** 发布，提交 `a7158ac2f48ca646b4527341b76f930f2aeff87e`。源码克隆到 `/Users/libo/projects/codebase-memory-mcp`。本地用 `make -f Makefile.cbm -j 8 BUILD_DIR=<临时目录> cbm` 编译同一标签，二进制标识 `dev`，版本由 Git SHA 固定。该版修复 npm、PyPI、Go wrapper 等安装路径，补充 Helm Chart 与部署对象、values 和镜像的关系。镜像身份变化会使已有项目升级后首次全量重建。 [正式发布页](https://github.com/DeusData/codebase-memory-mcp/releases/tag/v0.12.1) · [发布 API](https://api.github.com/repos/DeusData/codebase-memory-mcp/releases/latest)
- 代码基线为 **已安装的 CodeGraph 1.6.3**。比较输入固定在 KRouter `673007d601ad063653501e5e5dec26a93fbb4df8`，用 `git archive HEAD` 取快照。真实 Git diff 则在隔离克隆中比较同一提交与第一父提交 `faa005974f7e56445a96d7eff871419a625efa68`。 [对照源码](https://github.com/398894496-arch/KRouter/tree/673007d601ad063653501e5e5dec26a93fbb4df8)
- 记忆基线为 **本机安装的 Lmemory 2.1.2**，同名版本号也曾用于 KRouter 上游，两边的实现以各自源码为准。Lmemory 的公开仓库基于 KRouter，当前本地公开版本对应 `bcb47dc`。测试只使用 KRouter 已纳入版本管理的 30 页公开 Markdown 和 25 道题，无线上或私人知识库数据输入 CBM。 [Lmemory 实现和既有基准](https://github.com/TinkCarlos/Lmemory/tree/bcb47dc) · [题集与判定](https://github.com/398894496-arch/KRouter/blob/673007d/bench/memory_honesty/heldout.jsonl)

## 从输入到证据

**CBM 建的是代码关系图。** 原生 C 后端用 Tree-sitter 提取定义、导入和调用，部分语言再做嵌入式类型推断。文件、符号、文档章节、路由、资源、镜像都是节点，调用、依赖、配置和部署是有方向的边。每项目保存 SQLite 图。`search_graph` 支持结构筛选、BM25 和语义查询，`trace_path` 查调用、数据流和拓扑，`get_code_snippet` 回到源码，`query_graph` 支持只读 Cypher 子集。实际语言覆盖由语法解析、类型推断和项目写法共同决定。 [CBM 架构与 MCP](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/README.md#architecture) · [工具 schema](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/src/mcp/mcp.c#L539-L848)

**CBM 的增量索引明确报告新鲜度和已知缺口。** Watcher 在活跃 MCP 会话项目里追踪 Git HEAD 和工作区变更。增量路径按受影响文件和依赖重新处理，遇到无法可靠界定影响的变化会重建。`check_index_coverage` 能指出排除文件、部分解析和元数据变更。`index_status` 的当前 Git HEAD 可与图生成信息不同，复核时应看索引代次和待查文件是否在图里。 [Watcher](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/src/watcher/watcher.c#L1-L23) · [增量判定](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/src/pipeline/pipeline_incremental.c#L3882-L3936)

**CodeGraph 侧重把调用链和源码一次交给开发者。** 本机 Codex 中的 `codegraph_explore` 同一回合给出定位、相关符号正文和调用关系，CLI 可分别查 caller、callee、impact 和 affected 测试。CBM 的专用工具能分别查符号、关系和源码，也支持分页及结果长度上限。对需要精确复核的主路径，两边都值得从图跳回具体源码。

**Lmemory 建的是跨会话的来源索引。** 笔记和已导入会话摘录留在可读的 Markdown，SQLite FTS5 缓存可重建。查询先尝试受效力约束的别名定位，再走检索、排序、门槛和证据摘取。回执给出来源和可核对的证据位置，并用 `direct`、`related`、`none` 区分证据强度。纠错会写入新的来源和替换关系，旧页能够被降权或失效。主动会话归档与模型提炼走独立的授权配置。 [Lmemory 架构](https://github.com/TinkCarlos/Lmemory/blob/bcb47dc/docs/ARCHITECTURE.md) · [检索入口](https://github.com/TinkCarlos/Lmemory/blob/bcb47dc/skill/lmemory/scripts/route_knowledge.py#L466) · [纠错实现](https://github.com/TinkCarlos/Lmemory/blob/bcb47dc/skill/lmemory/scripts/corrections.py#L259)

**CBM 可以持久化项目架构文档。** `manage_adr` 读取或更新每个项目的一份 Markdown summary，也能按标题修改指定章节。源码保存的是整份项目文档，接口没有 Lmemory 的逐条来源、跨会话决定采集和替换语义。Lens 的本地聊天缓存按浏览器和项目保留 24 小时。 [ADR 写入](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/src/store/store.c#L11742-L11763) · [Lens 文档](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/README.md#chat-with-your-codebase-locally)

## 实测一 · 代码结构与变更

两边使用相同文件和已知函数标识。CBM 从 stdio MCP 调 `trace_path`（outbound、depth=1），CodeGraph 从 CLI 调 `callees --file … --json`，要求目标名称与定义文件同时正确。给两边精确起点，得分主要考查解析器记录调用边的能力。

- 两边均命中这些主路径中的十条边。`serve_stdio → handle → call → correct`，`correct → team.writing`，`apply_now → redact`，`main → canonical_lookup`，`bounded_search → recall → _recall → refresh`，`prompt → recall_note`。
- 两边共同漏掉 `correct → corrections.apply_now` 和 `recall_note → recollect.recollect`。CBM 扩展查询边类型依然没有第一条，用 `get_code_snippet` 可直接读到真实调用。两条都可以在源码中复核，这说明返回的邻接边不能单独作为影响范围的完整证据。 [纠错调用点](https://github.com/398894496-arch/KRouter/blob/673007d/skill/krouter/scripts/mcp_server.py#L533-L550) · [召回调用点](https://github.com/398894496-arch/KRouter/blob/673007d/skill/krouter/scripts/session_hook.py#L565-L583)
- 同一机器的首次建索引实测为 CBM **1.51 秒**、CodeGraph **5.93 秒**。前者计已启动 MCP 的一次完整索引请求，后者计 CLI 从启动到返回。两者索引文件范围和包含的节点类型不同。一次一进程查调用时，CBM CLI 中位数 **764 毫秒**，CodeGraph CLI **120 毫秒**。CBM 在已打开的 stdio MCP 中完成同样的查调用请求，中位数约 **13 毫秒**。这些数据用于看入口开销和交互方式，比较包含模型的真实开发轮次还需要计工具请求、读取和回答的总耗时。
- CBM 的覆盖检查确认默认排除了当前项目的 `deploy/`。隔离副本通过 `.cbmignore` 显式纳入后，Compose 和 Kubernetes 文件得到 `metadata_match`。`.service` 文件仍没有可用的索引新鲜度证据。部署图试用需要先对实物文件复核覆盖。 [目录默认规则](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/src/discover/discover.c#L50-L68) · [忽略规则](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/docs/cbmignore.md#precedence)

- 在真实 Git diff 上，CBM 的 `detect_changes(scope=files)` 列出全部 **22/22** 个变更文件，与 `git diff --name-only` 一致。`scope=tests` 在完整历史的克隆中识别到真实 base 和 HEAD，但因诊断、测试清单及覆盖证据不齐，回执给出 `run_all`。同一改动的 `compile_subconscious.py` 有专门的 `tests/test_index_pages.py`，CodeGraph `affected` 回报没有受影响测试。两项都只是读取选测建议，未执行全量或变更测试。 [CBM 选测接口](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/src/mcp/mcp.c#L803-L838) · [实际测试导入](https://github.com/398894496-arch/KRouter/blob/673007d/tests/test_index_pages.py#L49-L78)

## 实测二 · 跨会话记忆检索

以仓库既有的 `heldout.jsonl` 为准，共 9 道纠错题、6 道普通题、10 道应拒答题。CBM 用 `search_graph(query=原问题,label=Section,limit=5)` 返回文档候选。Lmemory 走 `lmemory_ask(route=search)`。第三个基线沿用仓库 `bm25-floor`，它跳过 `superseded` 页，拒答门槛在另一份开发题集上选好。正确率只判首个候选来源，拒答只判是否返回候选。没有接模型生成答案。 [既有评分程序](https://github.com/398894496-arch/KRouter/blob/673007d/bench/memory_honesty/run.py#L167-L250)

- **Lmemory** · 最新决定首位 **5/9**，普通题首位 **4/6**，无依据题无候选 **8/10**。15 道有依据题中 **10/15** 的正确来源进入返回列表。**0/9** 把明确已废弃的页排第一。25 次回执为 `related` 12 次、`none` 13 次，`related` 需要读证据再回答。
- **CBM** · 最新决定首位 **5/9**，普通题首位 **5/6**，无依据题无候选 **0/10**。正确来源进入候选 **14/15**，但 **2/9** 把已废弃的页排第一。比如询问新服务用哪个 Node 版本，全文排序返回旧版本页第一，最新页第三。额外做的 Markdown 语义查询探针没有得到 `semantic` 命中，所以不据此推断所有语义查询表现。
- **BM25 + 失效规则 + 门槛** · 最新决定首位 **8/9**，普通题首位 **5/6**，无依据题无候选 **7/10**。小样本上它找对的首位来源最多，值得作为改进 Lmemory 排名的基线。Lmemory 的两道无依据题仍返回了“发布流程”和“性能预算”两个相关但不回答原问题的页面。 [公开题与预期来源](https://github.com/398894496-arch/KRouter/blob/673007d/bench/memory_honesty/heldout.jsonl)

CBM 的覆盖更广，作为“给人找资料”的工具很实用。用于“告诉 Agent 现在该按哪条做”时，需要日期、替换关系和拒答机制。Lmemory 同时有漏召回，25 道公开英文题也不足以代表本机中文会话。

## 厂商公开数字怎样读

作者预印本在 31 个仓库使用 Claude Opus 4.6 做对照，CBM 与逐文件探索的平均答案质量分分别约 **0.83 和 0.92**，请求约 **1,000 和 10,000 tokens**，工具调用约 **2.3 和 4.8 次**。平均分和 tokens 同时报告，才能看出成本与质量的交换。README 里约 **120 倍**的数字来自另外五道结构题。标签自带的语言评估是早期 v0.3.0，允许多次尝试，不能拿来给本轮稳定版或我们的工具算通用胜率。 [预印本 §4.1](https://arxiv.org/html/2603.27277v1#S4.SS1) · [五题性能记录](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/README.md#performance) · [历史语言基准](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/docs/BENCHMARK.md)

Lmemory 公共 README 也分别标出了合成题和私有知识库回放。两边的 token 统计使用不同题目和口径，CBM 论文计其工作流开销，Lmemory 公共小样本计来源原文与 MCP 回执的输入长度。这些数据支持各自压缩上下文的设计，无法直接得出谁更省。 [Lmemory 上下文预算](https://github.com/TinkCarlos/Lmemory/blob/bcb47dc/README.zh.md#热缓存召回与-token-节省) · [CBM 测量说明](https://github.com/DeusData/codebase-memory-mcp/blob/v0.12.1/docs/MEASURING_SAVINGS.md)

## 值得借鉴的两处

1. **让代码和记忆回执更容易核对。** CBM 的索引代次、覆盖缺口与分页规则适合借鉴。Lmemory 可以沿现有回执明确告诉 Agent 证据何时更新、检索受什么范围限制，再考虑把代码来源链接接到项目决定上。
2. **用更强的基线做选择。** 对 Lmemory 先对照带失效过滤和阈值的 BM25，补齐中文改写近义问题，在同一批新题上比较漏答、误答、旧版命中和来源覆盖。对 CBM 则用真实部署拓扑和跨仓库问题做试点，统计能否指到正确文件及路径，再决定是否增加常驻工具。

本轮没有安装 CBM 到 Codex、运行安装脚本、启动 Lens 或改动既有配置。源码本地编译与 API 试验在隔离目录完成，比较范围是检索和索引工具。Git 提交、推送、部署和生产验收均未执行。
