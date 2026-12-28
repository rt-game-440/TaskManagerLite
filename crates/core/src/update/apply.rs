//! 识别安装方式，用已验签的新版替换主程序（ADR 0011“替换主程序”）。
//!
//! 按机器安装时由提权的本程序子进程完成。子进程只收到更新目录的路径，签名、版本和哈希全部自己核对，
//! 核对过的内容从内存写进安装目录，中间不运行、也不解压任何可被普通权限改写的文件。

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW};
use windows::core::{PCWSTR, w};

use super::manifest::{self, Hasher, Manifest};
use super::{Package, Version};
use crate::elevate::{CHILD_CODE_BASE, RunAsError, run_as_admin, system_exit_code};
use crate::error::SystemError;
use crate::taskmgr::same_path;
use crate::win::wide;

/// 提权子进程的命令行开关，后接更新目录。
const APPLY_ARG: &str = "--apply-update";
/// 子进程拒绝了更新文件或安装位置。
const INVALID_EXIT: u32 = CHILD_CODE_BASE | 0x300;
/// 写入中的新程序与换下来的旧程序的文件名后缀，与 installer/TaskManagerLite.iss 一致。
const NEW_SUFFIX: &str = ".update-new";
const OLD_SUFFIX: &str = ".update-old";
/// 旧程序可能仍在运行（其他用户的会话），删不掉时换一个编号。
const OLD_SLOTS: u32 = 8;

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

/// 没能完成更新的原因；除 [`InstallError::Restart`] 外本程序应继续运行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// 用户取消了授权。
    Cancelled,
    /// 启动或等待提权子进程失败。
    Launch(SystemError),
    /// 更新文件或安装位置没有通过核对。
    Invalid,
    /// 替换程序文件失败，原程序保持不变。
    Replace(SystemError),
    /// 提权子进程异常退出，附退出码。
    Failed(u32),
    /// 提权子进程超时，结果未知。
    Timeout,
    /// 已经换成新版，但没能重新打开。
    Restart(SystemError),
}

impl InstallError {
    pub fn code(&self) -> Option<i32> {
        match self {
            Self::Launch(e) | Self::Replace(e) | Self::Restart(e) => Some(e.code()),
            Self::Failed(code) => Some(*code as i32),
            Self::Cancelled | Self::Invalid | Self::Timeout => None,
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

/// 把本程序换成 `package` 里的新版（阻塞，放在后台线程调用），返回新版的路径。
/// 按机器安装且未提权时弹出 UAC。
pub fn apply(package: &Package, scope: InstallScope) -> Result<PathBuf, InstallError> {
    let exe = std::env::current_exe().map_err(|e| InstallError::Launch(e.into()))?;
    if scope == InstallScope::Machine && !crate::is_elevated() {
        let args = format!("{APPLY_ARG} \"{}\"", package.dir().display());
        check_exit(run_as_admin(&exe, &args))?;
    } else {
        apply_dir(package.dir())?;
    }
    Ok(exe)
}

/// 处理 `--apply-update <目录>`；不是这个开关时返回 `None`。须在创建窗口、取单实例锁之前调用。
pub fn run_apply_cli(args: &[OsString]) -> Option<i32> {
    if args.get(1).is_none_or(|a| a != APPLY_ARG) {
        return None;
    }
    let result = args.get(2).ok_or(InstallError::Invalid).and_then(|dir| apply_dir(Path::new(dir)));
    Some(match result {
        Ok(()) => 0,
        Err(InstallError::Replace(e)) => system_exit_code(&e) as i32,
        Err(_) => INVALID_EXIT as i32,
    })
}

fn check_exit(result: Result<u32, RunAsError>) -> Result<(), InstallError> {
    let system = |e: windows::core::Error| InstallError::Launch(SystemError::from_windows(&e));
    match result {
        Ok(0) => Ok(()),
        Ok(INVALID_EXIT) => Err(InstallError::Invalid),
        Ok(code) if code < CHILD_CODE_BASE => Err(InstallError::Replace(SystemError::Win32(code as i32))),
        Ok(code) => Err(InstallError::Failed(code)),
        Err(RunAsError::Cancelled) => Err(InstallError::Cancelled),
        Err(RunAsError::Launch(e) | RunAsError::Wait(e)) => Err(system(e)),
        Err(RunAsError::NoHandle) => Err(InstallError::Launch(SystemError::Win32(ERROR_INVALID_DATA.0 as i32))),
        Err(RunAsError::Timeout) => Err(InstallError::Timeout),
    }
}

/// 核对更新目录并替换本程序；只对安装版有效。
fn apply_dir(dir: &Path) -> Result<(), InstallError> {
    let replace_failed = |e: io::Error| InstallError::Replace(e.into());
    let exe = std::env::current_exe().map_err(replace_failed)?;
    let scope = install_scope().map_err(InstallError::Replace)?.ok_or(InstallError::Invalid)?;
    let current = Version::parse(env!("CARGO_PKG_VERSION")).ok_or(InstallError::Invalid)?;
    let (version, bytes) = verified_payload(dir, &current, &manifest::trusted_keys())?;
    replace(&exe, &bytes).map_err(replace_failed)?;
    // 只影响“应用和功能”里显示的版本号，写不进去不算更新失败。
    set_display_version(scope, &version);
    Ok(())
}

/// 读取并核对更新目录：清单签名有效、版本高于 `current`、内容的大小与 SHA-256 相符。
fn verified_payload(dir: &Path, current: &Version, keys: &[manifest::Bytes64]) -> Result<(Version, Vec<u8>), InstallError> {
    let read = |name: &str, limit: u64| -> Result<Vec<u8>, InstallError> {
        let mut out = Vec::new();
        File::open(dir.join(name))
            .and_then(|f| f.take(limit + 1).read_to_end(&mut out))
            .map_err(|_| InstallError::Invalid)?;
        if out.len() as u64 > limit { Err(InstallError::Invalid) } else { Ok(out) }
    };
    let text = read(manifest::MANIFEST_NAME, manifest::MAX_MANIFEST)?;
    let signature = read(manifest::SIGNATURE_NAME, manifest::MAX_MANIFEST)?;
    if !manifest::signed_by_any(keys, &text, &signature).map_err(InstallError::Replace)? {
        return Err(InstallError::Invalid);
    }
    let version = Manifest::version_of(&text).filter(|v| v > current).ok_or(InstallError::Invalid)?;
    let manifest = Manifest::parse(&text, &version).ok_or(InstallError::Invalid)?;
    let bytes = read(&manifest::payload_name(&version), manifest.size)?;
    let mut hasher = Hasher::new().map_err(InstallError::Replace)?;
    hasher.update(&bytes).map_err(InstallError::Replace)?;
    if bytes.len() as u64 != manifest.size || hasher.finish().map_err(InstallError::Replace)? != manifest.sha256 {
        return Err(InstallError::Invalid);
    }
    Ok((version, bytes))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn old_names(target: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    (0..OLD_SLOTS).map(move |i| with_suffix(target, &if i == 0 { OLD_SUFFIX.to_owned() } else { format!("{OLD_SUFFIX}{i}") }))
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// 正在运行的程序不能覆盖但能改名：新内容先完整写到旁边，旧程序改名让位，再把新文件改成原名。
/// 任何一步失败，原路径上仍是原来的程序。
fn replace(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let new = with_suffix(target, NEW_SUFFIX);
    remove_if_present(&new)?;
    let written = OpenOptions::new().write(true).create_new(true).open(&new).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    let swapped = written.and_then(|()| {
        let old = old_names(target)
            .find(|p| remove_if_present(p).is_ok())
            .ok_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists))?;
        fs::rename(target, &old)?;
        fs::rename(&new, target).inspect_err(|_| {
            let _ = fs::rename(&old, target);
        })
    });
    if swapped.is_err() {
        let _ = fs::remove_file(&new);
    }
    swapped
}

/// 删除换下来的旧程序；仍在运行或没有权限时留到下次。
pub(super) fn remove_replaced() {
    // 只清理安装版，不碰便携运行目录里的任何文件。
    let Ok(Some(_)) = install_scope() else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    for old in old_names(&exe) {
        let _ = fs::remove_file(old);
    }
}

fn set_display_version(scope: InstallScope, version: &Version) {
    let root = match scope {
        InstallScope::Machine => HKEY_LOCAL_MACHINE,
        InstallScope::User => HKEY_CURRENT_USER,
    };
    let (key, value) = (wide(UNINSTALL_KEY), wide(version.to_string()));
    // SAFETY: 指针在调用期间有效，数据长度含结尾的 0。
    let _ = unsafe {
        RegSetKeyValueW(root, PCWSTR(key.as_ptr()), w!("DisplayVersion"), REG_SZ.0, Some(value.as_ptr().cast()), (value.len() * 2) as u32)
    };
}

#[cfg(test)]
mod tests {
    use super::super::manifest::tests::{TestKey, hex, json};
    use super::*;

    /// 结束时删除的临时目录。
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("tml-apply-{}-{name}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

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
    fn payload_is_verified_again_before_replacing() {
        let dir = Dir::new("verify");
        let key = TestKey::new();
        let payload = b"new program".to_vec();
        let mut hasher = Hasher::new().unwrap();
        hasher.update(&payload).unwrap();
        let text = json("0.6.0", payload.len() as u64, &hex(&hasher.finish().unwrap())).to_string().into_bytes();
        let name = manifest::payload_name(&Version::parse("0.6.0").unwrap());
        fs::write(dir.0.join(manifest::MANIFEST_NAME), &text).unwrap();
        fs::write(dir.0.join(manifest::SIGNATURE_NAME), key.sign(&text)).unwrap();
        fs::write(dir.0.join(&name), &payload).unwrap();
        let check = |current: &str, key: &TestKey| verified_payload(&dir.0, &Version::parse(current).unwrap(), &[key.public()]);
        assert_eq!(check("0.5.0", &key).unwrap().1, payload);
        assert_eq!(check("0.6.0", &key), Err(InstallError::Invalid), "不重装同一版本");
        assert_eq!(check("0.7.0", &key), Err(InstallError::Invalid), "不降级");
        assert_eq!(check("0.5.0", &TestKey::new()), Err(InstallError::Invalid), "签名不符");
        fs::write(dir.0.join(&name), b"new progrbm").unwrap();
        assert_eq!(check("0.5.0", &key), Err(InstallError::Invalid), "内容被改动");
        fs::write(dir.0.join(&name), b"new program and more").unwrap();
        assert_eq!(check("0.5.0", &key), Err(InstallError::Invalid), "超出清单大小");
    }

    #[test]
    fn replace_swaps_or_leaves_the_original() {
        let dir = Dir::new("replace");
        let target = dir.0.join("app.exe");
        fs::write(&target, b"old").unwrap();
        // 占住临时文件名：写不进去时原程序不动。
        let new = with_suffix(&target, NEW_SUFFIX);
        fs::create_dir(&new).unwrap();
        assert!(replace(&target, b"new").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        fs::remove_dir(&new).unwrap();

        replace(&target, b"new").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read(with_suffix(&target, OLD_SUFFIX)).unwrap(), b"old");
        assert!(!new.exists());
        // 第一个旧文件名删不掉时换一个。
        let first = with_suffix(&target, OLD_SUFFIX);
        fs::remove_file(&first).unwrap();
        fs::create_dir(&first).unwrap();
        replace(&target, b"newer").unwrap();
        assert_eq!(fs::read(with_suffix(&target, &format!("{OLD_SUFFIX}1"))).unwrap(), b"new");
    }

    #[test]
    fn helper_exit_codes_map_to_reasons() {
        assert_eq!(check_exit(Ok(0)), Ok(()));
        assert_eq!(check_exit(Ok(INVALID_EXIT)), Err(InstallError::Invalid));
        assert_eq!(check_exit(Ok(32)), Err(InstallError::Replace(SystemError::Win32(32))));
        assert_eq!(check_exit(Ok(0xC000_0005)), Err(InstallError::Failed(0xC000_0005)));
        assert_eq!(check_exit(Err(RunAsError::Cancelled)), Err(InstallError::Cancelled));
        assert_eq!(check_exit(Err(RunAsError::Timeout)), Err(InstallError::Timeout));
        assert_eq!(run_apply_cli(&["exe".into()]), None);
        assert_eq!(run_apply_cli(&["exe".into(), APPLY_ARG.into()]), Some(INVALID_EXIT as i32));
    }
}
