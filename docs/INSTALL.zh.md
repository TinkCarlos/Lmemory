# 安装 Lmemory

从 GitHub 克隆源码安装，需要 Python 3.9 及以上版本和 SQLite FTS5。第一条启动命令只预览安装计划，第二条注册指定的 MCP 客户端。

```sh
git clone https://github.com/TinkCarlos/Lmemory.git
cd Lmemory
python3 scripts/bootstrap.py --dry-run --minimal --apps codex --no-open
python3 scripts/bootstrap.py --minimal --apps codex --no-open
```

Windows 可在 PowerShell 里用 `python .\scripts\bootstrap.py` 运行同一安装器。只安装命令行工具见[快速开始](../README.zh.md#快速开始)。下表选项适用于源码安装。

安装器先确认原生 Rust 引擎可运行，再建库和注册 MCP。下载的引擎放在 `~/.local/share/lmemory/bin`，不会覆盖 Python 命令入口。预编译支持 macOS、Linux 的 x64/arm64，以及 Windows x64。干净账号会下载对应版本的发行附件并校验 SHA-256；Claude Desktop 扩展在首次启动且缺少引擎时执行同一步。附件缺失或校验失败会停止安装，不会用无法运行的 Python 转发器代替。未发布的源码版本可先执行 `cargo build --release --locked`。

**Intel Mac** 默认可用全文检索和已配置的远程向量服务。要使用本地向量或重排模型，请在启动引擎的环境里将 `ORT_DYLIB_PATH` 设为可信的 x86_64 ONNX Runtime（1.24 或更高版本）`libonnxruntime.dylib` 的绝对路径。Apple Silicon 无需此设置。

| | 默认 | `--minimal`（最小安装） |
|---|---|---|
| 查询带出处、库里没有就直说 | 有 | 有 |
| 接哪些应用 | [下面这张表](../README.zh.md#能接哪些应用)里本机装了的全部 | 只接你用 `--apps claude,codex,cursor,…` 点名的（不点名就一个都不接） |
| Claude Code 插件（会话钩子） | 找到 `claude` 就装 | 不装 |
| Codex、Cursor 的会话钩子 | 找到应用就加 | 不加 |
| Cursor 规则（`~/.cursor/rules/`） | 写 | 只在 `--apps cursor` 时写 |
| 记会话 | 从现在起：每一轮结束就记下，只在本机、先脱敏、不调模型 | 不记 |
| 导入以前的会话（近 7 天） | 不导：安装最后一行给出一条命令，想导再跑；或一开始就加 `--all` | 不导 |
| 夜间任务、用你的模型提炼（会把文字发出去的两步） | 不开：`--ask` 先问你，`--timer` 直接开夜间任务 | 不开 |
| 在 Obsidian 里打开新库 | 只在你从终端运行时打开（`--open` 总是打开，`--no-open` 从不）；agent 代跑时不打开 | 同左 |

`--minimal` 只接入指定的查询工具。即使此前安装已允许记录会话，最小安装也会跳过凭据探测、会话钩子和后台任务。显式选择已有库时，Lmemory 可以读取上游目录映射；同目录的 Lmemory 映射优先。 已有默认记录库时，最小安装保留原来的记录位置，把本次选择的库传给指定的 MCP 客户端。

`--all` 做安装在不调模型时能做的全部事，也就是以前的默认：另外导入近 7 天的会话，有 claude-mem 的话把它的记忆也导进来。

默认安装会建或改的全部文件（`--dry-run` 先按你这台机器列一遍，一处都不改；安装时会逐条列出改过的设置文件，改之前都先留了备份）：

| 位置 | 是什么 |
|---|---|
| `~/Documents/Lmemory 记忆库/`（或你用 `--vault` 指定的文件夹） | 记忆本身，纯 Markdown。已有的文件夹一个文件都不覆盖，只补缺的 |
| `~/.dsh-lmemory/<版本>/`、`~/.dsh-lmemory/current` | 下载下来的发布包（从 clone 里装就用 clone 本身） |
| `~/.agents/skills/lmemory/` | 路由器 |
| `~/.config/lmemory/vault` | 记着记忆在哪，给钩子和 MCP 服务用 |
| `~/.claude.json`（`claude mcp add`）、`~/.claude/settings.json`（插件和它的市场） | Claude Code |
| `~/.codex/config.toml`（`codex mcp add`）、`~/.codex/hooks.json` | Codex |
| `~/.cursor/mcp.json`、`~/.cursor/hooks.json`、`~/.cursor/rules/` | Cursor |
| [下面表里](../README.zh.md#能接哪些应用)其他应用各自的 MCP 设置文件 | 只动本机装了的；改过的文件旁边留一份 `*.lmemory-bak` |
| Claude Desktop 的 `claude_desktop_config.json` | 只在应用关着时写（用扩展包的话：点安装后应用会先联网检查几秒，界面没有反应；只点一次、等它好，再点一次可能会把它卸掉）；开着时一个字不改：给你一个 `~/.config/lmemory/Lmemory.mcpb` 去双击，或者退出应用后跑安装最后打印的那条 `--connect claude-desktop` 命令 |
| `~/.cache/lmemory/`、`~/.local/state/lmemory/` | 搜索缓存（可重建）和导入进度 |

2.0 的实测范围：macOS（安装、升级、卸载、在各应用里）；Linux 在干净的 `python:3.12-slim` 容器里（安装、从 2.0 以前的目录升级、查询、拒答、`doctor`、卸载；容器里没有定时器，`--timer` 现在会明说夜间任务**没有**装上）。**Windows 这版没有实测**：没有可连上的 Windows 机器；2026-10-11 那次检查见 [`docs/VERIFY.md`](VERIFY.md)，旧目录搬家的逻辑由一个测试固定。

安装过程中除了下载本身，没有任何内容离开本机。装完：

```bash
./scripts/lmemory doctor     # 一句结论：正常，或缺什么、用哪条命令补
./scripts/lmemory search "上周 X 最后定了什么？"
```

（在 clone 里用 `./scripts/lmemory`；装了 Python 包、`lmemory` 在 PATH 上，直接 `lmemory`。）记忆文件夹就是纯 Markdown，用任何编辑器打开都行，喜欢的话也可以用 Obsidian。各个工具按这个顺序找它：`LMEMORY_VAULT`，其次 `OBSIDIAN_VAULT`（旧名字，照样认；两个都设了以 `LMEMORY_VAULT` 为准），最后是安装时记在 `~/.config/lmemory/vault` 里的路径。

### 没有 API key 时

查询、带出处的回答、库里没有就直说、本地导入会话、记下读起来像纠正的话，都照常；改了主意有三道保障：

1. **新页排前面。** 两页导入的会话对这个问题都答得差不多，较新的那页写了改动（`改成`、`换成`、`switched … to`、`instead of` 等）而且点到了这件事：新页排第一，回执写 `recall_conflict: an earlier page says otherwise`。不调模型；换别的说法改主意，它认不出来。
2. **agent 当轮落实。** 你纠正它时，它调 `lmemory_correct`：旧页标成已取代，下一次查询就给新答案。前提是 agent 真的去调（MCP 的说明里要求它调）。
3. **夜间借你已登录的 agent。** 开了夜间任务、又没有 key 时，提炼和纠正候选的判定借用一个已登录的 AI 编程命令行的订阅额度（`claude --print` 等；Codex 要设 `LMEMORY_ALLOW_CODEX=1`），每天最多 30 次，每次记在库里；`LMEMORY_HOST_CLI=0` 关掉。用 Codex 真跑过一次：会话提炼了，旧页标成了已取代。

既没有 key、也没登录任何命令行时，提炼（每页开头的「定了什么、改了什么」）、其余的夜间整理和纠正候选的判定都不跑；前两道没接住的改动，查询时旧页仍可能排第一。2026-11-10 在临时 HOME 里不配 key 实测：周一定 PostgreSQL、周三改 SQLite，导入、不提炼：SQLite 那页排第一并带冲突提示；调过 `lmemory_correct` 之后，旧页已取代，纠正页排第一。安装输出和 `lmemory doctor` 都会说你现在是哪种状态。

想先看看再装？下面只有最后一行会改动你的机器：

```bash
git clone https://github.com/TinkCarlos/Lmemory.git && cd Lmemory
./scripts/first_run.sh                      # 在示例库的临时副本上出一张回执
python3 scripts/bootstrap.py --dry-run      # 列出安装会改的每个文件和应用设置，一处都不改
python3 scripts/bootstrap.py --minimal --apps claude --vault ~/notes   # 只装查询、只接 Claude Code、用你的文件夹
```

**卸载：**

```bash
sh ~/.dsh-lmemory/current/scripts/uninstall.sh     # 在 clone 里：sh scripts/uninstall.sh；加 --dry-run 先列出来
```

它会停掉并删除夜间任务、路由器、规则、Lmemory 的 MCP 条目和钩子、Claude Code 插件（插件市场指向本机文件夹时一并删）和记下的库路径；你的记忆文件夹和钥匙文件一律不动。`--purge` 另外删缓存、状态和 `~/.dsh-lmemory`。


### T3 Code

T3 Code 按线程所选 Provider 分别加载配置：

- **Claude Code / Codex / Cursor**：直接复用本机对应的 Lmemory MCP 与 Hook 配置；Lmemory 的提问捕捉与会话导入会自动剥离 T3 Code 的 `<t3_code_instructions>` / `<user_request>` / `<runtime_info>` 外壳，不会污染记忆召回或会话摘录。
- **Antigravity**：T3 Code 使用独立的 `~/.t3/userdata/providers/antigravity/<id>/config/` 目录。运行下面命令可一键合并写入 Lmemory 的 MCP、`hooks.json` 与 `SKILL.md`（保留其他已有条目）：

```bash
python3 extras/antigravity/install_t3.py --dry-run
python3 extras/antigravity/install_t3.py --vault "/你的/记忆库/绝对路径"
```

支持 `--uninstall`、`--t3-dir`、`--skip-hooks` 等选项，详见 [`extras/antigravity/README.md`](../extras/antigravity/README.md)。

### Hermes 和 OpenClaw

**Hermes**（Hermes Agent）把 Lmemory 当作一个 stdio 的 MCP 服务接入。安装脚本不写 Hermes 的设置，自己加一次：

```bash
hermes mcp add lmemory --command python3 --args ~/.agents/skills/lmemory/scripts/mcp_server.py
hermes mcp test lmemory      # 连上并列出 lmemory_ask、lmemory_status、lmemory_note 等工具
```

这会在 Hermes 的 `config.yaml` 里写一条 `mcp_servers.lmemory`（`HERMES_HOME` 可以让 Hermes 用另一个配置目录）。记忆文件夹和别的应用一样从 `~/.config/lmemory/vault` 读，也可以在 `--args` 前加 `--env LMEMORY_VAULT=<文件夹>`。Hermes 只拿到查询工具：Lmemory 没有给它的会话钩子，所以没有每句话那一层，也没有会话开始的索引。在 Hermes Agent 0.18.2 上试过（2026-11-10，单独的 `HERMES_HOME`）：服务连上，五个工具都列出来了；在那里没有问问题（那份配置里没有登录任何模型）。

**OpenClaw** 从 `~/.agents/skills` 读技能（它的「个人 agent 技能」目录，[OpenClaw 文档：Skills](https://docs.openclaw.ai/tools/skills)），安装脚本正好把 Lmemory 放在那里（`~/.agents/skills/lmemory/`）。不用再做别的：agent 读那里的 `SKILL.md`，通过技能里的路由脚本查记忆，`sh ~/.agents/skills/lmemory/scripts/route_knowledge.sh search "<问题>"`（回执和 `lmemory_ask` 一样）。Lmemory 1.2.x 已经用这种方式在真实使用中跑过；2.x 还没有在 OpenClaw 里跑过。OpenClaw 也能接 MCP 服务（[OpenClaw 文档：MCP](https://docs.openclaw.ai/tools/mcp)），这条我们没试过：

```bash
openclaw mcp add lmemory --command python3 --arg ~/.agents/skills/lmemory/scripts/mcp_server.py
openclaw mcp probe lmemory
```

## 把以前的会话导进来

历史导入、模型提炼和定时维护分开授权。npx 默认在本地导入所选渠道的历史。Python 安装脚本默认从授权时刻开始记录，`--import` 和 `--all` 读取最近 7 天，`--all-history` 读取全部可用历史。默认重装保留原授权。选择仅记录新对话时，旧会话重开只采集有时间证据的新轮次。

可选的历史来源有 `pi`、`codex`、`antigravity`、`claude-code`、`cursor`、`opencode` 和 `gemini-cli`。OpenCode 从本地 SQLite 读取主会话，Gemini CLI 从项目的 chats 目录读取 JSON 或 JSONL。可用 `LMEMORY_OPENCODE_DB` 和 `LMEMORY_GEMINI_TMP` 指向其他位置。npx 对这两个新增渠道只读取历史。旧版未记录渠道的授权不会自动扩展到它们。

**预演和查看进度**。以下命令要求引擎帮助中列有 `--queue` 和 `--worker`。预演不保存同意、不写入记忆库、不调用模型。

```sh
lmemory import --dry-run --all --agents pi,codex,antigravity,claude-code,cursor,opencode,gemini-cli --consent --distill --queue
lmemory import --queue-status
```

**复核已有历史**。先执行 `lmemory import --review-history --dry-run` 查看影响，再执行 `lmemory import --review-history` 在本地核对自动摘录、历史提炼依据和规则归属。该操作不调用模型。原件按内容摘要保存在当前库的状态目录 `review-originals/`，规则清单在 `rule-review/history/`。证据不足的旧摘要保留原文并标为 `needs_review`，退出生效事实和摘要召回。确证误归或误激活的自动规则转为 `retired`。

如需逐条定位待核摘要，可执行 `LMEMORY_PROGRESS=1 lmemory import --review-history --dry-run`。标准错误中的 `[progress]` 行提供原页 SHA-256、摘要行号和未通过原因。若能唯一定位，`source_line` 指向问答中对应发言的起始行。诊断不输出对话正文。局部文字或同一行的多个技术标识只帮助定位，不能据此确认摘要。完整原句还须符合发言人、记录时间、轮次、提炼范围、主体、作用域和旧值。

需要模型从头复核时，在上面的完整预演命令中加 `--reprocess` 并明确选好获准的渠道。去掉 `--dry-run` 会保存这些渠道的持续授权并创建新队列。复核进度独立保存，保留原有摘要和未决请求。用 `--resume` 或 `--worker` 续跑已有任务。分渠道的 `running` 表示正在执行，`complete` 表示有新产出，`empty` 表示核对后无新增，`covered` 表示普通队列中已由其他入口处理。

**明确选择模型整理后**，npx 的 `--import distill` 或 Python 安装脚本的 `--import-distill` 先完成本地导入，再启动后台任务。安装器默认每批 10 个会话日，`--distill-max 0` 表示不限制批大小。按本地日期拆分会话，优先处理明确的纠正和长期要求，在各渠道之间轮转。普通单轮闲聊、自动任务、私密摘录和排除项目不会自动发给模型。长对话可能分多次请求。

- `--cli auto` 允许自动回退，优先尝试可用且获准的来源端。指定 `--cli pi` 等单一 CLI 或 `--cli api:OPENAI_API_KEY` 等单一提供商时，失败后不会改用其他服务。只传变量名，别把密钥放进命令行。
- `channels` 按渠道列出文件、解析、排除、写入和处理情况。`sessions` 是会话日数，`pages` 是摘录页数，`pending` 为待处理数，`empty` 表示已核对但没有可沉淀内容。`chars` 只是问答字符估算，不能代替模型实际输入 Token。
- `queued` 表示已排队。后台按批推进。中断或额度不足时，后续已开启的夜间、日内任务和受支持的会话结束钩子可续跑。已授权的队列也可用 `lmemory import --resume` 处理一批或 `--worker` 连续处理。两者都会调用模型。直接执行 `import --distill` 不会自动创建队列，超过单次额度会显示 `limited`。
- `partial` 表示存在失败、源内容变化或未决请求。先查看 `--queue-status`。进程中断或请求结果未知时，后台不会重发该项。只有通过服务端记录确认该次请求没有执行，才可用 `lmemory import --confirm-unexecuted JOB REVISION` 登记核对结果，两项参数均取自当前未决回执。该命令本身不会发送内容。无法核对时保留未决。
- `--queue-status` 的 `unknown` 包括同一记忆库的实时采集和旧批次，`queue_unknown` 只计当前清单内的未决任务。两者有重叠。`pending` 等于 `ready` 加 `waiting_source`。前者表示已发现来源、尚需校验版本的候选，后者保留原任务，等来源恢复后再校验。缺源任务不占用批次名额。`failed` 可能包含仍在等待的可重试项，不能直接与 `pending` 相加。
- 自动选择通道时，之前没有拿到明确结果的命令行会排到其他候选之后。冷却结束后仍可作为备选，成功调用后恢复原顺序。指定单一通道时保持原选择。当前请求结果未知时不会换通道重发。

**旧版清单对账**。先运行 `lmemory import --reconcile-queue --dry-run` 看数量，再用 `lmemory import --reconcile-queue` 只更新本地回执。两条命令都不调用模型，不改写清单或摘录。该操作适用于没有版本号的历史清单。旧版工具动作规则仅在完整输入摘要与原清单一致、且两种解析得到相同问答时生效。

Codex 在原目录把 `.jsonl` 压缩成 `.jsonl.zst` 后，队列可以在原文件缺失时找到压缩件。找到文件只代表来源可用，提交前仍须校验原清单版本和授权。已有回复但尚未确认写入的会话日会计入 `prior_received`，不占用新请求名额。

用 `lmemory nightly --status` 离线查看维护时间、上次运行结果和待核实的请求。返回的 `open_receipts` 按维护步骤列出输入数和批次数，一个批次可能包含多个输入。共享 MCP 的 `lmemory_status` 也会在有待核实记录时返回 `nightly_open_receipts`。读取失败会标为 `unverified`。这些数量与会话日队列分开统计。查询状态不会发送或清除请求。

- `covered` 表示已有提炼进度覆盖全部核验过的问答。`deferred` 表示保留已核实的进度，后续由原授权的任务处理剩余部分。两者都不代表新模型调用成功。
- `needs_review` 表示证据待核实，停止自动提交。`changed` 表示输入仍不匹配，保留原任务。旧版程序将待核实项显示为 `changed`。结果未知、收到但未能发布的请求仍保留原回执，不能通过对账解除。
- `lmemory import --revoke` 停止后续采集与队列处理。已经发出的请求和已有摘录会保留。单个会话可用 `#不记` 排除。证据来源、项目范围和技能处理规则见[对话提炼说明](SKILL_REFLECTION.md)。

## 从你自己的代码里用

Python 3.9+，同样的查询、收据和笔记：

```bash
pipx install "git+https://github.com/TinkCarlos/Lmemory"      # 或者：uvx --from git+https://github.com/TinkCarlos/Lmemory lmemory ask "…"
lmemory ask "我们怎么发版？"
```

```python
import lmemory
a = lmemory.ask("我们怎么发版？")
print(a.page, a.how, a.refused)          # 出处页、一句话答案、记忆里没有时为 True
lmemory.note("只从 main 打发版标签。", kind="decision")
```

JavaScript / TypeScript（Node 18+），本机的或团队服务都行（[`sdk/js`](../sdk/js)；还没发到 npm）：

```js
import { Lmemory } from "./sdk/js/index.js";
const a = await Lmemory.local().ask("我们怎么发版？");   // 团队服务：Lmemory.remote(url, { token })
console.log(a.page, a.how, a.refused);
```
