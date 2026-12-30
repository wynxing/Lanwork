//! 同目录临时文件 + 刷盘 + 替换。
//!
//! 目标已存在时用 `ReplaceFileW(REPLACEFILE_WRITE_THROUGH)`。
//! 目标不存在时用 `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`。
//! 替换失败时删除临时文件，不改原文件。

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::fsutil;

thread_local! {
    static BEFORE_REPLACE: RefCell<Option<Arc<dyn Fn() -> bool + Send + Sync>>> = const { RefCell::new(None) };
}

/// 替换正式文件之前调用。返回假则删掉临时文件，不改正式文件。
///
/// 只影响当前线程。外部写入用它在向前落盘前再看一次未写盘的修改。
/// 回滚和修复用 [`without_before_replace`]，这段时间不调用钩子。
#[cfg(test)]
pub(crate) fn set_before_replace(hook: Option<Arc<dyn Fn() -> bool + Send + Sync>>) {
    BEFORE_REPLACE.with(|slot| *slot.borrow_mut() = hook);
}

/// 暂时卸下当前线程的替换钩子。`body` 里的替换照常落盘，结束时把钩子装回去。
pub(crate) fn without_before_replace<T>(body: impl FnOnce() -> T) -> T {
    let previous = BEFORE_REPLACE.with(|slot| slot.borrow_mut().take());
    let _restore = RestoreHook { previous };
    body()
}

struct RestoreHook {
    previous: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Drop for RestoreHook {
    fn drop(&mut self) {
        let previous = self.previous.take();
        BEFORE_REPLACE.with(|slot| *slot.borrow_mut() = previous);
    }
}

pub(crate) fn is_replace_aborted(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::Interrupted && err.to_string().contains("replace aborted")
}

pub fn atomic_write(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let dest = fsutil::io_path(dest)?;
    let tmp = sibling_tmp(&dest)?;
    let write_result = write_temp(&tmp, bytes);
    if let Err(err) = write_result {
        let _ = fsutil::remove_file(&tmp);
        return Err(err);
    }
    let allowed =
        BEFORE_REPLACE.with(|slot| slot.borrow().as_ref().map(|hook| hook()).unwrap_or(true));
    if !allowed {
        let _ = fsutil::remove_file(&tmp);
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "replace aborted",
        ));
    }
    if let Err(err) = replace_file(&tmp, &dest) {
        let _ = fsutil::remove_file(&tmp);
        return Err(err);
    }
    let _ = fsutil::remove_file(&tmp);
    Ok(())
}

static NEW_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const MAX_TEMP_ATTEMPTS: usize = 64;

/// 写到还不存在的目标路径。若目标已存在则拒绝，不覆盖原文件，也不留下临时文件。
/// 临时文件名撞车时有限重试，绝不删除非本次独占创建的既有文件。
pub fn atomic_write_new(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_new_with(dest, bytes, || {
        let seq = NEW_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!(".lw-{}-{seq}.tmp", std::process::id())
    })
}

fn atomic_write_new_with(
    dest: &Path,
    bytes: &[u8],
    mut next_temp_name: impl FnMut() -> String,
) -> io::Result<()> {
    let dest = fsutil::io_path(dest)?;
    match std::fs::symlink_metadata(&dest) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination already exists",
            ));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let parent = dest
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing parent"))?;
    fsutil::create_dir_all(parent)?;
    let (tmp, mut file) = create_unique_temp(parent, &mut next_temp_name)?;
    let write_result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        flush_file_buffers(&file)?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_result {
        let _ = fsutil::remove_file(&tmp);
        return Err(err);
    }
    publish_new(&tmp, &dest)
}

fn create_unique_temp(
    parent: &Path,
    next_temp_name: &mut impl FnMut() -> String,
) -> io::Result<(PathBuf, std::fs::File)> {
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let candidate = parent.join(next_temp_name());
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("unable to allocate unique temporary file"))
}

#[cfg(windows)]
fn publish_new(tmp: &Path, dest: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH;
    let res = fsutil::windows_move(tmp, dest, MOVEFILE_WRITE_THROUGH);
    if let Err(err) = res {
        let _ = fsutil::remove_file(tmp);
        if matches!(err.raw_os_error(), Some(80 | 183)) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination already exists",
            ));
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_new(tmp: &Path, dest: &Path) -> io::Result<()> {
    let res = std::fs::hard_link(tmp, dest);
    let _ = fsutil::remove_file(tmp);
    res
}

fn write_temp(tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = tmp.parent() {
        fsutil::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(fsutil::io_path(tmp)?)?;
    file.write_all(bytes)?;
    flush_file_buffers(&file)?;
    Ok(())
}

fn sibling_tmp(dest: &Path) -> io::Result<PathBuf> {
    let name = dest
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file name"))?;
    let mut tmp_name = std::ffi::OsString::from(name);
    tmp_name.push(".tmp");
    let parent = dest
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing parent"))?;
    Ok(parent.join(tmp_name))
}

#[cfg(windows)]
fn flush_file_buffers(file: &std::fs::File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::FlushFileBuffers;

    let handle = file.as_raw_handle() as HANDLE;
    // SAFETY: handle 属于这个仍打开的文件，FlushFileBuffers 只要求可写的文件句柄。
    let ok = unsafe { FlushFileBuffers(handle) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        Err(io::Error::from_raw_os_error(code as i32))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn flush_file_buffers(file: &std::fs::File) -> io::Result<()> {
    // 产品路径在 Windows 上调用 FlushFileBuffers。这里只让非 Windows 测试把数据落到盘上。
    file.sync_all()
}

#[cfg(windows)]
fn replace_file(tmp: &Path, dest: &Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACEFILE_WRITE_THROUGH,
        ReplaceFileW,
    };

    const ERROR_FILE_NOT_FOUND: u32 = 2;
    let dest_w = fsutil::wide_null(dest);
    let tmp_w = fsutil::wide_null(tmp);
    if fsutil::exists(dest) {
        // SAFETY: 路径缓冲区以 0 结尾且在调用期间有效。备份文件名为空。
        // 不在共享冲突时改试 MoveFileEx：占用中的原文件必须保持不变。
        let ok = unsafe {
            ReplaceFileW(
                dest_w.as_ptr(),
                tmp_w.as_ptr(),
                std::ptr::null(),
                REPLACEFILE_WRITE_THROUGH,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let code = unsafe { GetLastError() };
        if code != ERROR_FILE_NOT_FOUND {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
    }
    // SAFETY: 同上。目标不存在（或刚被删掉）时把临时文件移成正式文件。
    let ok = unsafe {
        MoveFileExW(
            tmp_w.as_ptr(),
            dest_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        Err(io::Error::from_raw_os_error(code as i32))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(tmp: &Path, dest: &Path) -> io::Result<()> {
    std::fs::rename(tmp, dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_temp::TempDir;

    #[test]
    fn replace_keeps_previous_bytes_readable_as_one_value() {
        let temp = TempDir::new();
        let dest = temp.path().join("item.json");
        atomic_write(&dest, b"one").unwrap();
        atomic_write(&dest, b"two").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"two");
        assert!(!temp.path().join("item.json.tmp").exists());
    }

    #[test]
    fn aborted_replace_keeps_the_previous_snapshot_readable() {
        let temp = TempDir::new();
        let dest = temp.path().join("item.json");
        atomic_write(&dest, b"{\"body\":\"kept\"}").unwrap();
        set_before_replace(Some(std::sync::Arc::new(|| false)));
        let err = atomic_write(&dest, b"{\"body\":\"new\"}").unwrap_err();
        set_before_replace(None);
        assert!(is_replace_aborted(&err));
        assert_eq!(std::fs::read(&dest).unwrap(), b"{\"body\":\"kept\"}");
        assert!(!temp.path().join("item.json.tmp").exists());
    }

    #[test]
    fn atomic_write_new_creates_file_and_refuses_overwrite() {
        let temp = TempDir::new();
        let dest = temp.path().join("nested").join("export.json");
        atomic_write_new(&dest, b"first").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        let err = atomic_write_new(&dest, b"second").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        let leftovers: Vec<_> = std::fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn atomic_write_new_retries_on_temp_collision_without_deleting_existing_tmp() {
        let temp = TempDir::new();
        let existing_tmp = temp.path().join(".lw-fixed-0.tmp");
        std::fs::write(&existing_tmp, b"test only").unwrap();
        let dest = temp.path().join("export.json");
        let mut idx = 0usize;
        atomic_write_new_with(&dest, b"exported", || {
            let name = format!(".lw-fixed-{idx}.tmp");
            idx += 1;
            name
        })
        .unwrap();
        assert_eq!(idx, 2);
        assert_eq!(std::fs::read(&dest).unwrap(), b"exported");
        assert_eq!(std::fs::read(&existing_tmp).unwrap(), b"test only");
        assert!(!temp.path().join(".lw-fixed-1.tmp").exists());
    }

    #[test]
    fn atomic_write_new_fails_without_deleting_existing_tmp_when_retries_exhausted() {
        let temp = TempDir::new();
        let existing_tmp = temp.path().join(".lw-always-taken.tmp");
        std::fs::write(&existing_tmp, b"keep intact").unwrap();
        let dest = temp.path().join("export.json");
        let mut attempts = 0usize;
        let err = atomic_write_new_with(&dest, b"exported", || {
            attempts += 1;
            ".lw-always-taken.tmp".to_owned()
        })
        .unwrap_err();
        assert_eq!(attempts, MAX_TEMP_ATTEMPTS);
        assert_ne!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(!dest.exists());
        assert_eq!(std::fs::read(&existing_tmp).unwrap(), b"keep intact");
    }
}
