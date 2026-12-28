# 对话后反思与分层自动 Skill 生命周期（`SKILL_REFLECTION`）

本文档说明 Lmemory 在对话结束后如何调用大模型分析当轮内容，将产出分层沉淀为**可复用可执行 Skill** 与**轻量防错规则**，并在后续每次有效对话后持续更新、合并、退役或删除对应资产。

---

## 历史提炼与生效依据

首次安装在用户选择模型后按[安装指南](INSTALL.zh.md)建立后台队列。状态目录按记忆库隔离，队列只保留任务、来源定位标识和版本摘要。来源内容变化、会话排除、权限撤销和未决回执都会阻止自动发送。已确认的分段先保存，后续从已核实的轮次继续。

- 决定和规则必须能回到本段对应的用户原话。助手对事实的陈述单独标明来源。审查结论、示例、提议和疑问不能直接变成人工纠正。成功段还会用本地规则复查被遗漏的明确长期要求。
- 规则保留原始时间及摘录页内的轮次。与已有规则冲突或重提已失效规则时，在库对应的本地状态目录 `rule-review/` 保存待核对记录，不加入生效规则。旧证据不能更新后来修订的 Skill。
- 只有能对照操作记录和验证结果的高置信创建才可直接生效，证据不足的流程保留为草稿。修改、合并和退役要检查来源、目标、项目及版本。模型提出合并时只合并已有流程，不采纳附加命令。手工技能仍受保护。

### 离线核对采集原文

新版采集在摘录正文保留问答，去掉可识别的宿主包装，沿用本地脱敏配置。首尾空白会清理，换行统一为 LF，正文中的空行和缩进保留。工具记录独立于问答。文件头只为各轮增加时间、提问行数和双方各自的 SHA-256 指纹。缺少有效时间或回复时，对应值为空。

按来源、会话和日期找到摘录。摘要中的 `turn_idx` 从当天第 1 轮起算，每页的 `turn_start` 标明该页首轮。取 `turn_evidence[turn_idx - turn_start]`，按 `source_role` 选取对应指纹。去掉角色标签和续行的两格排版缩进后，用 UTF-8 原文复算。防错规则的 `evidence_turn` 仍从所链接页面的第 1 轮起算。

指纹只能核对正文与记录是否一致。摘要仍须逐条核实来源、角色和含义。旧页仅在重新采集且原文相容时补齐证据，冲突页保留原样。旧任务的授权输入发生变化时仍禁止重发。旧版引擎可能漏读超过 2,500 字符的文件头，同一记忆库应统一写入版本。

## 1. 分层承载模型

| 层级 | 存储位置（Vault 真相源） | 适用条件 | 宿主同步产物 |
|---|---|---|---|
| **多步骤可执行 Skill** | `02 经验与方法/技能/`（`type: lmemory-skill`, `managed: auto`, `slug: lmemory-auto-*`） | `steps.len() >= 2`，含具体命令/排错路径/验证方式 | 仅全局技能在活跃或显式开启草稿同步时，导出为 `<dest>/lmemory-auto-<slug>/SKILL.md` |
| **聚合防错规则 / 红线** | `02 经验与方法/防错规则/{通用,项目/<proj>}/`（`type: guardrail`） | 1–2 句（`<= 120` 字）工程约束或单点纠错 | 全局 `active` 规则聚合写入单个 `<dest>/lmemory-auto-global-guardrails/SKILL.md`（不按条建目录） |
| **决策 / 事实 / 偏好 / 会话内取代** | 原会话摘录页 `05 时间日志/会话摘录/*.md` 的 `## 定了什么、改了什么（模型提炼）` | 对话内配置变更、架构选型、事实 | 供 `SessionStart` 近期决策与 `lmemory_ask` 检索使用 |

活跃自动 Skill 容量上限：全局 `AUTO_SKILL_GLOBAL_CAP = 30`，单项目 `AUTO_SKILL_PROJECT_CAP = 12`；达到上限后仅以 `draft` 留库，需先合并或退役旧 Skill。

---

## 2. 强类型 `SkillAction` 与生命周期状态机

`reflect_from_turns_llm`（`src/extract.rs`）在调用模型前会注入当前库内活跃防错规则与尚未退役或被替代的自动技能（`active_guardrails_context_for_prompt`、`auto_skills_context_for_prompt`），强制模型输出 JSON：

```json
{
  "items": [
    {"kind": "decision|fact|preference|correction|guardrail", "scope": "project|global", "entity": "...", "slot": "...", "value": "...", "old_value": "...", "when": "...", "category": "wrong_edit|bad_advice|missing_test|better_practice|process_rule", "ts": "HH:MM", "turn_idx": 1, "source_role": "user|assistant", "aliases": "..."}
  ],
  "skill_actions": [
    {"action": "noop|create|update|merge|retire", "...": "..."}
  ]
}
```

每段对话先对照本项目和全局的活跃技能、草稿以及本次会话已提出的变更。按触发条件、目标、操作和验收方式判断是否同一流程。按对话相关性选取最多 25 条，另用有限篇幅提供完整步骤、避坑和验证命令。已覆盖就跳过，常规执行、一次性查询、静态问答不建技能。只有新目标才新建。

依赖仓库、业务规则或专用服务时选项目。换一个项目仍能原样执行的流程可选全局，例如用户级软件设置。范围不确定时选项目，无法确定项目根时跳过项目技能创建。项目技能和规则保存在库中，由对应项目的会话加载，不向仓库写文件。旧版分发到全局的项目副本在下次同步时按清单清理，库内原件保留。

### 状态流转规则（`apply_skill_actions` + `skill_lifecycle_step`）

1. **`Create`**：校验 `name`、`use_when`、`steps.len() >= 2` 且不含密钥格式；同范围按标识、触发描述及实际步骤查重。重名不能覆盖原流程，原步骤顺序完整保留时可补充缺失步骤；`confidence == "high"` 且有可核验的操作与验收证据、未达作用域活跃上限时直接写为 `status: active`，否则先写为 `status: draft`。
2. **`Draft -> Active`**：自动 Skill（`managed: auto`）在夜间/生命周期检查中被用户采纳 **1 次**（`PROMOTE_ADOPTED_AUTO = 1`；经验卡长出的传统 Skill 保持 `PROMOTE_ADOPTED = 2`）或后续反思给出 `Update { promote: true }` 即转正为 `active`。
3. **`Update`**：按 `skill_id` 或 `slug` 匹配且要求 `managed == "auto"`；默认补充步骤和避坑，内容与状态不变时不写入。精简时必须读到完整候选，传入与当前版本一致的 `rewrite_version`、理由、完整步骤、避坑和验证命令。可用空数组和空字符串明确移除过时的避坑和验证命令。有效更新保留原 ID 和出处并递增版本。
4. **`Merge`**：仅合并同范围的自动技能。保留原步骤顺序、避坑和验证。步骤顺序冲突时跳过合并。先写入 `keep_id` 并置 `drop_ids` 为 `status: superseded`、`superseded_by: "[[...]]"`。
5. **`Retire`**：仅对 `managed == "auto"` 生效，置为 `status: retired`；自动草稿若达到 45 天或提出 4 次仍零采纳，同样自动撤回。

所有自动 Skill 变更均写入 `90 系统文件/自动化/记忆变更记录.md` 并生成 `[lmemory-run <rid>]` Git 提交，可通过 `lmemory skills undo <rid>` 一键回滚。

---

## 3. 归属隔离与四道结构性防线

1. **宿主目录双锁隔离（`sync_auto_skills_to_hosts`）**：
   - 仅分发全局技能和通用防错汇总。仅当目录已存在（或通过 `LMEMORY_SKILL_SYNC_DIRS` / `--dest` 显式指定）时同步；
   - 仅写入与清理同时满足「`lmemory-auto-` 前缀 + 不含路径穿越字符 + 登记在目标目录 `.lmemory-auto-skills.json` 清单内」的子目录；
   - 用户手工安装的 Skill 及 `lmemory skills export`（`.lmemory-skills-export.json`）托管目录**零接触、绝不误删或覆盖**。
2. **定时 SOP 模板拦截（`is_scheduled_sop_template_session`）**：单轮/双轮（`<= 2` 轮）长定时提示词（`>= 120` 字符且命中 `>= 2` 个 SOP 信号，如 `请严格按`、`should_skip_run`、`SKILL.md`、`防限流` 等）且后续无人工纠错线索时跳过反思提炼。
3. **跨项目防串扰硬降级（`has_project_specific_leak` & `is_container_parent_dir`）**：
   - 标为 `global` 的新技能若包含当前项目名、项目路径或“本仓库”等限定词，会降为 `project`。用户级配置目录（如 `~/.config/` 和 `~/.pi/agent/`）本身不触发降级。向全局技能写入项目专用内容的更新或合并会被拒绝。
   - 项目技能经 `lmemory_skill` 读取或采纳时传 `id` 和当前目录绝对路径 `cwd`。范围按调用者提供的目录筛选，未传目录只能匹配全局。CLI 管理员仍可按 ID 查看库内原件。
   - 非 Git 仓库的容器父目录（`projects`/`repos`/`workspace` 等）不作为具体项目名落盘。
4. **Antigravity `agy-hook stop` 节流**：
   - `agy-hook stop` 默认仅本地同步会话摘录（`import_single_file_local`，0 次大模型调用）；
   - 仅当新增轮次命中人工纠错/建议线索，或距离上次反思累计新轮次 `>= LMEMORY_AGY_STOP_MIN_TURNS`（默认 `4`）且冷却时间 `>= LMEMORY_AGY_STOP_COOLDOWN_SECS`（默认 `300` 秒）时才触发反思；`agy-hook end` 会话结束总是触发。

---

## 4. 相关环境变量与命令

| 变量 / 命令 | 默认值 | 说明 |
|---|---|---|
| `LMEMORY_SESSION_REFLECT` | `auto`（`LlmOrLocal`） | 设为 `local` 仅跑本地规则提取，设为 `0`/`off` 关闭对话后反思 |
| `LMEMORY_AUTO_SKILL_SYNC` | `0`（关闭） | 设为 `1`/`on` 开启自动同步至宿主 Skill 目录；默认关闭以免自动技能占用常驻上下文 |
| `LMEMORY_AUTO_SKILL_SYNC_DRAFTS` | `0`（关闭） | 设为 `1` 时连同 `draft` 自动 Skill 一起同步到宿主目录 |
| `LMEMORY_SKILL_SYNC_DIRS` | 空（自动探测已存在宿主目录） | 显式指定自动同步目标目录列表（路径分隔符分隔） |
| `LMEMORY_AGY_STOP_MIN_TURNS` / `LMEMORY_AGY_STOP_COOLDOWN_SECS` | `4` / `300` | `agy-hook stop` 普通轮次触发反思的最小新增轮数与冷却秒数 |
| `lmemory skills sync [--dest DIR]` | — | 手动触发一次受管自动 Skill 与全局防错汇总同步到宿主目录 |
| `lmemory skills undo <run>` | — | 按 `[lmemory-run <run>]` 撤销一轮自动 Skill 变更 |
