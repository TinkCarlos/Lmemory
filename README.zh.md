# Lmemory

**在 Codex 里定下的事，换到 Antigravity 还能查到原话。**

Lmemory 让多个编程助手共用一份本地 Markdown 记忆库。它能保存你授权采集的对话，让助手在新任务开始时找回项目决定、你纠正过的错误和验证过的做法。你可以用编辑器或 Obsidian 打开原文，查看结论从哪来、后来有没有改过。

[English](README.md) · [快速开始](#快速开始) · [工作原理](#工作原理) · [系统架构](#系统架构) · [排查问题](#排查问题) · [npm](https://www.npmjs.com/package/dsh-lmemory) · [发布记录](https://github.com/TinkCarlos/Lmemory/releases)

![Lmemory 档案卡片上高亮显示的原文证据](https://raw.githubusercontent.com/TinkCarlos/Lmemory/6b3ca759ffeed54de661b0b4d7a7d421cd3e098c/docs/img/lmemory-hero.webp)

## 为什么发版改到了周二

内置演示库里有两份发版记录。第一份写着每周五下午发版。两天后，团队把时间改到了周二上午，旧记录标记为已取代。

> **你问**　还是周五发版吗？
>
> **助手可以据此回答**　现在是每周二上午。因为测试要到周一才能跑完。
>
> **出处**　`02 经验与方法/发版日（改）.md`，2026 年 11 月 4 日。

在 2.5.4 的中文演示库里，`lmemory_ask` 将这条查询标为 `related`，并把改期记录排在首位。助手要读到原文写着「发版改到每周二上午，不再周五，因为测试周一才跑完」，才能同时回答时间和原因。

## 快速开始

### 先试演示

已有 [uv](https://docs.astral.sh/uv/) 和 Git 时，运行下面的命令。首次运行会下载程序。演示用临时库，不接入你的客户端，也不读取你的聊天历史。

```sh
uvx --from git+https://github.com/TinkCarlos/Lmemory@v2.5.4 lmemory demo --lang zh
```

看前两个问题的结果。即使问句里带着「周五」，排在前面的仍应是改到周二的那页。演示结束后临时库会自动清理。

### 接入自己的工具

准备好 Node.js 和 npm，建议使用 Node.js 22。配置客户端时请确保 Python 3 可用。运行交互式安装向导，勾选你使用的工具。

```sh
npx dsh-lmemory@latest
```

**第一次用，建议选「跳过历史」**。如果只想接入 Codex 和 Antigravity，可以直接指定。第一行预览，第二行执行。

```sh
npx dsh-lmemory@latest --apps codex,antigravity --import none --lang zh --dry-run
npx dsh-lmemory@latest --apps codex,antigravity --import none --lang zh
```

| 安装选项 | 已有对话 | 今后的对话 |
| --- | --- | --- |
| `--import none` | 跳过 | 首装从现在起本地采集，重装沿用原授权 |
| `--import all` | 本地导入所选工具的历史 | 本地采集，关闭模型提炼 |
| `--import distill` | 导入并安排分批提炼 | 授权将符合条件的内容发给配置的模型，可能消耗额度 |
| `--no-import` | 跳过 | 保持原有采集授权，首装不新增授权 |

上表描述的是安装器的导入和授权行为。能否自动采集新对话还取决于[客户端支持](#能接哪些应用)。

安装器优先复用已登记的库。第一次安装时，通常在首个接入工具的目录下创建一份库。上面的例子使用 `~/.codex/lmemory`。已有 Markdown 或 Obsidian 库时，用 `--vault` 指定目录。安装结果和默认配置文件 `~/.config/lmemory/vault` 都能告诉你实际路径。

### 验证跨工具接续

1. 重启客户端。在 Codex 的 `/hooks` 里检查 Lmemory 命令，确认信任后再启用。重点看 `Stop` 和 `SessionEnd`。
2. 在 Codex 里完成一轮真实任务，比如确定项目的发版时间和原因。等助手回答完，再开新会话。
3. 在另一个已接入的工具里打开**同一项目目录**，提出下面的问题。也可以在 Codex 的新会话里试。

> 请用 Lmemory 查一下这个项目现在怎么安排发版，为什么这么定？给出来源文件和支持结论的原句。如果只能找到旧安排，请告诉我。

检查引用的原句、日期和项目是否与刚才的对话一致。如果助手只能查到旧笔记，请[单独检查采集](#排查问题)。

接入自己的 Agent 时，调用 `lmemory_ask`，把用户的问题传给 `query`，把项目根目录的绝对路径传给 `project`。查历史用 `route="search"`，查当前项目规则用 `route="correction"`。

## 工作原理

| 时机 | Lmemory 做什么 | 下次能用到什么 |
| --- | --- | --- |
| 开始会话、提交问题 | 支持的客户端通过钩子带入相关项目规则。助手也能通过 MCP 主动查询 | 例如准备发布时，先提醒你上次要求核对的迁移步骤 |
| 一轮对话结束 | 钩子或插件通知本机队列。后台读取已完成的问答，按会话和日期更新 Markdown 摘录与索引 | 可以回查原话，无需等待模型提炼 |
| 后台提炼 | 获得模型授权后，后台提炼决定、事实和可复用步骤，并核对原始轮次与说话人 | 有证据的内容才会进入摘要。计划模式下的临时要求和长期决定分开处理 |
| 你纠正了助手 | 助手可以显式记录适用范围和新规则，并将被替代的旧规则保留为历史 | 同一项目再次遇到类似任务时，能找回当前有效的约束 |

### 怎样让下一次更有用

在支持写入的客户端里，可以直接对助手说下面这些话。只有你希望它写入时，才发出相应指令。

| 你想做什么 | 可以怎么说 | 对应工具 |
| --- | --- | --- |
| 留下一项决定 | 「把刚确认的发版安排和原因记到今天的笔记里。」 | `lmemory_note` |
| 纠正反复出现的错误 | 「以后这个项目发版前先核对数据库迁移方案。请记为项目规则。」 | `lmemory_correct` |
| 复用成功的方法 | 「把刚才实际跑通的回滚步骤、踩过的坑和验证结果整理成可复用流程。」 | `lmemory_reflect` |
| 查一条结论的依据 | 「查当前项目的发布规则，引用原文，标出仍不确定的地方。」 | `lmemory_ask` |

`lmemory_reflect` 需要可写的本地 MCP 和可核验的会话证据。提交的流程可能先成为候选，后续结合实际使用结果再更新。详见[流程提炼与技能维护](docs/SKILL_REFLECTION.md)。

## 系统架构

```mermaid
flowchart TB
    A["Codex · Antigravity · 其他客户端"] -->|钩子或插件通知| B["本机任务队列"]
    B -->|读取已完成的问答| C["Rust 引擎 · 采集与校验"]
    C -->|先保存摘录| D["共享 Markdown 记忆库"]
    C -.->|单独授权| E["模型提炼"]
    E -->|候选条目| V["核对轮次和说话人"]
    V -->|仅保存有依据的条目| D
    D -->|更新索引| F["SQLite FTS5"]
    A -->|MCP 查询| G["Rust 引擎 · 检索与排序"]
    F --> G
    G -->|摘录、来源、证据状态| A
```

- **接入层**由 [MCP 服务](src/mcp.rs)和[采集钩子](src/capture.rs)组成。MCP（模型上下文协议）让助手调用工具。钩子和插件通知[本机队列](src/import/live.rs)何时采集。只配置 MCP 也能查库。
- **存储层**把项目资料、会话摘录、方法和规则保存在 Markdown 中。中文库的会话摘录在 `05 时间日志/会话摘录/`，项目规则在 `02 经验与方法/防错规则/项目/`。[SQLite 索引](src/index.rs)可以重建。队列、授权和回执另存在本机状态目录，默认是 `~/.local/state/lmemory`。
- **检索层**结合关键词、项目范围、日期和生效状态[筛选并排序](src/recall.rs)。可选的向量检索和重排可以补充关键词召回。助手拿到相关片段和定位信息后，能按需打开原文。
- **进程与共享**由客户端配置决定。通常每个客户端启动自己的 MCP 进程，通过标准输入输出通信，读写同一个库。macOS 还可选用[共享 MCP 服务](docs/AUTO_CAPTURE.md#safe-restart-of-the-macos-shared-service)，让多个客户端复用一个工作进程。

[架构详解](docs/ARCHITECTURE.md) · [采集与回执](docs/AUTO_CAPTURE.md) · [检索协议](PROTOCOL.md) · [Rust 源码](src/)

## 能接哪些应用

| 客户端 | 通过 npm 安装器接入 | 自动采集 |
| --- | --- | --- |
| Codex、Antigravity、Cursor | MCP 和客户端钩子 | 授权后按各自支持的事件采集 |
| Pi、Claude Code | MCP，Pi 还会安装技能 | 会话接入方式见[安装指南](docs/INSTALL.zh.md) |
| OpenCode 2.x | 安装器选项用于导入历史 | 实时采集需[单独启用本地插件](docs/AUTO_CAPTURE.md#live-capture-in-the-rust-engine)，再重启 OpenCode 服务 |
| Gemini CLI | 安装器选项用于导入历史 | 该选项不安装实时钩子 |
| Claude Desktop、其他 MCP 客户端 | 使用[桌面扩展](https://github.com/TinkCarlos/Lmemory/releases/latest/download/Lmemory.mcpb)或手动配置 | 取决于客户端及已安装的集成 |

<details>
<summary>把 OpenCode 2.x 的新对话接到现有库</summary>

如果已经通过 npm 安装并授权本地采集，在匹配版本的源码仓库根目录运行以下命令。下面使用 macOS / Linux 的默认安装路径。

```sh
python3 scripts/enable_opencode_live.py \
  --vault "$(cat "$HOME/.config/lmemory/vault")" \
  --engine "$HOME/.local/share/lmemory/bin/lmemory"
```

新加入 OpenCode 时，插件只在本地采集授权时间之后的对话。已有授权会保留。重启 OpenCode 服务加载插件。这个步骤不修改 MCP 配置，查询时仍需让 OpenCode 的 MCP 连接指向同一个库。

</details>

<details>
<summary>手动配置 MCP，以 Codex 为例</summary>

如果安装器已写入配置，请直接核对现有条目。手动接入时，把以下内容放入 Codex 的 `config.toml`，将两个路径换成你机器上的绝对路径。

```toml
[mcp_servers.lmemory]
command = "/absolute/path/to/lmemory"
args = ["--vault", "/absolute/path/to/notes", "mcp"]
```

在客户端里用 `lmemory_status` 查看连接的库。这个配置只注册 MCP 服务。会话钩子、客户端信任和采集授权需要分别检查。

</details>

也可下载 [macOS / Linux 安装脚本](https://github.com/TinkCarlos/Lmemory/releases/latest/download/bootstrap.sh)或 [Windows 安装脚本](https://github.com/TinkCarlos/Lmemory/releases/latest/download/bootstrap.ps1)。预编译引擎支持 macOS 和 Linux 的 x64、ARM64，以及 Windows x64。

## 命令行速查

通过 npm 安装后，macOS 和 Linux 用户可在项目根目录执行以下命令。已将 `lmemory` 加入 PATH 的用户可直接用命令名。Windows 对应的程序是 `$HOME\.local\share\lmemory\bin\lmemory.exe`。

```sh
LM="$HOME/.local/share/lmemory/bin/lmemory"
"$LM" doctor --json
"$LM" ask "项目现在怎么安排发版？" --project "$PWD"
"$LM" why "项目现在怎么安排发版？" --project "$PWD"
"$LM" capture status
"$LM" import --queue-status
```

`ask` 返回证据，`why` 解释来源为何入选。要查看已有摘录中哪些内容需要复核，可运行 `"$LM" import --review-history --dry-run` 预览。

<details>
<summary>让助手主动补充当前项目的上下文</summary>

在上面设置过 `LM` 的终端中进入项目根目录。启用任务提示需要本地采集授权、可用的索引以及允许记录查询的非严格模式。提示可以补充相关工作线索，仍要按原文核实。

```sh
"$LM" assist enable --project "$PWD"
"$LM" assist refresh --project "$PWD"
"$LM" assist status --project "$PWD"
```

要关闭这个项目的提示，运行 `"$LM" assist disable --project "$PWD"`。它和采集授权是两个独立设置。

</details>

<details>
<summary>从源码安装命令行工具</summary>

使用 Python 3.9 或更新版本。以下命令适用于 macOS 或 Linux。

```sh
git clone https://github.com/TinkCarlos/Lmemory.git
cd Lmemory
python3 -m venv .venv
. .venv/bin/activate
python -m pip install .
lmemory demo --lang zh
```

首次运行时若没有可用的本机引擎，启动器会下载并校验对应版本的引擎。未发布的源码版本可先执行 `cargo build --release --locked`。

</details>

## 排查问题

| 现象 | 先看哪里 | 如何判断 |
| --- | --- | --- |
| 助手能查库，却找不到刚才的对话 | `doctor --json` 和 `capture status` | 核对库路径、客户端钩子、授权和 `last_capture`。首次采集前这个字段可以为空 |
| 查到了旧决定 | `why` 和来源页 | 检查项目路径、日期及旧记录是否已标为 `superseded` |
| 对话能查到，但没有新增摘要 | `import --queue-status` 和摘录页 | 本地采集可以单独运行。开启模型提炼后，`empty` 表示没有新增条目，`digest_turns` 表示已覆盖的轮数 |
| 模型任务停在 `received` | `unpublished` 列表及目录写权限 | 模型已返回，本地发布尚未确认。先检查磁盘和权限 |
| 模型任务显示 `unknown` | 该次调用的日志和任务回执 | 结果不确定，先查原始记录，避免重复发送 |

夜间定时整理是独立功能。如果 `doctor` 报告 `nightly_job` 缺失，请分别检查定时任务和 `host_hooks`。可以用 `last_capture` 与实际摘录确认实时采集是否工作。

**怎样判断证据够不够？** `direct` 有直接依据，`related` 需要核对原句是否回答了问题，`none` 表示当前证据不足。

## 数据与隐私

<a name="它不会做什么"></a>

- Markdown 是本地明文文件。选择库目录时要考虑文件权限、备份和同步范围。对不想采集的会话，在首条消息里加入 `#不记` 或 `#nocapture`。
- 本地全文检索无需 API 密钥。接收检索结果的助手能看到返回片段，使用云端助手时要考虑这些内容会进入其上下文。
- 模型提炼可使用已登录的命令行工具或配置的 API，可能向外部服务发送内容并消耗额度。开启前先核对授权范围。学习结果保存在库里的规则、笔记和流程中，模型权重保持不变。

[安全说明](SECURITY.md) · [模型调用方式](docs/HOST-LANE.md) · [历史导入与复核](docs/INSTALL.zh.md#把以前的会话导进来)

## 检索实测

<a name="用数字说话"></a>
<a name="自己复现"></a>
<a name="热缓存召回与-token-节省"></a>

在 12 份虚构发布手册的 24 道公开合成题上，预期来源 **24/24** 排名第一。测试 Mac 上三轮热缓存测试，每轮 120 次 stdio MCP 查询，中位数 **2.56–2.96 毫秒**，P95 **3.24–4.06 毫秒**。

同组来源全文及路径为 72,864 个 token，MCP 回执为 14,644 个，证据载荷减少 **79.9%**。这项测量使用 `o200k_base` 分词并统一临时库路径，只比较发给助手的证据，未计入指令、工具定义、模型回复及后续原文读取。[测量脚本](bench/scale/context_budget.py) · [更多基准测试](docs/BENCHMARK.md)

```sh
uv run --no-project --with tiktoken==0.14.0 python bench/scale/context_budget.py
```

## 项目文档

[安装与配置](docs/INSTALL.zh.md) · [实现说明](docs/DETAILS.zh.md) · [客户端与用例](docs/OVERVIEW.zh.md) · [框架集成](docs/FRAMEWORKS.zh.md) · [团队使用](docs/TEAM.zh.md) · [更新日志](CHANGELOG.md) · [参与贡献](CONTRIBUTING.md)

Lmemory 由 [Tink](https://github.com/TinkCarlos) 维护，基于 [KRouter](https://github.com/398894496-arch/KRouter) 改造，保留原版权声明与 [MIT 许可证](LICENSE)。
