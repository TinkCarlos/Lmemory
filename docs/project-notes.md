# Lmemory 项目重大注意事项

## 版本记录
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

## 3. 不可违背的数据、安全与测试红线

1. **本地无脱敏原则（已由用户确认）**：所有记忆与会话数据仅保存在本地，导入、存储、索引、检索与查看默认**不脱敏（不替换为 `<redacted>`）、不对任何页面做 `secret page: path only` 禁言**；仅保留可选环境变量 `LMEMORY_REDACT=1` 供旧脱敏单测按需验证。
2. **保护 `Clippings` 与手工笔记**：会话导入仅覆盖更新带有 `source: lmemory-import`（或历史 `krouter-import`）标记的自动导入摘录页，严禁覆盖或删除用户手写规则页、主题页及 `Clippings/` 目录；重导时必须保留原有的 `## 补录原对话` 段落与已生成的模型提炼摘要。
3. **评测零污染硬隔离**：运行 2,000 题或任何无头评测/子代理委托任务时，必须设置 `LMEMORY_NO_QUERY_LOG=1`（及 `LMEMORY_NO_CAPTURE=1`）并使用临时工作目录；`lmemory_capture`、`import_sessions`、`recollect` 与 Rust `import`/`capture` 均自动拦截上述环境变量、`ZEROGROK_CHILD_RUN=1` 及 `/tmp`、`/var/folders` 临时目录（含 `antigravity-cli/cache/conversation_metadata.json` 中的 `WorkspaceURIs`），严禁将评测或批处理会话反向导入 `/Users/libo/Documents/第二大脑`。
4. **数据库无外键、测试不跑全量旧慢套件**：SQLite 索引表严禁使用 `FOREIGN KEY`；只运行本次改动及受影响入口的定向测试与真实端到端验收；清理任何临时 `uv.lock`，未经明确授权不执行 `git commit` 或 `git push`。
5. 已有评测摘录通过 `skill/lmemory/scripts/isolate_evaluations.py --vault <路径>` 预览，核实清单后用 `--apply` 移入库外隔离区。回滚用 `--restore --apply`。正常测试用独立库快照、状态与缓存，保留集按完整会话划分，暴露给开发者的一批只可作为回归集。
