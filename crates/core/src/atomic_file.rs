//! 设置与 CSV 共用的整文件写入。写入和落盘都成功后才替换目标。

use std::fs;
use std::io::{self, Write};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_INFO, FILE_SHARE_DELETE, FileDispositionInfo, SetFileInformationByHandle,
};

/// 新建文件时拿到的删除权限可能在按路径重新打开时已不可用。用原句柄标记删除。
fn discard(file: fs::File, path: &Path) {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    let marked = unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()), FileDispositionInfo, std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    drop(file);
    if marked.is_err() {
        // 某些文件系统不支持按句柄标记删除。清理不能掩盖最初的写入错误。
        let _ = fs::remove_file(path);
    }
}

/// 临时文件与目标同目录，保证改名不跨卷。创建冲突时不触碰其他实例或上次留下的文件。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    for _ in 0..32 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!(".tml-{}-{id}.tmp", std::process::id());
        if path.file_name().is_some_and(|file| file.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let tmp = dir.join(name);
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE.0 | DELETE.0)
            .share_mode(FILE_SHARE_DELETE.0)
            .open(&tmp)
        {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            other => other?,
        };
        let result = file.write_all(bytes).and_then(|()| file.sync_all()).and_then(|()| fs::rename(&tmp, path));
        if result.is_err() {
            discard(file, &tmp);
        }
        return result;
    }
    Err(io::ErrorKind::AlreadyExists.into())
}
