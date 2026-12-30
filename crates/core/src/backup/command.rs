//! 薄命令。规则在 [`super::service`]。

use std::path::{Path, PathBuf};

use super::error::BackupError;
use super::legacy_todos::{LegacyTodoExportError, LegacyTodoExportSummary};
use super::package::{PackageOverview, PackagePreview};
use super::service::{
    BackupService, LaunchBackup, LegacySafeImportConfirmation, LegacySafeImportOutcome,
    LegacySafeImportPreview, ListedBackup,
};
use crate::capture::CivilDate;
use crate::storage::{BootHooks, Store};

/// 设置页的备份、导出和导入调用这些命令。
#[derive(Clone, Debug)]
pub struct BackupCommands {
    service: BackupService,
}

impl BackupCommands {
    #[must_use]
    pub fn open(store: Store) -> Self {
        Self {
            service: BackupService::open(store),
        }
    }

    #[must_use]
    pub fn service(&self) -> &BackupService {
        &self.service
    }

    pub fn export(&self, dest: &Path, now_ms: i64) -> Result<PackageOverview, BackupError> {
        self.service.export(dest, now_ms)
    }

    pub fn backup_manual(&self, now_ms: i64) -> Result<PathBuf, BackupError> {
        self.service.backup_manual(now_ms)
    }

    /// 自动备份和手动备份，从新到旧。不含 `import-`。合计不超过 7 份。
    pub fn list_retained(&self) -> Result<Vec<ListedBackup>, BackupError> {
        self.service.list_retained()
    }

    pub fn backup_on_launch(
        &self,
        today: CivilDate,
        now_ms: i64,
    ) -> Result<LaunchBackup, BackupError> {
        self.service.backup_on_launch(today, now_ms)
    }

    pub fn inspect(&self, package: &Path) -> Result<PackagePreview, BackupError> {
        self.service.inspect(package)
    }

    /// 确认后的导入。结束后重载已打开的服务内存，再发布变更。
    pub fn import(&self, package: &Path, now_ms: i64) -> Result<PackageOverview, BackupError> {
        self.service.import(package, now_ms)
    }

    /// 退役后导入/恢复路径的只读预览。检查包内容与历史待办保留策略结果，不写盘。
    pub fn inspect_preserving_legacy_todos(
        &self,
        package: &Path,
    ) -> Result<LegacySafeImportPreview, BackupError> {
        self.service.inspect_preserving_legacy_todos(package)
    }

    /// 退役后导入/恢复路径的只读预览，并返回绑定本次压缩包原始字节 SHA-256、
    /// 数据目录与本地历史快照的受保护确认凭据（不写盘、不创建备份）。
    pub fn prepare_import_preserving_legacy_todos(
        &self,
        package: &Path,
    ) -> Result<LegacySafeImportConfirmation, BackupError> {
        self.service.prepare_import_preserving_legacy_todos(package)
    }

    /// 确认执行与只读预览绑定的受保护导入/恢复路径。
    ///
    /// 单次读取 `package` 并核对字节 SHA-256 与预览一致（校验后不再重读 ZIP）；
    /// 在写锁内核验数据目录与本地历史处理决策未变化且未损坏，否则在创建回滚包、
    /// `import.pending` 或改盘前直接拒绝并要求重新预览。
    /// 若磁盘替换已完成但随后的 `reload_memories` 失败，返回
    /// [`BackupError::ReloadAfterImport`] 并带回实际 `rollback_backup` 与报告。
    pub fn confirm_import_preserving_legacy_todos(
        &self,
        package: &Path,
        confirmation: &LegacySafeImportConfirmation,
        now_ms: i64,
    ) -> Result<LegacySafeImportOutcome, BackupError> {
        self.service
            .confirm_import_preserving_legacy_todos(package, confirmation, now_ms)
    }

    /// 待办退役后可选用的保护导入/恢复路径（保留现有 [`Self::import`] 的整库替换语义）。
    pub fn import_preserving_legacy_todos(
        &self,
        package: &Path,
        now_ms: i64,
    ) -> Result<LegacySafeImportOutcome, BackupError> {
        self.service.import_preserving_legacy_todos(package, now_ms)
    }

    /// 只读检查本地历史待办、收纳待办关联、待解除记录与隔离文件，不写盘、不改数据。
    pub fn inspect_legacy_todos(&self) -> Result<LegacyTodoExportSummary, LegacyTodoExportError> {
        self.service.inspect_legacy_todos()
    }

    /// 只读导出本地历史待办为独立可读 JSON。不覆盖已有文件，部分读取失败时返回错误。
    pub fn export_legacy_todos(
        &self,
        dest: &Path,
        now_ms: i64,
    ) -> Result<LegacyTodoExportSummary, LegacyTodoExportError> {
        self.service.export_legacy_todos(dest, now_ms)
    }

    /// 直接从已有备份或导出 ZIP 只读提取历史待办，不导入、不覆盖当前数据。
    pub fn export_legacy_todos_from_package(
        &self,
        package: &Path,
        dest: &Path,
        now_ms: i64,
    ) -> Result<LegacyTodoExportSummary, LegacyTodoExportError> {
        self.service
            .export_legacy_todos_from_package(package, dest, now_ms)
    }

    /// 把导入恢复注册到 [`crate::storage::Store::boot`]。
    pub fn register_boot_hooks(hooks: &mut BootHooks) {
        BackupService::register_boot_hooks(hooks);
    }
}
