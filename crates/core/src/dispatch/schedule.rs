//! 一个待处理请求、递增序号，以及本地结果和文件结果的合并。
//!
//! 组合中的预编辑不要调用 [`Dispatch::submit`]。起点时间是已提交文本变化的时刻。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use crate::apps::{
    AppHit, AppIndex, AppRefreshHandle, HiddenApp, LaunchTarget, RefreshReport, UserCatalog,
    WallEntry, launch_key, load_user_catalog, save_user_catalog,
};
use crate::files::{
    FILE_INDEX_UNAVAILABLE, FileCommands, FileHit, FileKind, FileQueryResult, FileSource,
};
use crate::notes::NoteCommands;
use crate::search::{
    DISPLAY_LIMIT, FieldRole, Hit, HitKind, OPEN_FILE_LABEL, OPEN_WEBSITE_LABEL,
    PATH_UNAVAILABLE_LABEL, PathRead, READ_TIMEOUT_LABEL, RankedGroup, SearchGroup,
    WebSearchEngine, classify_prefix, hit_kind_rank, load_system, looks_like_local_path,
    open_folder_label, open_website, present, rank_hits,
};
use crate::shelves::{ShelfCommands, normalize_path, normalize_web_url};
use crate::storage::{self, EntityKind, Error as StorageError, StartupError, Store};
use crate::todos::TodoCommands;

use super::icon::{IconCache, IconLoader, UserBatch};
use super::icon_disk::ICON_DISK_DIR;
use super::index::MemoryIndex;
use super::model::{
    DispatchError, FILE_DELAY_NS, FileProgress, LATENCY_METRIC_RESULT, LATENCY_SOURCE_EVERYTHING,
    LATENCY_SOURCE_LOCAL, LATENCY_SOURCE_WINDOWS_SEARCH, LatencyRecord, QueryView, RowDetail,
    SearchRow, Surface, UsageKey, ViewPhase,
};
use super::usage::{UsageHandle, UsageKeep, rank_query_hash, rank_weight};

/// 单调时钟的纳秒。测量工具只做减法，不把它当成 Unix 时间。
pub trait Monotonic: Send {
    fn now_ns(&self) -> u64;
}

/// 进程启动后的单调时间。
#[derive(Debug, Default)]
pub struct SystemClock;

impl Monotonic for SystemClock {
    fn now_ns(&self) -> u64 {
        static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let origin = ORIGIN.get_or_init(std::time::Instant::now);
        u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// 应用来源。正式构建传 [`AppIndex`]。
pub trait AppLookup: Send {
    fn query(&mut self, text: &str) -> Vec<AppHit>;

    /// 应用墙。[`crate::apps::AppIndex`] 列面向用户的可启动来源（开始菜单、商店应用、便携应用）里未隐藏的条目。
    /// 默认实现没有整表，只把非空过滤交给 [`Self::query`]。
    fn wall(&mut self, filter: &str) -> Vec<WallEntry> {
        let filter = filter.trim();
        if filter.is_empty() {
            Vec::new()
        } else {
            self.query(filter)
                .into_iter()
                .map(|hit| WallEntry {
                    entry: hit.entry,
                    kind: Some(hit.kind),
                })
                .collect()
        }
    }

    fn hide(&mut self, _key: &str) -> Result<(), String> {
        Err("应用索引不支持隐藏".to_owned())
    }

    fn restore(&mut self, _key: &str) -> bool {
        false
    }

    fn hidden_apps(&mut self) -> Vec<HiddenApp> {
        Vec::new()
    }

    fn user_catalog(&mut self) -> UserCatalog {
        UserCatalog::default()
    }

    /// 导入替换 `user-apps.json` 之后，用磁盘上的那份换掉内存。默认不支持。
    fn replace_user_catalog(&mut self, _catalog: UserCatalog) -> Result<(), String> {
        Err("应用索引不支持更换用户目录".to_owned())
    }

    /// 只重建开始菜单来源。默认不支持。
    fn refresh_start_menu(&mut self) -> Result<(), String> {
        Err("应用索引不支持刷新".to_owned())
    }

    /// 重新枚举全部来源。默认不支持。
    fn refresh_all(&mut self) -> Result<(), String> {
        self.refresh_all_report().map(|_| ())
    }

    /// 重新枚举全部来源并返回刷新报告（含单一来源失败与缓存写盘结果）。默认不支持。
    fn refresh_all_report(&mut self) -> Result<RefreshReport, String> {
        Err("应用索引不支持刷新".to_owned())
    }

    /// 取出不依赖外部查询锁的刷新句柄。正式 [`AppIndex`] 返回 `Some`，测试替身返回 `None`。
    fn refresh_handle(&self) -> Option<AppRefreshHandle> {
        None
    }

    /// 新快照发布后回调，用于通知界面重载应用墙与搜索条。
    fn set_on_apps_changed(&mut self, _callback: Arc<dyn Fn() + Send + Sync>) {}

    /// 当前索引里有没有这个启动键。默认没有。
    fn contains_launch_key(&mut self, _key: &str) -> bool {
        false
    }

    /// 开始菜单来源里有没有这个启动键。默认没有。
    fn start_menu_has(&mut self, _key: &str) -> bool {
        false
    }
}

impl AppLookup for AppIndex {
    fn query(&mut self, text: &str) -> Vec<AppHit> {
        AppIndex::query(self, text)
    }

    fn wall(&mut self, filter: &str) -> Vec<WallEntry> {
        AppIndex::wall(self, filter)
    }

    fn hide(&mut self, key: &str) -> Result<(), String> {
        AppIndex::hide(self, key).map_err(|err| err.to_string())
    }

    fn restore(&mut self, key: &str) -> bool {
        AppIndex::restore(self, key)
    }

    fn hidden_apps(&mut self) -> Vec<HiddenApp> {
        AppIndex::hidden_apps(self)
    }

    fn user_catalog(&mut self) -> UserCatalog {
        AppIndex::user_catalog(self)
    }

    fn replace_user_catalog(&mut self, catalog: UserCatalog) -> Result<(), String> {
        AppIndex::set_user_catalog(self, catalog)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    fn refresh_start_menu(&mut self) -> Result<(), String> {
        AppIndex::refresh_start_menu(self)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    fn refresh_all(&mut self) -> Result<(), String> {
        AppIndex::refresh(self)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    fn refresh_all_report(&mut self) -> Result<RefreshReport, String> {
        AppIndex::refresh(self).map_err(|err| err.to_string())
    }

    fn refresh_handle(&self) -> Option<AppRefreshHandle> {
        Some(AppIndex::refresh_handle(self))
    }

    fn set_on_apps_changed(&mut self, callback: Arc<dyn Fn() + Send + Sync>) {
        AppIndex::set_on_published(self, callback);
    }

    fn contains_launch_key(&mut self, key: &str) -> bool {
        AppIndex::contains_launch_key(self, key)
    }

    fn start_menu_has(&mut self, key: &str) -> bool {
        AppIndex::start_menu_has(self, key)
    }
}

/// 文件来源。正式构建传 [`FileCommands`]。序号原样带回。
pub trait FileLookup: Send {
    fn query(&mut self, sequence: u64, text: &str) -> FileQueryResult;
}

impl FileLookup for FileCommands {
    fn query(&mut self, sequence: u64, text: &str) -> FileQueryResult {
        FileCommands::query(self, sequence, text)
    }
}

/// 待办、便签和收纳服务。索引在启动完成之后读它们的内存。
///
/// 收纳打不开时 `shelves` 为 `None`，搜索里的「网页」组为空。
pub struct Services {
    pub todos: TodoCommands,
    pub notes: NoteCommands,
    pub shelves: Option<ShelfCommands>,
}

/// 可替换的来源和时钟。测试用它换掉文件查询和时钟。
pub struct Sides<A, F, C, I> {
    pub apps: A,
    pub files: F,
    pub clock: C,
    pub icons: I,
}

/// 搜索条和面板共用的查询调度。
///
/// 调用顺序：`TodoCommands::boot` 成功，再 `NoteCommands::open`（导入恢复会换文件），
/// 然后 [`Dispatch::build`]。这几份服务必须就是正在写入的那一份；克隆仍共享内存。
/// 查询时不读盘。变更消息发出时，待办、便签和收纳的内存已经是新值。
pub struct Dispatch {
    store: Store,
    inner: Mutex<Inner>,
    usage: Arc<UsageHandle>,
    apps: Mutex<Box<dyn AppLookup>>,
    files: Mutex<Box<dyn FileLookup>>,
    clock: Mutex<Box<dyn Monotonic>>,
    icons: Arc<Mutex<IconCache>>,
    /// `None` 时用系统读取。测试放进一个替身，避免碰真实磁盘。
    paths: Mutex<Option<Box<dyn PathLookup>>>,
}

struct Inner {
    usage: Arc<UsageHandle>,
    todos: TodoCommands,
    notes: NoteCommands,
    shelves: Option<ShelfCommands>,
    index: MemoryIndex,
    changes: std::sync::mpsc::Receiver<crate::storage::EntityChanged>,
    built: bool,
    generation: u64,
    sequence: u64,
    mode: Mode,
    latency: Vec<LatencyRecord>,
    web_engine: WebSearchEngine,
}

enum Mode {
    Empty,
    Capture,
    Search(Box<SearchState>),
}

struct SearchState {
    exact_aliases: HashSet<String>,
    sequence: u64,
    generation: u64,
    text: String,
    start_ns: u64,
    /// 本地分组已经放进这次搜索。文件请求要等它为真，避免文件行先于应用、待办和便签出现。
    local_ready: bool,
    local_groups: Vec<RankedGroup<SearchRow>>,
    file_hits: Vec<FileHit>,
    file: FileSlot,
    unavailable: Option<&'static str>,
    /// 明确本机路径模式。为真时不混入网页搜索、全盘文件索引或其他本地分组。
    is_path: bool,
    /// 本机路径这一组。
    path_rows: Vec<SearchRow>,
    /// Ctrl+Backspace 写回的上一层。
    path_up: Option<String>,
    path: PathSlot,
}

enum FileSlot {
    Waiting { not_before_ns: u64 },
    InFlight,
    Done,
    Skipped,
}

enum PathSlot {
    Idle,
    Pending,
    InFlight,
    Done,
}

/// 后台线程要读的一次路径。序号过期的结果丢掉。
pub struct PathRequest {
    sequence: u64,
    generation: u64,
    text: String,
}

impl PathRequest {
    #[must_use]
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
}

/// 测试替换本机路径的读取。正式构建不设置，走 [`load_system`]。
pub(crate) trait PathLookup: Send {
    fn load(&mut self, text: &str) -> PathRead;
}

struct SearchPlan {
    sequence: u64,
    generation: u64,
    text: String,
}

struct FileJob {
    sequence: u64,
    generation: u64,
    start_ns: u64,
    text: String,
}

enum Begun {
    Ready(QueryView),
    NeedApps(SearchPlan),
}

/// `poll` 的结果。`sent` 只表示文件请求已经发出。
pub struct PollReport {
    pub sent: bool,
    pub accepted: bool,
    pub view: QueryView,
}

fn save_catalog(store: &crate::storage::Store, apps: &mut dyn AppLookup) -> Result<(), String> {
    let catalog = apps.user_catalog();
    store.with_write_lock(|| save_user_catalog(&store.user_apps_path(), &catalog))
}

impl Dispatch {
    /// 用系统时钟和壳层图标缓存打开。
    #[must_use]
    pub fn open(store: Store, services: Services, apps: AppIndex, files: FileCommands) -> Self {
        Self::new(
            store,
            services,
            Sides {
                apps,
                files,
                clock: SystemClock,
                icons: super::icon::ShellIcons,
            },
        )
    }

    #[must_use]
    pub fn new<A, F, C, I>(store: Store, services: Services, sides: Sides<A, F, C, I>) -> Self
    where
        A: AppLookup + 'static,
        F: FileLookup + 'static,
        C: Monotonic + 'static,
        I: IconLoader + 'static,
    {
        let changes = store.subscribe();
        let usage = UsageHandle::open(store.clone());
        let icon_dir = store.cache_dir().join(ICON_DISK_DIR);
        Self {
            store,
            usage: Arc::clone(&usage),
            inner: Mutex::new(Inner {
                usage,
                todos: services.todos,
                notes: services.notes,
                shelves: services.shelves,
                index: MemoryIndex::empty(),
                changes,
                built: false,
                generation: 0,
                sequence: 0,
                mode: Mode::Empty,
                latency: Vec::new(),
                web_engine: WebSearchEngine::default(),
            }),
            apps: Mutex::new(Box::new(sides.apps)),
            files: Mutex::new(Box::new(sides.files)),
            clock: Mutex::new(Box::new(sides.clock)),
            icons: Arc::new(Mutex::new(IconCache::with_disk(sides.icons, icon_dir))),
            paths: Mutex::new(None),
        }
    }

    /// 加载修复和导入恢复完成之后才建索引。失败时索引仍不可用。
    pub fn build(&self) -> Result<(), DispatchError> {
        let built = self.store.build_index(|_| {
            let mut inner = storage::lock_mutex(&self.inner);
            inner
                .rebuild()
                .map_err(|message| StorageError::Startup(StartupError::Load { message }))?;
            inner.built = true;
            Ok(())
        });
        if built.is_ok() {
            self.flush_usage();
        }
        match built {
            Ok(()) => Ok(()),
            Err(StorageError::NotReady) => Err(DispatchError::NotReady),
            Err(err) => Err(DispatchError::Index(err.to_string())),
        }
    }

    /// 搜索和收纳页共用的那一份收纳命令。收纳服务没有打开时为 `None`。
    pub fn shelf_commands(&self) -> Option<ShelfCommands> {
        storage::lock_mutex(&self.inner).shelves.clone()
    }

    /// 搜索条快速收集和结果菜单共用的那一份便签命令。
    pub fn note_commands(&self) -> NoteCommands {
        storage::lock_mutex(&self.inner).notes.clone()
    }

    /// 按启动目标隐藏，并写入 `user-apps.json`。写盘失败时把内存改回去。
    pub fn hide_app(&self, key: &str) -> Result<(), String> {
        let mut apps = storage::lock_mutex(&self.apps);
        apps.hide(key)?;
        if let Err(err) = save_catalog(&self.store, &mut **apps) {
            let _ = apps.restore(key);
            return Err(err);
        }
        Ok(())
    }

    /// 从隐藏名单去掉这个键，并写入 `user-apps.json`。本来就没有时不写盘。
    /// 写盘失败时把这一项加回内存。
    pub fn restore_hidden_app(&self, key: &str) -> Result<(), String> {
        let mut apps = storage::lock_mutex(&self.apps);
        if !apps.restore(key) {
            return Ok(());
        }
        if let Err(err) = save_catalog(&self.store, &mut **apps) {
            let _ = apps.hide(key);
            return Err(err);
        }
        Ok(())
    }

    /// 只重建开始菜单来源，并等到结束。正式索引在释放应用查询锁后等待，不阻塞搜索条和应用墙。
    pub fn refresh_start_menu(&self) -> Result<(), String> {
        let handle = storage::lock_mutex(&self.apps).refresh_handle();
        if let Some(handle) = handle {
            return handle
                .refresh_start_menu()
                .map(|_| ())
                .map_err(|err| err.to_string());
        }
        storage::lock_mutex(&self.apps).refresh_start_menu()
    }

    /// 重新枚举全部应用来源，并等到结束。正式索引在释放应用查询锁后等待，不阻塞搜索条和应用墙。
    pub fn refresh_apps(&self) -> Result<(), String> {
        self.refresh_apps_report().map(|_| ())
    }

    /// 重新枚举全部应用来源并返回刷新报告（含单一来源失败与缓存结果）。
    /// 正式索引在释放应用查询锁后等待，不阻塞搜索条和应用墙。
    pub fn refresh_apps_report(&self) -> Result<RefreshReport, String> {
        let handle = storage::lock_mutex(&self.apps).refresh_handle();
        if let Some(handle) = handle {
            return handle.refresh().map_err(|err| err.to_string());
        }
        storage::lock_mutex(&self.apps).refresh_all_report()
    }

    /// 订阅应用索引发布事件（启动后台重建、目录/注册表监听自动更新或手动刷新完成后触发）。
    pub fn set_on_apps_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        storage::lock_mutex(&self.apps).set_on_apps_changed(Arc::new(callback));
    }

    /// 当前索引里有没有这个启动键。
    #[must_use]
    pub fn contains_launch_key(&self, key: &str) -> bool {
        storage::lock_mutex(&self.apps).contains_launch_key(key)
    }

    /// 开始菜单来源里有没有这个启动键。
    #[must_use]
    pub fn start_menu_has(&self, key: &str) -> bool {
        storage::lock_mutex(&self.apps).start_menu_has(key)
    }

    /// 应用墙上的条目。搜索和应用墙共用别名及隐藏规则。
    #[must_use]
    pub fn wall_apps(&self, filter: &str) -> Vec<WallEntry> {
        storage::lock_mutex(&self.apps).wall(filter)
    }

    /// 只对已经过滤并排除隐藏项的结果应用历史顺序。
    pub fn wall_history(&self, filter: &str, recent: bool) -> Vec<WallEntry> {
        let mut entries = self.wall_apps(filter);
        self.usage.with_book(|book| {
            let score = |item: &WallEntry| {
                let key = launch_key(&item.entry.target);
                if recent {
                    book.recent_apps
                        .iter()
                        .position(|k| k == &key)
                        .map_or(0, |i| (book.recent_apps.len() - i) as u64)
                } else {
                    book.item_count(&UsageKey::App(key))
                }
            };
            entries.retain(|e| score(e) > 0);
            entries.sort_by_cached_key(|e| std::cmp::Reverse(score(e)));
        });
        entries.truncate(12);
        entries
    }

    pub fn app_catalog(&self) -> UserCatalog {
        storage::lock_mutex(&self.apps).user_catalog()
    }

    /// 拒绝覆盖编辑期间发生的导入或其它修改。写入失败时不发布新条目。
    pub fn save_app_catalog(
        &self,
        expected: &UserCatalog,
        next: UserCatalog,
    ) -> Result<(), String> {
        let mut apps = storage::lock_mutex(&self.apps);
        let path = self.store.user_apps_path();
        self.store.with_write_lock(|| {
            if &apps.user_catalog() != expected || &load_user_catalog(&path)? != expected {
                return Err("应用列表已变化，请重新打开编辑".into());
            }
            save_user_catalog(&path, &next)?;
            if let Err(e) = apps.replace_user_catalog(next) {
                let disk = save_user_catalog(&path, expected);
                let memory = apps.replace_user_catalog(expected.clone());
                if disk.is_err() || memory.is_err() {
                    return Err(format!("索引更新失败，请重新载入应用：{e}"));
                }
                return Err(e);
            }
            Ok(())
        })
    }

    /// 设置页要列出的隐藏项。
    #[must_use]
    pub fn hidden_apps(&self) -> Vec<HiddenApp> {
        storage::lock_mutex(&self.apps).hidden_apps()
    }

    /// 从磁盘重新读 `user-apps.json`。文件不在时换成空目录。
    pub fn reload_user_catalog(&self) -> Result<(), String> {
        let catalog = load_user_catalog(&self.store.user_apps_path())?;
        storage::lock_mutex(&self.apps).replace_user_catalog(catalog)
    }

    /// 已提交的文本变化。
    ///
    /// 搜索条会先分类。收集前缀不入查询队列，并使旧序号失效。面板不分类。
    /// 预编辑期间不要调用。
    pub fn submit(&self, surface: Surface, text: &str) -> Result<QueryView, DispatchError> {
        let now = self.now_ns();
        let begun = {
            let mut inner = storage::lock_mutex(&self.inner);
            inner.sync()?;
            inner.begin(surface, text, now)?
        };
        match begun {
            Begun::Ready(view) => Ok(view),
            Begun::NeedApps(plan) => {
                let (apps, aliases) = {
                    let mut source = storage::lock_mutex(&self.apps);
                    let hits = source.query(&plan.text);
                    let aliases = if hits.iter().any(|a| a.kind == HitKind::Exact) {
                        let query = plan.text.trim().to_lowercase();
                        source
                            .user_catalog()
                            .aliases
                            .into_iter()
                            .filter(|a| a.name.trim().to_lowercase() == query)
                            .map(|a| launch_key(&a.target))
                            .collect()
                    } else {
                        HashSet::new()
                    };
                    (hits, aliases)
                };
                let mut inner = storage::lock_mutex(&self.inner);
                Ok(inner.finish_local(plan, apps, aliases, &self.usage))
            }
        }
    }

    /// 60ms 到了才调用文件来源。调用期间不持有调度锁，迟到结果按序号丢掉。
    pub fn poll(&self) -> Result<PollReport, DispatchError> {
        let now = self.now_ns();
        let job = {
            let mut inner = storage::lock_mutex(&self.inner);
            inner.sync()?;
            inner.take_file_job(now)
        };
        let Some(job) = job else {
            return Ok(PollReport {
                sent: false,
                accepted: false,
                view: self.view(),
            });
        };
        let result = storage::lock_mutex(&self.files).query(job.sequence, &job.text);
        let mut inner = storage::lock_mutex(&self.inner);
        let accepted = inner.finish_file(&job, result);
        let view = inner.view();
        Ok(PollReport {
            sent: true,
            accepted,
            view,
        })
    }

    /// 有本机路径要读时取出这一次。界面线程只调用 [`Self::submit`]，不在这里读目录。
    pub fn take_path_request(&self) -> Option<PathRequest> {
        let mut inner = storage::lock_mutex(&self.inner);
        let Mode::Search(state) = &mut inner.mode else {
            return None;
        };
        if !matches!(state.path, PathSlot::Pending) {
            return None;
        }
        let request = PathRequest {
            sequence: state.sequence,
            generation: state.generation,
            text: state.text.clone(),
        };
        state.path = PathSlot::InFlight;
        Some(request)
    }

    /// 在后台线程里读路径并写入这次搜索。序号已经变了就丢掉，返回 `false`。
    ///
    /// 不返回当时的结果。文件阶段可能在这之后才合并，界面投递时再读 [`Self::view`]。
    pub fn complete_path(&self, request: PathRequest) -> bool {
        let read = self.read_path(&request.text);
        let mut inner = storage::lock_mutex(&self.inner);
        let current = matches!(
            &inner.mode,
            Mode::Search(state)
                if state.sequence == request.sequence && state.generation == request.generation
        );
        if !current {
            return false;
        }
        let query = match &inner.mode {
            Mode::Search(state) => state.text.clone(),
            Mode::Empty | Mode::Capture => String::new(),
        };
        let hash = rank_query_hash(&query);
        self.usage.with_book(|book| {
            inner.apply_path(read, |path, folder| {
                let key = if folder {
                    UsageKey::Folder(path.to_owned())
                } else {
                    UsageKey::File(path.to_owned())
                };
                rank_weight(book, hash.as_deref(), &key)
            });
        });
        true
    }

    /// 测试用。替换之后，[`Self::complete_path`] 不再访问系统目录。
    #[cfg(test)]
    pub(crate) fn set_path_source(&self, source: Box<dyn PathLookup>) {
        *storage::lock_mutex(&self.paths) = Some(source);
    }

    fn read_path(&self, text: &str) -> PathRead {
        let mut slot = storage::lock_mutex(&self.paths);
        if let Some(custom) = slot.as_mut() {
            return custom.load(text);
        }
        drop(slot);
        load_system(text)
    }

    #[must_use]
    pub fn view(&self) -> QueryView {
        storage::lock_mutex(&self.inner).view()
    }

    /// 界面只接受当前序号。收集、空输入和更新的输入之后，旧序号为假。
    #[must_use]
    pub fn accepts(&self, sequence: u64) -> bool {
        storage::lock_mutex(&self.inner).accepts(sequence)
    }

    /// 网页搜索那一条用的搜索引擎。下一次投影这次搜索时读取。
    pub fn set_web_search_engine(&self, engine: WebSearchEngine) {
        storage::lock_mutex(&self.inner).web_engine = engine;
    }

    /// 从搜索结果打开一项。总次数和当前这次输入的次数各加 1。
    ///
    /// 当前输入已经清掉时，只加总次数。写盘由 [`Self::flush_usage`] 完成。
    pub fn record_open(&self, key: &UsageKey) -> bool {
        let query = {
            let inner = storage::lock_mutex(&self.inner);
            match &inner.mode {
                Mode::Search(state) => state.text.clone(),
                Mode::Empty | Mode::Capture => String::new(),
            }
        };
        self.record_open_for_query(key, &query)
    }

    /// 用打开当时的输入计次。搜索条收起之后仍用这一份。
    pub fn record_open_for_query(&self, key: &UsageKey, query: &str) -> bool {
        self.usage.record(key, query)
    }

    /// 把内存里的次数写入 `search-usage.json`。没有变化时不写。
    pub fn flush_usage(&self) {
        let keep = storage::lock_mutex(&self.inner).usage_keep();
        self.usage.flush(&keep);
    }

    #[must_use]
    pub fn usage_count(&self, key: &UsageKey) -> u64 {
        self.usage.item_count(key)
    }

    #[must_use]
    pub fn usage_query_count(&self, key: &UsageKey, query: &str) -> u64 {
        self.usage.query_count_text(key, query)
    }

    #[must_use]
    pub fn resident_todo_ids(&self) -> Vec<String> {
        storage::lock_mutex(&self.inner).index.todo_ids()
    }

    #[must_use]
    pub fn resident_note_ids(&self) -> Vec<String> {
        storage::lock_mutex(&self.inner).index.note_ids()
    }

    /// 搜索和收纳共用的缓存。
    #[must_use]
    pub fn icon_cache(&self) -> Arc<Mutex<IconCache>> {
        Arc::clone(&self.icons)
    }

    /// 只取当前可见行的图标。被 20 条名额丢掉的命中不会来取。
    /// 这一批算作用户请求，空闲预热会等到它结束再继续。
    pub fn load_visible_icons(&self) -> Vec<(super::model::IconKey, super::icon::RgbaImage)> {
        let keys = storage::lock_mutex(&self.inner).visible_icon_keys();
        let batch = UserBatch::enter(&self.icons);
        let mut loaded = Vec::new();
        for key in keys {
            if let Some(image) = batch.load(&key) {
                loaded.push((key, image));
            }
        }
        loaded
    }

    #[must_use]
    pub fn latency_records(&self) -> Vec<LatencyRecord> {
        storage::lock_mutex(&self.inner).latency.clone()
    }

    pub fn drain_latency_records(&self) -> Vec<LatencyRecord> {
        std::mem::take(&mut storage::lock_mutex(&self.inner).latency)
    }

    /// 界面在同序号的结果第一次渲染完成时调用。不依赖窗口类型。
    pub fn mark_rendered(&self, sequence: u64, source: &str, end_ns: u64) -> bool {
        let mut inner = storage::lock_mutex(&self.inner);
        let Some(record) = inner
            .latency
            .iter_mut()
            .find(|record| record.seq == sequence && record.source == Some(source))
        else {
            return false;
        };
        record.end_ns = Some(end_ns);
        true
    }

    pub fn mark_warmup(&self, sequence: u64) {
        let mut inner = storage::lock_mutex(&self.inner);
        for record in &mut inner.latency {
            if record.seq == sequence {
                record.warmup = true;
            }
        }
    }

    fn now_ns(&self) -> u64 {
        storage::lock_mutex(&self.clock).now_ns()
    }
}

impl Inner {
    fn rebuild(&mut self) -> Result<(), String> {
        self.index.rebuild_todos(&self.todos)?;
        self.index.rebuild_notes(&self.notes);
        self.index.rebuild_shelves(self.shelves.as_ref());
        while self.changes.try_recv().is_ok() {}
        self.index.rebuild_todos(&self.todos)?;
        self.index.rebuild_notes(&self.notes);
        self.index.rebuild_shelves(self.shelves.as_ref());
        Ok(())
    }

    fn sync(&mut self) -> Result<(), DispatchError> {
        if !self.built {
            return Err(DispatchError::NotReady);
        }
        let mut todo = false;
        let mut note = false;
        let mut shelf = false;
        while let Ok(event) = self.changes.try_recv() {
            match event.kind {
                EntityKind::Todo => todo = true,
                EntityKind::Note => note = true,
                EntityKind::Shelf => shelf = true,
                EntityKind::Config => {}
            }
        }
        if todo {
            self.index
                .rebuild_todos(&self.todos)
                .map_err(DispatchError::Index)?;
        }
        if note {
            self.index.rebuild_notes(&self.notes);
        }
        if shelf {
            self.index.rebuild_shelves(self.shelves.as_ref());
        }
        Ok(())
    }

    fn usage_keep(&self) -> UsageKeep {
        let mut keep = UsageKeep::default();
        if let Ok(lists) = self.todos.lists() {
            keep.todos_known = true;
            for list in lists {
                for item in list.items {
                    keep.todos.insert(item.id);
                }
            }
        }
        keep.notes_known = true;
        for note in self.notes.list() {
            keep.notes.insert(note.id);
        }
        for note in self.notes.deleted() {
            keep.notes.insert(note.id);
        }
        if let Some(shelves) = &self.shelves
            && let Ok(groups) = shelves.list()
        {
            keep.shelves_known = true;
            for group in groups {
                for item in &group.refs {
                    let token = UsageKeep::shelf_token(&group.id, &item.path);
                    if item.folder {
                        keep.shelf_folders.insert(token);
                    } else {
                        keep.shelf_files.insert(token);
                    }
                }
                for web in &group.web_refs {
                    if let Some(normalized) = normalize_web_url(&web.url) {
                        keep.webs.insert(normalized.key);
                    }
                }
            }
        }
        keep
    }

    fn begin(&mut self, surface: Surface, text: &str, now: u64) -> Result<Begun, DispatchError> {
        if !self.built {
            return Err(DispatchError::NotReady);
        }
        match surface {
            Surface::SearchBar => match classify_prefix(text) {
                crate::search::PrefixClass::Empty => {
                    self.invalidate(Mode::Empty);
                    Ok(Begun::Ready(self.view()))
                }
                crate::search::PrefixClass::TodoCapture(_)
                | crate::search::PrefixClass::NoteCapture(_) => {
                    self.invalidate(Mode::Capture);
                    Ok(Begun::Ready(self.view()))
                }
                crate::search::PrefixClass::Search => Ok(self.begin_search(text, now)),
            },
            Surface::Panel => {
                if text.is_empty() {
                    self.invalidate(Mode::Empty);
                    Ok(Begun::Ready(self.view()))
                } else {
                    Ok(self.begin_search(text, now))
                }
            }
        }
    }

    fn begin_search(&mut self, text: &str, now: u64) -> Begun {
        self.generation = self.generation.saturating_add(1);
        self.supersede_current();
        self.sequence = self.sequence.saturating_add(1);
        let sequence = self.sequence;
        let generation = self.generation;
        let blank = is_blank(text);
        let is_path = looks_like_local_path(text);
        self.mode = Mode::Search(Box::new(SearchState {
            sequence,
            generation,
            text: text.to_owned(),
            start_ns: now,
            local_ready: is_path,
            exact_aliases: HashSet::new(),
            local_groups: Vec::new(),
            file_hits: Vec::new(),
            file: if blank || is_path {
                FileSlot::Skipped
            } else {
                FileSlot::Waiting {
                    not_before_ns: now.saturating_add(FILE_DELAY_NS),
                }
            },
            unavailable: None,
            is_path,
            path_rows: Vec::new(),
            path_up: None,
            path: if is_path {
                PathSlot::Pending
            } else {
                PathSlot::Idle
            },
        }));
        self.latency.push(LatencyRecord {
            metric: LATENCY_METRIC_RESULT,
            source: Some(LATENCY_SOURCE_LOCAL),
            seq: sequence,
            start_ns: now,
            end_ns: None,
            warmup: false,
            superseded: false,
        });
        if is_path {
            Begun::Ready(self.view())
        } else {
            Begun::NeedApps(SearchPlan {
                sequence,
                generation,
                text: text.to_owned(),
            })
        }
    }

    fn invalidate(&mut self, mode: Mode) {
        self.generation = self.generation.saturating_add(1);
        self.supersede_current();
        self.mode = mode;
    }

    fn finish_local(
        &mut self,
        plan: SearchPlan,
        apps: Vec<AppHit>,
        aliases: HashSet<String>,
        usage: &UsageHandle,
    ) -> QueryView {
        let current = matches!(
            &self.mode,
            Mode::Search(state)
                if state.sequence == plan.sequence && state.generation == plan.generation
        );
        if !current {
            return self.view();
        }
        let groups = usage.with_book(|book| {
            local_groups(
                &self.index,
                book,
                rank_query_hash(&plan.text).as_deref(),
                &plan.text,
                &apps,
            )
        });
        if let Mode::Search(state) = &mut self.mode {
            state.exact_aliases = aliases;
            state.local_groups = groups;
            state.local_ready = true;
        }
        self.view()
    }

    fn take_file_job(&mut self, now: u64) -> Option<FileJob> {
        let Mode::Search(state) = &self.mode else {
            return None;
        };
        if !state.local_ready {
            return None;
        }
        let FileSlot::Waiting { not_before_ns } = state.file else {
            return None;
        };
        if now < not_before_ns {
            return None;
        }
        let job = FileJob {
            sequence: state.sequence,
            generation: state.generation,
            start_ns: state.start_ns,
            text: state.text.clone(),
        };
        if let Mode::Search(state) = &mut self.mode {
            state.file = FileSlot::InFlight;
        }
        Some(job)
    }

    fn finish_file(&mut self, job: &FileJob, result: FileQueryResult) -> bool {
        let current = matches!(
            &self.mode,
            Mode::Search(state)
                if state.sequence == job.sequence && state.generation == job.generation
        );
        if !current {
            self.push_file_sample(job, &result, true);
            return false;
        }
        if result.sequence != job.sequence {
            if let Mode::Search(state) = &mut self.mode {
                state.file = FileSlot::Done;
                state.file_hits.clear();
            }
            self.push_file_sample(job, &result, true);
            return false;
        }
        let unavailable = result.source == FileSource::Unavailable;
        let hits = if unavailable {
            Vec::new()
        } else {
            result.hits.clone()
        };
        if let Mode::Search(state) = &mut self.mode {
            state.file = FileSlot::Done;
            state.file_hits = hits;
            state.unavailable = unavailable.then_some(FILE_INDEX_UNAVAILABLE);
        }
        if matches!(
            result.source,
            FileSource::Everything | FileSource::WindowsSearch
        ) {
            self.push_file_sample(job, &result, false);
        }
        true
    }

    fn push_file_sample(&mut self, job: &FileJob, result: &FileQueryResult, superseded: bool) {
        let Some(source) = latency_source(result.source) else {
            return;
        };
        self.latency.push(LatencyRecord {
            metric: LATENCY_METRIC_RESULT,
            source: Some(source),
            seq: job.sequence,
            start_ns: job.start_ns,
            end_ns: None,
            warmup: false,
            superseded,
        });
    }

    fn supersede_current(&mut self) {
        let Mode::Search(state) = &self.mode else {
            return;
        };
        let sequence = state.sequence;
        // 已经画出来的结果不算被取代：新输入在它之后才到。
        for record in &mut self.latency {
            if record.seq == sequence && record.end_ns.is_none() {
                record.superseded = true;
            }
        }
    }

    fn accepts(&self, sequence: u64) -> bool {
        matches!(&self.mode, Mode::Search(state) if state.sequence == sequence)
    }

    fn apply_path(&mut self, read: PathRead, frequency: impl Fn(&str, bool) -> u64) {
        let presented = present(read, frequency);
        let Mode::Search(state) = &mut self.mode else {
            return;
        };
        state.path = PathSlot::Done;
        state.path_up = presented.up.clone();
        state.path_rows = path_rows(&presented);
    }

    fn view(&self) -> QueryView {
        match &self.mode {
            Mode::Empty => QueryView::idle(ViewPhase::Empty),
            Mode::Capture => QueryView::idle(ViewPhase::Capture),
            Mode::Search(state) => {
                let (rows, file) = project(state, self.web_engine, &self.usage);
                QueryView {
                    phase: ViewPhase::Results,
                    sequence: Some(state.sequence),
                    start_ns: Some(state.start_ns),
                    text: state.text.clone(),
                    rows,
                    file,
                    file_unavailable: if state.is_path {
                        None
                    } else {
                        state.unavailable
                    },
                    path_up: state.path_up.clone(),
                    path_count: state.path_rows.len(),
                    path_pending: matches!(state.path, PathSlot::Pending | PathSlot::InFlight),
                }
            }
        }
    }

    fn visible_icon_keys(&self) -> Vec<super::model::IconKey> {
        self.view()
            .rows
            .into_iter()
            .filter_map(|row| row.icon)
            .collect()
    }
}

fn project(
    state: &SearchState,
    engine: WebSearchEngine,
    usage: &UsageHandle,
) -> (Vec<SearchRow>, FileProgress) {
    if state.is_path {
        return (state.path_rows.clone(), FileProgress::Idle);
    }
    let mut groups = state.local_groups.clone();
    let progress = match state.file {
        FileSlot::Waiting { .. } => FileProgress::Waiting,
        FileSlot::InFlight => FileProgress::InFlight,
        FileSlot::Skipped => FileProgress::Settled,
        FileSlot::Done => {
            let (files, folders) = file_rows(&state.file_hits);
            if !files.is_empty() {
                groups.push(RankedGroup {
                    group: SearchGroup::File,
                    items: files,
                });
            }
            if !folders.is_empty() {
                groups.push(RankedGroup {
                    group: SearchGroup::Folder,
                    items: folders,
                });
            }
            FileProgress::Settled
        }
    };
    // 先合并后截断，避免弱命中耗尽后续类别的名额。稳定排序沿用各来源的原顺序。
    let mut rows: Vec<_> = groups.into_iter().flat_map(|group| group.items).collect();
    let shown = shelf_file_identities(&rows);
    rows.retain(|row| {
        !matches!((&row.group,&row.detail),
        (SearchGroup::File, RowDetail::File {path}) if shown.contains(&file_identity(path)))
    });
    let query = state.text.trim().to_lowercase();
    let hash = rank_query_hash(&query);
    usage.with_book(|book| {
        rows.sort_by_cached_key(|row| {
            let tier = if row.group == SearchGroup::Browser {
                0
            } else if matches!(&row.usage,UsageKey::App(key) if state.exact_aliases.contains(key)) {
                1
            } else {
                let kind = row.kind.unwrap_or_else(|| {
                    let name = row.label.to_lowercase();
                    if name == query {
                        HitKind::Exact
                    } else if name.starts_with(&query) {
                        HitKind::Prefix
                    } else if name.contains(&query) {
                        HitKind::Substring
                    } else {
                        HitKind::Fuzzy
                    }
                });
                2 + hit_kind_rank(kind)
            };
            (
                tier,
                std::cmp::Reverse(rank_weight(book, hash.as_deref(), &row.usage)),
            )
        });
    });
    rows.truncate(DISPLAY_LIMIT);
    if let Some(row) = web_search_row(&state.text, engine) {
        rows.push(row);
    }
    (rows, progress)
}

/// 有输入时总是有这一条，放在最后。输入像网址时「打开网址」仍在最前。
fn web_search_row(text: &str, engine: WebSearchEngine) -> Option<SearchRow> {
    if is_blank(text) {
        return None;
    }
    Some(SearchRow {
        group: SearchGroup::WebSearch,
        kind: None,
        usage: UsageKey::WebSearch,
        label: engine.label(text),
        location: String::new(),
        icon: None,
        detail: RowDetail::WebSearch {
            url: engine.search_url(text),
        },
    })
}

fn local_groups(
    index: &MemoryIndex,
    usage: &super::usage::UsageBook,
    query_hash: Option<&str>,
    text: &str,
    apps: &[AppHit],
) -> Vec<RankedGroup<SearchRow>> {
    let mut groups = Vec::new();
    if let Some(row) = browser_row(text) {
        groups.push(RankedGroup {
            group: SearchGroup::Browser,
            items: vec![row],
        });
    }
    let app_rows = rank_app_rows(apps, usage, query_hash);
    if !app_rows.is_empty() {
        groups.push(RankedGroup {
            group: SearchGroup::Application,
            items: app_rows,
        });
    }
    let todos = index.rank_todos(text, usage, query_hash);
    if !todos.is_empty() {
        groups.push(RankedGroup {
            group: SearchGroup::Todo,
            items: todos,
        });
    }
    let notes = index.rank_notes(text, usage, query_hash);
    if !notes.is_empty() {
        groups.push(RankedGroup {
            group: SearchGroup::Note,
            items: notes,
        });
    }
    let shelves = index.rank_shelves(text, usage, query_hash);
    if !shelves.is_empty() {
        groups.push(RankedGroup {
            group: SearchGroup::Shelf,
            items: shelves,
        });
    }
    groups
}

/// 输入像网址时放在最前。名称是「打开网址」，地址由 [`open_website`] 补全。
fn browser_row(text: &str) -> Option<SearchRow> {
    let url = open_website(text)?;
    Some(SearchRow {
        group: SearchGroup::Browser,
        kind: None,
        usage: UsageKey::Browser(url.clone()),
        label: OPEN_WEBSITE_LABEL.to_owned(),
        location: String::new(),
        icon: None,
        detail: RowDetail::Browser { url },
    })
}

fn rank_app_rows(
    hits: &[AppHit],
    usage: &super::usage::UsageBook,
    query_hash: Option<&str>,
) -> Vec<SearchRow> {
    let prepared = hits
        .iter()
        .enumerate()
        .filter_map(|(index, hit)| {
            let id = u64::try_from(index).ok()?;
            Some(Hit {
                id,
                role: FieldRole::Name,
                field_index: 0,
                kind: hit.kind,
                score: hit.score,
            })
        })
        .collect::<Vec<_>>();
    let counts = hits
        .iter()
        .map(|hit| {
            rank_weight(
                usage,
                query_hash,
                &UsageKey::App(launch_key(&hit.entry.target)),
            )
        })
        .collect::<Vec<_>>();
    rank_hits(&prepared, |id| {
        counts.get(id as usize).copied().unwrap_or(0)
    })
    .into_iter()
    .filter_map(|hit| {
        let index = usize::try_from(hit.id).ok()?;
        hits.get(index).map(|app| app_row(app, hit.kind))
    })
    .collect()
}

fn app_row(hit: &AppHit, kind: HitKind) -> SearchRow {
    let key = launch_key(&hit.entry.target);
    SearchRow {
        group: SearchGroup::Application,
        kind: Some(kind),
        usage: UsageKey::App(key),
        label: hit.entry.name.clone(),
        location: app_location(&hit.entry.target),
        icon: app_icon(hit),
        detail: RowDetail::App(hit.clone()),
    }
}

fn app_location(target: &LaunchTarget) -> String {
    match target {
        LaunchTarget::Path { path, .. } => path.display().to_string(),
        LaunchTarget::Aumid { .. } | LaunchTarget::Url { .. } => String::new(),
    }
}

fn app_icon(hit: &AppHit) -> Option<super::model::IconKey> {
    icon_of(&hit.entry)
}

/// 一条应用在图标缓存里的键。没有可取的文件或 AUMID 时为 `None`。
#[must_use]
pub fn icon_of(entry: &crate::apps::AppEntry) -> Option<super::model::IconKey> {
    if let Some(path) = &entry.icon_path {
        let path = path.to_string_lossy().to_string();
        if !path.is_empty() {
            return Some(super::model::IconKey {
                path,
                index: entry.icon_index,
            });
        }
    }
    match &entry.target {
        LaunchTarget::Path { path, .. } => {
            let path = path.to_string_lossy().to_string();
            (!path.is_empty()).then_some(super::model::IconKey { path, index: 0 })
        }
        LaunchTarget::Aumid { aumid } => {
            let aumid = aumid.trim();
            (!aumid.is_empty()).then(|| super::model::IconKey {
                path: format!(r"shell:AppsFolder\{aumid}"),
                index: 0,
            })
        }
        LaunchTarget::Url { .. } => None,
    }
}

fn shelf_file_identities(rows: &[SearchRow]) -> HashSet<String> {
    rows.iter()
        .filter_map(|row| match (&row.group, &row.detail) {
            (SearchGroup::Shelf, RowDetail::File { path }) => Some(file_identity(path)),
            _ => None,
        })
        .collect()
}

fn file_identity(path: &str) -> String {
    normalize_path(path)
        .map(|item| item.key)
        .unwrap_or_else(|_| path.to_owned())
}

fn file_rows(hits: &[FileHit]) -> (Vec<SearchRow>, Vec<SearchRow>) {
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for hit in hits {
        let row = file_row(hit);
        match hit.kind {
            FileKind::File => files.push(row),
            FileKind::Folder => folders.push(row),
        }
    }
    (files, folders)
}

fn path_rows(presented: &crate::search::PathRows) -> Vec<SearchRow> {
    if presented.timeout {
        return vec![SearchRow {
            group: SearchGroup::File,
            kind: None,
            usage: UsageKey::PathTimeout,
            label: READ_TIMEOUT_LABEL.to_owned(),
            location: String::new(),
            icon: None,
            detail: RowDetail::PathTimeout,
        }];
    }
    if presented.unavailable {
        return vec![SearchRow {
            group: SearchGroup::File,
            kind: None,
            usage: UsageKey::PathUnavailable,
            label: PATH_UNAVAILABLE_LABEL.to_owned(),
            location: String::new(),
            icon: None,
            detail: RowDetail::PathUnavailable,
        }];
    }
    let mut rows = Vec::new();
    if let Some(path) = &presented.open_folder {
        rows.push(open_path_folder(path));
    }
    if let Some(path) = &presented.open_file {
        rows.push(open_path_file(path));
    }
    rows.extend(presented.listed.iter().map(listed_row));
    rows
}

fn open_path_folder(path: &str) -> SearchRow {
    SearchRow {
        group: SearchGroup::Folder,
        kind: None,
        usage: UsageKey::Folder(path.to_owned()),
        label: open_folder_label(path),
        location: path.to_owned(),
        icon: Some(super::model::IconKey {
            path: path.to_owned(),
            index: 0,
        }),
        detail: RowDetail::Folder {
            path: path.to_owned(),
        },
    }
}

fn open_path_file(path: &str) -> SearchRow {
    SearchRow {
        group: SearchGroup::File,
        kind: None,
        usage: UsageKey::File(path.to_owned()),
        label: OPEN_FILE_LABEL.to_owned(),
        location: path.to_owned(),
        icon: Some(super::model::IconKey {
            path: path.to_owned(),
            index: 0,
        }),
        detail: RowDetail::File {
            path: path.to_owned(),
        },
    }
}

fn listed_row(item: &crate::search::Listed) -> SearchRow {
    let icon = Some(super::model::IconKey {
        path: item.path.clone(),
        index: 0,
    });
    if item.folder {
        SearchRow {
            group: SearchGroup::Folder,
            kind: item.kind,
            usage: UsageKey::Folder(item.path.clone()),
            label: item.name.clone(),
            location: item.path.clone(),
            icon,
            detail: RowDetail::Folder {
                path: item.path.clone(),
            },
        }
    } else {
        SearchRow {
            group: SearchGroup::File,
            kind: item.kind,
            usage: UsageKey::File(item.path.clone()),
            label: item.name.clone(),
            location: item.path.clone(),
            icon,
            detail: RowDetail::File {
                path: item.path.clone(),
            },
        }
    }
}

fn file_row(hit: &FileHit) -> SearchRow {
    let icon = if hit.path.is_empty() {
        None
    } else {
        Some(super::model::IconKey {
            path: hit.path.clone(),
            index: 0,
        })
    };
    match hit.kind {
        FileKind::File => SearchRow {
            group: SearchGroup::File,
            kind: None,
            usage: UsageKey::File(hit.path.clone()),
            label: hit.name.clone(),
            location: hit.path.clone(),
            icon,
            detail: RowDetail::File {
                path: hit.path.clone(),
            },
        },
        FileKind::Folder => SearchRow {
            group: SearchGroup::Folder,
            kind: None,
            usage: UsageKey::Folder(hit.path.clone()),
            label: hit.name.clone(),
            location: hit.path.clone(),
            icon,
            detail: RowDetail::Folder {
                path: hit.path.clone(),
            },
        },
    }
}

fn latency_source(source: FileSource) -> Option<&'static str> {
    match source {
        FileSource::Everything => Some(LATENCY_SOURCE_EVERYTHING),
        FileSource::WindowsSearch => Some(LATENCY_SOURCE_WINDOWS_SEARCH),
        FileSource::Unavailable | FileSource::Blank => None,
    }
}

fn is_blank(text: &str) -> bool {
    !text.chars().any(|ch| !ch.is_whitespace())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use crate::apps::AppHit;
    use crate::files::{
        EverythingStatus, FileHit, FileKind, FileQueryResult, FileSource, WindowsSearchStatus,
    };
    use crate::notes::{NoteCommands, NoteInput};
    use crate::storage::{Store, StorePaths};
    use crate::todos::TodoCommands;

    use crate::search::{DirItem, PathRead};

    use super::super::icon::MissingIcons;
    use super::super::model::{FileProgress, RowDetail, Surface, UsageKey};
    use super::FILE_DELAY_NS;
    use super::{AppLookup, Dispatch, FileLookup, Monotonic, PathLookup, Services, Sides};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("lanwork-dispatch-note-{nanos}-{seq}"));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    struct Clock;

    impl Monotonic for Clock {
        fn now_ns(&self) -> u64 {
            0
        }
    }

    struct NoApps;

    impl AppLookup for NoApps {
        fn query(&mut self, _text: &str) -> Vec<AppHit> {
            Vec::new()
        }
    }

    struct SharedClock(Arc<AtomicU64>);

    impl Monotonic for SharedClock {
        fn now_ns(&self) -> u64 {
            self.0.load(Ordering::Relaxed)
        }
    }

    struct OneIndexedFile;

    impl FileLookup for OneIndexedFile {
        fn query(&mut self, sequence: u64, _text: &str) -> FileQueryResult {
            FileQueryResult {
                sequence,
                everything: EverythingStatus::Ready,
                windows_search: WindowsSearchStatus::NotChecked,
                source: FileSource::Everything,
                hits: vec![FileHit {
                    name: "indexed.txt".to_owned(),
                    path: r"C:\Work\indexed.txt".to_owned(),
                    kind: FileKind::File,
                }],
            }
        }
    }

    struct NoFiles;

    impl FileLookup for NoFiles {
        fn query(&mut self, sequence: u64, _text: &str) -> FileQueryResult {
            FileQueryResult {
                sequence,
                everything: EverythingStatus::NotChecked,
                windows_search: WindowsSearchStatus::NotChecked,
                source: FileSource::Blank,
                hits: Vec::new(),
            }
        }
    }

    fn input(title: &str) -> NoteInput {
        NoteInput {
            title: title.to_owned(),
            body: String::new(),
            tags: Vec::new(),
            pinned: false,
        }
    }

    #[test]
    fn concurrent_query_sees_the_note_already_in_memory() {
        let temp = TempDir::new();
        let root = temp.path.clone();
        let store = Store::open(StorePaths {
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            user_profile: root.join("profile"),
            local_app_data: root.join("local"),
        })
        .unwrap();
        let todos = TodoCommands::open(store.clone());
        todos.boot().unwrap();
        let notes = NoteCommands::open(store.clone()).unwrap();
        let dispatch = Arc::new(Dispatch::new(
            store.clone(),
            Services {
                todos,
                notes: notes.clone(),
                shelves: None,
            },
            Sides {
                apps: NoApps,
                files: NoFiles,
                clock: Clock,
                icons: MissingIcons,
            },
        ));
        dispatch.build().unwrap();
        let created = notes.create(&input("旧标题")).unwrap();
        let indexed = dispatch.submit(Surface::Panel, "旧标题").unwrap();
        assert_eq!(indexed.rows.len(), 2);
        assert_eq!(indexed.rows[0].label, "旧标题");
        assert_eq!(indexed.rows[1].group, crate::search::SearchGroup::WebSearch);

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let done_rx = Arc::new(Mutex::new(done_rx));
        let wait_rx = Arc::clone(&done_rx);
        let reader = {
            let dispatch = Arc::clone(&dispatch);
            std::thread::spawn(move || {
                started_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("publish");
                let view = dispatch.submit(Surface::Panel, "新标题").unwrap();
                assert_eq!(
                    view.rows
                        .iter()
                        .filter(|row| row.group != crate::search::SearchGroup::WebSearch)
                        .map(|row| row.label.as_str())
                        .collect::<Vec<_>>(),
                    vec!["新标题"]
                );
                done_tx.send(()).unwrap();
            })
        };
        store.set_publish_probe(Some(Arc::new(move || {
            let _ = started_tx.send(());
            let _ = wait_rx
                .lock()
                .expect("done channel")
                .recv_timeout(Duration::from_secs(2));
        })));
        notes
            .save(&created.id, created.revision, &input("新标题"))
            .unwrap();
        store.set_publish_probe(None);
        reader.join().unwrap();
    }

    struct UnavailableFiles;

    impl FileLookup for UnavailableFiles {
        fn query(&mut self, sequence: u64, _text: &str) -> FileQueryResult {
            FileQueryResult {
                sequence,
                everything: EverythingStatus::NotRunning,
                windows_search: WindowsSearchStatus::Unavailable,
                source: FileSource::Unavailable,
                hits: Vec::new(),
            }
        }
    }

    struct FixedDir;

    impl PathLookup for FixedDir {
        fn load(&mut self, text: &str) -> PathRead {
            let entry = |name: &str, folder: bool| DirItem {
                name: name.to_owned(),
                folder,
                hidden: false,
                system: false,
            };
            match text {
                r"C:\tmp" | r#""C:\tmp""# | "C:/tmp" => PathRead::Folder {
                    path: r"C:\tmp".to_owned(),
                    up: Some(r"C:\".to_owned()),
                },
                r"C:\tmp\" => PathRead::Directory {
                    dir: r"C:\tmp".to_owned(),
                    filter: String::new(),
                    entries: vec![entry("sessions", true), entry("readme.txt", false)],
                    up: Some(r"C:\".to_owned()),
                },
                r"C:\tmp\se" => PathRead::Directory {
                    dir: r"C:\tmp".to_owned(),
                    filter: "se".to_owned(),
                    entries: vec![entry("sessions", true), entry("readme.txt", false)],
                    up: Some(r"C:\".to_owned()),
                },
                r"C:\tmp\readme.txt" => PathRead::File {
                    path: r"C:\tmp\readme.txt".to_owned(),
                    up: Some(r"C:\tmp\".to_owned()),
                },
                r"C:\empty" => PathRead::Folder {
                    path: r"C:\empty".to_owned(),
                    up: Some(r"C:\".to_owned()),
                },
                r"C:\empty\" => PathRead::Directory {
                    dir: r"C:\empty".to_owned(),
                    filter: String::new(),
                    entries: Vec::new(),
                    up: Some(r"C:\".to_owned()),
                },
                r"C:\missing\" => PathRead::Missing {
                    up: Some(r"C:\".to_owned()),
                },
                r"C:\Work\a" => PathRead::Directory {
                    dir: r"C:\Work".to_owned(),
                    filter: "a".to_owned(),
                    entries: vec![entry("ab.txt", false), entry("aa.txt", false)],
                    up: Some(r"C:\".to_owned()),
                },
                r"C:\Work\" => PathRead::Directory {
                    dir: r"C:\Work".to_owned(),
                    filter: String::new(),
                    entries: vec![
                        entry("b-file", false),
                        entry("a-dir", true),
                        entry("b-dir", true),
                        entry("a-file", false),
                    ],
                    up: Some(r"C:\".to_owned()),
                },
                r"C:\hang" => PathRead::Timeout {
                    up: Some(r"C:\".to_owned()),
                },
                _ => PathRead::NotPath,
            }
        }
    }

    #[test]
    fn explicit_path_direct_open_browse_filter_feedback_and_usage() {
        let temp = TempDir::new();
        let root = temp.path.clone();
        let store = Store::open(StorePaths {
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            user_profile: root.join("profile"),
            local_app_data: root.join("local"),
        })
        .unwrap();
        let todos = TodoCommands::open(store.clone());
        todos.boot().unwrap();
        let notes = NoteCommands::open(store.clone()).unwrap();
        notes.create(&input(r"C:\tmp 笔记")).unwrap();
        let dispatch = Dispatch::new(
            store,
            Services {
                todos,
                notes,
                shelves: None,
            },
            Sides {
                apps: NoApps,
                files: OneIndexedFile,
                clock: Clock,
                icons: MissingIcons,
            },
        );
        dispatch.build().unwrap();
        dispatch.set_path_source(Box::new(FixedDir));

        // 无尾斜杠的已存在文件夹：等待阶段不出现网页搜索、笔记或全盘命中。
        let pending = dispatch.submit(Surface::SearchBar, r"C:\tmp").unwrap();
        assert!(pending.rows.is_empty());
        assert!(pending.path_pending);
        assert_eq!(pending.file, FileProgress::Idle);
        assert!(pending.file_unavailable.is_none());

        let request = dispatch.take_path_request().expect("direct folder request");
        assert!(dispatch.complete_path(request));
        let direct = dispatch.view();
        assert!(!direct.path_pending);
        assert_eq!(direct.rows.len(), 1);
        assert_eq!(direct.rows[0].label, "打开 tmp");
        assert_eq!(direct.rows[0].location, r"C:\tmp");
        assert_eq!(direct.rows[0].group, crate::search::SearchGroup::Folder);
        assert_eq!(direct.path_up.as_deref(), Some(r"C:\"));
        assert!(matches!(
            direct.rows[0].detail,
            RowDetail::Folder { ref path } if path == r"C:\tmp"
        ));
        assert!(
            direct
                .rows
                .iter()
                .all(|row| row.group != crate::search::SearchGroup::WebSearch)
        );

        // 带引号与正斜杠同样直达本体。
        for variant in [r#""C:\tmp""#, "C:/tmp"] {
            dispatch.submit(Surface::SearchBar, variant).unwrap();
            let req = dispatch.take_path_request().expect("variant request");
            assert!(dispatch.complete_path(req));
            let view = dispatch.view();
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.rows[0].label, "打开 tmp");
            assert_eq!(view.rows[0].location, r"C:\tmp");
        }

        // 空目录：无尾斜杠直接打开本体，带尾斜杠列表为空且不混入网页搜索。
        dispatch.submit(Surface::SearchBar, r"C:\empty").unwrap();
        let req = dispatch.take_path_request().expect("empty direct");
        assert!(dispatch.complete_path(req));
        assert_eq!(dispatch.view().rows[0].label, "打开 empty");

        dispatch.submit(Surface::SearchBar, r"C:\empty\").unwrap();
        let req = dispatch.take_path_request().expect("empty browse");
        assert!(dispatch.complete_path(req));
        let empty_view = dispatch.view();
        assert!(empty_view.rows.is_empty());
        assert!(!empty_view.path_pending);

        // 带尾斜杠只列直接子项，输入前缀只在这一层筛选。
        dispatch.submit(Surface::SearchBar, r"C:\Work\").unwrap();
        let request = dispatch.take_path_request().expect("path request");
        assert!(dispatch.complete_path(request));
        let view = dispatch.view();
        let labels: Vec<_> = view.rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, ["a-dir", "b-dir", "a-file", "b-file"]);
        assert_eq!(view.rows[0].group, crate::search::SearchGroup::Folder);
        assert_eq!(view.path_up.as_deref(), Some(r"C:\"));
        assert!(matches!(
            view.rows[2].detail,
            RowDetail::File { ref path } if path == r"C:\Work\a-file"
        ));

        // 模拟加入收纳后对同一目录重新 submit。等待期间不允许打开旧行。
        let mut saved = None;
        let pending = dispatch.submit(Surface::SearchBar, &view.text).unwrap();
        assert!(pending.path_pending && pending.rows.is_empty());
        let waiting = crate::shell::selection_after_refresh(
            &mut saved,
            Some(&view.rows[1].usage),
            pending.text == view.text,
            &pending.rows,
            pending.path_pending,
        );
        assert!(pending.rows.get(waiting).is_none());
        assert!(dispatch.complete_path(dispatch.take_path_request().unwrap()));
        let refreshed = dispatch.view();
        let selected = crate::shell::selection_after_refresh(
            &mut saved,
            None,
            refreshed.text == pending.text,
            &refreshed.rows,
            refreshed.path_pending,
        );
        assert_eq!(refreshed.rows[selected].usage, view.rows[1].usage);
        assert_eq!(refreshed.rows[selected].label, "b-dir");

        dispatch.record_open(&UsageKey::File(r"C:\Work\aa.txt".to_owned()));
        assert_eq!(
            dispatch.usage_count(&UsageKey::File(r"C:\Work\aa.txt".to_owned())),
            1
        );
        dispatch.submit(Surface::SearchBar, r"C:\Work\a").unwrap();
        let request = dispatch.take_path_request().expect("filtered");
        assert!(dispatch.complete_path(request));
        let filtered = dispatch.view();
        let filtered_labels: Vec<_> = filtered.rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(filtered_labels, ["aa.txt", "ab.txt"]);

        // 完整文件路径仍直接打开文件，不显示网页搜索。
        dispatch
            .submit(Surface::SearchBar, r"C:\tmp\readme.txt")
            .unwrap();
        let req = dispatch.take_path_request().expect("file path");
        assert!(dispatch.complete_path(req));
        let file_view = dispatch.view();
        assert_eq!(file_view.rows.len(), 1);
        assert_eq!(file_view.rows[0].label, "打开这个文件");
        assert_eq!(file_view.rows[0].location, r"C:\tmp\readme.txt");
        assert_eq!(file_view.path_up.as_deref(), Some(r"C:\tmp\"));

        // 目录不可用和读取超时各有明确反馈行，不混入网页搜索，也不计使用次数。
        dispatch.submit(Surface::SearchBar, r"C:\missing\").unwrap();
        let req = dispatch.take_path_request().expect("missing");
        assert!(dispatch.complete_path(req));
        let missing = dispatch.view();
        assert_eq!(missing.rows.len(), 1);
        assert_eq!(missing.rows[0].label, "目录不可用");
        assert!(matches!(missing.rows[0].detail, RowDetail::PathUnavailable));
        assert_eq!(missing.rows[0].usage, UsageKey::PathUnavailable);
        assert!(!dispatch.record_open(&UsageKey::PathUnavailable));
        assert_eq!(dispatch.usage_count(&UsageKey::PathUnavailable), 0);

        dispatch.submit(Surface::SearchBar, r"C:\hang").unwrap();
        let request = dispatch.take_path_request().expect("timeout");
        assert!(dispatch.complete_path(request));
        let timed = dispatch.view();
        assert_eq!(timed.rows.len(), 1);
        assert_eq!(timed.rows[0].label, "读取超时");
        assert!(matches!(timed.rows[0].detail, RowDetail::PathTimeout));
        assert_eq!(timed.rows[0].usage, UsageKey::PathTimeout);
        assert!(!dispatch.record_open(&UsageKey::PathTimeout));
        assert_eq!(dispatch.usage_count(&UsageKey::PathTimeout), 0);

        // 普通查询保持正常（不走路径请求，有网页搜索）。
        let plain = dispatch.submit(Surface::SearchBar, "a:b").unwrap();
        assert!(dispatch.take_path_request().is_none());
        assert_eq!(
            plain.rows.last().map(|row| row.group),
            Some(crate::search::SearchGroup::WebSearch)
        );
    }

    #[test]
    fn explicit_path_ignores_file_index_in_early_late_and_unavailable_cases() {
        let now = Arc::new(AtomicU64::new(0));
        let temp = TempDir::new();
        let root = temp.path.clone();
        let store = Store::open(StorePaths {
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            user_profile: root.join("profile"),
            local_app_data: root.join("local"),
        })
        .unwrap();
        let todos = TodoCommands::open(store.clone());
        todos.boot().unwrap();
        let notes = NoteCommands::open(store.clone()).unwrap();
        let dispatch = Dispatch::new(
            store,
            Services {
                todos,
                notes,
                shelves: None,
            },
            Sides {
                apps: NoApps,
                files: OneIndexedFile,
                clock: SharedClock(Arc::clone(&now)),
                icons: MissingIcons,
            },
        );
        dispatch.build().unwrap();
        dispatch.set_path_source(Box::new(FixedDir));

        // 1) 普通查询触发文件索引后，再切到显式路径，旧文件索引不会混入。
        dispatch.submit(Surface::SearchBar, "tmp").unwrap();
        now.store(FILE_DELAY_NS, Ordering::Relaxed);
        let settled_plain = dispatch.poll().unwrap();
        assert!(settled_plain.sent && settled_plain.accepted);
        assert!(
            settled_plain
                .view
                .rows
                .iter()
                .any(|row| row.label == "indexed.txt")
        );

        // 2) 显式路径在 poll 之前和之后都不触发文件索引，也不混入全盘命中。
        dispatch.submit(Surface::SearchBar, r"C:\tmp").unwrap();
        now.store(FILE_DELAY_NS * 3, Ordering::Relaxed);
        let before_path = dispatch.poll().unwrap();
        assert!(!before_path.sent);
        assert!(before_path.view.rows.is_empty());

        let request = dispatch.take_path_request().expect("path request");
        assert!(dispatch.complete_path(request));
        now.store(FILE_DELAY_NS * 6, Ordering::Relaxed);
        let after_path = dispatch.poll().unwrap();
        assert!(!after_path.sent);
        let final_view = dispatch.view();
        assert_eq!(final_view.rows.len(), 1);
        assert_eq!(final_view.rows[0].label, "打开 tmp");
        assert!(
            final_view.rows.iter().all(|row| row.label != "indexed.txt"
                && row.group != crate::search::SearchGroup::WebSearch)
        );

        // 3) 乱序旧路径结果被新输入淘汰。
        dispatch.submit(Surface::SearchBar, r"C:\tmp\").unwrap();
        let stale_req = dispatch.take_path_request().expect("stale req");
        dispatch.submit(Surface::SearchBar, r"C:\tmp\se").unwrap();
        let fresh_req = dispatch.take_path_request().expect("fresh req");
        assert!(dispatch.complete_path(fresh_req));
        assert!(!dispatch.complete_path(stale_req));
        let fresh_view = dispatch.view();
        let labels: Vec<_> = fresh_view
            .rows
            .iter()
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(labels, ["sessions"]);

        // 4) 文件索引不可用时，显式路径依然可用且不报「文件索引不可用」，普通查询照常报告。
        let temp2 = TempDir::new();
        let root2 = temp2.path.clone();
        let store2 = Store::open(StorePaths {
            data_dir: root2.join("data"),
            cache_dir: root2.join("cache"),
            user_profile: root2.join("profile"),
            local_app_data: root2.join("local"),
        })
        .unwrap();
        let todos2 = TodoCommands::open(store2.clone());
        todos2.boot().unwrap();
        let notes2 = NoteCommands::open(store2.clone()).unwrap();
        let now2 = Arc::new(AtomicU64::new(0));
        let dispatch2 = Dispatch::new(
            store2,
            Services {
                todos: todos2,
                notes: notes2,
                shelves: None,
            },
            Sides {
                apps: NoApps,
                files: UnavailableFiles,
                clock: SharedClock(Arc::clone(&now2)),
                icons: MissingIcons,
            },
        );
        dispatch2.build().unwrap();
        dispatch2.set_path_source(Box::new(FixedDir));

        dispatch2.submit(Surface::SearchBar, r"C:\tmp").unwrap();
        let req = dispatch2
            .take_path_request()
            .expect("path when unavailable");
        assert!(dispatch2.complete_path(req));
        let view2 = dispatch2.view();
        assert_eq!(view2.rows.len(), 1);
        assert_eq!(view2.rows[0].label, "打开 tmp");
        assert!(view2.file_unavailable.is_none());

        dispatch2.submit(Surface::SearchBar, "tmp").unwrap();
        now2.store(FILE_DELAY_NS, Ordering::Relaxed);
        let plain2 = dispatch2.poll().unwrap();
        assert!(plain2.sent && plain2.accepted);
        assert_eq!(
            plain2.view.file_unavailable,
            Some(crate::files::FILE_INDEX_UNAVAILABLE)
        );
    }

    #[test]
    fn capture_mode_skips_file_search_and_rejects_stale_results() {
        struct CountingFiles(Arc<AtomicU64>);
        impl FileLookup for CountingFiles {
            fn query(&mut self, sequence: u64, _text: &str) -> FileQueryResult {
                self.0.fetch_add(1, Ordering::Relaxed);
                FileQueryResult {
                    sequence,
                    everything: EverythingStatus::Ready,
                    windows_search: WindowsSearchStatus::NotChecked,
                    source: FileSource::Everything,
                    hits: vec![FileHit {
                        name: "notes.txt".to_owned(),
                        path: r"C:\Work\notes.txt".to_owned(),
                        kind: FileKind::File,
                    }],
                }
            }
        }

        let temp = TempDir::new();
        let store = Store::open(StorePaths {
            data_dir: temp.path.join("data"),
            cache_dir: temp.path.join("cache"),
            user_profile: temp.path.join("profile"),
            local_app_data: temp.path.join("local"),
        })
        .unwrap();
        let todos = TodoCommands::open(store.clone());
        todos.boot().unwrap();
        let notes = NoteCommands::open(store.clone()).unwrap();
        let active = notes
            .create(&NoteInput {
                title: "notes 标题".into(),
                body: "第一行\n第二行关键".into(),
                tags: Vec::new(),
                pinned: false,
            })
            .unwrap();
        let trashed = notes
            .create(&NoteInput {
                title: "回收站 notes".into(),
                body: "不应出现".into(),
                tags: Vec::new(),
                pinned: false,
            })
            .unwrap();
        notes.soft_delete(&trashed.id, trashed.revision).unwrap();

        let file_calls = Arc::new(AtomicU64::new(0));
        let now = Arc::new(AtomicU64::new(0));
        let dispatch = Dispatch::new(
            store,
            Services {
                todos,
                notes: notes.clone(),
                shelves: None,
            },
            Sides {
                apps: NoApps,
                files: CountingFiles(Arc::clone(&file_calls)),
                clock: SharedClock(Arc::clone(&now)),
                icons: MissingIcons,
            },
        );
        dispatch.build().unwrap();

        // 先发起普通搜索（`/notes` 仍是搜索，不进入收集模式），再验证便签检索排除回收站。
        let search = dispatch.submit(Surface::SearchBar, "/notes").unwrap();
        assert_eq!(search.phase, super::super::model::ViewPhase::Results);
        let old_seq = search.sequence.expect("search sequence");

        let note_search = dispatch.submit(Surface::SearchBar, "notes").unwrap();
        assert_eq!(note_search.phase, super::super::model::ViewPhase::Results);
        assert!(
            note_search
                .rows
                .iter()
                .any(|row| matches!(&row.detail, RowDetail::Note { id } if id == &active.id))
        );
        assert!(
            !note_search
                .rows
                .iter()
                .any(|row| matches!(&row.detail, RowDetail::Note { id } if id == &trashed.id)),
            "回收站便签不应出现在搜索结果"
        );

        let capture = dispatch
            .submit(Surface::SearchBar, "/note 会议纪要")
            .unwrap();
        assert_eq!(capture.phase, super::super::model::ViewPhase::Capture);
        assert!(capture.sequence.is_none());
        assert!(capture.rows.is_empty());
        assert!(!dispatch.accepts(old_seq));

        now.store(FILE_DELAY_NS * 2, Ordering::Relaxed);
        let report = dispatch.poll().unwrap();
        assert!(!report.sent);
        assert_eq!(file_calls.load(Ordering::Relaxed), 0);

        // `/notes` 仍走正常搜索并触发文件查询。
        let back = dispatch.submit(Surface::SearchBar, "/notes").unwrap();
        assert_eq!(back.phase, super::super::model::ViewPhase::Results);
        now.store(FILE_DELAY_NS * 4, Ordering::Relaxed);
        let report = dispatch.poll().unwrap();
        assert!(report.sent && report.accepted);
        assert_eq!(file_calls.load(Ordering::Relaxed), 1);

        // 多行正文命中返回对应行。
        let body_hit = dispatch.submit(Surface::SearchBar, "第二行关键").unwrap();
        let row = body_hit
            .rows
            .iter()
            .find(|row| matches!(&row.detail, RowDetail::Note { id } if id == &active.id))
            .expect("body hit");
        assert_eq!(row.location, "第二行关键");
        assert_eq!(
            dispatch.note_commands().get(&active.id).unwrap().body,
            "第一行\n第二行关键"
        );
    }
}
