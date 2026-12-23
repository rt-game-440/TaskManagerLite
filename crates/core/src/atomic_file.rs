//! 设置与 CSV 共用的整文件写入。写入和落盘都成功后才替换目标。

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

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
        let mut file = match fs::File::create_new(&tmp) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            other => other?,
        };
        let result = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| fs::rename(&tmp, path));
        if result.is_err() {
            // 清理失败不能掩盖最初的写入错误（例如磁盘空间不足）。
            let _ = fs::remove_file(&tmp);
        }
        return result;
    }
    Err(io::ErrorKind::AlreadyExists.into())
}
