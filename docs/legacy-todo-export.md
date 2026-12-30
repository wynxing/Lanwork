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

## 设置入口（已在 `feat/211-legacy-export-ui` 接入）

在「设置 → 数据」分组的备份列表下方提供两个独立只读入口，与现有「备份」「导出」「导入」并列且保持原行为不变（#211 当前不移除「待办」分类或任何待办功能）：

- **历史待办 / 「导出历史待办」：** 每次显式进入/重进「数据」、切换数据目录或完成导入后，在后台线程调用 `BackupCommands::inspect_legacy_todos()`（按递增序号丢弃过期回包，不在每次渲染时读盘，避免同目录新增待办后沿用旧空库缓存）。无本地历史待办时显示「没有可导出的历史待办」并禁用导出按钮；存在异常文件或历史隔离文件时保持可点并提示风险。点击后打开非覆盖保存对话框（建议文件名 `lanwork-legacy-todos-YYYYMMDD.json`），在后台调用 `export_legacy_todos`。
- **从旧备份提取 / 「选择备份 ZIP」：** 即使当前数据目录零待办或正在检查也始终可见且空闲时可用。点击后先后选择已有备份/导出 ZIP 与保存路径，在后台调用 `export_legacy_todos_from_package`，不导入、不还原、不改动当前数据目录。
- **反馈与互斥：**
  - 本地可用性与旧备份 ZIP 提取结果分列展示（`历史待办` 行仅反映本地状态，`从旧备份提取` 行仅显示提取状态或错误，无常驻说明句）；检查未结束时完成的 ZIP 结果不会被迟到检查覆盖，ZIP 也不改写本地导出可用状态；取消对话框不清空既有状态。
  - 与迁移、备份、导出、导入、恢复共用忙碌互斥；确认导入期间同样禁用，避免状态交错。
  - 导出/提取成功展示摘要：`清单 X，待办 Y（已完成 Z，回收站 W），关联收纳 S 组`（`summary.shelf_links` 是含待办关联的收纳分组数，不是单条引用数）；内部队列计数保留在导出的 JSON `summary.pendingPurgeQueueCount` 中，不在正常界面显示实现术语。若 `quarantinedFiles` 非空，状态标示「导出不完整」或「提取不完整」并显示隔离文件数量。
  - 取消不写盘、不报错；目标已存在时拒绝覆盖并显示错误；检查失败标示「检查失败」以区分「导出失败」「提取失败」；遇到 `Partial` 或写盘失败时在数据页详情区展示一次可读错误与相对路径（不在底栏重复同一完整错误），不提示「导出成功」，也不修改原始数据。
  - 日志仅记录操作分类与必要计数（不含任何源/目标路径、相对路径或错误详情）。
  - 两个入口按钮支持 `Tab` 聚焦、`Enter`/`Space` 触发、`Esc` 放行，窄窗和高 DPI 下整页可滚动且详情文字自动换行。

## 后续待办（不在本批范围）

- 依据 #219 先在当前代码与固定数据夹具上留存含 10,000 条待办的基线记录。
- 规格确认后在后续 PR 移除待办页、搜索结果、提醒、托盘角标、待办悬浮窗、收纳关联区及旧分类，并将安静时段迁移至通用通知供扩展使用。
- 制定 `todo.read` / `todo.complete` 与外部 AI 待办接口的停用提示与兼容行为，同步更新 `docs/product.md`、`docs/tools.md`、`docs/external-ai.md`、`docs/architecture.md` 和 `README.md`。
- 补充 Windows 实机安装版/便携版通知行为、安静时段补发与旧通知点击安全处理的验证记录。
