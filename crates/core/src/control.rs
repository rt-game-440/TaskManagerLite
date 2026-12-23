//! 结束进程、关键进程判定与提权。

use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBreakOnTermination};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use crate::error::SystemError;
use crate::instance::WAIT_FOR_ARG;
use crate::nt::RawProcess;
use crate::snapshot::ProcessKey;
use crate::system::filetime;

pub(crate) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    pub(crate) fn from_raw(h: HANDLE) -> Self {
        Self(h)
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(crate) fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> windows::core::Result<OwnedHandle> {
    unsafe { OpenProcess(access, false, pid) }.map(OwnedHandle)
}

pub(crate) fn create_time(h: &OwnedHandle) -> windows::core::Result<u64> {
    let mut t = [FILETIME::default(); 4];
    let [c, e, k, u] = &mut t;
    unsafe { GetProcessTimes(h.0, c, e, k, u) }?;
    Ok(filetime(t[0]))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndError {
    /// 进程已退出，或 PID 已被别的进程复用。
    Gone,
    /// 权限不足，通常需要提权。
    AccessDenied,
    Other(SystemError),
}

/// 用进程对象的信号状态判定存活，避免把退出码 259 误认为 STILL_ACTIVE。
pub(crate) fn running(h: &OwnedHandle) -> Result<bool, EndError> {
    match unsafe { WaitForSingleObject(h.raw(), 0) } {
        WAIT_TIMEOUT => Ok(true),
        WAIT_OBJECT_0 => Ok(false),
        _ => Err(EndError::Other(std::io::Error::last_os_error().into())),
    }
}

pub(crate) fn live_handle(key: ProcessKey, access: PROCESS_ACCESS_RIGHTS) -> Result<OwnedHandle, EndError> {
    let h = match open(key.pid, access | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
        Ok(h) => h,
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Err(EndError::Gone),
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => return Err(EndError::AccessDenied),
        Err(e) => return Err(EndError::Other(SystemError::from_windows(&e))),
    };
    let created = create_time(&h).map_err(|e| EndError::Other(SystemError::from_windows(&e)))?;
    if created != key.create_time || !running(&h)? {
        return Err(EndError::Gone);
    }
    Ok(h)
}

/// 结束进程。先核对创建时间，防止误杀复用了同一 PID 的新进程。
pub fn end_process(key: ProcessKey) -> Result<(), EndError> {
    end_process_if(key, || true).map(|_| ())
}

/// 在已锁定目标身份、即将执行时做最后一次父链检查。返回 false 表示没有执行。
pub(crate) fn end_process_if(key: ProcessKey, attached: impl FnOnce() -> bool) -> Result<bool, EndError> {
    let h = live_handle(key, PROCESS_TERMINATE).map_err(|e| {
        // 仍被引用的已退出对象也可能拒绝打开终止句柄，用只读句柄区分。
        if e == EndError::AccessDenied && matches!(live_handle(key, PROCESS_ACCESS_RIGHTS(0)), Err(EndError::Gone)) {
            EndError::Gone
        } else {
            e
        }
    })?;
    if !attached() {
        return Ok(false);
    }
    match unsafe { TerminateProcess(h.0, 1) } {
        Ok(()) => Ok(true),
        Err(_) if matches!(running(&h), Ok(false)) => Err(EndError::Gone),
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => Err(EndError::AccessDenied),
        Err(e) => Err(EndError::Other(SystemError::from_windows(&e))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_query_or_wait_rights_are_not_evidence_of_exit() {
        let pid = std::process::id();
        let query = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        assert_eq!(running(&query), Err(EndError::Other(SystemError::Win32(5))));
        let wait = open(pid, PROCESS_SYNCHRONIZE).unwrap();
        assert_eq!(create_time(&wait).unwrap_err().code(), ERROR_ACCESS_DENIED.to_hresult());
    }
}

/// 读不到系统标记时（普通权限下打不开受保护进程）兜底使用的名单，只在会话 0 生效。
const PROTECTED_FALLBACK: &[&str] =
    &["system", "registry", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe"];

/// 关键进程：系统标记了“终止即崩溃”的进程，以及本程序自身和 explorer.exe。
pub fn is_critical(raw: &RawProcess) -> bool {
    let name = raw.name.to_ascii_lowercase();
    if raw.pid == std::process::id() || name == "explorer.exe" || raw.pid == 4 {
        return true;
    }
    match open(raw.pid, PROCESS_QUERY_INFORMATION) {
        Ok(h) => {
            let mut flag = 0u32;
            let status = unsafe {
                NtQueryInformationProcess(
                    h.0,
                    ProcessBreakOnTermination,
                    (&mut flag as *mut u32).cast(),
                    4,
                    std::ptr::null_mut(),
                )
            };
            if status.is_ok() { flag != 0 } else { raw.session_id == 0 && PROTECTED_FALLBACK.contains(&name.as_str()) }
        }
        Err(_) => raw.session_id == 0 && PROTECTED_FALLBACK.contains(&name.as_str()),
    }
}

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

/// 以管理员身份重新启动本程序。用户在 UAC 中拒绝时返回 false。
/// 新实例带 `--wait-for <本进程 PID>`：本进程此刻还没退出、仍占着单实例互斥量，新实例要等本进程退出后再取锁。
pub fn relaunch_elevated() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = HSTRING::from(exe.as_os_str());
    let args = HSTRING::from(format!("{WAIT_FOR_ARG} {}", std::process::id()));
    let r = unsafe { ShellExecuteW(None, w!("runas"), &exe, &args, PCWSTR::null(), SW_SHOWNORMAL) };
    r.0 as isize > 32
}
