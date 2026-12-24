//! 以管理员身份（UAC）启动本程序的一次性子进程并等待结果，以及父子进程之间的命令行与退出码约定。
//! 父子进程是同一个 exe：启动项、服务走 [`run_elevated`]；接管任务管理器有自己的退出码表，只复用 [`run_as_admin`]。
//!
//! 退出码约定（启动项、服务的子进程）：
//! - 0：成功；
//! - 小于 [`CHILD_CODE_BASE`]：Win32 错误码；
//! - `0x2000_0000` 起（customer 位，系统错误码不会占用）：业务失败，由各领域还原成结构化原因；
//! - 其余大值：子进程异常退出（NTSTATUS），不能当作 Win32 错误码解释。

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HRESULT, HSTRING, PCWSTR, w};

use crate::error::{ElevationError, SystemError};

/// 专用退出码的起点（bit 29，customer 位）。
pub(crate) const CHILD_CODE_BASE: u32 = 0x2000_0000;
/// 服务子进程业务失败的号段。
pub(crate) const SERVICE_CODES: u32 = CHILD_CODE_BASE | 0x100;
/// 启动项子进程业务失败的号段。
pub(crate) const STARTUP_CODES: u32 = CHILD_CODE_BASE | 0x200;
/// 子进程失败了，但原因既不是 Win32 错误码也不在业务号段里。
pub(crate) const UNKNOWN_CHILD_CODE: u32 = CHILD_CODE_BASE | 0xFF;

/// 调用 `ShellExecuteEx` 等外壳接口前需要 COM 单线程套间；已经以别的模式初始化过则沿用，不重复反初始化。
pub(crate) struct ComScope(bool);

impl ComScope {
    pub(crate) fn init() -> Self {
        // S_OK 与 S_FALSE（本线程已初始化）都要配对一次 CoUninitialize；RPC_E_CHANGED_MODE 是失败码，不能配对。
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok())
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// [`run_as_admin`] 拿不到子进程退出码的原因。
#[derive(Debug)]
pub(crate) enum RunAsError {
    /// 用户在 UAC 提示中取消。
    Cancelled,
    /// 启动子进程失败。
    Launch(windows::core::Error),
    /// 子进程没有返回句柄。
    NoHandle,
    /// 读取子进程退出码失败。
    Wait(windows::core::Error),
    /// 等待超时，结果未知。
    Timeout,
}

fn launch_error(e: windows::core::Error) -> RunAsError {
    if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) { RunAsError::Cancelled } else { RunAsError::Launch(e) }
}

/// 以管理员身份运行 `exe args`，等待它退出（最多 60 秒）并返回退出码。会阻塞，界面应放到后台线程调用。
pub(crate) fn run_as_admin(exe: &Path, args: &str) -> Result<u32, RunAsError> {
    let _com = ComScope::init();
    let file = HSTRING::from(exe.as_os_str());
    let args = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(launch_error)?;
    let process = info.hProcess;
    if process.is_invalid() {
        return Err(RunAsError::NoHandle);
    }
    let result = unsafe {
        if WaitForSingleObject(process, 60_000) == WAIT_OBJECT_0 {
            let mut code = 1u32;
            GetExitCodeProcess(process, &mut code).map(|()| code).map_err(RunAsError::Wait)
        } else {
            Err(RunAsError::Timeout)
        }
    };
    unsafe {
        let _ = CloseHandle(process);
    }
    result
}

/// 以固定参数启动提权的本程序子进程并等待它退出；退出码按模块开头的约定解释。
pub(crate) fn run_elevated(args: &str) -> Result<(), ElevationError> {
    let exe = std::env::current_exe()?;
    check_exit(run_as_admin(&exe, args).map_err(elevation_error)?)
}

fn elevation_error(e: RunAsError) -> ElevationError {
    match e {
        RunAsError::Cancelled => ElevationError::Cancelled,
        RunAsError::Launch(e) | RunAsError::Wait(e) => ElevationError::System(SystemError::from_windows(&e)),
        RunAsError::NoHandle => ElevationError::NoHandle,
        RunAsError::Timeout => ElevationError::Timeout,
    }
}

fn check_exit(code: u32) -> Result<(), ElevationError> {
    match code {
        0 => Ok(()),
        c if c < CHILD_CODE_BASE => Err(ElevationError::System(SystemError::Win32(c as i32))),
        c => Err(ElevationError::ChildFailed(c)),
    }
}

/// 子进程里的系统错误用作退出码：Win32 错误码（含包在 HRESULT 里的），否则 [`UNKNOWN_CHILD_CODE`]。
pub(crate) fn system_exit_code(e: &SystemError) -> u32 {
    let code = match e {
        SystemError::Win32(code) => *code as u32,
        // HRESULT_FROM_WIN32：高 16 位固定为 0x8007。
        SystemError::Other { code, .. } if *code as u32 & 0xFFFF_0000 == 0x8007_0000 => *code as u32 & 0xFFFF,
        SystemError::Other { .. } => 0,
    };
    if (1..CHILD_CODE_BASE).contains(&code) { code } else { UNKNOWN_CHILD_CODE }
}

/// 业务失败的退出码：号段起点加它在表里的序号；不在表里时为 [`UNKNOWN_CHILD_CODE`]。
pub(crate) fn reason_exit_code<E: PartialEq>(base: u32, table: &[E], reason: &E) -> u32 {
    table.iter().position(|r| r == reason).map_or(UNKNOWN_CHILD_CODE, |i| base + i as u32)
}

/// [`reason_exit_code`] 的逆运算；退出码不属于这张表时返回 `None`。
pub(crate) fn reason_from_exit_code<E: Clone>(base: u32, table: &[E], code: u32) -> Option<E> {
    table.get(code.checked_sub(base)? as usize).cloned()
}

/// 名称按 UTF-8 字节转十六进制传给提权子进程，避免引号与空格转义问题。
pub(crate) fn hex(s: &str) -> String {
    s.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

/// 解不出（长度、字符或 UTF-8 不合法）时返回 `None`。
pub(crate) fn unhex(hex: &str) -> Option<String> {
    if !hex.is_ascii() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uac_cancel_is_recognized() {
        let error = |code: u32| windows::core::Error::from_hresult(HRESULT::from_win32(code));
        assert!(matches!(launch_error(error(ERROR_CANCELLED.0)), RunAsError::Cancelled));
        assert!(matches!(launch_error(error(5)), RunAsError::Launch(_)));
        assert_eq!(elevation_error(launch_error(error(ERROR_CANCELLED.0))), ElevationError::Cancelled);
    }

    #[test]
    fn exit_codes_are_not_confused_with_each_other() {
        assert_eq!(check_exit(0), Ok(()));
        assert_eq!(check_exit(5), Err(ElevationError::System(SystemError::Win32(5))));
        // 业务失败、访问冲突与 panic = "abort" 的 NTSTATUS 都不能当作 Win32 错误码。
        for code in [SERVICE_CODES, UNKNOWN_CHILD_CODE, 0xC000_0005, 0xC000_0409] {
            assert_eq!(check_exit(code), Err(ElevationError::ChildFailed(code)));
        }
    }

    #[test]
    fn system_errors_become_win32_exit_codes() {
        let other = |code: i32| SystemError::Other { code, message: "x".into() };
        assert_eq!(system_exit_code(&SystemError::Win32(1060)), 1060);
        assert_eq!(system_exit_code(&other(HRESULT::from_win32(5).0)), 5);
        assert_eq!(system_exit_code(&other(0x8000_4005_u32 as i32)), UNKNOWN_CHILD_CODE);
        assert_eq!(system_exit_code(&other(0)), UNKNOWN_CHILD_CODE);
        assert_eq!(system_exit_code(&SystemError::Win32(0)), UNKNOWN_CHILD_CODE, "失败不能以 0 退出");
    }

    #[test]
    fn names_survive_the_command_line() {
        assert_eq!(unhex(&hex("中 \"x\"")).as_deref(), Some("中 \"x\""));
        assert_eq!(unhex("e4b8ad"), Some("中".to_owned()));
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("a"), None);
    }
}
