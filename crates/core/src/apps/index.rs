//! 先加载缓存，再在后台重建。目录和注册表变化触发系统来源重建。
//!
//! `refresh` 是整表重建，设置页和应用墙在后台线程调用，不阻塞界面。
//! 便携应用、别名和隐藏来自调用方传入的用户目录，不从 Windows 枚举。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::search::{FieldInput, FieldRole, HitKind, MatchIndex, hit_kind_rank};

use super::cache::{self, CacheLoad, CacheStatus};
use super::catalog::{self, HiddenApp, UserCatalog};
use super::model::{
    AppEntry, AppSource, LaunchTarget, SourceAttempt, SourceError, SourceSnapshots,
    apply_source_results, launch_key,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppHit {
    pub entry: AppEntry,
    pub kind: HitKind,
    pub score: u32,
}

/// 应用墙上的一条。没有过滤时 `kind` 为空。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallEntry {
    pub entry: AppEntry,
    pub kind: Option<HitKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshReport {
    pub entry_count: usize,
    pub errors: Vec<SourceError>,
    pub cache_saved: bool,
    pub cache_error: Option<String>,
    pub elapsed: Duration,
}

/// 手动刷新后显示给用户的状态文字和是否出错。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshFeedback {
    pub status: String,
    pub is_error: bool,
}

#[must_use]
pub fn format_refresh_feedback(result: &Result<RefreshReport, String>) -> RefreshFeedback {
    match result {
        Err(message) => RefreshFeedback {
            status: format!("刷新失败：{message}"),
            is_error: true,
        },
        Ok(report) if !report.errors.is_empty() => {
            let mut names: Vec<&'static str> = Vec::new();
            for error in &report.errors {
                let name = error.source.display_name();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            RefreshFeedback {
                status: format!("{}刷新失败，已保留上次结果", names.join("、")),
                is_error: true,
            }
        }
        Ok(report) if report.cache_error.is_some() => RefreshFeedback {
            status: format!("已刷新 {} 个应用，缓存未保存", report.entry_count),
            is_error: true,
        },
        Ok(report) => RefreshFeedback {
            status: format!("已刷新 {} 个应用", report.entry_count),
            is_error: false,
        },
    }
}

#[derive(Debug)]
pub enum IndexError {
    WorkerStopped,
    Timeout,
    MissingEnv,
    UnsupportedPlatform,
    Spawn(String),
    NotIndexed,
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WorkerStopped => write!(f, "应用索引线程已停止"),
            Self::Timeout => write!(f, "应用索引刷新超时"),
            Self::MissingEnv => write!(f, "缺少 LOCALAPPDATA"),
            Self::UnsupportedPlatform => write!(f, "应用索引的系统枚举只在 Windows 上可用"),
            Self::Spawn(message) => write!(f, "应用索引线程没有启动: {message}"),
            Self::NotIndexed => write!(f, "应用不在索引里"),
        }
    }
}

impl std::error::Error for IndexError {}

pub(crate) trait SourceEnumerator: Send {
    fn enumerate(&mut self, source: AppSource) -> Result<Vec<AppEntry>, String>;
    fn watch_directories(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    /// 非递归监视的目录，只关心顶层子目录或文件的增删（例如商店包目录、执行别名目录）。
    fn watch_shallow_directories(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    /// 是否监视系统注册表里的商店包、App Paths 与卸载登记变化。测试替身默认关闭。
    fn watch_system_registry(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RebuildKind {
    All,
    System,
    StartMenu,
    User,
}

// 同一批请求共享发布结果。后续自动刷新不能覆盖已完成请求的回执。
type Ticket = Arc<OnceLock<RefreshReport>>;

struct Msg {
    ticket: Option<Ticket>,
    kind: RebuildKind,
    shutdown: bool,
}

struct Published {
    entries: Vec<AppEntry>,
    match_index: MatchIndex,
}

struct Gate {
    latest: Ticket,
    stopped: bool,
}

type PublishedCallback = Arc<dyn Fn() + Send + Sync>;

struct Shared {
    published: RwLock<Published>,
    catalog: RwLock<UserCatalog>,
    gate: Mutex<Gate>,
    cv: Condvar,
    cache_path: PathBuf,
    revision: AtomicU64,
    on_published: Mutex<Option<PublishedCallback>>,
}

/// 可跨线程持有的刷新句柄。等待枚举完成时不占用外部应用查询锁，避免阻塞搜索条和应用墙。
#[derive(Clone)]
pub struct AppRefreshHandle {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
}

impl AppRefreshHandle {
    /// 只重建开始菜单来源，并等到这次重建结束。
    pub fn refresh_start_menu(&self) -> Result<RefreshReport, IndexError> {
        let ticket = submit_rebuild(&self.tx, &self.shared, RebuildKind::StartMenu)?;
        wait_ticket(&self.shared, ticket, Duration::from_secs(30))
    }

    /// 重新枚举全部来源并替换缓存。
    pub fn refresh(&self) -> Result<RefreshReport, IndexError> {
        let ticket = submit_rebuild(&self.tx, &self.shared, RebuildKind::All)?;
        wait_ticket(&self.shared, ticket, Duration::from_secs(180))
    }
}

pub struct AppIndex {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
    worker: Option<JoinHandle<()>>,
    cache_status: CacheStatus,
}

pub(crate) struct OpenOptions {
    pub cache_path: PathBuf,
    pub extra_shortcut_dir: Option<PathBuf>,
    pub watch: bool,
    pub background_rebuild: bool,
    pub debounce: Duration,
    pub enumerator: Option<Box<dyn SourceEnumerator>>,
    pub cache_log: Option<crate::storage::Log>,
    pub user_catalog: UserCatalog,
}

impl AppIndex {
    /// 从进程环境打开索引。缓存固定在 `%LOCALAPPDATA%\Lanwork\cache\apps.json`。
    /// 测量用快捷方式目录只读 `LANWORK_EXTRA_SHORTCUT_DIR`。
    pub fn open_from_process() -> Result<Self, IndexError> {
        let local = std::env::var("LOCALAPPDATA").map_err(|_| IndexError::MissingEnv)?;
        let local = local.trim();
        if local.is_empty() {
            return Err(IndexError::MissingEnv);
        }
        let cache_path = crate::storage::cache_dir(Path::new(local)).join(cache::CACHE_FILE_NAME);
        let extra = std::env::var(super::EXTRA_SHORTCUT_DIR_ENV)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        open_with(OpenOptions {
            cache_path,
            extra_shortcut_dir: extra,
            watch: true,
            background_rebuild: true,
            debounce: super::DEFAULT_DEBOUNCE,
            enumerator: None,
            cache_log: process_cache_log(),
            user_catalog: UserCatalog::default(),
        })
    }

    #[must_use]
    pub fn cache_status(&self) -> &CacheStatus {
        &self.cache_status
    }

    #[must_use]
    pub fn entries(&self) -> Vec<AppEntry> {
        read_lock(&self.shared.published).entries.clone()
    }

    /// 查显示名和备用名。已隐藏的启动目标不出现。同一条只留命中类型最前的一种。
    #[must_use]
    pub fn query(&self, text: &str) -> Vec<AppHit> {
        let published = read_lock(&self.shared.published);
        let hidden = hidden_keys(&self.shared.catalog);
        let hits = published.match_index.query(text);
        let mut chosen: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
        let mut out: Vec<AppHit> = Vec::new();
        for hit in hits {
            if let Some(&index) = chosen.get(&hit.id) {
                if let Some(slot) = out.get_mut(index)
                    && hit_kind_rank(hit.kind) < hit_kind_rank(slot.kind)
                {
                    slot.kind = hit.kind;
                    slot.score = hit.score;
                }
                continue;
            }
            let Some(entry) = published.entries.get(hit.id as usize) else {
                chosen.insert(hit.id, usize::MAX);
                continue;
            };
            if hidden.contains(&launch_key(&entry.target)) {
                chosen.insert(hit.id, usize::MAX);
                continue;
            }
            chosen.insert(hit.id, out.len());
            out.push(AppHit {
                entry: entry.clone(),
                kind: hit.kind,
                score: hit.score,
            });
        }
        out
    }

    /// 应用墙上的条目。保留面向用户的可启动来源（开始菜单、商店应用、便携应用）里未隐藏的应用，
    /// 不把 PATH 命令或只来自注册表 App Paths 的条目铺满墙。
    /// 空过滤按名称不区分大小写排列。
    /// 有过滤时走 [`Self::query`]，再只留面向用户的来源；命中类型靠前，同一种再按名称。
    /// 别名命中时显示名仍是索引里的名称。
    #[must_use]
    pub fn wall(&self, filter: &str) -> Vec<WallEntry> {
        let filter = filter.trim();
        if filter.is_empty() {
            let published = read_lock(&self.shared.published);
            let hidden = hidden_keys(&self.shared.catalog);
            let mut entries: Vec<AppEntry> = published
                .entries
                .iter()
                .filter(|entry| listed_on_wall(entry, &hidden))
                .cloned()
                .collect();
            entries.sort_by(|left, right| {
                cmp_wall_name(&left.name, &right.name, &left.target, &right.target)
            });
            return entries
                .into_iter()
                .map(|entry| WallEntry { entry, kind: None })
                .collect();
        }
        let mut hits = self.query(filter);
        hits.retain(|hit| hit.entry.source.is_wall_source());
        hits.sort_by(|left, right| {
            hit_kind_rank(left.kind)
                .cmp(&hit_kind_rank(right.kind))
                .then_with(|| {
                    cmp_wall_name(
                        &left.entry.name,
                        &right.entry.name,
                        &left.entry.target,
                        &right.entry.target,
                    )
                })
        });
        hits.into_iter()
            .map(|hit| WallEntry {
                entry: hit.entry,
                kind: Some(hit.kind),
            })
            .collect()
    }

    /// 当前内存中的用户目录。落盘由调用方 `save_user_catalog` 完成。
    #[must_use]
    pub fn user_catalog(&self) -> UserCatalog {
        read_lock(&self.shared.catalog).clone()
    }

    /// 替换用户目录，并只重建便携应用和别名。隐藏名单一并换成这份目录里的。
    pub fn set_user_catalog(&self, catalog: UserCatalog) -> Result<RefreshReport, IndexError> {
        *write_lock(&self.shared.catalog) = catalog;
        let ticket = self.submit(RebuildKind::User)?;
        self.wait(ticket, Duration::from_secs(30))
    }

    /// 按启动目标隐藏。应用不在当前索引里时返回 [`IndexError::NotIndexed`]。
    pub fn hide(&self, key: &str) -> Result<(), IndexError> {
        let key = key.trim();
        if key.is_empty() {
            return Err(IndexError::NotIndexed);
        }
        let name = {
            let published = read_lock(&self.shared.published);
            published
                .entries
                .iter()
                .find(|entry| launch_key(&entry.target) == key)
                .map(|entry| entry.name.clone())
        };
        let Some(name) = name else {
            return Err(IndexError::NotIndexed);
        };
        let mut catalog = write_lock(&self.shared.catalog);
        if catalog.hidden.iter().any(|item| item.launch_key == key) {
            return Ok(());
        }
        catalog.hidden.push(HiddenApp {
            launch_key: key.to_owned(),
            name,
        });
        Ok(())
    }

    /// 从隐藏名单去掉这个键。本来就没有时返回 `false`。
    pub fn restore(&self, key: &str) -> bool {
        let key = key.trim();
        let mut catalog = write_lock(&self.shared.catalog);
        let before = catalog.hidden.len();
        catalog.hidden.retain(|item| item.launch_key != key);
        catalog.hidden.len() != before
    }

    /// 设置页要列出的隐藏项。索引里还有同一键时，用当前显示名。
    #[must_use]
    pub fn hidden_apps(&self) -> Vec<HiddenApp> {
        let published = read_lock(&self.shared.published);
        let catalog = read_lock(&self.shared.catalog);
        catalog
            .hidden
            .iter()
            .map(|item| {
                let name = published
                    .entries
                    .iter()
                    .find(|entry| launch_key(&entry.target) == item.launch_key)
                    .map(|entry| entry.name.clone())
                    .unwrap_or_else(|| item.name.clone());
                HiddenApp {
                    launch_key: item.launch_key.clone(),
                    name,
                }
            })
            .collect()
    }

    /// 当前已发布的索引里有没有这个启动键。
    #[must_use]
    pub fn contains_launch_key(&self, key: &str) -> bool {
        let key = key.trim();
        if key.is_empty() {
            return false;
        }
        read_lock(&self.shared.published)
            .entries
            .iter()
            .any(|entry| launch_key(&entry.target) == key)
    }

    /// 开始菜单来源里有没有这个启动键。
    #[must_use]
    pub fn start_menu_has(&self, key: &str) -> bool {
        let key = key.trim();
        if key.is_empty() {
            return false;
        }
        read_lock(&self.shared.published)
            .entries
            .iter()
            .any(|entry| entry.source == AppSource::StartMenu && launch_key(&entry.target) == key)
    }

    /// 每次后台发布新快照时递增。
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }

    /// 新快照发布后回调，用于通知界面重载开着的应用墙与搜索条。回调在释放内部锁后执行。
    pub fn set_on_published(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        *lock_mutex(&self.shared.on_published) = Some(callback);
    }

    /// 取出不依赖外部查询锁的刷新句柄，供后台刷新线程使用。
    #[must_use]
    pub fn refresh_handle(&self) -> AppRefreshHandle {
        AppRefreshHandle {
            shared: Arc::clone(&self.shared),
            tx: self.tx.clone(),
        }
    }

    /// 只重建开始菜单来源，并等到这次重建结束。
    pub fn refresh_start_menu(&self) -> Result<RefreshReport, IndexError> {
        let ticket = self.submit(RebuildKind::StartMenu)?;
        self.wait(ticket, Duration::from_secs(30))
    }

    /// 重新枚举全部来源并替换缓存。
    pub fn refresh(&self) -> Result<RefreshReport, IndexError> {
        self.refresh_timeout(Duration::from_secs(180))
    }

    pub(crate) fn refresh_timeout(&self, timeout: Duration) -> Result<RefreshReport, IndexError> {
        let ticket = self.submit(RebuildKind::All)?;
        self.wait(ticket, timeout)
    }

    pub fn wait_idle(&self) -> Result<RefreshReport, IndexError> {
        let ticket = Arc::clone(&lock_mutex(&self.shared.gate).latest);
        self.wait(ticket, Duration::from_secs(180))
    }

    fn submit(&self, kind: RebuildKind) -> Result<Ticket, IndexError> {
        submit_rebuild(&self.tx, &self.shared, kind)
    }

    fn wait(&self, ticket: Ticket, timeout: Duration) -> Result<RefreshReport, IndexError> {
        wait_ticket(&self.shared, ticket, timeout)
    }
}

fn submit_rebuild(
    tx: &Sender<Msg>,
    shared: &Shared,
    kind: RebuildKind,
) -> Result<Ticket, IndexError> {
    let ticket = Ticket::default();
    let mut gate = lock_mutex(&shared.gate);
    tx.send(Msg {
        ticket: Some(Arc::clone(&ticket)),
        kind,
        shutdown: false,
    })
    .map_err(|_| IndexError::WorkerStopped)?;
    gate.latest = Arc::clone(&ticket);
    Ok(ticket)
}

fn wait_ticket(
    shared: &Shared,
    ticket: Ticket,
    timeout: Duration,
) -> Result<RefreshReport, IndexError> {
    let deadline = Instant::now() + timeout;
    let mut guard = lock_mutex(&shared.gate);
    loop {
        if let Some(report) = ticket.get() {
            return Ok(report.clone());
        }
        if guard.stopped {
            return Err(IndexError::WorkerStopped);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(IndexError::Timeout);
        }
        let (next, _) = shared
            .cv
            .wait_timeout(guard, deadline - now)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard = next;
    }
}

impl Drop for AppIndex {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg {
            ticket: None,
            kind: RebuildKind::All,
            shutdown: true,
        });
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) fn open_with(options: OpenOptions) -> Result<AppIndex, IndexError> {
    let loaded = cache::load_cache_logged(&options.cache_path, options.cache_log.as_ref());
    let cache_status = CacheStatus::from(&loaded);
    let initial_entries = match &loaded {
        CacheLoad::Loaded(entries) => entries.clone(),
        CacheLoad::Missing | CacheLoad::Discarded { .. } | CacheLoad::Unreadable => Vec::new(),
    };
    let snapshots = SourceSnapshots::from_entries(&initial_entries);
    let published = build_published(snapshots.merged());
    let report = RefreshReport {
        entry_count: published.entries.len(),
        errors: Vec::new(),
        cache_saved: false,
        cache_error: None,
        elapsed: Duration::ZERO,
    };
    let shared = Arc::new(Shared {
        published: RwLock::new(published),
        catalog: RwLock::new(options.user_catalog),
        gate: Mutex::new(Gate {
            latest: Arc::new(OnceLock::from(report)),
            stopped: false,
        }),
        cv: Condvar::new(),
        cache_path: options.cache_path,
        revision: AtomicU64::new(0),
        on_published: Mutex::new(None),
    });
    let (tx, rx) = mpsc::channel();
    if options.background_rebuild {
        submit_rebuild(&tx, &shared, RebuildKind::All)?;
    }
    let enumerator = match options.enumerator {
        Some(enumerator) => enumerator,
        None => default_enumerator(options.extra_shortcut_dir)?,
    };
    let worker_shared = Arc::clone(&shared);
    let worker_tx = tx.clone();
    let watch = options.watch;
    let debounce = options.debounce;
    let worker = thread::Builder::new()
        .name("lanwork-apps".to_owned())
        .spawn(move || {
            worker_main(
                rx,
                worker_tx,
                worker_shared,
                enumerator,
                snapshots,
                watch,
                debounce,
            );
        })
        .map_err(|err| IndexError::Spawn(err.to_string()))?;
    Ok(AppIndex {
        shared,
        tx,
        worker: Some(worker),
        cache_status,
    })
}

fn process_cache_log() -> Option<crate::storage::Log> {
    let paths = crate::storage::resolve_from_process().ok()?;
    crate::storage::Log::open(
        paths.data_dir.join("logs").join("app.log"),
        crate::storage::LogSettings::default(),
    )
    .ok()
}

fn default_enumerator(
    extra_shortcut_dir: Option<PathBuf>,
) -> Result<Box<dyn SourceEnumerator>, IndexError> {
    #[cfg(windows)]
    {
        Ok(Box::new(super::windows::WindowsSources::new(
            extra_shortcut_dir,
        )))
    }
    #[cfg(not(windows))]
    {
        let _ = extra_shortcut_dir;
        Err(IndexError::UnsupportedPlatform)
    }
}

fn worker_main(
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    mut enumerator: Box<dyn SourceEnumerator>,
    mut snapshots: SourceSnapshots,
    watch: bool,
    debounce: Duration,
) {
    let _notify = WorkerExit(Arc::clone(&shared));
    let watcher = if watch {
        let directories = enumerator.watch_directories();
        let shallow_directories = enumerator.watch_shallow_directories();
        let system_registry = enumerator.watch_system_registry();
        spawn_watcher(
            directories,
            shallow_directories,
            system_registry,
            tx,
            debounce,
        )
    } else {
        None
    };
    while let Some(batch) = recv_batch(&rx) {
        let shutdown = batch.iter().any(|msg| msg.shutdown);
        let rebuilds: Vec<&Msg> = batch.iter().filter(|msg| !msg.shutdown).collect();
        if !rebuilds.is_empty() {
            let kind = combine_kind(rebuilds.iter().map(|msg| msg.kind));
            let outcome = rebuild(
                &mut *enumerator,
                &mut snapshots,
                kind,
                &shared.cache_path,
                &shared,
            );
            publish(&shared, outcome, &rebuilds);
        }
        if shutdown {
            drop(watcher);
            break;
        }
    }
}

struct WorkerExit(Arc<Shared>);

impl Drop for WorkerExit {
    fn drop(&mut self) {
        let mut gate = lock_mutex(&self.0.gate);
        gate.stopped = true;
        drop(gate);
        self.0.cv.notify_all();
    }
}

fn recv_batch(rx: &Receiver<Msg>) -> Option<Vec<Msg>> {
    let first = rx.recv().ok()?;
    let mut batch = vec![first];
    while let Ok(extra) = rx.try_recv() {
        batch.push(extra);
    }
    Some(batch)
}

struct RebuildOutcome {
    entries: Vec<AppEntry>,
    report: RefreshReport,
}

fn combine_kind(kinds: impl Iterator<Item = RebuildKind>) -> RebuildKind {
    let mut all = false;
    let mut system = false;
    let mut start_menu = false;
    let mut user = false;
    for kind in kinds {
        match kind {
            RebuildKind::All => all = true,
            RebuildKind::System => system = true,
            RebuildKind::StartMenu => start_menu = true,
            RebuildKind::User => user = true,
        }
    }
    if all || ((system || start_menu) && user) {
        RebuildKind::All
    } else if system {
        RebuildKind::System
    } else if user {
        RebuildKind::User
    } else {
        RebuildKind::StartMenu
    }
}

fn rebuild(
    enumerator: &mut dyn SourceEnumerator,
    snapshots: &mut SourceSnapshots,
    kind: RebuildKind,
    cache_path: &Path,
    shared: &Shared,
) -> RebuildOutcome {
    let started = Instant::now();
    let sources: &[AppSource] = match kind {
        RebuildKind::All => &AppSource::ALL,
        RebuildKind::System => &AppSource::SYSTEM,
        RebuildKind::StartMenu => &[AppSource::StartMenu],
        RebuildKind::User => &[AppSource::Portable, AppSource::Alias],
    };
    let catalog = if sources
        .iter()
        .any(|source| matches!(source, AppSource::Portable | AppSource::Alias))
    {
        Some(read_lock(&shared.catalog).clone())
    } else {
        None
    };
    let mut attempts = Vec::with_capacity(sources.len());
    for source in sources {
        let result = if let Some(catalog) = &catalog
            && matches!(source, AppSource::Portable | AppSource::Alias)
        {
            Ok(user_source_entries(catalog, *source))
        } else {
            let result = catch_unwind(AssertUnwindSafe(|| enumerator.enumerate(*source)));
            match result {
                Ok(result) => result,
                Err(_) => Err("枚举中断".to_owned()),
            }
        };
        attempts.push(SourceAttempt {
            source: *source,
            result,
        });
    }
    let applied = apply_source_results(snapshots, &attempts);
    // 用户覆盖单独存储。否则重启后移除别名或恢复系统名称会读回已合并的旧值。
    let system = super::model::dedupe_entries(&[
        &snapshots.start_menu,
        &snapshots.app_paths,
        &snapshots.path,
        &snapshots.store,
    ]);
    let (cache_saved, cache_error) = match cache::save_cache(cache_path, &system) {
        Ok(()) => (true, None),
        Err(message) => (false, Some(message)),
    };
    RebuildOutcome {
        entries: applied.entries,
        report: RefreshReport {
            entry_count: 0,
            errors: applied.errors,
            cache_saved,
            cache_error,
            elapsed: started.elapsed(),
        },
    }
}

fn publish(shared: &Shared, outcome: RebuildOutcome, requests: &[&Msg]) {
    let mut report = outcome.report;
    let published = build_published(outcome.entries);
    report.entry_count = published.entries.len();
    {
        let mut slot = write_lock(&shared.published);
        *slot = published;
    }
    {
        let mut gate = lock_mutex(&shared.gate);
        shared.revision.fetch_add(1, Ordering::Release);
        for ticket in requests.iter().filter_map(|msg| msg.ticket.as_ref()) {
            let _ = ticket.set(report.clone());
        }
        // 自动刷新没有请求方。仅在没有更新请求等待时更新 wait_idle 的快照。
        if gate.latest.get().is_some() && requests.iter().all(|msg| msg.ticket.is_none()) {
            gate.latest = Arc::new(OnceLock::from(report));
        }
    }
    shared.cv.notify_all();
    let callback = lock_mutex(&shared.on_published).clone();
    if let Some(callback) = callback {
        let _ = catch_unwind(AssertUnwindSafe(move || callback()));
    }
}

fn build_published(entries: Vec<AppEntry>) -> Published {
    let mut match_index = MatchIndex::new();
    for (index, entry) in entries.iter().enumerate() {
        let mut fields = Vec::with_capacity(1 + entry.alternate_names.len());
        fields.push(FieldInput {
            role: FieldRole::Name,
            text: &entry.name,
        });
        for name in &entry.alternate_names {
            if !name.trim().is_empty() {
                fields.push(FieldInput {
                    role: FieldRole::Alias,
                    text: name,
                });
            }
        }
        match_index.insert(index as u64, &fields);
    }
    Published {
        entries,
        match_index,
    }
}

fn user_source_entries(catalog: &UserCatalog, source: AppSource) -> Vec<AppEntry> {
    match source {
        AppSource::Portable => catalog::portable_entries(catalog),
        AppSource::Alias => catalog::alias_entries(catalog),
        AppSource::StartMenu | AppSource::AppPaths | AppSource::Path | AppSource::Store => {
            Vec::new()
        }
    }
}

fn cmp_wall_name(
    left_name: &str,
    right_name: &str,
    left_target: &LaunchTarget,
    right_target: &LaunchTarget,
) -> std::cmp::Ordering {
    fold_name(left_name)
        .cmp(&fold_name(right_name))
        .then_with(|| left_name.cmp(right_name))
        .then_with(|| launch_key(left_target).cmp(&launch_key(right_target)))
}

fn fold_name(name: &str) -> String {
    name.trim().chars().flat_map(char::to_lowercase).collect()
}

/// 应用墙列面向用户的可启动来源（开始菜单、商店应用、便携应用）。隐藏键与搜索共用。
fn listed_on_wall(entry: &AppEntry, hidden: &std::collections::HashSet<String>) -> bool {
    if !entry.source.is_wall_source() {
        return false;
    }
    let key = launch_key(&entry.target);
    !key.is_empty() && !hidden.contains(&key)
}

fn hidden_keys(catalog: &RwLock<UserCatalog>) -> std::collections::HashSet<String> {
    read_lock(catalog)
        .hidden
        .iter()
        .map(|item| item.launch_key.clone())
        .collect()
}

fn spawn_watcher(
    directories: Vec<PathBuf>,
    shallow_directories: Vec<PathBuf>,
    system_registry: bool,
    tx: Sender<Msg>,
    debounce: Duration,
) -> Option<Watcher> {
    if directories.is_empty() && shallow_directories.is_empty() && !system_registry {
        return None;
    }
    #[cfg(windows)]
    {
        super::windows::watch::spawn(
            directories,
            shallow_directories,
            system_registry,
            debounce,
            move || {
                let _ = tx.send(Msg {
                    ticket: None,
                    kind: RebuildKind::System,
                    shutdown: false,
                });
            },
        )
        .ok()
        .map(Watcher::Windows)
    }
    #[cfg(not(windows))]
    {
        let _ = (
            directories,
            shallow_directories,
            system_registry,
            tx,
            debounce,
        );
        None
    }
}

enum Watcher {
    /// 句柄只靠 `Drop` 停掉监视线程，业务代码不读取它。
    #[cfg(windows)]
    #[allow(dead_code)]
    Windows(super::windows::watch::WatchHandle),
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // 字段在这个函数返回后析构。Windows 上 `WatchHandle` 会发停止信号并
        // 等待监视线程结束。非 Windows 构建没有变体，仍实现 `Drop`，
        // 关闭路径上的 `drop(watcher)` 在两个目标上都成立。
    }
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
struct Delay {
    release: Mutex<bool>,
    cv: Condvar,
}

#[cfg(test)]
impl Delay {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            release: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn wait(&self) {
        let mut released = lock_mutex(&self.release);
        let start = Instant::now();
        while !*released && start.elapsed() < Duration::from_secs(5) {
            let (next, _) = self
                .cv
                .wait_timeout(released, Duration::from_millis(100))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            released = next;
        }
    }

    fn release(&self) {
        *lock_mutex(&self.release) = true;
        self.cv.notify_all();
    }
}

#[cfg(test)]
struct FakeSources {
    results: std::collections::HashMap<AppSource, Result<Vec<AppEntry>, String>>,
    delay: Option<Arc<Delay>>,
    delayed: bool,
}

#[cfg(test)]
impl SourceEnumerator for FakeSources {
    fn enumerate(&mut self, source: AppSource) -> Result<Vec<AppEntry>, String> {
        if !self.delayed {
            if let Some(delay) = &self.delay {
                delay.wait();
            }
            self.delayed = true;
        }
        self.results
            .get(&source)
            .cloned()
            .unwrap_or_else(|| Ok(Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::LaunchTarget;
    use crate::storage::test_temp::TempDir;

    fn entry(name: &str, source: AppSource, path: &str) -> AppEntry {
        AppEntry {
            name: name.to_owned(),
            source,
            target: LaunchTarget::Path {
                path: PathBuf::from(path),
                args: String::new(),
                working_directory: None,
            },
            icon_path: None,
            icon_index: 0,
            source_path: None,
            alternate_names: Vec::new(),
        }
    }

    #[test]
    fn cache_is_searchable_before_background_rebuild_replaces_it() {
        let temp = TempDir::new();
        let cache_path = temp.path().join("apps.json");
        let cached = entry("来自缓存", AppSource::Path, r"C:\Cache\old.exe");
        cache::save_cache(&cache_path, &[cached]).unwrap();
        let delay = Delay::new();
        let fresh = entry("重建后", AppSource::Path, r"C:\Fresh\new.exe");
        let mut results = std::collections::HashMap::new();
        results.insert(AppSource::Path, Ok(vec![fresh]));
        let index = open_with(OpenOptions {
            cache_path,
            extra_shortcut_dir: None,
            watch: false,
            background_rebuild: true,
            debounce: Duration::from_millis(50),
            enumerator: Some(Box::new(FakeSources {
                results,
                delay: Some(Arc::clone(&delay)),
                delayed: false,
            })),
            cache_log: None,
            user_catalog: UserCatalog::default(),
        })
        .unwrap();
        assert!(matches!(index.cache_status(), CacheStatus::Loaded(1)));
        assert_eq!(index.entries()[0].name, "来自缓存");
        assert_eq!(index.query("来自缓存").len(), 1);
        delay.release();
        let report = index.wait_idle().unwrap();
        assert!(report.cache_saved);
        assert!(report.errors.is_empty());
        assert_eq!(index.entries().len(), 1);
        assert_eq!(index.entries()[0].name, "重建后");
        assert!(index.query("来自缓存").is_empty());
        assert_eq!(index.query("重建后").len(), 1);
    }

    #[test]
    fn corrupt_cache_is_discarded_and_refresh_writes_a_new_file() {
        let temp = TempDir::new();
        let cache_path = temp.path().join("apps.json");
        std::fs::write(&cache_path, b"not-json").unwrap();
        let fresh = entry("新的", AppSource::Store, r"C:\Apps\new.exe");
        let mut results = std::collections::HashMap::new();
        results.insert(AppSource::Store, Ok(vec![fresh]));
        results.insert(AppSource::StartMenu, Err("开始菜单不可用".into()));
        let index = open_with(OpenOptions {
            cache_path: cache_path.clone(),
            extra_shortcut_dir: None,
            watch: false,
            background_rebuild: false,
            debounce: Duration::from_millis(50),
            enumerator: Some(Box::new(FakeSources {
                results,
                delay: None,
                delayed: false,
            })),
            cache_log: None,
            user_catalog: UserCatalog::default(),
        })
        .unwrap();
        assert_eq!(*index.cache_status(), CacheStatus::Discarded);
        assert!(index.entries().is_empty());
        assert!(!cache_path.exists());
        let report = index.refresh_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].source, AppSource::StartMenu);
        assert_eq!(index.entries().len(), 1);
        assert_eq!(index.entries()[0].name, "新的");
        assert!(cache_path.is_file());
    }

    #[test]
    fn catalog_aliases_are_searchable_and_hidden_apps_leave_query() {
        let temp = TempDir::new();
        let cache_path = temp.path().join("apps.json");
        let note = entry("记事本", AppSource::Path, r"C:\Apps\note.exe");
        cache::save_cache(&cache_path, std::slice::from_ref(&note)).unwrap();
        let index = open_with(OpenOptions {
            cache_path,
            extra_shortcut_dir: None,
            watch: false,
            background_rebuild: false,
            debounce: Duration::from_millis(50),
            enumerator: Some(Box::new(FakeSources {
                results: std::collections::HashMap::new(),
                delay: None,
                delayed: false,
            })),
            cache_log: None,
            user_catalog: UserCatalog::default(),
        })
        .unwrap();
        let report = index
            .set_user_catalog(UserCatalog {
                portable: vec![entry("便携工具", AppSource::Portable, r"D:\Tools\tool.exe")],
                aliases: vec![crate::apps::AppAlias {
                    name: "笔记".into(),
                    target: note.target.clone(),
                }],
                hidden: Vec::new(),
            })
            .unwrap();
        assert!(report.errors.is_empty());
        assert_eq!(index.query("便携工具").len(), 1);
        assert_eq!(index.query("便携工具")[0].entry.name, "便携工具");
        let alias_hits = index.query("笔记");
        assert_eq!(alias_hits.len(), 1);
        assert_eq!(alias_hits[0].entry.name, "记事本");
        assert_eq!(alias_hits[0].kind, crate::search::HitKind::Exact);
        assert!(index.query("找不到的别名").is_empty());

        let key = launch_key(&note.target);
        index.hide(&key).unwrap();
        assert!(index.query("记事本").is_empty());
        assert!(index.query("笔记").is_empty());
        assert!(index.entries().iter().any(|item| item.name == "记事本"));
        assert_eq!(index.hidden_apps()[0].name, "记事本");
        assert!(index.restore(&key));
        assert_eq!(index.query("记事本").len(), 1);
        assert!(!index.restore(&key));
        assert!(index.hide("missing").is_err());
        assert!(!index.query("jsb").is_empty());
        drop(index);
        let super::CacheLoad::Loaded(saved) =
            cache::load_cache_logged(&temp.path().join("apps.json"), None)
        else {
            panic!("cache")
        };
        assert_eq!(saved, vec![note]);
    }

    #[test]
    fn refresh_without_a_catalog_drops_cached_portable_apps() {
        let temp = TempDir::new();
        let cache_path = temp.path().join("apps.json");
        cache::save_cache(
            &cache_path,
            &[entry("旧便携", AppSource::Portable, r"D:\Old\old.exe")],
        )
        .unwrap();
        let index = open_with(OpenOptions {
            cache_path,
            extra_shortcut_dir: None,
            watch: false,
            background_rebuild: false,
            debounce: Duration::from_millis(50),
            enumerator: Some(Box::new(FakeSources {
                results: std::collections::HashMap::new(),
                delay: None,
                delayed: false,
            })),
            cache_log: None,
            user_catalog: UserCatalog::default(),
        })
        .unwrap();
        assert_eq!(index.entries()[0].name, "旧便携");
        index.refresh_timeout(Duration::from_secs(5)).unwrap();
        assert!(index.entries().is_empty());
        index
            .set_user_catalog(UserCatalog {
                portable: vec![entry("新便携", AppSource::StartMenu, r"D:\New\new.exe")],
                aliases: Vec::new(),
                hidden: Vec::new(),
            })
            .unwrap();
        assert_eq!(index.entries().len(), 1);
        assert_eq!(index.entries()[0].name, "新便携");
        assert_eq!(index.entries()[0].source, AppSource::Portable);
    }

    fn open_cached(entries: &[AppEntry]) -> (TempDir, AppIndex) {
        let temp = TempDir::new();
        let cache_path = temp.path().join("apps.json");
        cache::save_cache(&cache_path, entries).unwrap();
        let index = open_with(OpenOptions {
            cache_path,
            extra_shortcut_dir: None,
            watch: false,
            background_rebuild: false,
            debounce: Duration::from_millis(50),
            enumerator: Some(Box::new(FakeSources {
                results: std::collections::HashMap::new(),
                delay: None,
                delayed: false,
            })),
            cache_log: None,
            user_catalog: UserCatalog::default(),
        })
        .unwrap();
        (temp, index)
    }

    fn wall_names(index: &AppIndex, filter: &str) -> Vec<String> {
        index
            .wall(filter)
            .into_iter()
            .map(|item| item.entry.name)
            .collect()
    }

    #[test]
    fn wall_lists_visible_apps_and_filters_like_search() {
        let wx = entry("wx", AppSource::StartMenu, r"C:\Apps\wx.exe");
        let wechat = entry("微信", AppSource::StartMenu, r"C:\Apps\wechat.exe");
        let alpha = entry("Alpha", AppSource::StartMenu, r"C:\Apps\alpha.exe");
        let beta = entry("beta", AppSource::StartMenu, r"C:\Apps\beta.exe");
        let hidden = entry("记事本", AppSource::StartMenu, r"C:\Apps\note.exe");
        let (_temp, mut index) = open_cached(&[
            wechat.clone(),
            beta.clone(),
            hidden.clone(),
            alpha.clone(),
            wx.clone(),
        ]);
        index.hide(&launch_key(&hidden.target)).unwrap();

        let listed = index.wall("");
        assert!(listed.iter().all(|item| item.kind.is_none()));
        assert_eq!(
            listed
                .iter()
                .map(|item| item.entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Alpha", "beta", "wx", "微信"]
        );
        let via_trait = crate::dispatch::AppLookup::wall(&mut index, "");
        assert_eq!(
            via_trait
                .iter()
                .map(|item| item.entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Alpha", "beta", "wx", "微信"]
        );

        let exact = index.wall("wx");
        assert_eq!(exact[0].entry.name, "wx");
        assert_eq!(exact[0].kind, Some(crate::search::HitKind::Exact));
        assert_eq!(exact[1].entry.name, "微信");
        assert_eq!(exact[1].kind, Some(crate::search::HitKind::Initial));
        assert_eq!(wall_names(&index, "weixin"), vec!["微信".to_owned()]);
        assert_eq!(
            index.wall("weixin")[0].kind,
            Some(crate::search::HitKind::Pinyin)
        );
        assert!(wall_names(&index, "记事本").is_empty());
        assert!(wall_names(&index, "wx").iter().all(|name| name != "记事本"));
    }

    #[test]
    fn wall_filter_keeps_the_indexed_name_when_an_alias_matches() {
        let note = entry("记事本", AppSource::StartMenu, r"C:\Apps\note.exe");
        let (_temp, index) = open_cached(std::slice::from_ref(&note));
        index
            .set_user_catalog(UserCatalog {
                portable: Vec::new(),
                aliases: vec![crate::apps::AppAlias {
                    name: "笔记".into(),
                    target: note.target.clone(),
                }],
                hidden: Vec::new(),
            })
            .unwrap();
        assert_eq!(wall_names(&index, ""), vec!["记事本".to_owned()]);
        let hits = index.wall("笔记");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.name, "记事本");
        assert_eq!(hits[0].kind, Some(crate::search::HitKind::Exact));
    }

    #[test]
    fn wall_includes_start_menu_store_and_portable_and_excludes_path_tools() {
        let notepad = entry("记事本", AppSource::StartMenu, r"C:\Windows\notepad.exe");
        let ipconfig = entry(
            "ipconfig",
            AppSource::Path,
            r"C:\Windows\System32\ipconfig.exe",
        );
        let javaw = entry("javaw", AppSource::AppPaths, r"C:\Java\javaw.exe");
        let portable = entry("便携工具", AppSource::Portable, r"D:\Tools\tool.exe");
        let hidden = entry(
            "命令提示符",
            AppSource::StartMenu,
            r"C:\Windows\System32\cmd.exe",
        );
        let mut calculator = entry("计算器", AppSource::Store, r"C:\unused.exe");
        calculator.target = LaunchTarget::Aumid {
            aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
        };
        calculator.alternate_names = crate::apps::rules::store_alternate_names(
            "计算器",
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
        );
        let (_temp, index) = open_cached(&[
            notepad,
            ipconfig,
            javaw,
            portable,
            hidden.clone(),
            calculator,
        ]);
        index.hide(&launch_key(&hidden.target)).unwrap();

        assert_eq!(
            wall_names(&index, ""),
            vec![
                "便携工具".to_owned(),
                "计算器".to_owned(),
                "记事本".to_owned(),
            ]
        );
        assert!(wall_names(&index, "ipconfig").is_empty());
        assert!(wall_names(&index, "javaw").is_empty());
        assert_eq!(wall_names(&index, "便携"), vec!["便携工具".to_owned()]);
        assert_eq!(wall_names(&index, "计算"), vec!["计算器".to_owned()]);
        assert_eq!(wall_names(&index, "jsq"), vec!["计算器".to_owned()]);
        assert_eq!(wall_names(&index, "jisuanqi"), vec!["计算器".to_owned()]);
        assert_eq!(wall_names(&index, "calc"), vec!["计算器".to_owned()]);
        assert!(wall_names(&index, "命令").is_empty());
        assert!(
            index
                .query("ipconfig")
                .iter()
                .any(|hit| hit.entry.name == "ipconfig")
        );
        assert!(
            index
                .query("javaw")
                .iter()
                .any(|hit| hit.entry.name == "javaw")
        );
        assert!(
            index
                .query("计算器")
                .iter()
                .any(|hit| hit.entry.name == "计算器")
        );
    }

    type SourceMap = std::collections::HashMap<AppSource, Result<Vec<AppEntry>, String>>;

    struct DynamicSources {
        results: Arc<Mutex<SourceMap>>,
        gate: Option<Arc<Delay>>,
    }

    impl SourceEnumerator for DynamicSources {
        fn enumerate(&mut self, source: AppSource) -> Result<Vec<AppEntry>, String> {
            if let Some(gate) = &self.gate {
                gate.wait();
            }
            lock_mutex(&self.results)
                .get(&source)
                .cloned()
                .unwrap_or_else(|| Ok(Vec::new()))
        }
    }

    #[test]
    fn store_app_supports_alias_hide_restore_uninstall_and_reinstall() {
        let temp = TempDir::new();
        let cache_path = temp.path().join("apps.json");
        let aumid = LaunchTarget::Aumid {
            aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
        };
        let store_calc = AppEntry {
            name: "计算器".into(),
            source: AppSource::Store,
            target: aumid.clone(),
            icon_path: None,
            icon_index: 0,
            source_path: None,
            alternate_names: crate::apps::rules::store_alternate_names(
                "计算器",
                "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            ),
        };
        let shared_results = Arc::new(Mutex::new(std::collections::HashMap::from([(
            AppSource::Store,
            Ok(vec![store_calc.clone()]),
        )])));
        let index = open_with(OpenOptions {
            cache_path,
            extra_shortcut_dir: None,
            watch: false,
            background_rebuild: false,
            debounce: Duration::from_millis(50),
            enumerator: Some(Box::new(DynamicSources {
                results: Arc::clone(&shared_results),
                gate: None,
            })),
            cache_log: None,
            user_catalog: UserCatalog {
                portable: Vec::new(),
                aliases: vec![crate::apps::AppAlias {
                    name: "算盘".into(),
                    target: aumid.clone(),
                }],
                hidden: Vec::new(),
            },
        })
        .unwrap();

        index.refresh_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(wall_names(&index, ""), vec!["计算器".to_owned()]);
        assert_eq!(wall_names(&index, "算盘"), vec!["计算器".to_owned()]);
        assert_eq!(index.query("算盘")[0].entry.name, "计算器");
        assert_eq!(wall_names(&index, "jsq"), vec!["计算器".to_owned()]);
        assert_eq!(wall_names(&index, "calc"), vec!["计算器".to_owned()]);

        // 隐藏与恢复：搜索与应用墙共用规则。
        let key = launch_key(&aumid);
        index.hide(&key).unwrap();
        assert!(wall_names(&index, "").is_empty());
        assert!(wall_names(&index, "计算器").is_empty());
        assert!(index.query("计算器").is_empty());
        assert!(index.query("算盘").is_empty());
        assert_eq!(index.hidden_apps()[0].name, "计算器");
        assert!(index.restore(&key));
        assert_eq!(wall_names(&index, ""), vec!["计算器".to_owned()]);
        assert_eq!(index.query("计算器").len(), 1);

        // 卸载后刷新消失；重装后刷新重新出现且别名仍然生效。
        lock_mutex(&shared_results).insert(AppSource::Store, Ok(Vec::new()));
        index.refresh_timeout(Duration::from_secs(5)).unwrap();
        assert!(wall_names(&index, "").is_empty());
        assert!(index.query("计算器").is_empty());

        lock_mutex(&shared_results).insert(AppSource::Store, Ok(vec![store_calc]));
        index.refresh_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(wall_names(&index, ""), vec!["计算器".to_owned()]);
        assert_eq!(wall_names(&index, "算盘"), vec!["计算器".to_owned()]);
    }

    #[test]
    fn single_source_failure_keeps_previous_snapshot_and_formats_feedback() {
        let temp = TempDir::new();
        let cache_path = temp.path().join("apps.json");
        let store_calc = AppEntry {
            name: "计算器".into(),
            source: AppSource::Store,
            target: LaunchTarget::Aumid {
                aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
            },
            icon_path: None,
            icon_index: 0,
            source_path: None,
            alternate_names: Vec::new(),
        };
        let desktop_v1 = entry("旧桌面", AppSource::StartMenu, r"C:\Apps\old.exe");
        let desktop_v2 = entry("新桌面", AppSource::StartMenu, r"C:\Apps\new.exe");
        let shared_results = Arc::new(Mutex::new(std::collections::HashMap::from([
            (AppSource::Store, Ok(vec![store_calc])),
            (AppSource::StartMenu, Ok(vec![desktop_v1])),
        ])));
        let index = open_with(OpenOptions {
            cache_path,
            extra_shortcut_dir: None,
            watch: false,
            background_rebuild: false,
            debounce: Duration::from_millis(50),
            enumerator: Some(Box::new(DynamicSources {
                results: Arc::clone(&shared_results),
                gate: None,
            })),
            cache_log: None,
            user_catalog: UserCatalog::default(),
        })
        .unwrap();

        let first = index.refresh_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            format_refresh_feedback(&Ok(first)),
            RefreshFeedback {
                status: "已刷新 2 个应用".into(),
                is_error: false,
            }
        );

        // 商店来源失败，开始菜单更新：商店上次有效快照保留，开始菜单替换为新快照。
        {
            let mut map = lock_mutex(&shared_results);
            map.insert(AppSource::Store, Err("商店应用枚举中断".into()));
            map.insert(AppSource::StartMenu, Ok(vec![desktop_v2]));
        }
        let second = index.refresh_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(second.errors.len(), 1);
        assert_eq!(second.errors[0].source, AppSource::Store);
        assert_eq!(
            wall_names(&index, ""),
            vec!["新桌面".to_owned(), "计算器".to_owned()]
        );
        assert!(index.query("旧桌面").is_empty());
        assert_eq!(
            format_refresh_feedback(&Ok(second)),
            RefreshFeedback {
                status: "商店应用刷新失败，已保留上次结果".into(),
                is_error: true,
            }
        );

        let err_feedback = format_refresh_feedback(&Err("超时".into()));
        assert_eq!(
            err_feedback,
            RefreshFeedback {
                status: "刷新失败：超时".into(),
                is_error: true,
            }
        );
    }

    #[test]
    fn completed_refresh_keeps_its_own_report_after_the_next_publish() {
        let (_temp, index) = open_cached(&[]);
        let ticket = index.submit(RebuildKind::All).unwrap();
        let first = index.wait_idle().unwrap();
        let mut catalog = index.user_catalog();
        catalog
            .portable
            .push(entry("Beta", AppSource::Portable, r"C:\Beta.exe"));
        let next = index.set_user_catalog(catalog).unwrap();
        assert_eq!(first.entry_count, 0);
        assert_eq!(next.entry_count, 1);
        assert_eq!(index.wait(ticket, Duration::ZERO).unwrap(), first);
        assert_eq!(index.wait_idle().unwrap(), next);
    }

    #[test]
    fn refresh_handle_runs_without_blocking_queries_and_notifies_on_publish() {
        let temp = TempDir::new();
        let cache_path = temp.path().join("apps.json");
        let cached = entry("已有应用", AppSource::StartMenu, r"C:\Apps\existing.exe");
        cache::save_cache(&cache_path, &[cached]).unwrap();
        let delay = Delay::new();
        let added = AppEntry {
            name: "新商店应用".into(),
            source: AppSource::Store,
            target: LaunchTarget::Aumid {
                aumid: "Contoso.FreshApp_8wekyb3d8bbwe!App".into(),
            },
            icon_path: None,
            icon_index: 0,
            source_path: None,
            alternate_names: Vec::new(),
        };
        let shared_results = Arc::new(Mutex::new(std::collections::HashMap::from([(
            AppSource::Store,
            Ok(vec![added]),
        )])));
        let index = open_with(OpenOptions {
            cache_path,
            extra_shortcut_dir: None,
            watch: false,
            background_rebuild: false,
            debounce: Duration::from_millis(50),
            enumerator: Some(Box::new(DynamicSources {
                results: Arc::clone(&shared_results),
                gate: Some(Arc::clone(&delay)),
            })),
            cache_log: None,
            user_catalog: UserCatalog::default(),
        })
        .unwrap();

        let (notify, notified) = mpsc::channel();
        index.set_on_published(Arc::new(move || {
            let _ = notify.send(());
        }));
        let rev_before = index.revision();
        let handle = index.refresh_handle();
        let worker = std::thread::spawn(move || handle.refresh());

        // 刷新阻塞在枚举阶段时，查询和应用墙立即可读，不阻塞。
        assert_eq!(wall_names(&index, ""), vec!["已有应用".to_owned()]);
        assert_eq!(index.query("已有应用").len(), 1);

        delay.release();
        let report = worker.join().unwrap().unwrap();
        assert!(report.errors.is_empty());
        assert_eq!(wall_names(&index, ""), vec!["新商店应用".to_owned()]);
        assert!(index.revision() > rev_before);
        // 回执先于回调唤醒等待线程，不能用 join 推断发布回调已经结束。
        notified.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(index);
        assert!(notified.try_recv().is_err());
    }

    #[test]
    fn portable_matching_path_tool_is_promoted_to_wall_and_distinct_args_stay_separate() {
        let path_tool = entry("tool", AppSource::Path, r"D:\Bin\tool.exe");
        let work_profile = AppEntry {
            name: "工具工作版".into(),
            source: AppSource::StartMenu,
            target: LaunchTarget::Path {
                path: PathBuf::from(r"D:\Bin\tool.exe"),
                args: "--profile work".into(),
                working_directory: None,
            },
            icon_path: None,
            icon_index: 0,
            source_path: None,
            alternate_names: Vec::new(),
        };
        let personal_profile = AppEntry {
            name: "工具个人版".into(),
            source: AppSource::StartMenu,
            target: LaunchTarget::Path {
                path: PathBuf::from(r"D:\Bin\tool.exe"),
                args: "--profile personal".into(),
                working_directory: None,
            },
            icon_path: None,
            icon_index: 0,
            source_path: None,
            alternate_names: Vec::new(),
        };
        let (_temp, index) = open_cached(&[path_tool, work_profile, personal_profile]);
        index
            .set_user_catalog(UserCatalog {
                portable: vec![entry("我的工具", AppSource::Portable, r"d:\bin\tool.exe")],
                aliases: Vec::new(),
                hidden: Vec::new(),
            })
            .unwrap();
        assert_eq!(
            wall_names(&index, ""),
            vec![
                "工具个人版".to_owned(),
                "工具工作版".to_owned(),
                "我的工具".to_owned(),
            ]
        );
    }
}
