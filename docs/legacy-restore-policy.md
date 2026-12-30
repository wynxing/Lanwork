# 退役后历史待办导入/恢复兼容策略（#211）

本文说明待办退役后应用层可选用的历史待办保护恢复路径（无界面前置改动）。本改动不移除现有待办功能，不改变现有 `BackupCommands::import` 的整库替换语义，也不修改产品规格、设置界面或 `#219` 测量路径。

## 接口与共存策略

- 现有入口 `BackupCommands::import(&self, package, now_ms)` 保持整库替换语义不变，继续兼容现有调用方。
- 新增可选入口（与现有 `import` 共用内部 `apply` 与 `import_holding` 实现）：
  - `BackupCommands::inspect_preserving_legacy_todos(&self, package) -> Result<LegacySafeImportPreview, BackupError>`：只读预览，不写盘、不创建备份（保留 `#230` 兼容）。
  - `BackupCommands::import_preserving_legacy_todos(&self, package, now_ms) -> Result<LegacySafeImportOutcome, BackupError>`：执行受保护恢复，返回 `overview`、`rollback_backup`（`backups/import-<now_ms>.zip` 路径）和 `LegacyTodoRestoreReport`（保留 `#230` 兼容）。
  - `BackupCommands::prepare_import_preserving_legacy_todos(&self, package) -> Result<LegacySafeImportConfirmation, BackupError>`：只读预览并返回绑定本次预览的受保护确认凭据（私有字段封装包原始字节 SHA-256、数据目录身份、本地历史快照指纹及确认报告，供后续应用确认链路接入）。
  - `BackupCommands::confirm_import_preserving_legacy_todos(&self, package, confirmation, now_ms) -> Result<LegacySafeImportOutcome, BackupError>`：执行绑定预览的受保护恢复。
  - `restore_report_text(&LegacyTodoRestoreReport) -> String`：供界面或调用方直接展示的结果摘要。
- `todos/*.json` 和 `todo-float.json` 继续保留在常规备份与导出白名单中。

## 预览绑定与确认保护（`prepare` / `confirm`）

为防止「只读预览 → 用户确认」期间源压缩包被同路径替换、篡改、损坏，或本机历史/数据目录发生漂移，后续应用层应优先使用预览绑定入口：

1. **单次读取与原始字节 SHA-256 绑定**：`prepare_import_preserving_legacy_todos` 读取一次 ZIP 并计算原始字节 SHA-256；`confirm_import_preserving_legacy_todos` 对 `package` 只做一次读取，先核对实际即将应用的同一次读取字节 SHA-256 与预览凭据一致，再从该内存缓冲直接解析与执行导入，校验后绝不再次读取 ZIP。不依赖路径字符串、修改时间、文件大小或概览计数判定一致（可准确拦截同名空包替换、同概览不同便签正文/不同工具脚本及字节损坏）。
2. **写锁内状态复核**：在 `Store::with_write_lock` 内重新校验：
   - 数据目录身份（词法绝对路径与规范化真实路径）与预览时一致（拦截 `data_dir` 迁移、跨库确认及符号链接切换）；
   - 本地历史待办、`todo-float.json`、收纳关联与 `todo-purge-pending.json` 仍可严格读取且无新增损坏；
   - 本地历史快照指纹（覆盖合法历史文件原字节、收纳关联、`todo-purge-pending.json` 计数与已隔离文件清单）及 `LegacyTodoRestoreReport` 处理决策与确认时完全一致。
3. **写前拒绝**：上述任一校验失败（包内容变化/损坏、数据目录变化、本地历史变化或损坏）时，均在创建 `backups/import-*.zip` 回滚包、写入 `import.pending` 或修改任何磁盘文件前直接返回明确错误（要求重新预览）；既有回滚包冲突时仍保持非覆盖原子递增行为（`-1.zip`、`-2.zip`…），失败路径不触发回滚包创建。
4. **私有封装与取消**：`LegacySafeImportConfirmation` 所有内部字段私有（仅提供只读访问器 `preview()`、`package_sha256()`、`package_sha256_hex()`、`data_dir()`），取消时直接丢弃即可，零写入。既有 `inspect_preserving_legacy_todos`、`import_preserving_legacy_todos` 与 `import` API 保持完全兼容。

## 恢复规则（写入与删除两个分支）

以下规则按「本地历史快照是否为空」判定，覆盖 `todos/*.json`、`todo-float.json` 以及对应既有隔离文件（`todos/*.corrupt-*`、`todo-float.json.corrupt-*`）：

| 本地状态 | 包内状态 | 写入分支 | 删除分支 | `disposition` |
| :--- | :--- | :--- | :--- | :--- |
| 空 | 无 | 不适用 | 不适用 | `NoneInEither` |
| 空 | 有（含零条目清单或 `todo-float.json`） | 原字节恢复 `todos/*.json` 与 `todo-float.json`（保留未知字段） | 无本地旧文件 | `RestoredFromPackage` |
| 非空 | 无 | 跳过 | 保留全部本地 `todos/*.json` 与 `todo-float.json`，不删除 | `PreservedLocal` |
| 非空 | 有（同名同字节） | 跳过（记入 `unchanged_files`） | 保留全部本地旧文件 | `PreservedLocal` |
| 非空 | 有（同名不同字节 / 包内独有） | 跳过，不覆盖、不混入（记入 `conflicts`） | 保留全部本地旧文件 | `PreservedLocalWithConflicts` |

补充说明：

- **零待办清单**：只要 `todos/inbox.json` 文件存在（即使 `items` 为空），本地即视为非空，避免用包内非空清单静默覆盖本地已清空的清单。
- **仅存在 `todo-float.json`**：同样视为本地非空，不会被空包删除、不会被同名包覆盖，也不会把包内 `todos/*.json` 混入本机。
- **冲突与直接提取途径**：`PreservedLocalWithConflicts` 明确区分 `LegacyConflictKind::DifferentContent`（同名不同字节）和 `LegacyConflictKind::PackageOnlyNotApplied`（包内独有未混入）。仅当包内确实包含 `todos/*.json` 时 `package_has_extractable_todos` 才为真，此时用户或应用层可直接调用现有 `BackupCommands::export_legacy_todos_from_package(package, dest, now_ms)` 从 ZIP 只读提取历史待办；若仅 `todo-float.json` 冲突，`package_has_extractable_todos` 为假，摘要不提示可从 ZIP 提取悬浮窗。

## 收纳关联与便签策略

- 便签（`notes/*.json`）与收纳（`shelves/*.json`）仍按确认范围从导入包原字节恢复，保留旧版单条 `todoId`、`todoIds`、`noteIds` 及未知字段。
- **不做自动重绑**：不会把导入前的旧 `todoId`/`todoIds` 强行拼接或改写到导入后的收纳分组上，避免因分组改名、删改或重新编排导致错误绑定。
- **导入前原始关联可取回**：`import_holding` 仍在替换前通过 `collect_raw` 生成精确原始字节回滚包（默认 `backups/import-<now_ms>.zip`，若同名文件已存在则通过 `storage::atomic_write_new` 非覆盖原子发布自动递增为 `import-<now_ms>-1.zip`、`-2.zip`…，绝不覆盖既有回滚包或同路径源包），具体路径在结果 `rollback_backup` 中返回。导入前的原始 `todos/`、`todo-float.json`、`shelves/`（含旧 `todoId` 原字段）均可从该回滚包中取回，并可通过 `export_legacy_todos_from_package(&rollback_backup, dest, now_ms)` 只读提取。
- 报告显式区分并记录：
  - `pre_import_shelves_with_todo_links`、`pre_import_shelf_links_changed`、`pre_import_shelf_links_changed_files`；
  - `orphaned_imported_shelf_todo_links`（导入收纳中指向最终本机待办集合里不存在 ID 的关联数）；
  - `uncertain_imported_shelf_todo_links` 与 `uncertain_imported_shelf_todo_link_files`（保留本机历史时，导入收纳指向与本机同 ID 但内容不同、包内未定义、或本机存在 `todos/*.corrupt-*` 导致来源不确定的待办关联数，提示用户对照原包核对，不混淆为孤立或已确认匹配）。

## 坏历史、隔离文件与 `import.pending` 回滚

- **坏历史严格拒绝**：在写入 `import.pending` 或修改任何磁盘文件前，对本机与包内的 `todos/*.json`、`todo-float.json`、`shelves/*.json` 与本机 `todo-purge-pending.json` 进行严格审计。遇到语法错误、非对象、不支持的 `schemaVersion`（含 `todo-purge-pending.json` 的非 1 版本，不影响 `#229` 只读导出原有的宽容告警）、非法待办文件名、非 UTF-8 文件名、`items`/`completed`/`deletedAt`/`todoId`/`todoIds`/`ids` 类型异常，`todo-float.json` 的 `floatWindow`/`floatDock`/`floatStack`/`floatShown` 格式异常，或读取失败时，直接返回 `BackupError`，不跳过、不改写、不报告为完整/清空/隔离；可缺省/null 字段与未知扩展字段均允许并原样保留。
- **既有隔离文件**：`todos/*.corrupt-*` 与 `todo-float.json.corrupt-*` 保持原样、不读取、不删除，并使本地视为非空、`complete` 为 `false`，防止静默伪装为完整历史或空库。
- **`import.pending` 精确回滚不变**：导入期间写盘失败或启动恢复 `import.pending` 时，仍走 `ApplyMode::ExactRollback`，按 `backups/import-<now_ms>.zip` 的原字节恢复并清除新增文件，不清除密钥。
- **写盘完成后的内存重载失败（`BackupError::ReloadAfterImport`）**：受保护恢复（`confirm_import_preserving_legacy_todos` 与 `import_preserving_legacy_todos`）在 `import_holding` 已经替换磁盘、清除 `import.pending` 并生成回滚包之后，若 `Store::reload_memories()` 返回错误，不会再丢弃回滚包信息，而是返回 `BackupError::ReloadAfterImport { outcome: Box<LegacySafeImportOutcome>, source }`（不发布变更事件，避免订阅者读取失效内存）。调用方必须将其视为「已写入磁盘但部分未生效」：清除待确认凭据、展示实际 `rollback_backup` 相对路径与脱敏错误、不把失效内存缓存当作新配置重新应用、不按未写入重试或重开导入前工具窗口，并刷新历史待办检查。真正写前拒绝与 `import_holding` 内已回滚的失败仍返回原 `BackupError` 语义。

## 验证范围与边界

- 本 PR 仅修改 `crates/core/src/backup`、新增对应集成测试及本文档。
- 未改动 `crates/app` 设置页/导出界面、`docs/product.md`、待办行为及 `#219` 测量脚本。
- 验证在 Linux 环境通过 Rust 单测与集成测试（以及外部 `lanwork-211-upgrade-tests` 验收副本切换到新入口）完成；未涉及 Windows 外壳与 Toast 实机交互。

## 收纳兼容

旧组的 `todoIds` 为 `null` 时按缺省数组处理，保留 `todoId` 的单项关联。受保护恢复按收纳服务实际使用的模型校验分组，无法加载的内容在预览阶段拒绝。只读提取仍可从其他字段损坏的分组中找回可解析的历史关联。
