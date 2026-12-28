//! 本地日志：每次启动一个 `logs/yyyy-MM-dd HH-mm-ss.log`，只记录启动耗时和错误。

use std::fs::{self, File, OpenOptions};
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
            // 追加而不是覆盖：更新后重新打开得很快时，两次启动可能落在同一秒，覆盖会丢掉前一次的记录。
            OpenOptions::new().create(true).append(true).open(d.join(format!("{}.log", tml_core::local_timestamp()))).ok()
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

    /// 响应里的地址、标签和错误描述不能直接写入日志。
    pub fn update(
        &mut self,
        result: &Result<tml_core::update::UpdateStatus, tml_core::update::UpdateError>,
        elapsed: std::time::Duration,
    ) {
        use tml_core::update::{RELEASES_PAGE, UpdateStatus};
        let summary = match result {
            Ok(UpdateStatus::UpToDate { latest }) => format!("最新 最新版={latest}"),
            Ok(UpdateStatus::Available(r)) => {
                let page = if r.url == RELEASES_PAGE { "发布列表" } else { "版本详情" };
                format!("有新版本 最新版={} 发布页={page}", r.version)
            }
            Err(e) => {
                format!("失败 原因={} 错误码={:?}", network_reason(e), e.code())
            }
        };
        self.line(format!("检查更新 结果={summary} 耗时={} ms", elapsed.as_millis()));
    }

    pub fn end_error(&mut self, action: &'static str, pid: u32, error: &tml_core::EndError) {
        use tml_core::{EndError, SystemError};
        let reason = match error {
            EndError::Gone => "已退出".into(),
            EndError::AccessDenied => "拒绝访问".into(),
            EndError::Other(SystemError::Win32(code)) => format!("错误码={code}"),
            EndError::Other(SystemError::Other { code, .. }) => format!("HRESULT={code:#010x}"),
        };
        self.line(format!("{action}失败 pid={pid} {reason}"));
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

fn network_reason(e: &tml_core::update::UpdateError) -> &'static str {
    use tml_core::update::UpdateError;
    match e {
        UpdateError::BadCurrentVersion(_) => "当前版本无效",
        UpdateError::Timeout => "超时",
        UpdateError::Unreachable(_) => "连接失败",
        UpdateError::Secure(_) => "安全连接失败",
        UpdateError::Network(_) => "网络错误",
        UpdateError::NoRelease => "无正式发布",
        UpdateError::RateLimited => "请求过于频繁",
        UpdateError::Http(_) => "HTTP",
        UpdateError::BadResponse => "响应无效",
        UpdateError::BadTag(_) => "标签无效",
    }
}

/// 下载更新失败的摘要，只含类别与错误码。
pub fn download_failure(e: &tml_core::update::DownloadError) -> String {
    use tml_core::update::DownloadError;
    let reason = match e {
        DownloadError::Cancelled => "已取消",
        DownloadError::Network(e) => network_reason(e),
        DownloadError::Unavailable => "缺少更新文件",
        DownloadError::BadSignature => "签名无效",
        DownloadError::ManifestMismatch => "清单不符",
        DownloadError::Corrupt => "更新文件损坏",
        DownloadError::Disk(_) => "磁盘",
        DownloadError::Verification(_) => "系统校验失败",
    };
    format!("失败 原因={reason} 错误码={:?}", e.code())
}

/// 未开始安装的摘要，只含类别与错误码。
pub fn install_failure(e: &tml_core::update::InstallError) -> String {
    use tml_core::update::InstallError;
    let reason = match e {
        InstallError::Cancelled => "已取消",
        InstallError::Launch(_) => "启动失败",
        InstallError::Invalid => "核对未通过",
        InstallError::Replace(_) => "替换失败",
        InstallError::Failed(_) => "子进程异常退出",
        InstallError::Timeout => "超时",
        InstallError::Restart(_) => "重新打开失败",
    };
    format!("原因={reason} 错误码={:?}", e.code())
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
