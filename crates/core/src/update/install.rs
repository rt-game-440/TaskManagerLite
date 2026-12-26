//! 识别安装方式，启动安装包并等它就绪（ADR 0011“安装与退出的衔接”）。

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{CREATE_EVENT_MANUAL_RESET, CreateEventExW, INFINITE, WaitForMultipleObjects};
use windows::core::{PCWSTR, w};

use super::Package;
use crate::error::SystemError;
use crate::instance::{EVENT_OWNER_ACCESS, EVENT_SDDL, with_security_attributes};
use crate::taskmgr::same_path;
use crate::win::{OwnedHandle, wide};

/// 与 installer/TaskManagerLite.iss 的 AppId 一致；测试构建对应测试安装包，不碰真实安装。
#[cfg(not(feature = "update-test"))]
const UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{F7DFE2D2-EB9C-41F1-8A19-DEE27FD47DC5}_is1";
#[cfg(feature = "update-test")]
const UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{F7DFE2D2-EB9C-41F1-8A19-DEE27FD47DC5}-test_is1";

/// 本程序由安装包安装时的安装范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallScope {
    /// 为所有用户安装，更新需要管理员授权。
    Machine,
    /// 只为当前用户安装。
    User,
}

/// 没能开始安装的原因；此时本程序应继续运行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// 启动或等待安装包失败。
    Launch(SystemError),
    /// 用户取消了授权（安装包退出码 2）。
    Cancelled,
    /// 安装包在就绪之前结束，附退出码。
    SetupExited(i32),
}

impl InstallError {
    pub fn code(&self) -> Option<i32> {
        match self {
            Self::Launch(e) => Some(e.code()),
            Self::Cancelled => None,
            Self::SetupExited(code) => Some(*code),
        }
    }
}

/// 本程序的安装范围；登记的安装目录与本 exe 所在目录不一致（便携运行）时为 `None`。
pub fn install_scope() -> Result<Option<InstallScope>, SystemError> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or(SystemError::Win32(ERROR_INVALID_DATA.0 as i32))?;
    scope_of(dir, |root| install_location(root, UNINSTALL_KEY))
}

fn scope_of(dir: &Path, location: impl Fn(HKEY) -> Result<Option<PathBuf>, SystemError>) -> Result<Option<InstallScope>, SystemError> {
    let mut result = Ok(None);
    for (root, scope) in [(HKEY_LOCAL_MACHINE, InstallScope::Machine), (HKEY_CURRENT_USER, InstallScope::User)] {
        match location(root) {
            Ok(Some(installed)) if same_path(&installed, dir) => return Ok(Some(scope)),
            Err(e) => result = Err(e),
            _ => {}
        }
    }
    result
}

fn install_location(root: HKEY, key: &str) -> Result<Option<PathBuf>, SystemError> {
    let key = wide(key);
    let mut buf = vec![0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: 只读查询，指针在调用期间有效，缓冲区大小由 bytes 给出。
    let result = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            w!("InstallLocation"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    match result {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(None),
        ERROR_SUCCESS => {}
        e => return Err(SystemError::Win32(e.0 as i32)),
    }
    let invalid = || SystemError::Win32(ERROR_INVALID_DATA.0 as i32);
    let len = buf.iter().position(|&c| c == 0).ok_or_else(invalid)?;
    let text = String::from_utf16(&buf[..len]).map_err(|_| invalid())?;
    // Inno 登记的目录带结尾的反斜杠。
    let text = text.trim_end_matches('\\');
    if text.is_empty() { Err(invalid()) } else { Ok(Some(text.into())) }
}

/// 传给安装包的参数。`/TMLREADY` 与 installer/TaskManagerLite.iss 一致。
fn arguments(scope: InstallScope, event: &str) -> String {
    let scope = match scope {
        InstallScope::Machine => "/ALLUSERS",
        InstallScope::User => "/CURRENTUSER",
    };
    format!("/SILENT /NORESTART {scope} /MERGETASKS=\"!replacetaskmgr,!desktopicon\" /TMLREADY={event}")
}

/// 已启动、尚未就绪的安装包。
pub struct PendingInstall {
    setup: Child,
    ready: OwnedHandle,
}

impl PendingInstall {
    /// 以普通方式启动安装包，由它自己请求管理员授权。`package` 须保留到本程序退出。
    pub fn start(package: &Package, scope: InstallScope) -> Result<Self, InstallError> {
        let failed = |e: windows::core::Error| InstallError::Launch(SystemError::from_windows(&e));
        let mut random = [0u8; 16];
        unsafe { BCryptGenRandom(None, &mut random, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok().map_err(failed)?;
        let id: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let name = format!(r"Local\TaskManagerLite.UpdateReady.{id}");
        let name_w = wide(&name);
        let ready = with_security_attributes(EVENT_SDDL, |sa| unsafe {
            CreateEventExW(sa, PCWSTR(name_w.as_ptr()), CREATE_EVENT_MANUAL_RESET, EVENT_OWNER_ACCESS)
        })
        .map(OwnedHandle::from_raw)
        .map_err(failed)?;
        let mut command = Command::new(package.path());
        command.raw_arg(arguments(scope, &name));
        // 不占用安装目录，也不把本程序的当前目录带给安装包。
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.current_dir(root);
        }
        let setup = command.spawn().map_err(|e| InstallError::Launch(e.into()))?;
        Ok(Self { setup, ready })
    }

    /// 等到安装包取得授权并锁住自身文件（阻塞，放在后台线程调用）。成功后本程序应保存设置并尽快退出。
    pub fn wait_ready(mut self) -> Result<(), InstallError> {
        let handles = [self.ready.raw(), HANDLE(self.setup.as_raw_handle())];
        // 两者同时就绪时返回下标小的，即优先认就绪事件。
        let which = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if which == WAIT_OBJECT_0 {
            return Ok(());
        }
        match self.setup.try_wait() {
            // 2：Inno 在开始安装前被用户取消，含拒绝授权。
            Ok(Some(status)) => Err(match status.code().unwrap_or(-1) {
                2 => InstallError::Cancelled,
                code => InstallError::SetupExited(code),
            }),
            Ok(None) => Err(InstallError::Launch(std::io::Error::last_os_error().into())),
            Err(e) => Err(InstallError::Launch(e.into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_requires_matching_directory() {
        let dir = std::env::temp_dir();
        let other = Path::new(r"C:\Windows");
        let at = |machine: Option<&Path>, user: Option<&Path>| {
            let (machine, user) = (machine.map(Path::to_owned), user.map(Path::to_owned));
            scope_of(&dir, move |root| Ok(if root == HKEY_LOCAL_MACHINE { machine.clone() } else { user.clone() })).unwrap()
        };
        assert_eq!(at(Some(&dir), None), Some(InstallScope::Machine));
        assert_eq!(at(None, Some(&dir)), Some(InstallScope::User));
        assert_eq!(at(Some(other), Some(&dir)), Some(InstallScope::User), "按机器装的是另一份");
        assert_eq!(at(Some(other), None), None, "便携运行");
        assert_eq!(at(None, None), None);
    }

    #[test]
    fn missing_registration_is_portable() {
        assert_eq!(install_location(HKEY_CURRENT_USER, r"Software\TaskManagerLite-test\no-such-key"), Ok(None));
        let dir = std::env::temp_dir();
        assert_eq!(scope_of(&dir, |_| Err(SystemError::Win32(5))), Err(SystemError::Win32(5)));
        assert_eq!(scope_of(&dir, |root| if root == HKEY_LOCAL_MACHINE {
            Err(SystemError::Win32(5))
        } else {
            Ok(Some(dir.clone()))
        }), Ok(Some(InstallScope::User)));
    }

    #[test]
    fn arguments_keep_user_choices() {
        let args = arguments(InstallScope::User, r"Local\X");
        assert!(args.contains("/CURRENTUSER") && !args.contains("/ALLUSERS"));
        assert!(arguments(InstallScope::Machine, "x").contains("/ALLUSERS"));
        assert!(args.contains(r#"/MERGETASKS="!replacetaskmgr,!desktopicon""#));
        assert!(args.ends_with(r"/TMLREADY=Local\X"));
        assert!(!args.contains("/SUPPRESSMSGBOXES"), "本程序退出后，出错只能由安装包告诉用户");
    }

    fn pending(program: &str, args: &str) -> PendingInstall {
        let ready = unsafe { CreateEventExW(None, None, CREATE_EVENT_MANUAL_RESET, EVENT_OWNER_ACCESS) }.unwrap();
        PendingInstall { setup: Command::new(program).raw_arg(args).spawn().unwrap(), ready: OwnedHandle::from_raw(ready) }
    }

    #[test]
    fn early_exit_means_not_installed() {
        assert_eq!(pending("cmd.exe", "/c exit 2").wait_ready(), Err(InstallError::Cancelled));
        assert_eq!(pending("cmd.exe", "/c exit 1").wait_ready(), Err(InstallError::SetupExited(1)));
    }

    #[test]
    fn ready_event_wins_even_if_setup_already_exited() {
        let mut p = pending("cmd.exe", "/c exit 0");
        p.setup.wait().unwrap();
        unsafe { windows::Win32::System::Threading::SetEvent(p.ready.raw()) }.unwrap();
        assert_eq!(p.wait_ready(), Ok(()));
    }
}
