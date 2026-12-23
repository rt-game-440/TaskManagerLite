//! 本地日志：每次启动一个 `logs/yyyy-MM-dd HH-mm-ss.log`，只记录启动耗时和错误。

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

const KEEP: usize = 20;

#[cfg_attr(test, derive(Default))] // 离屏测试不创建文件，也不触发旧日志清理。
pub struct Log {
    file: Option<File>,
}

/// 日志目录：环境变量 `TML_LOG_DIR`，否则为可执行文件旁的 `logs`。
fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("TML_LOG_DIR") {
        return Some(d.into());
    }
    Some(std::env::current_exe().ok()?.parent()?.join("logs"))
}

impl Log {
    pub fn open() -> Self {
        let file = dir().and_then(|d| {
            fs::create_dir_all(&d).ok()?;
            prune(&d);
            File::create(d.join(format!("{}.log", tml_core::local_timestamp()))).ok()
        });
        Self { file }
    }

    pub fn line(&mut self, msg: impl AsRef<str>) {
        if let Some(f) = &mut self.file {
            let _ = writeln!(f, "{} {}", tml_core::local_timestamp(), msg.as_ref());
        }
    }

    /// 搜索框可能含路径、命令行或地址。日志只接收状态与行数。
    pub fn search(&mut self, page: &'static str, empty: bool, shown: usize, total: Option<usize>) {
        let state = if empty { "清空" } else { "筛选" };
        match total {
            Some(total) => self.line(format!("{page} 搜索={state} 显示 {shown}/{total}")),
            None => self.line(format!("{page} 搜索={state} 显示 {shown} 行")),
        }
    }

    pub fn end_error(&mut self, pid: u32, error: &tml_core::EndError) {
        use tml_core::{EndError, SystemError};
        let reason = match error {
            EndError::Gone => "已退出".into(),
            EndError::AccessDenied => "拒绝访问".into(),
            EndError::Other(SystemError::Win32(code)) => format!("错误码={code}"),
            EndError::Other(SystemError::Other { code, .. }) => format!("HRESULT={code:#010x}"),
        };
        self.line(format!("结束进程失败 pid={pid} {reason}"));
    }

    /// 外壳的错误描述可能包含传入的路径或搜索词。
    pub fn shell_error(&mut self, action: &'static str, error: &tml_core::ShellError) {
        use tml_core::ShellError;
        match error {
            ShellError::NotFound => self.line(format!("{action}失败 文件不存在")),
            ShellError::Failed { code, .. } => self.line(format!("{action}失败 HRESULT={code:#010x}")),
            ShellError::ShellExecute(code) => self.line(format!("{action}失败 错误码={code}")),
        }
    }
}

/// 只保留最近的若干个日志文件。文件名即时间戳，按名称排序即按时间排序。
fn prune(dir: &std::path::Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut logs: Vec<PathBuf> =
        entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
    if logs.len() < KEEP {
        return;
    }
    logs.sort();
    for p in &logs[..logs.len() + 1 - KEEP] {
        let _ = fs::remove_file(p);
    }
}
