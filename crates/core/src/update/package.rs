//! 下载、校验并持有安装包（ADR 0011）。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

use super::manifest::{self, Hasher, Manifest};
use super::{Release, UpdateError, Version, http};
use crate::error::SystemError;

const DIR_PREFIX: &str = "TaskManagerLite-update-";
/// 清单与签名都只有几百字节。
const MAX_MANIFEST: usize = 16 * 1024;

/// 下载或校验失败的原因。界面层按枚举映射文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    /// 用户取消。
    Cancelled,
    /// 网络失败。
    Network(UpdateError),
    /// 发布里缺少清单、签名或安装包，或本程序没有内置公钥。
    Unavailable,
    /// 清单的签名无效。
    BadSignature,
    /// 清单内容与要安装的版本不符。
    ManifestMismatch,
    /// 安装包的大小或 SHA-256 与清单不符。
    Corrupt,
    /// 写入或读取临时文件失败。
    Disk(SystemError),
    /// 系统校验服务失败，与文件本身未通过校验区分。
    Verification(SystemError),
}

impl DownloadError {
    /// 写日志用的错误码。
    pub fn code(&self) -> Option<i32> {
        match self {
            Self::Network(e) => e.code(),
            Self::Disk(e) | Self::Verification(e) => Some(e.code()),
            _ => None,
        }
    }
}

impl From<io::Error> for DownloadError {
    fn from(e: io::Error) -> Self {
        Self::Disk(e.into())
    }
}

fn network(e: UpdateError) -> DownloadError {
    // 发布本身存在，404 说明里面没有这个文件。
    if e == UpdateError::NoRelease { DownloadError::Unavailable } else { DownloadError::Network(e) }
}

/// 是否内置了发布公钥；没有时无法验签，不提供应用内安装。
pub fn updates_enabled() -> bool {
    !manifest::trusted_keys().is_empty()
}

/// 发布文件所在的地址前缀，后接 `<标签>/<文件名>`。只有测试构建能改写。
fn download_base() -> String {
    #[cfg(feature = "update-test")]
    if let Ok(base) = std::env::var("TML_UPDATE_BASE") {
        return base;
    }
    format!("{}/download", super::RELEASES_PAGE)
}

/// 已通过校验的安装包。存活期间文件不能被改写、删除或重命名；释放时删除文件。
#[derive(Debug)]
pub struct Package {
    version: Version,
    dir: TempDir,
    path: PathBuf,
    /// 只读句柄，仅共享读取。
    file: Option<File>,
}

impl Package {
    pub fn version(&self) -> &Version {
        &self.version
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// 安装包已接手保护：只释放句柄，文件留给下次启动时清理。
    pub fn hand_over(mut self) {
        self.dir.0 = None;
        self.file = None;
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        // 先关句柄，随后 `dir` 才能删除文件。
        self.file = None;
    }
}

/// 释放时连同里面的安装包一起删除的临时目录。
#[derive(Debug)]
struct TempDir(Option<PathBuf>);

impl TempDir {
    fn create(root: &Path) -> Result<Self, DownloadError> {
        let mut random = [0u8; 16];
        unsafe { BCryptGenRandom(None, &mut random, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
            .ok()
            .map_err(|e| DownloadError::Disk(SystemError::from_windows(&e)))?;
        let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let path = root.join(format!("{DIR_PREFIX}{name}"));
        fs::create_dir(&path)?;
        Ok(Self(Some(path)))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = remove_update_dir(path);
        }
    }
}

/// 只删除本程序放进去的安装包和空目录，不递归，免得误删别的内容。
fn remove_update_dir(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(version) = name.strip_prefix("TaskManagerLite-")
            .and_then(|s| s.strip_suffix("-setup.exe"))
            .and_then(Version::parse)
            && manifest::installer_name(&version) == name
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
        }
    }
    fs::remove_dir(dir)
}

/// 删除以前留下的更新目录，返回仍被占用而没删掉的个数（刚更新完时安装包还没退出）。
pub fn clean_leftovers() -> usize {
    clean_leftovers_in(&std::env::temp_dir())
}

fn clean_leftovers_in(root: &Path) -> usize {
    let Ok(entries) = fs::read_dir(root) else { return 0 };
    entries
        .flatten()
        .filter(|e| {
            e.file_name().to_string_lossy().strip_prefix(DIR_PREFIX).is_some_and(|id| {
                id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
        })
        // 跳过联接与符号链接，不跟到别处去删。
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink_dir()))
        .filter(|e| remove_update_dir(&e.path()).is_err())
        .count()
}

/// 下载 `release` 的清单、签名和安装包并逐项校验（阻塞，放在后台线程调用）。
/// 任何一步失败或 `cancel` 置位，都会删除已下载的文件。`progress` 收到已下载与总字节数。
pub fn download(
    release: &Release,
    current: &str,
    cancel: &AtomicBool,
    progress: impl FnMut(u64, u64),
) -> Result<Package, DownloadError> {
    let base = download_base();
    let source = |name: &str| http::get(&format!("{base}/{}/{name}", release.tag), current, None).map_err(network);
    download_from(release, current, &manifest::trusted_keys(), &std::env::temp_dir(), cancel, source, progress)
}

/// 正文的来源；测试里用内存数据代替网络。
trait Body {
    fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, UpdateError>;
}

impl Body for http::Response {
    fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, UpdateError> {
        self.read(buf)
    }
}

fn read_small(mut body: impl Body) -> Result<Vec<u8>, DownloadError> {
    let (mut out, mut buf) = (Vec::new(), [0u8; 4096]);
    loop {
        let n = body.read_chunk(&mut buf).map_err(network)?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() > MAX_MANIFEST {
            return Err(DownloadError::ManifestMismatch);
        }
    }
}

fn download_from<B: Body>(
    release: &Release,
    current: &str,
    keys: &[manifest::Bytes64],
    root: &Path,
    cancel: &AtomicBool,
    source: impl Fn(&str) -> Result<B, DownloadError>,
    mut progress: impl FnMut(u64, u64),
) -> Result<Package, DownloadError> {
    let check_cancel = || if cancel.load(Ordering::Relaxed) { Err(DownloadError::Cancelled) } else { Ok(()) };
    if keys.is_empty() {
        return Err(DownloadError::Unavailable);
    }
    let version = &release.version;
    // 标签会拼进地址，只接受规范写法；版本必须高于当前版本，不能被引导去降级。
    if release.tag != format!("v{version}") || Version::parse(current).is_none_or(|c| *version <= c) {
        return Err(DownloadError::ManifestMismatch);
    }
    let text = read_small(source("update.json")?)?;
    check_cancel()?;
    let signature = read_small(source("update.json.sig")?)?;
    check_cancel()?;
    if !manifest::signed_by_any(keys, &text, &signature).map_err(DownloadError::Verification)? {
        return Err(DownloadError::BadSignature);
    }
    let manifest = Manifest::parse(&text, version).ok_or(DownloadError::ManifestMismatch)?;

    let name = manifest::installer_name(version);
    let mut body = source(&name)?;
    let dir = TempDir::create(root)?;
    let path = dir.0.as_deref().unwrap_or(root).join(&name);
    let mut file = OpenOptions::new().write(true).create_new(true).share_mode(0).open(&path)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut received = 0u64;
    let written = loop {
        if let Err(e) = check_cancel() {
            break Err(e);
        }
        match body.read_chunk(&mut buf) {
            Err(e) => break Err(network(e)),
            Ok(0) => break Ok(()),
            Ok(n) => {
                received += n as u64;
                if received > manifest.size {
                    break Err(DownloadError::Corrupt);
                }
                if let Err(e) = file.write_all(&buf[..n]) {
                    break Err(e.into());
                }
                progress(received, manifest.size);
            }
        }
    };
    // 写句柄开着时系统不允许运行这个文件，所以关闭后以只读方式重新打开，再从新句柄校验全部内容。
    drop(file);
    written?;
    let mut file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(&path)?;
    if hash_file(&mut file, manifest.size)? != Some(manifest.sha256) {
        drop(file);
        return Err(DownloadError::Corrupt);
    }
    check_cancel()?;
    Ok(Package { version: version.clone(), dir, path, file: Some(file) })
}

/// 大小不符返回 `None`。
fn hash_file(file: &mut File, size: u64) -> Result<Option<manifest::Sha256>, DownloadError> {
    if file.metadata()?.len() != size {
        return Ok(None);
    }
    let mut hasher = Hasher::new().map_err(DownloadError::Verification)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf)? {
            0 => return hasher.finish().map(Some).map_err(DownloadError::Verification),
            n => hasher.update(&buf[..n]).map_err(DownloadError::Verification)?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::manifest::tests::{TestKey, hex, json};
    use super::*;
    use std::collections::HashMap;

    struct Memory(io::Cursor<Vec<u8>>);

    impl Body for Memory {
        fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, UpdateError> {
            Ok(self.0.read(buf).unwrap())
        }
    }

    /// 一次合成的发布；各用例改动其中一处。结束时删除临时根目录。
    struct Fixture {
        root: PathBuf,
        key: TestKey,
        files: HashMap<String, Vec<u8>>,
        release: Release,
    }

    const SETUP: &str = "TaskManagerLite-0.6.0-setup.exe";

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("tml-package-{}-{name}", std::process::id()));
            fs::create_dir_all(&root).unwrap();
            let mut f = Self {
                root,
                key: TestKey::new(),
                files: HashMap::from([(SETUP.to_owned(), vec![7u8; 200_000])]),
                release: Release {
                    version: Version::parse("0.6.0").unwrap(),
                    tag: "v0.6.0".into(),
                    name: String::new(),
                    notes: String::new(),
                    url: String::new(),
                },
            };
            let mut hasher = Hasher::new().unwrap();
            hasher.update(&f.files[SETUP]).unwrap();
            let manifest = json("0.6.0", 200_000, &hex(&hasher.finish().unwrap()));
            f.sign(manifest.to_string().into_bytes());
            f
        }

        fn sign(&mut self, manifest: Vec<u8>) {
            self.files.insert("update.json.sig".into(), self.key.sign(&manifest));
            self.files.insert("update.json".into(), manifest);
        }

        fn run_with(&self, current: &str, cancel: &AtomicBool, progress: impl FnMut(u64, u64)) -> Result<Package, DownloadError> {
            let source = |name: &str| {
                self.files.get(name).map(|b| Memory(io::Cursor::new(b.clone()))).ok_or(DownloadError::Unavailable)
            };
            download_from(&self.release, current, &[self.key.public()], &self.root, cancel, source, progress)
        }

        fn error(&self) -> DownloadError {
            let e = self.run_with("0.5.0", &AtomicBool::new(false), |_, _| {}).unwrap_err();
            assert_eq!(fs::read_dir(&self.root).unwrap().count(), 0, "失败后不留文件");
            e
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn verified_package_is_locked_until_dropped() {
        let f = Fixture::new("ok");
        let mut last = (0, 0);
        let package = f.run_with("0.5.0", &AtomicBool::new(false), |n, total| last = (n, total)).unwrap();
        assert_eq!(last, (200_000, 200_000));
        assert_eq!(package.version().to_string(), "0.6.0");
        let path = package.path().to_owned();
        let dir = path.parent().unwrap().to_owned();
        assert_eq!(fs::read(&path).unwrap().len(), 200_000, "允许读取与运行");
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        assert!(fs::remove_file(&path).is_err());
        assert!(fs::rename(&path, dir.join("x.exe")).is_err());
        assert!(fs::rename(&dir, f.root.join("moved")).is_err());
        assert_eq!(clean_leftovers_in(&f.root), 1, "使用中的安装包不清理");
        drop(package);
        assert!(!dir.exists());
    }

    #[test]
    fn cleanup_preserves_similarly_named_backups() {
        let f = Fixture::new("backup");
        let backup = f.root.join(format!("{DIR_PREFIX}backup"));
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join(SETUP), b"backup").unwrap();
        let dir = TempDir::create(&f.root).unwrap();
        let path = dir.0.as_ref().unwrap();
        for name in ["TaskManagerLite-copy-setup.exe", "TaskManagerLite-v1.0.0-setup.exe", SETUP] {
            fs::write(path.join(name), b"test").unwrap();
        }
        assert_eq!(clean_leftovers_in(&f.root), 1);
        assert!(backup.join(SETUP).exists());
        assert!(path.join("TaskManagerLite-copy-setup.exe").exists());
        assert!(path.join("TaskManagerLite-v1.0.0-setup.exe").exists());
        assert!(!path.join(SETUP).exists());
    }

    #[test]
    fn handed_over_package_is_left_for_cleanup() {
        let f = Fixture::new("handover");
        let package = f.run_with("0.5.0", &AtomicBool::new(false), |_, _| {}).unwrap();
        let path = package.path().to_owned();
        package.hand_over();
        assert!(path.exists());
        // 目录里有不认识的文件时不删。
        let extra = path.parent().unwrap().join("other.txt");
        fs::write(&extra, "x").unwrap();
        assert_eq!(clean_leftovers_in(&f.root), 1);
        assert!(extra.exists());
        fs::remove_file(&extra).unwrap();
        assert_eq!(clean_leftovers_in(&f.root), 0);
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 0);
    }

    #[test]
    fn rejects_untrusted_or_damaged_files() {
        let mut f = Fixture::new("bad");
        f.files.get_mut(SETUP).unwrap()[100] ^= 1;
        assert_eq!(f.error(), DownloadError::Corrupt, "内容被改动");
        f.files.get_mut(SETUP).unwrap().pop();
        assert_eq!(f.error(), DownloadError::Corrupt, "不完整");
        f.files.get_mut(SETUP).unwrap().extend([7; 10]);
        assert_eq!(f.error(), DownloadError::Corrupt, "超出清单大小");

        let mut f = Fixture::new("sig");
        f.files.get_mut("update.json").unwrap().push(b' ');
        assert_eq!(f.error(), DownloadError::BadSignature);
        // 先验签再解析：无法解析且没签名的清单报签名无效。
        f.files.insert("update.json".into(), b"{".to_vec());
        assert_eq!(f.error(), DownloadError::BadSignature);
        f.sign(b"{".to_vec());
        assert_eq!(f.error(), DownloadError::ManifestMismatch);
        f.sign(json("0.5.9", 200_000, &"ab".repeat(32)).to_string().into_bytes());
        assert_eq!(f.error(), DownloadError::ManifestMismatch, "旧版清单冒充新版本");
        f.files.insert("update.json".into(), vec![b' '; MAX_MANIFEST + 1]);
        assert_eq!(f.error(), DownloadError::ManifestMismatch, "清单过大");
    }

    #[test]
    fn rejects_missing_files_downgrade_and_odd_tags() {
        for name in ["update.json", "update.json.sig", SETUP] {
            let mut f = Fixture::new("missing");
            f.files.remove(name);
            assert_eq!(f.error(), DownloadError::Unavailable, "{name}");
        }
        let mut f = Fixture::new("version");
        for current in ["0.6.0", "0.7.0", "bad"] {
            assert_eq!(f.run_with(current, &AtomicBool::new(false), |_, _| {}).unwrap_err(), DownloadError::ManifestMismatch);
        }
        f.release.tag = "V0.6.0+../x".into();
        assert_eq!(f.error(), DownloadError::ManifestMismatch);
    }

    #[test]
    fn cancel_stops_and_removes_partial_file() {
        let f = Fixture::new("cancel");
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let result = f.run_with("0.5.0", &cancel, |_, _| {
            calls += 1;
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(result.unwrap_err(), DownloadError::Cancelled);
        assert_eq!(calls, 1, "取消后不再继续下载");
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 0);
    }
}
