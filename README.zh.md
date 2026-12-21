# Lmemory

[English](README.md) · [npm](https://www.npmjs.com/package/dsh-lmemory) · [发布版本](https://github.com/TinkCarlos/Lmemory/releases) · [实测数据](#相比-krouter-改了什么)

![Lmemory 封面，档案卡片上的原文证据被高亮标出](docs/img/lmemory-hero.webp)

**给编程 Agent 一份能追溯原文的项目记忆。** Lmemory 是面向 Codex、Claude Code、Cursor 的开源本地 MCP 记忆服务器。换个会话，也可以追问项目当时为什么这么定、哪个修复真正解决了问题、哪条规则后来被取代。Lmemory 从 Markdown 知识库里找回相关摘录、文件路径和原文行号，Agent 可以据此核对答案。

## 快速开始

安装 Node.js 后，可以通过 npm 一条命令启动 Lmemory 的交互式安装。加上 `--dry-run` 可以先预览安装操作。

```sh
npx dsh-lmemory@latest
```

也可下载 [macOS 与 Linux 安装脚本](https://github.com/TinkCarlos/Lmemory/releases/latest/download/bootstrap.sh)、[Windows 安装脚本](https://github.com/TinkCarlos/Lmemory/releases/latest/download/bootstrap.ps1)或 [Claude Desktop 扩展](https://github.com/TinkCarlos/Lmemory/releases/latest/download/Lmemory.mcpb)。

### 我们实测了什么

| 结果 | 测试条件 |
| --- | --- |
| **首问耗时缩短 20.7%** | 同一份 1,801 页知识库，与本机 KRouter 做六轮空缓存对照。含索引重建的首问中位数从 7.334 秒降到 5.818 秒。 |
| **3,090 对检索回执一致** | 1,030 道题分别回放三轮，去掉观测时间戳后两版回执逐字一致。两版均在 1,014 道跨项目题中找回了 1,012 道题的原会话和日期。 |
| **证据载荷少 79.9%** | 在 24 道公开合成题上，同一批来源全文需要 72,864 token，MCP 回执用 14,644 token。这个数字衡量发送给 Agent 的证据载荷。 |

[查看测试方法、评分口径和复现命令](#相比-krouter-改了什么)

### 运行命令行演示

需要 Python 3.9 或更新版本。没有原生引擎时，首次运行实际命令会下载并校验与包版本匹配的引擎。若源码版本还没发布对应附件，请先在该源码目录执行 `cargo build --release --locked`。

```sh
git clone https://github.com/TinkCarlos/Lmemory.git
cd Lmemory
python3 -m venv .venv
. .venv/bin/activate
python -m pip install .
lmemory demo --lang zh
```

演示会在临时目录建立样例库，展示查找原决定、查到更新后的决定，以及库里缺少答案时的回执。

也可以直接运行固定发布版的演示。

```sh
uvx --from git+https://github.com/TinkCarlos/Lmemory@v2.4.2 lmemory demo --lang zh
```

从 v2.4.2 起，Intel Mac 安装后即可使用全文检索。本地向量检索和重排需要 x86_64 版 ONNX Runtime，`ORT_DYLIB_PATH` 的配置方法见[安装指南](docs/INSTALL.zh.md)。

### 查询自己的笔记

```sh
LMEMORY_NO_QUERY_LOG=1 lmemory --vault "/你的/笔记目录" ask "我们之前怎么定的发布流程？"
```

### 通过 MCP 接入 Codex

把下面这段加入 Codex 配置并替换路径，查询工具名是 `lmemory_ask`。

```toml
[mcp_servers.lmemory]
command = "/absolute/path/to/Lmemory/.venv/bin/lmemory"
args = ["--vault", "/笔记目录的绝对路径", "mcp"]

[mcp_servers.lmemory.env]
LMEMORY_NO_QUERY_LOG = "1"
```

检索在本机运行，返回来源路径、证据行，以及三种记忆状态之一。`direct` 有直接依据、`related` 只有相关记录、`none` 没有足够依据。检索使用 SQLite，无需 API 密钥。

### 复核已导入的历史

从 v2.4.2 起，可以先预览哪些已导入的摘录和规则需要复核。预览在本机运行，无需调用模型。

```sh
lmemory --vault "/你的/笔记目录" import --review-history --dry-run
```

正式复核的操作见[历史会话导入与复核](docs/INSTALL.zh.md#把以前的会话导进来)，完整变更见 [v2.4.2 发布说明](https://github.com/TinkCarlos/Lmemory/releases/tag/v2.4.2)。

## 工作原理

1. **在本机索引 Markdown。** SQLite FTS5 索引笔记标题、词项和段落。别名可以直达已知来源，其余查询结合关键词、项目范围、日期和证据排序。
2. **区分当前决定和历史决定。** 记录纠正时，可以给旧决定标记「已取代」。原文仍保留在库里，可供回查。
3. **给 Agent 返回可核对的出处。** 检索回执会给出摘录、来源文件和行号，并标明有直接依据、只有相关资料，还是证据不足。

## 常见问题

### Codex 和 Claude Code 怎么共享跨会话记忆？

Codex 和 Claude Code 可以通过 Lmemory 的 MCP 服务访问同一个本地 Markdown 库。新会话可查询库里已记录的项目决定、经验和纠正。接入方式见[安装指南](docs/INSTALL.zh.md)和[支持的客户端](docs/OVERVIEW.zh.md)。

### 能把现有 Obsidian 知识库用作 AI Agent 的记忆吗？

Lmemory 可以直接索引现有 Obsidian 库里的 Markdown 文件。你可以继续用 Obsidian 编辑原文，编程 Agent 通过 MCP 查同一份资料。具体配置见[安装指南](docs/INSTALL.zh.md)。

### 本地 MCP 记忆需要 API 密钥吗？

SQLite 检索和带出处的回执在本机运行，无需 API 密钥。可选的模型整理功能需要用户授权，并使用已配置的模型服务或支持的已登录命令行工具。详见[无 API 密钥时的行为](docs/INSTALL.zh.md#没有-api-key-时)。

### 能导入 Codex 或 Claude Code 的历史会话吗？

Lmemory 安装器支持从 Codex、Claude Code 等客户端本地导入历史。已有摘录可执行 `lmemory import --review-history --dry-run` 预览复核。详见[历史会话导入与复核](docs/INSTALL.zh.md#把以前的会话导进来)。

### 知识库里找不到答案时会怎样？

证据不足时，检索可返回 `none`。只有相关材料时，可返回 `related`，Agent 可以顺着回执核对原文。查看[检索回执示例](docs/OVERVIEW.zh.md)和[基准测试](docs/BENCHMARK.md)。

## 相比 KRouter 改了什么

Lmemory 在重建索引时对每个段落只做一次文本规范化，供分词和证据打标签共用。同一次重建中，重复出现的段落会复用处理结果。日期、时长、频率等数字证据也减少了正则扫描。按日期检索历史对话时，可以识别 KRouter 和 Lmemory 导入的会话摘录。

### 本地 Codex 知识库对比

两个版本在同一台 Mac 上使用 Python 3.12.13，读取同一份 **1,801 页 Markdown** 的知识库快照。基线是此前日常使用、已包含早期优化的 KRouter 本机版。每轮使用独立空缓存，计时从发出第一条 stdio MCP 查询开始，到完成索引重建并返回回执为止。两版交替先运行。

| 指标 | 本机 KRouter | Lmemory |
| --- | ---: | ---: |
| 含索引重建的首问耗时中位数，共 6 轮 | 7.334 秒 | **5.818 秒** |
| 跨项目题命中原会话和日期 | 1,012 / 1,014 | 1,012 / 1,014 |
| 跨项目题完整覆盖全部预期事实 | 1,012 / 1,014 | 1,012 / 1,014 |
| 跨项目来源中可核对的事实 | 1,958 / 1,962 | 1,958 / 1,962 |

Lmemory **六轮都更快**，首问中位数缩短 **20.7%**。另外用同一批 **1,030 道题**复测三轮，去掉观测时间戳后，**3,090 对检索回执逐字一致**。以上结果衡量本机安装版的检索和来源证据。本仓库公开汇总结果和索引优化代码，公开版从库内笔记和已导入的摘录取证。

### 热缓存召回与 token 节省

使用 12 份虚构发布手册生成 **24 道公开合成题**，预期来源在 **24/24 题**中排在第一。缓存预热后，同一台 Mac 上测了三轮，每轮 120 次 stdio MCP 查询。三轮中位数为 **2.56–2.96 毫秒**，P95 为 **3.24–4.06 毫秒**。

| 同一组 24 道题送入上下文的内容 | 输入 token 总数 |
| --- | ---: |
| 同一批检索来源的全文及路径 | 72,864 |
| Lmemory MCP 回执，含证据和检索元数据 | **14,644** |

在这组样本中，上下文 token **减少 79.9%**。统计使用 `o200k_base` 分词器，统一临时库路径。模型指令、工具定义、模型回答及后续打开原文的消耗另计。

```sh
uv run --no-project --with tiktoken==0.14.0 python bench/scale/context_budget.py
```

### 空缓存首问对比

这是使用 `lmemory-bench-20261119` 标签对应版本进行的较早一轮对比。

三个版本在同一台 Apple M5、同一套 Python 3.12.13 上，使用相同的 **10,017 页 Markdown**（10,000 页生成内容加公开模板）。每次从空缓存发出第一道 stdio MCP 查询，共测六轮，交替反转执行顺序。

| 版本 | 首问耗时中位数 | 段落证据 |
| --- | ---: | --- |
| [KRouter v2.1.2](https://github.com/398894496-arch/KRouter/releases/tag/v2.1.2) | 6.681 秒 | 基准 |
| [上游 KRouter `673007d`](https://github.com/398894496-arch/KRouter/commit/673007d) | 7.482 秒 | 逐项一致 |
| **Lmemory** | **6.159 秒** | 逐项一致 |

在这批样本里，Lmemory 的首问中位数比衍生基线低 **17.7%**，比正式发布版低 **7.8%**。每轮比较首问和 36 道公开检索题，去除时间戳和安装路径的差异后，每组对比的 **222/222 份回执逐字一致**。和 v2.1.2 对照时有五轮更快，和固定上游提交对照时六轮都更快。这组数字衡量的是合成库检索，模型作答和其他资料库的表现可能不同。

### 复现对比

在 Lmemory 仓库目录执行以下命令。`lmemory-bench-20261119` 标签指向本次实测的版本。

```sh
git clone https://github.com/398894496-arch/KRouter.git ../krouter-upstream
git -C ../krouter-upstream worktree add --detach ../krouter-v2.1.2 v2.1.2
git -C ../krouter-upstream worktree add --detach ../krouter-673007d 673007d
git worktree add --detach ../lmemory-bench lmemory-bench-20261119
python3 ../lmemory-bench/bench/scale/cold_rebuild.py ../krouter-v2.1.2 ../krouter-673007d ../lmemory-bench --rounds 6
```

脚本自行生成笔记并使用隔离缓存，输出首问耗时、检索回执和段落证据是否一致。

## 项目文档

<a name="能接哪些应用"></a>

- Lmemory 支持本地 stdio MCP 客户端。Codex、Claude Code、Cursor 等接入方法见[安装指南](docs/INSTALL.zh.md)。

<a name="它不会做什么"></a>

- 检索机制和配置选项见[实现说明](docs/DETAILS.zh.md)。

<a name="用数字说话"></a>
<a name="自己复现"></a>

- 查看[本地 Codex 知识库对比](#本地-codex-知识库对比)和[可复现的合成库基准](#空缓存首问对比)。

## 致谢与许可证

Lmemory 由 [Tink](https://github.com/TinkCarlos) 维护，基于 [KRouter](https://github.com/398894496-arch/KRouter) 改造，保留原版权声明与 [MIT 许可证](LICENSE)。
