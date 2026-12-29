//! 收纳规则和写盘。
//!
//! 内存只在对应写入成功之后更新。变更消息在批次提交时发出，提交发生在内存更新之后。
//! 写盘失败时把已经替换的分组文件写回操作前内容，不提交、不发布 `EntityChanged`，
//! 内存保持操作前状态。回滚再失败时重新读入，让内存和磁盘一致，并返回错误。
//!
//! 这里只通过存储层改 `shelves/<id>.json`。不探测拖入路径的属性，
//! 也不对用户文件做删除、移动或复制。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::notes::{FloatDock, FloatGeometry, FloatStackSlot};
use crate::storage::{CollectionKind, DocumentId, Store, lock_mutex};
use crate::todos::{TodoCommands, TodoNotice};

use super::error::ShelfError;
use super::model::{
    AddRefsOutcome, EXISTS_TIMEOUT, IncomingRef, LoadedShelf, Shelf, ShelfFile, ShelfRef,
    normalize_name, sort_groups, unsupported,
};
use super::path::normalize_path;

#[derive(Default)]
struct Cache {
    groups: BTreeMap<String, Shelf>,
    skipped: BTreeMap<String, u32>,
    poisoned: bool,
}

struct ExistsCheck {
    timeout: Duration,
    probe: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

struct Inner {
    store: Store,
    cache: Mutex<Cache>,
    write: Mutex<()>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    seq: AtomicU64,
    exists: Mutex<ExistsCheck>,
    #[cfg(test)]
    fail_at: Mutex<Option<usize>>,
}

/// 收纳的进程内服务。克隆共享同一份缓存和写锁。
///
/// 界面应通过 [`super::ShelfCommands`] 调用。
#[derive(Clone)]
pub struct ShelfService {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ShelfService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShelfService")
            .field("store", &self.inner.store)
            .finish_non_exhaustive()
    }
}

impl ShelfService {
    /// 从 `shelves/` 加载。损坏的文件由存储层隔离，其余分组照常读入。
    pub fn open(store: Store) -> Result<Self, ShelfError> {
        Self::open_at(store, now_millis)
    }

    /// `now` 提供引用的加入时间。测试用它固定时间戳。
    pub fn open_at<F>(store: Store, now: F) -> Result<Self, ShelfError>
    where
        F: Fn() -> i64 + Send + Sync + 'static,
    {
        let service = Self {
            inner: Arc::new(Inner {
                store,
                cache: Mutex::new(Cache::default()),
                write: Mutex::new(()),
                now: Arc::new(now),
                seq: AtomicU64::new(1),
                exists: Mutex::new(ExistsCheck {
                    timeout: EXISTS_TIMEOUT,
                    probe: Arc::new(probe_filesystem),
                }),
                #[cfg(test)]
                fail_at: Mutex::new(None),
            }),
        };
        service.reload()?;
        let reload: Arc<dyn crate::storage::MemoryReload> = service.inner.clone();
        service.inner.store.watch_memory(&reload);
        drop(reload);
        Ok(service)
    }

    pub(crate) fn check_group_id(&self, id: &str) -> Result<(), ShelfError> {
        self.inner
            .store
            .document_path(&DocumentId::Shelf(id.to_owned()))?;
        Ok(())
    }

    pub(crate) fn check_todo_id(&self, id: &str) -> Result<(), ShelfError> {
        match self
            .inner
            .store
            .document_path(&DocumentId::Todo(id.to_owned()))
        {
            Ok(_) => Ok(()),
            Err(_) => Err(ShelfError::InvalidTodoId { id: id.to_owned() }),
        }
    }

    pub(crate) fn check_note_id(&self, id: &str) -> Result<(), ShelfError> {
        match self
            .inner
            .store
            .document_path(&DocumentId::Note(id.to_owned()))
        {
            Ok(_) => Ok(()),
            Err(_) => Err(ShelfError::InvalidNoteId { id: id.to_owned() }),
        }
    }

    pub fn create_group(&self, name: &str) -> Result<Shelf, ShelfError> {
        let name = normalize_name(name).ok_or(ShelfError::BlankName)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let order = next_order(self.groups()?.iter().map(|group| group.order))?;
        let id = self.allocate_id()?;
        let shelf = Shelf {
            id,
            name,
            order,
            todo_ids: Vec::new(),
            note_ids: Vec::new(),
            refs: Vec::new(),
            web_refs: Vec::new(),
            float: None,
            float_dock: None,
            float_stack: None,
            float_shown: None,
        };
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    pub fn rename_group(&self, id: &str, name: &str) -> Result<Shelf, ShelfError> {
        let name = normalize_name(name).ok_or(ShelfError::BlankName)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        if shelf.name == name {
            return Ok(shelf);
        }
        shelf.name = name;
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 删除分组数据文件。不改用户文件。
    pub fn delete_group(&self, id: &str) -> Result<(), ShelfError> {
        self.check_group_id(id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        self.ensure_editable(id)?;
        if self.lookup(id)?.is_none() {
            return Err(ShelfError::NotFound { id: id.to_owned() });
        }
        let mut batch = self.inner.store.begin_batch()?;
        batch.remove(&DocumentId::Shelf(id.to_owned()))?;
        self.cache_remove(id);
        batch.commit()?;
        Ok(())
    }

    pub fn reorder_groups(&self, ids: &[String]) -> Result<(), ShelfError> {
        for id in ids {
            self.check_group_id(id)?;
        }
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let groups = self.groups()?;
        let mut ordered = reorder(groups, ids)?;
        let mut changed = Vec::new();
        for (index, group) in ordered.iter_mut().enumerate() {
            let order = i64::try_from(index).unwrap_or(i64::MAX);
            if group.order != order {
                group.order = order;
                changed.push(group.clone());
            }
        }
        self.persist(&changed)?;
        Ok(())
    }

    /// 把路径加入分组。
    ///
    /// `group_id` 为空且当前没有分组时，创建名为「收纳」的分组，和引用同一次写入。
    /// 同一分组内规范化路径相同则不新增。任何失败都不留下空分组。
    pub fn add_refs(
        &self,
        group_id: Option<&str>,
        incoming: &[IncomingRef],
    ) -> Result<AddRefsOutcome, ShelfError> {
        if let Some(id) = group_id {
            self.check_group_id(id)?;
        }
        let prepared = prepare_incoming(incoming)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let groups = self.groups()?;
        let shelf = match group_id {
            Some(id) => self.group(id)?,
            None if groups.is_empty() => {
                if prepared.is_empty() {
                    return Ok(AddRefsOutcome {
                        group: None,
                        added: 0,
                    });
                }
                let id = self.allocate_id()?;
                Shelf {
                    id,
                    name: super::model::DEFAULT_GROUP_NAME.to_owned(),
                    order: next_order(groups.iter().map(|group| group.order))?,
                    todo_ids: Vec::new(),
                    note_ids: Vec::new(),
                    refs: Vec::new(),
                    web_refs: Vec::new(),
                    float: None,
                    float_dock: None,
                    float_stack: None,
                    float_shown: None,
                }
            }
            None => return Err(ShelfError::TargetGroupRequired),
        };
        let mut next = shelf.clone();
        let added_at = (self.inner.now)();
        let mut added = 0usize;
        for item in prepared {
            if next
                .refs
                .iter()
                .any(|existing| existing.path_key() == item.key)
            {
                continue;
            }
            next.refs.push(ShelfRef {
                path: item.stored,
                name: item.name,
                folder: item.folder,
                added_at,
            });
            added += 1;
        }
        if added == 0 {
            let group = if group_id.is_some() {
                Some(shelf)
            } else {
                None
            };
            return Ok(AddRefsOutcome { group, added: 0 });
        }
        self.persist_one(&next)?;
        Ok(AddRefsOutcome {
            group: Some(next),
            added,
        })
    }

    /// 从分组去掉一条引用。不改用户文件。
    pub fn remove_ref(&self, id: &str, path: &str) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        let normalized = normalize_path(path)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        let before = shelf.refs.len();
        shelf.refs.retain(|item| item.path_key() != normalized.key);
        if shelf.refs.len() == before {
            return Err(ShelfError::RefNotFound {
                id: id.to_owned(),
                path: path.to_owned(),
            });
        }
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 把网址加入分组。
    ///
    /// 比较范围是全部分组：规范化结果相同则不新增，也不改先加入的那一条。
    /// `group_id` 为空且当前没有分组时，创建名为「收纳」的分组，和引用同一次写入。
    /// 一批里有一条无法规范化，则整批不写。写盘失败时不留下空分组。
    pub fn add_web_refs(
        &self,
        group_id: Option<&str>,
        incoming: &[super::model::IncomingWeb],
    ) -> Result<AddRefsOutcome, ShelfError> {
        if let Some(id) = group_id {
            self.check_group_id(id)?;
        }
        let prepared = prepare_web(incoming)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let groups = self.groups()?;
        let shelf = match group_id {
            Some(id) => self.group(id)?,
            None if groups.is_empty() => {
                if prepared.is_empty() {
                    return Ok(AddRefsOutcome {
                        group: None,
                        added: 0,
                    });
                }
                let id = self.allocate_id()?;
                Shelf {
                    id,
                    name: super::model::DEFAULT_GROUP_NAME.to_owned(),
                    order: next_order(groups.iter().map(|group| group.order))?,
                    todo_ids: Vec::new(),
                    note_ids: Vec::new(),
                    refs: Vec::new(),
                    web_refs: Vec::new(),
                    float: None,
                    float_dock: None,
                    float_stack: None,
                    float_shown: None,
                }
            }
            None => return Err(ShelfError::TargetGroupRequired),
        };
        let mut seen = web_keys(&groups);
        let mut next = shelf.clone();
        let added_at = (self.inner.now)();
        let mut added = 0usize;
        for item in prepared {
            if !seen.insert(item.key) {
                continue;
            }
            next.web_refs.push(super::model::WebRef {
                url: item.stored,
                title: item.title,
                added_at,
            });
            added += 1;
        }
        if added == 0 {
            let group = if group_id.is_some() {
                Some(shelf)
            } else {
                None
            };
            return Ok(AddRefsOutcome { group, added: 0 });
        }
        self.persist_one(&next)?;
        Ok(AddRefsOutcome {
            group: Some(next),
            added,
        })
    }

    /// 从分组去掉一条网页引用。不关闭、不移动浏览器标签。
    pub fn remove_web_ref(&self, id: &str, url: &str) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        let normalized =
            super::weblink::normalize_web_url(url).ok_or_else(|| ShelfError::InvalidUrl {
                url: url.to_owned(),
            })?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        let before = shelf.web_refs.len();
        shelf.web_refs.retain(|item| {
            super::weblink::normalize_web_url(&item.url)
                .is_none_or(|existing| existing.key != normalized.key)
        });
        if shelf.web_refs.len() == before {
            return Err(ShelfError::RefNotFound {
                id: id.to_owned(),
                path: url.to_owned(),
            });
        }
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 把一篇便签的稳定 ID 引用加入分组。不复制正文，也不删除原文。
    ///
    /// `group_id` 为空且当前没有分组时，创建名为「收纳」的分组，和引用同一次写入。
    /// 同一分组里已经有这篇便签时不新增、不写盘，`added` 为 0。
    pub fn add_note_ref(
        &self,
        group_id: Option<&str>,
        note_id: &str,
    ) -> Result<AddRefsOutcome, ShelfError> {
        if let Some(id) = group_id {
            self.check_group_id(id)?;
        }
        self.check_note_id(note_id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let groups = self.groups()?;
        let shelf = match group_id {
            Some(id) => self.group(id)?,
            None if groups.is_empty() => {
                let id = self.allocate_id()?;
                Shelf {
                    id,
                    name: super::model::DEFAULT_GROUP_NAME.to_owned(),
                    order: next_order(groups.iter().map(|group| group.order))?,
                    todo_ids: Vec::new(),
                    note_ids: Vec::new(),
                    refs: Vec::new(),
                    web_refs: Vec::new(),
                    float: None,
                    float_dock: None,
                    float_stack: None,
                    float_shown: None,
                }
            }
            None => return Err(ShelfError::TargetGroupRequired),
        };
        if shelf.note_ids.iter().any(|existing| existing == note_id) {
            return Ok(AddRefsOutcome {
                group: Some(shelf),
                added: 0,
            });
        }
        let mut next = shelf;
        next.note_ids.push(note_id.to_owned());
        self.persist_one(&next)?;
        Ok(AddRefsOutcome {
            group: Some(next),
            added: 1,
        })
    }

    /// 从分组去掉一条便签引用。不删除原便签。
    pub fn remove_note_ref(&self, id: &str, note_id: &str) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        self.check_note_id(note_id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        let before = shelf.note_ids.len();
        shelf.note_ids.retain(|existing| existing != note_id);
        if shelf.note_ids.len() == before {
            return Err(ShelfError::RefNotFound {
                id: id.to_owned(),
                path: note_id.to_owned(),
            });
        }
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 把路径引用和网页引用从一组挪到另一组。
    ///
    /// 同一分组，或这次没有给出引用时，不写盘。一条都对不上时返回 [`ShelfError::RefNotFound`]，也不写盘。
    /// 路径在目标分组里已经有一条时，只从源分组去掉，
    /// 不留下第二条。网页引用在全部分组里仍只留一条：从源分组拿走，加到目标分组末尾。
    /// 两组在同一次写入里保存。不移动、不复制、不删除用户文件，也不关闭或移动浏览器标签。
    pub fn move_refs(
        &self,
        from_id: &str,
        to_id: &str,
        paths: &[String],
        urls: &[String],
    ) -> Result<super::model::MoveRefsOutcome, ShelfError> {
        self.check_group_id(from_id)?;
        self.check_group_id(to_id)?;
        let path_keys = path_keys_of(paths)?;
        let url_keys = url_keys_of(urls)?;
        if from_id == to_id || (path_keys.is_empty() && url_keys.is_empty()) {
            let shelf = self.get(from_id)?;
            return Ok(super::model::MoveRefsOutcome {
                target: shelf.clone(),
                source: shelf,
                moved: 0,
            });
        }
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut source = self.group(from_id)?;
        let mut target = self.group(to_id)?;
        let mut moved = 0usize;
        let mut taken_paths = Vec::new();
        source.refs.retain(|item| {
            if path_keys.iter().any(|key| key == &item.path_key()) {
                taken_paths.push(item.clone());
                false
            } else {
                true
            }
        });
        for item in taken_paths {
            let key = item.path_key();
            if !target
                .refs
                .iter()
                .any(|existing| existing.path_key() == key)
            {
                target.refs.push(item);
            }
            moved += 1;
        }
        let mut taken_web = Vec::new();
        source.web_refs.retain(|item| {
            let matched = super::weblink::normalize_web_url(&item.url)
                .is_some_and(|normalized| url_keys.iter().any(|key| key == &normalized.key));
            if matched {
                taken_web.push(item.clone());
                false
            } else {
                true
            }
        });
        for item in taken_web {
            let key = super::weblink::normalize_web_url(&item.url).map(|normalized| normalized.key);
            let already = key.as_ref().is_some_and(|key| {
                target.web_refs.iter().any(|existing| {
                    super::weblink::normalize_web_url(&existing.url)
                        .is_some_and(|normalized| normalized.key == *key)
                })
            });
            if !already {
                target.web_refs.push(item);
            }
            moved += 1;
        }
        if moved == 0 {
            return Err(ShelfError::RefNotFound {
                id: from_id.to_owned(),
                path: paths.first().or(urls.first()).cloned().unwrap_or_default(),
            });
        }
        self.persist(&[source.clone(), target.clone()])?;
        Ok(super::model::MoveRefsOutcome {
            source,
            target,
            moved,
        })
    }

    /// 再关联一条待办，排在已有关联之后。已经关联这一条时不写盘。
    ///
    /// 只校验待办 id 的格式。该 id 是否已有待办，产品规格没有写，这里不检查。
    pub fn link_todo(&self, id: &str, todo_id: &str) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        self.check_todo_id(todo_id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        if shelf.todo_ids.iter().any(|existing| existing == todo_id) {
            return Ok(shelf);
        }
        shelf.todo_ids.push(todo_id.to_owned());
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 记下这个分组的悬浮窗的展开位置、大小和贴边。不改名称、顺序、关联和引用。
    ///
    /// 这是界面记下的值，服务不判断它是否还在某个显示器内。值没有变化时不写盘。
    /// `dock` 为 `None` 表示不贴边。
    pub fn set_float(
        &self,
        id: &str,
        geometry: FloatGeometry,
        dock: Option<FloatDock>,
    ) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        if shelf.float == Some(geometry) && shelf.float_dock == dock {
            return Ok(shelf);
        }
        shelf.float = Some(geometry);
        shelf.float_dock = dock;
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 记下这个分组属于哪一叠。不改名称、顺序、关联和引用。值没有变化时不写盘。
    pub fn set_stack(&self, id: &str, slot: Option<FloatStackSlot>) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        if shelf.float_stack == slot {
            return Ok(shelf);
        }
        shelf.float_stack = slot;
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 记下这个分组是否留在下次要打开的那一组里。
    ///
    /// 不改名称、引用、位置和叠页。值没有变化时不写盘。
    pub fn set_shown(&self, id: &str, shown: bool) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        if shelf.float_shown == Some(shown) {
            return Ok(shelf);
        }
        shelf.float_shown = Some(shown);
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 解除这个分组对一条待办的关联，其余关联不动。没有这条关联时不写盘。
    pub fn unlink_todo(&self, id: &str, todo_id: &str) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        self.check_todo_id(todo_id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let mut shelf = self.group(id)?;
        let before = shelf.todo_ids.len();
        shelf.todo_ids.retain(|existing| existing != todo_id);
        if shelf.todo_ids.len() == before {
            return Ok(shelf);
        }
        self.persist_one(&shelf)?;
        Ok(shelf)
    }

    /// 按待办 id 解除所有分组上对这一条的关联，各分组的其他关联不动。没有关联时不写盘。
    pub fn unlink_todo_everywhere(&self, todo_id: &str) -> Result<Vec<String>, ShelfError> {
        self.check_todo_id(todo_id)?;
        let _write = lock_mutex(&self.inner.write);
        self.ensure_usable()?;
        let changed: Vec<Shelf> = self
            .groups()?
            .into_iter()
            .filter(|group| group.todo_ids.iter().any(|existing| existing == todo_id))
            .map(|mut group| {
                group.todo_ids.retain(|existing| existing != todo_id);
                group
            })
            .collect();
        let ids = changed.iter().map(|group| group.id.clone()).collect();
        self.persist(&changed)?;
        Ok(ids)
    }

    /// 收到待办永久删除事件后解除关联。
    ///
    /// 目前唯一的事件是 [`TodoNotice::Purged`]。待办服务在永久删除写入成功后发出它。
    pub fn apply_todo_notice(&self, notice: &TodoNotice) -> Result<(), ShelfError> {
        match notice {
            TodoNotice::Purged { item_id } => {
                self.unlink_todo_everywhere(item_id)?;
                Ok(())
            }
        }
    }

    /// 订阅待办服务的领域事件，并补上订阅前已经永久删除的关联。
    ///
    /// 先订阅，这样补解除期间新发出的 `Purged` 留在通道里。然后同步处理
    /// `todo-purge-pending.json`：只解除记录中已经不在任何清单里的 id，
    /// 写盘成功后才从记录去掉。待办还在时不解除。不在记录里的关联不动。
    /// 随后的事件在后台线程里解除并确认记录，直到订阅端关闭。重复调用会再订一份。
    pub fn watch_todo_notices(&self, todos: &TodoCommands) {
        let notices = todos.subscribe_notices();
        self.finish_pending_purges(todos);
        self.watch_notices_acking(notices, todos.clone());
    }

    fn finish_pending_purges(&self, todos: &TodoCommands) {
        let ids = match todos.pending_purges() {
            Ok(ids) => ids,
            Err(err) => {
                todos
                    .store()
                    .log_warn(&format!("读取待办清除记录失败，本次不补解除关联：{err}"));
                return;
            }
        };
        let mut acked = Vec::new();
        for id in ids {
            match todos.item(&id) {
                Ok(_) => continue,
                Err(crate::todos::TodoError::ItemNotFound { .. }) => {}
                Err(crate::todos::TodoError::NotLoaded) => {
                    todos.store().log_warn("待办尚未加载，本次不补解除关联");
                    break;
                }
                Err(err) => {
                    todos
                        .store()
                        .log_warn(&format!("读取待办失败，本次不解除关联：{id}：{err}"));
                    continue;
                }
            }
            match self.unlink_todo_everywhere(&id) {
                Ok(_) => acked.push(id),
                Err(err) => {
                    todos
                        .store()
                        .log_warn(&format!("补解除收纳关联失败，已跳过：{id}：{err}"));
                }
            }
        }
        if let Err(err) = todos.ack_purges(&acked) {
            todos
                .store()
                .log_warn(&format!("确认待办清除记录失败，下次启动再试：{err}"));
        }
    }

    fn watch_notices_acking(&self, notices: Receiver<TodoNotice>, todos: TodoCommands) {
        let service = self.clone();
        thread::Builder::new()
            .name("lanwork-shelf-todo-notice".to_owned())
            .spawn(move || {
                while let Ok(notice) = notices.recv() {
                    let TodoNotice::Purged { item_id } = &notice;
                    match service.unlink_todo_everywhere(item_id) {
                        Ok(_) => {
                            let _ = todos.ack_purges(std::slice::from_ref(item_id));
                        }
                        Err(err) => {
                            todos.store().log_warn(&format!(
                                "解除收纳关联失败，清除记录保留：{item_id}：{err}"
                            ));
                        }
                    }
                }
            })
            .expect("spawn shelf notice thread");
    }

    /// 只按通道里的事件解除关联，不读清除记录。
    #[cfg(test)]
    pub(crate) fn watch_notices(&self, notices: Receiver<TodoNotice>) {
        let service = self.clone();
        thread::Builder::new()
            .name("lanwork-shelf-todo-notice".to_owned())
            .spawn(move || {
                while let Ok(notice) = notices.recv() {
                    let _ = service.apply_todo_notice(&notice);
                }
            })
            .expect("spawn shelf notice thread");
    }

    pub fn get(&self, id: &str) -> Result<Shelf, ShelfError> {
        self.check_group_id(id)?;
        self.ensure_usable()?;
        self.group(id)
    }

    pub fn list(&self) -> Result<Vec<Shelf>, ShelfError> {
        self.ensure_usable()?;
        let mut groups = self.groups()?;
        sort_groups(&mut groups);
        Ok(groups)
    }

    /// 在后台线程检查路径是否存在。
    ///
    /// 每条路径单独计时。超时、查询失败或路径无法规范化时，该条为 false。
    /// 结果与输入顺序一致。不修改用户文件。
    pub fn check_exists(&self, paths: &[String]) -> Vec<bool> {
        let check = lock_mutex(&self.inner.exists);
        let timeout = check.timeout;
        let probe = Arc::clone(&check.probe);
        drop(check);
        let mut workers = Vec::with_capacity(paths.len());
        for path in paths {
            let probe = Arc::clone(&probe);
            let path = path.clone();
            workers.push(thread::spawn(move || path_exists(&path, &probe, timeout)));
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap_or(false))
            .collect()
    }

    fn ensure_usable(&self) -> Result<(), ShelfError> {
        if lock_mutex(&self.inner.cache).poisoned {
            Err(ShelfError::Unreadable)
        } else {
            Ok(())
        }
    }

    fn poison(&self) {
        let mut cache = lock_mutex(&self.inner.cache);
        cache.groups.clear();
        cache.skipped.clear();
        cache.poisoned = true;
    }

    fn group(&self, id: &str) -> Result<Shelf, ShelfError> {
        self.ensure_editable(id)?;
        self.lookup(id)?
            .ok_or_else(|| ShelfError::NotFound { id: id.to_owned() })
    }

    fn ensure_editable(&self, id: &str) -> Result<(), ShelfError> {
        let cache = lock_mutex(&self.inner.cache);
        if let Some(found) = cache.skipped.get(id) {
            return Err(unsupported(id, *found));
        }
        Ok(())
    }

    fn lookup(&self, id: &str) -> Result<Option<Shelf>, ShelfError> {
        let cache = lock_mutex(&self.inner.cache);
        Ok(cache.groups.get(id).cloned())
    }

    fn groups(&self) -> Result<Vec<Shelf>, ShelfError> {
        let cache = lock_mutex(&self.inner.cache);
        Ok(cache.groups.values().cloned().collect())
    }

    fn persist_one(&self, shelf: &Shelf) -> Result<(), ShelfError> {
        self.persist(std::slice::from_ref(shelf))
    }

    fn persist(&self, shelves: &[Shelf]) -> Result<(), ShelfError> {
        if shelves.is_empty() {
            return Ok(());
        }
        let preimages = {
            let cache = lock_mutex(&self.inner.cache);
            shelves
                .iter()
                .map(|shelf| cache.groups.get(&shelf.id).cloned())
                .collect::<Vec<_>>()
        };
        let fail_at = self.take_fail_at();
        let mut batch = self.inner.store.begin_batch()?;
        let mut replaced = Vec::new();
        for (index, shelf) in shelves.iter().enumerate() {
            if fail_at == Some(index) {
                drop(batch);
                return self.finish_failed(&preimages, &replaced, injected_error());
            }
            let file = ShelfFile::from_shelf(shelf);
            match batch.write_json(&DocumentId::Shelf(shelf.id.clone()), &file) {
                Ok(_) => replaced.push(shelf.id.clone()),
                Err(err) => {
                    drop(batch);
                    return self.finish_failed(&preimages, &replaced, err.into());
                }
            }
        }
        self.cache_upsert(shelves);
        batch.commit()?;
        Ok(())
    }

    fn finish_failed(
        &self,
        preimages: &[Option<Shelf>],
        replaced: &[String],
        err: ShelfError,
    ) -> Result<(), ShelfError> {
        if replaced.is_empty() {
            return Err(err);
        }
        match self.restore(preimages, replaced) {
            Ok(()) => Err(err),
            Err(_) => match self.reload() {
                Ok(()) => Err(err),
                Err(reload_err) => {
                    self.poison();
                    Err(reload_err)
                }
            },
        }
    }

    /// 把本批次已经替换的数据文件写回操作前内容。不提交，因此不发布变更。
    fn restore(&self, preimages: &[Option<Shelf>], replaced: &[String]) -> Result<(), ShelfError> {
        let mut batch = self.inner.store.begin_batch()?;
        for id in replaced {
            let previous = preimages.iter().find_map(|shelf| {
                shelf
                    .as_ref()
                    .filter(|shelf| shelf.id == *id)
                    .map(ShelfFile::from_shelf)
            });
            let write = if let Some(file) = previous {
                batch
                    .write_json(&DocumentId::Shelf(id.clone()), &file)
                    .map(|_| ())
            } else {
                batch.remove(&DocumentId::Shelf(id.clone())).map(|_| ())
            };
            if let Err(err) = write {
                drop(batch);
                return Err(err.into());
            }
        }
        drop(batch);
        Ok(())
    }

    fn cache_upsert(&self, shelves: &[Shelf]) {
        let mut cache = lock_mutex(&self.inner.cache);
        for shelf in shelves {
            cache.skipped.remove(&shelf.id);
            cache.groups.insert(shelf.id.clone(), shelf.clone());
        }
    }

    fn cache_remove(&self, id: &str) {
        let mut cache = lock_mutex(&self.inner.cache);
        cache.groups.remove(id);
        cache.skipped.remove(id);
    }

    fn reload(&self) -> Result<(), ShelfError> {
        reload_inner(&self.inner)
    }

    fn allocate_id(&self) -> Result<String, ShelfError> {
        for _ in 0..32 {
            let seq = self.inner.seq.fetch_add(1, Ordering::Relaxed);
            let millis = (self.inner.now)();
            let id = format!("s{millis:x}{seq:x}");
            let taken = {
                let cache = lock_mutex(&self.inner.cache);
                cache.groups.contains_key(&id) || cache.skipped.contains_key(&id)
            };
            if taken {
                continue;
            }
            self.check_group_id(&id)?;
            return Ok(id);
        }
        Err(ShelfError::AllocateId)
    }

    fn take_fail_at(&self) -> Option<usize> {
        #[cfg(test)]
        {
            return lock_mutex(&self.inner.fail_at).take();
        }
        #[cfg(not(test))]
        {
            None
        }
    }

    #[cfg(test)]
    fn fail_next_write_at(&self, index: usize) {
        *lock_mutex(&self.inner.fail_at) = Some(index);
    }

    #[cfg(test)]
    fn set_exists_check<F>(&self, timeout: Duration, probe: F)
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        *lock_mutex(&self.inner.exists) = ExistsCheck {
            timeout,
            probe: Arc::new(probe),
        };
    }
}

struct PreparedRef {
    stored: String,
    key: String,
    name: String,
    folder: bool,
}

fn prepare_incoming(incoming: &[IncomingRef]) -> Result<Vec<PreparedRef>, ShelfError> {
    let mut prepared = Vec::new();
    let mut seen = Vec::new();
    for item in incoming {
        let normalized = normalize_path(&item.path)?;
        if seen.iter().any(|key| key == &normalized.key) {
            continue;
        }
        seen.push(normalized.key.clone());
        prepared.push(PreparedRef {
            stored: normalized.stored,
            key: normalized.key,
            name: normalized.name,
            folder: item.folder,
        });
    }
    Ok(prepared)
}

fn path_exists(
    path: &str,
    probe: &Arc<dyn Fn(&str) -> bool + Send + Sync>,
    timeout: Duration,
) -> bool {
    let Ok(normalized) = normalize_path(path) else {
        return false;
    };
    let (sender, receiver) = mpsc::channel();
    let probe = Arc::clone(probe);
    let stored = normalized.stored;
    let _ = thread::Builder::new()
        .name("lanwork-shelf-exists".to_owned())
        .spawn(move || {
            let found = probe(&stored);
            let _ = sender.send(found);
        });
    receiver.recv_timeout(timeout).unwrap_or(false)
}

fn probe_filesystem(path: &str) -> bool {
    std::path::Path::new(path).try_exists().unwrap_or(false)
}

impl ShelfRef {
    fn path_key(&self) -> String {
        super::path::fold_key(&self.path)
    }
}

fn next_order(values: impl Iterator<Item = i64>) -> Result<i64, ShelfError> {
    values.max().map_or(Ok(0), |max| {
        max.checked_add(1).ok_or(ShelfError::InvalidOrder)
    })
}

fn reorder(mut groups: Vec<Shelf>, ids: &[String]) -> Result<Vec<Shelf>, ShelfError> {
    if groups.len() != ids.len() {
        return Err(ShelfError::InvalidOrder);
    }
    let mut ordered = Vec::with_capacity(groups.len());
    for id in ids {
        let Some(pos) = groups.iter().position(|group| group.id == *id) else {
            return Err(ShelfError::InvalidOrder);
        };
        ordered.push(groups.remove(pos));
    }
    Ok(ordered)
}

struct PreparedWeb {
    key: String,
    stored: String,
    title: String,
}

fn prepare_web(incoming: &[super::model::IncomingWeb]) -> Result<Vec<PreparedWeb>, ShelfError> {
    let mut prepared = Vec::with_capacity(incoming.len());
    for item in incoming {
        let normalized =
            super::weblink::normalize_web_url(&item.url).ok_or_else(|| ShelfError::InvalidUrl {
                url: item.url.clone(),
            })?;
        prepared.push(PreparedWeb {
            key: normalized.key,
            stored: normalized.stored,
            title: item.title.trim().to_owned(),
        });
    }
    Ok(prepared)
}

fn path_keys_of(paths: &[String]) -> Result<Vec<String>, ShelfError> {
    let mut keys = Vec::new();
    for path in paths {
        let normalized = normalize_path(path)?;
        if !keys.iter().any(|key| key == &normalized.key) {
            keys.push(normalized.key);
        }
    }
    Ok(keys)
}

fn url_keys_of(urls: &[String]) -> Result<Vec<String>, ShelfError> {
    let mut keys = Vec::new();
    for url in urls {
        let normalized = super::weblink::normalize_web_url(url)
            .ok_or_else(|| ShelfError::InvalidUrl { url: url.clone() })?;
        if !keys.iter().any(|key| key == &normalized.key) {
            keys.push(normalized.key);
        }
    }
    Ok(keys)
}

fn web_keys(groups: &[Shelf]) -> std::collections::BTreeSet<String> {
    let mut keys = std::collections::BTreeSet::new();
    for group in groups {
        for web in &group.web_refs {
            if let Some(normalized) = super::weblink::normalize_web_url(&web.url) {
                keys.insert(normalized.key);
            }
        }
    }
    keys
}

/// 全部分组里规范化结果相同的网址只留先加入的那一条。不写盘，下次保存该分组时才写回去。
fn collapse_duplicate_web_refs(groups: &mut BTreeMap<String, Shelf>) {
    let mut ranked = Vec::new();
    for shelf in groups.values() {
        for (index, web) in shelf.web_refs.iter().enumerate() {
            let Some(normalized) = super::weblink::normalize_web_url(&web.url) else {
                continue;
            };
            ranked.push((
                normalized.key,
                web.added_at,
                shelf.order,
                shelf.id.clone(),
                index,
            ));
        }
    }
    ranked.sort_by(|left, right| {
        left.1
            .cmp(&right.1)
            .then(left.2.cmp(&right.2))
            .then(left.3.cmp(&right.3))
            .then(left.4.cmp(&right.4))
    });
    let mut winner = BTreeMap::<String, (String, usize)>::new();
    for (key, _, _, id, index) in &ranked {
        winner
            .entry(key.clone())
            .or_insert_with(|| (id.clone(), *index));
    }
    for shelf in groups.values_mut() {
        let id = shelf.id.clone();
        let mut kept = Vec::new();
        for (index, web) in shelf.web_refs.iter().enumerate() {
            let Some(normalized) = super::weblink::normalize_web_url(&web.url) else {
                continue;
            };
            if winner.get(&normalized.key) == Some(&(id.clone(), index)) {
                kept.push(web.clone());
            }
        }
        shelf.web_refs = kept;
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

impl crate::storage::MemoryReload for Inner {
    fn reload_memory(&self) -> Result<(), String> {
        reload_inner(self).map_err(|err| err.to_string())
    }
}

fn reload_inner(inner: &Inner) -> Result<(), ShelfError> {
    let loaded = inner
        .store
        .read_collection::<ShelfFile>(CollectionKind::Shelves)?;
    let mut cache = Cache::default();
    for file in loaded.files {
        match file.value.into_loaded(file.id.clone()) {
            LoadedShelf::Group(shelf) => {
                cache.groups.insert(shelf.id.clone(), *shelf);
            }
            LoadedShelf::Unsupported { found } => {
                cache.skipped.insert(file.id, found);
            }
        }
    }
    collapse_duplicate_web_refs(&mut cache.groups);
    *lock_mutex(&inner.cache) = cache;
    Ok(())
}

fn injected_error() -> ShelfError {
    ShelfError::Store(crate::storage::Error::io(
        crate::storage::IoAction::Replace,
        "fault",
        std::io::Error::other("injected"),
    ))
}

#[cfg(test)]
mod tests;
