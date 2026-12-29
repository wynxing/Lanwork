# 历史待办旧数据策略与导出前置设计（#211）

本文是 #211 的第一批无界面前置方案说明，明确移除待办功能前后的旧数据去向、后续设置入口建议，以及本批已落地的 core 只读导出能力。本批不移除任何现有功能，不改界面、提醒、配置或现有备份包格式，也不触碰 #219 的性能夹具与测量路径。

## 旧数据策略

1. **升级不静默删除。** 后续版本移除待办入口与后台行为时，保留磁盘上原有的 `todos/*.json`、`todo-float.json`、`reminder-sent.json`、`todo-purge-pending.json`，以及收纳分组 `shelves/*.json` 中的 `todoId`/`todoIds` 字段，不自动删除或改写。
2. **导出严格只读。** 历史待办导出不调用 `TodoCommands::boot()`，因此不会触发 30 天回收站自动清除、不会执行 `movedAt`/`currentSince` 去重修复，也不会把坏 JSON 改名隔离。原始文件在导出前后保持字节一致。
3. **无损保留全部待办历史与未知字段。** 以 JSON 对象直接读取并保留以下内容：
   - 全部清单与条目（含未完成、已完成、回收站、`everCompleted`、`generatedUntouched`、`generatedNext`）。
   - 日期、提醒、周期（含 `until`、`monthDay`）、排序（`order`）、当前标记（`current`、`currentSince`）、来源（`source`）、回收站来源清单（`originListId`、`deletedAt`）、移动时间（`movedAt`）与修订号（`revision`）。
   - 清单级和条目级的未知字段放入 `extraFields` 原样保留；嵌套对象（如 `recurrence`、`source`、`generatedNext`）按原始 JSON 值保留。
   - 若存在跨清单重复待办 id、多条 `current: true`、高于 1 的 `schemaVersion` 或文件 id 与 JSON `id` 不一致，不丢弃、不改写，全部保留并在 `warnings` 中标注。
   - 收纳关联从 `shelves/*.json` 只提取 `todoId`/`todoIds` 关联关系、分组 id、名称及是否混有便签关联的计数（`hasNoteLinks`、`noteLinkCount`），并保留指向不存在待办的孤立关联（`orphanedTodoIds`）。
   - 若存在 `todo-purge-pending.json`，它属于内部清除队列，不导出其中的待办 id；仅在摘要中记录聚合计数 `pendingPurgeQueueCount` 并在 `warnings` 中提示存在内部队列（不含任何 id）。原待办清单与收纳分组里的 `todoId`/`todoIds` 关联保持完整。
   - 若 `todos/` 或 `shelves/` 下存在既有 `*.corrupt-*` 隔离文件，只记录相对文件名到 `quarantinedFiles`，不读取文件内容、不改名。
4. **避免导出无关正文与密钥。** 导出流程不打开也不写入 `notes/*.json`、`config.json`、`external-ai.json`、`user-apps.json`、`search-usage.json`、`reminder-sent.json`、`todo-float.json`、`tool-enabled.json`、`tool-storage/*`、`tool-windows/*`、`tools/*`、`github/*`、`cache/*`、`logs/*`、`backups/*`、`import.pending`，也不读取环境变量或凭据管理器；收纳中的 `refs`、`webRefs` 与 `noteIds` 原值不写入导出文件。
5. **同时支持旧备份包只读提取。** 可复用现有 `backup::zipstore::read_stored` 与 `backup::package::inspect_files` 校验规则，直接从已有导出包或自动/手动备份 ZIP 中提取历史待办，无需先导入覆盖当前数据目录。现有备份 ZIP 格式保持不变。
6. **防覆盖、防污染源库与防部分失败误报。**
   - 输出格式为独立可读的 JSON（`format: "lanwork-legacy-todos"`, `formatVersion: 1`），无需解压即可查阅，也便于程序解析。
   - 两种来源（本地数据目录与备份 ZIP）均阻止导出到 `MayDolist`、`cache_dir`、`bootstrap.json`、数据目录自身、会被 Lanwork 当作数据的子目录（`todos`、`notes`、`shelves`、`tool-storage`、`tool-windows`、`tools`、`backups`、`logs`、`cache`、`github`）以及保留数据文件（`config.json`、`user-apps.json`、`search-usage.json`、`todo-float.json`、`todo-purge-pending.json`、`reminder-sent.json`、`tool-enabled.json`、`external-ai.json`、`import.pending`），并解析符号链接/别名路径防止绕过；同时不拒绝合理的外部目标路径。
   - 目标文件已存在时直接拒绝（`AlreadyExists`），不覆盖既有导出。
   - 先写入同目录唯一临时文件（`create_new` 独占创建；若临时文件名撞车则有限重试，绝不删除非本次创建的既有 `.tmp` 文件）并刷盘，再以非覆盖方式原子发布（非 Windows 使用 `hard_link` 后删除临时文件；Windows 使用不带 `MOVEFILE_REPLACE_EXISTING` 的 `MoveFileExW`）。仅清理本次独占创建的临时文件，目标路径不留半成品。
   - 默认严格模式：若任一 `todos/*.json`、`shelves/*.json` 或 `todo-purge-pending.json` 无法读取或解析，清单 `items` / 收纳待办关联字段类型异常，或条目 `completed`（缺省或 `null` 仍按旧版兼容视为未完成）不是布尔值、`deletedAt`（缺省或 `null` 视为未进回收站）不是整数时间戳，返回 `Partial` 错误且不写出目标文件，避免把异常记录改写或把部分失败误报为成功。错误与 `unreadableFiles` 不包含原始文件内容。
   - 既有隔离文件（`*.corrupt-*`）会记入 `quarantinedFiles` 并使导出结果 `summary.complete` 为 `false`，不静默伪装为完整导出。

## 后续设置入口建议（供后续 UI PR 确认）

本批不改动界面。待 #219 基线留存、规格确认后，建议后续界面 PR 按以下方式接入：

- **位置：** 放在「设置 → 数据」分组中，与现有的「备份」「导出」「导入」并列（#211 移除「待办」分类后，安静时段移至通用通知，旧待办导出留在数据管理处）。
- **显隐建议：** 调用 `BackupCommands::inspect_legacy_todos()` 检测本地是否存在 `todos/*.json`、收纳里的 `todoId`/`todoIds`、待解除清除记录或隔离文件。存在时显示「导出历史待办」按钮；不存在时可隐藏或仅在有数据时显示（或保留次要入口并提示「没有可导出的历史待办」）。
- **交互建议：**
  - 点击后打开系统保存文件对话框，默认文件名建议如 `lanwork-legacy-todos-YYYYMMDD.json`。
  - 目标已存在时提示更换文件名或由用户明确另存，底层仍默认拒绝覆盖。
  - 导出成功后展示数量摘要：`清单 X，待办 Y（已完成 Z，回收站 W），收纳关联 S`；若 `quarantinedFiles` 非空，明确提示存在未读取的历史隔离文件。
  - 若遇到 `Partial` 或写盘失败，直接显示失败文件相对路径与原因，不提示「导出成功」，也不修改原始数据。
  - 若用户仅保留了旧版本备份 ZIP，可后续补「从备份提取历史待办」入口，复用 `BackupCommands::export_legacy_todos_from_package`。

## 后续待办（不在本批范围）

- 依据 #219 先在当前代码与固定数据夹具上留存含 10,000 条待办的基线记录。
- 规格确认后在后续 PR 移除待办页、搜索结果、提醒、托盘角标、待办悬浮窗、收纳关联区及旧分类，并将安静时段迁移至通用通知供扩展使用。
- 制定 `todo.read` / `todo.complete` 与外部 AI 待办接口的停用提示与兼容行为，同步更新 `docs/product.md`、`docs/tools.md`、`docs/external-ai.md`、`docs/architecture.md` 和 `README.md`。
- 补充 Windows 实机安装版/便携版通知行为、安静时段补发与旧通知点击安全处理的验证记录。
