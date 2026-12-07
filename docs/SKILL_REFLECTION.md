# 对话后反思与分层自动 Skill 生命周期（`SKILL_REFLECTION`）

本文档说明 Lmemory 在对话结束后如何调用大模型分析当轮内容，将产出分层沉淀为**可复用可执行 Skill** 与**轻量防错规则**，并在后续每次有效对话后持续更新、合并、退役或删除对应资产。

---

## 1. 分层承载模型

| 层级 | 存储位置（Vault 真相源） | 适用条件 | 宿主同步产物 |
|---|---|---|---|
| **多步骤可执行 Skill** | `02 经验与方法/技能/`（`type: lmemory-skill`, `managed: auto`, `slug: lmemory-auto-*`） | `steps.len() >= 2`，含具体命令/排错路径/验证方式 | 活跃（`status: active`）或显式开启草稿同步时，导出为 `<dest>/lmemory-auto-<slug>/SKILL.md` |
| **聚合防错规则 / 红线** | `02 经验与方法/防错规则/{通用,项目/<proj>}/`（`type: guardrail`） | 1–2 句（`<= 120` 字）工程约束或单点纠错 | 全局 `active` 规则聚合写入单个 `<dest>/lmemory-auto-global-guardrails/SKILL.md`（不按条建目录） |
| **决策 / 事实 / 偏好 / 会话内取代** | 原会话摘录页 `05 时间日志/会话摘录/*.md` 的 `## 定了什么、改了什么（模型提炼）` | 对话内配置变更、架构选型、事实 | 供 `SessionStart` 近期决策与 `lmemory_ask` 检索使用 |

活跃自动 Skill 容量上限：全局 `AUTO_SKILL_GLOBAL_CAP = 15`，单项目 `AUTO_SKILL_PROJECT_CAP = 5`；达到上限后仅以 `draft` 留库，需先合并或退役旧 Skill。

---

## 2. 强类型 `SkillAction` 与生命周期状态机

`reflect_from_turns_llm`（`src/extract.rs`）在调用模型前会注入当前库内活跃防错规则与非死亡自动托管 Skill 摘要（`active_guardrails_context_for_prompt`、`auto_skills_context_for_prompt`），强制模型输出 JSON：

```json
{
  "items": [
    {"kind": "decision|fact|preference|correction|guardrail", "scope": "project|global", "entity": "...", "slot": "...", "value": "...", "old_value": "...", "when": "...", "category": "wrong_edit|bad_advice|missing_test|better_practice|process_rule", "ts": "HH:MM", "turn_idx": 1, "aliases": "..."}
  ],
  "skill_actions": [
    {"action": "noop|create|update|merge|retire", "...": "..."}
  ]
}
```

### 状态流转规则（`apply_skill_actions` + `skill_lifecycle_step`）

1. **`Create`**：校验 `name`、`use_when`、`steps.len() >= 2` 且不含密钥格式；同作用域按 `slug` 或近义匹配去重，命中则转为原地更新；`confidence == "high"` 且未达作用域活跃上限时直接写为 `status: active`，否则先写为 `status: draft`。
2. **`Draft -> Active`**：自动 Skill（`managed: auto`）在夜间/生命周期检查中被用户采纳 **1 次**（`PROMOTE_ADOPTED_AUTO = 1`；经验卡长出的传统 Skill 保持 `PROMOTE_ADOPTED = 2`）或后续反思给出 `Update { promote: true }` 即转正为 `active`。
3. **`Update`**：按 `skill_id` 或 `slug` 匹配且要求 `managed == "auto"`；增量保留原有 `steps`/`pitfalls`/`verify_cmd` 中未重传的段落，追加新坑点与出处记录，版本号 `version + 1`。
4. **`Merge`**：将 `drop_ids`（仅限 `managed == "auto"`）的内容并入 `keep_id` 并置 `drop_ids` 为 `status: superseded`、`superseded_by: "[[...]]"`。
5. **`Retire`**：仅对 `managed == "auto"` 生效，置为 `status: retired`；若 45 天或提出 4 次零采纳同样自动撤回。

所有自动 Skill 变更均写入 `90 系统文件/自动化/记忆变更记录.md` 并生成 `[lmemory-run <rid>]` Git 提交，可通过 `lmemory skills undo <rid>` 一键回滚。

---

## 3. 归属隔离与四道结构性防线

1. **宿主目录双锁隔离（`sync_auto_skills_to_hosts`）**：
   - 仅当目录已存在（或通过 `LMEMORY_SKILL_SYNC_DIRS` / `--dest` 显式指定）时同步；
   - 仅写入与清理同时满足「`lmemory-auto-` 前缀 + 不含路径穿越字符 + 登记在目标目录 `.lmemory-auto-skills.json` 清单内」的子目录；
   - 用户手工安装的 Skill 及 `lmemory skills export`（`.lmemory-skills-export.json`）托管目录**零接触、绝不误删或覆盖**。
2. **定时 SOP 模板拦截（`is_scheduled_sop_template_session`）**：单轮/双轮（`<= 2` 轮）长定时提示词（`>= 120` 字符且命中 `>= 2` 个 SOP 信号，如 `请严格按`、`should_skip_run`、`SKILL.md`、`防限流` 等）且后续无人工纠错线索时跳过反思提炼。
3. **跨项目防串扰硬降级（`has_project_specific_leak` & `is_container_parent_dir`）**：
   - LLM 标为 `global` 的防错规则或 `SkillAction::Create` 若包含本机路径（`/Users/...`、`/home/...`、`~/....`、`src/...` 等）或当前项目名，代码层强制降级为 `project`；
   - 非 Git 仓库的容器父目录（`projects`/`repos`/`workspace` 等）不作为具体项目名落盘。
4. **Antigravity `agy-hook stop` 节流**：
   - `agy-hook stop` 默认仅本地同步会话摘录（`import_single_file_local`，0 次大模型调用）；
   - 仅当新增轮次命中人工纠错/建议线索，或距离上次反思累计新轮次 `>= LMEMORY_AGY_STOP_MIN_TURNS`（默认 `4`）且冷却时间 `>= LMEMORY_AGY_STOP_COOLDOWN_SECS`（默认 `300` 秒）时才触发反思；`agy-hook end` 会话结束总是触发。

---

## 4. 相关环境变量与命令

| 变量 / 命令 | 默认值 | 说明 |
|---|---|---|
| `LMEMORY_SESSION_REFLECT` | `auto`（`LlmOrLocal`） | 设为 `local` 仅跑本地规则提取，设为 `0`/`off` 关闭对话后反思 |
| `LMEMORY_AUTO_SKILL_SYNC` | `1`（开启） | 设为 `0`/`off` 关闭自动同步至宿主 Skill 目录 |
| `LMEMORY_AUTO_SKILL_SYNC_DRAFTS` | `0`（关闭） | 设为 `1` 时连同 `draft` 自动 Skill 一起同步到宿主目录 |
| `LMEMORY_SKILL_SYNC_DIRS` | 空（自动探测已存在宿主目录） | 显式指定自动同步目标目录列表（路径分隔符分隔） |
| `LMEMORY_AGY_STOP_MIN_TURNS` / `LMEMORY_AGY_STOP_COOLDOWN_SECS` | `4` / `300` | `agy-hook stop` 普通轮次触发反思的最小新增轮数与冷却秒数 |
| `lmemory skills sync [--dest DIR]` | — | 手动触发一次受管自动 Skill 与全局防错汇总同步到宿主目录 |
| `lmemory skills undo <run>` | — | 按 `[lmemory-run <run>]` 撤销一轮自动 Skill 变更 |
