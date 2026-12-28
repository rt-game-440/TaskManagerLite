//! 更新清单：先对原始字节验签，再解析内容（ADR 0011）。

use serde_json::Value;
use windows::Win32::Foundation::{NTSTATUS, STATUS_INVALID_SIGNATURE};
use crate::error::SystemError;
use windows::Win32::Security::Cryptography::{
    BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALG_HANDLE, BCRYPT_ECDSA_PUBLIC_P256_MAGIC, BCRYPT_FLAGS, BCRYPT_HASH_HANDLE,
    BCRYPT_KEY_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptDestroyKey, BCryptFinishHash,
    BCryptHashData, BCryptImportKeyPair, BCryptVerifySignature,
};

use super::Version;

const FORMAT: u64 = 2;
const PRODUCT: &str = "TaskManagerLite";
/// 更新文件大小上限：远大于实际程序，只防止异常清单耗尽磁盘或内存。
const MAX_PAYLOAD: u64 = 256 << 20;
/// 清单与签名都只有几百字节。
pub(super) const MAX_MANIFEST: u64 = 16 * 1024;
pub(super) const MANIFEST_NAME: &str = "update.json";
pub(super) const SIGNATURE_NAME: &str = "update.json.sig";

/// P-256 公钥的 X‖Y，或签名的 r‖s。
pub(super) type Bytes64 = [u8; 64];
pub(super) type Sha256 = [u8; 32];

/// 本程序信任的公钥：日常、备用各一把。文件里只有一行十六进制，`#` 开头的是注释；尚未生成时为空。
#[cfg(not(feature = "update-test"))]
const KEY_FILES: &[&str] =
    &[include_str!("../../update-keys/primary.pub"), include_str!("../../update-keys/backup.pub")];
/// 测试构建只信任编译时传入的测试公钥，不信任正式公钥。
#[cfg(feature = "update-test")]
const KEY_FILES: &[&str] = &[match option_env!("TML_UPDATE_TEST_KEY") {
    Some(key) => key,
    None => "",
}];

pub(super) fn trusted_keys() -> Vec<Bytes64> {
    KEY_FILES.iter().filter_map(|text| text.lines().find(|l| !l.trim_start().starts_with('#')).and_then(unhex)).collect()
}

/// 解析固定长度的十六进制，忽略首尾空白。
fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let text = text.trim();
    if text.len() != N * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn checked(status: NTSTATUS) -> Result<(), SystemError> {
    status.ok().map_err(|e| SystemError::Other { code: status.0, message: e.to_string() })
}

/// 流式计算 SHA-256。保留失败步骤的系统错误码。
pub(super) struct Hasher {
    handle: BCRYPT_HASH_HANDLE,
}

impl Hasher {
    pub(super) fn new() -> Result<Self, SystemError> {
        let mut handle = BCRYPT_HASH_HANDLE::default();
        checked(unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, None, None, 0) })?;
        Ok(Self { handle })
    }

    pub(super) fn update(&mut self, data: &[u8]) -> Result<(), SystemError> {
        checked(unsafe { BCryptHashData(self.handle, data, 0) })
    }

    pub(super) fn finish(self) -> Result<Sha256, SystemError> {
        let mut out = Sha256::default();
        checked(unsafe { BCryptFinishHash(self.handle, &mut out, 0) })?;
        Ok(out)
    }
}

impl Drop for Hasher {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = BCryptDestroyHash(self.handle);
            }
        }
    }
}

fn verify(key: &Bytes64, hash: &Sha256, signature: &Bytes64) -> Result<bool, SystemError> {
    // BCRYPT_ECCKEY_BLOB：魔数、单个坐标的字节数，随后是 X、Y。
    let mut blob = Vec::with_capacity(72);
    blob.extend_from_slice(&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
    blob.extend_from_slice(&32u32.to_le_bytes());
    blob.extend_from_slice(key);
    let mut handle = BCRYPT_KEY_HANDLE::default();
    unsafe {
        checked(BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, BCRYPT_ECCPUBLIC_BLOB, &mut handle, &blob, 0))?;
        let status = BCryptVerifySignature(handle, None, hash, signature, BCRYPT_FLAGS(0));
        let _ = BCryptDestroyKey(handle);
        if status == STATUS_INVALID_SIGNATURE { Ok(false) } else { checked(status).map(|()| true) }
    }
}

/// `signature` 是 r‖s 的十六进制文本；任一把公钥验签通过即可。
pub(super) fn signed_by_any(keys: &[Bytes64], message: &[u8], signature: &[u8]) -> Result<bool, SystemError> {
    let Some(signature) = std::str::from_utf8(signature).ok().and_then(unhex) else { return Ok(false) };
    let mut hasher = Hasher::new()?;
    hasher.update(message)?;
    let hash = hasher.finish()?;
    let mut result = Ok(false);
    for key in keys {
        match verify(key, &hash, &signature) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(e) => result = Err(e),
        }
    }
    result
}

/// 已验签的清单内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Manifest {
    pub size: u64,
    pub sha256: Sha256,
}

/// 更新文件（新版主程序）的文件名由版本号决定，与 scripts/lib/update-sign.ps1 一致。
/// 不用 `.exe` 扩展名，免得用户从发布页下载后直接运行。
pub(super) fn payload_name(version: &Version) -> String {
    format!("{PRODUCT}-{version}-update.bin")
}

impl Manifest {
    /// 清单声明的版本号；只用于已验签的清单。
    pub(super) fn version_of(bytes: &[u8]) -> Option<Version> {
        let json: Value = serde_json::from_slice(bytes).ok()?;
        Version::parse(json.get("version")?.as_str()?)
    }

    /// 解析已验签的清单；格式、产品名、版本号或文件名与期望不符时返回 `None`。
    pub(super) fn parse(bytes: &[u8], expected: &Version) -> Option<Self> {
        let json: Value = serde_json::from_slice(bytes).ok()?;
        let text = |key: &str| json.get(key).and_then(Value::as_str);
        let size = json.get("size").and_then(Value::as_u64)?;
        let matches = json.get("format").and_then(Value::as_u64) == Some(FORMAT)
            && text("product") == Some(PRODUCT)
            && text("version") == Some(expected.to_string().as_str())
            && text("file") == Some(payload_name(expected).as_str())
            && (1..=MAX_PAYLOAD).contains(&size);
        if !matches {
            return None;
        }
        Some(Self { size, sha256: unhex(text("sha256")?)? })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use windows::Win32::Security::Cryptography::{
        BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair, BCryptSignHash,
    };

    /// 只存在于本次测试进程里的密钥。
    pub(crate) struct TestKey(BCRYPT_KEY_HANDLE);

    impl TestKey {
        pub(crate) fn new() -> Self {
            let mut key = BCRYPT_KEY_HANDLE::default();
            unsafe {
                BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut key, 256, 0).ok().unwrap();
                BCryptFinalizeKeyPair(key, 0).ok().unwrap();
            }
            Self(key)
        }

        pub(crate) fn public(&self) -> Bytes64 {
            let (mut blob, mut len) = ([0u8; 72], 0);
            unsafe { BCryptExportKey(self.0, None, BCRYPT_ECCPUBLIC_BLOB, Some(&mut blob), &mut len, 0) }.ok().unwrap();
            assert_eq!(len, 72);
            blob[8..].try_into().unwrap()
        }

        pub(crate) fn sign(&self, message: &[u8]) -> Vec<u8> {
            let mut hasher = Hasher::new().unwrap();
            hasher.update(message).unwrap();
            let hash = hasher.finish().unwrap();
            let (mut out, mut len) = ([0u8; 64], 0);
            unsafe { BCryptSignHash(self.0, None, &hash, Some(&mut out), &mut len, BCRYPT_FLAGS(0)) }.ok().unwrap();
            hex(&out).into_bytes()
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            unsafe {
                let _ = BCryptDestroyKey(self.0);
            }
        }
    }

    pub(crate) fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn hashes_known_vector_in_pieces() {
        let mut h = Hasher::new().unwrap();
        h.update(b"a").unwrap();
        h.update(b"bc").unwrap();
        assert_eq!(hex(&h.finish().unwrap()), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    /// RFC 6979 A.2.5（P-256、SHA-256、消息 "sample"）：确认字节序与 .NET、其他实现一致。
    #[test]
    fn preserves_system_status() {
        use windows::Win32::Foundation::STATUS_ACCESS_DENIED;
        assert_eq!(checked(STATUS_ACCESS_DENIED).unwrap_err().code(), STATUS_ACCESS_DENIED.0);
    }

    #[test]
    fn verifies_published_vector() {
        let key = unhex(concat!(
            "60FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB6",
            "7903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299"
        ))
        .unwrap();
        let sig = concat!(
            "EFD48B2AACB6A8FD1140DD9CD45E81D69D2C877B56AAF991C34D0EA84EAF3716",
            "F7CB1C942D657C41D436C7A1B6E29F65F3E900DBB9AFF4064DC4AB2F843ACDA8"
        );
        assert!(signed_by_any(&[key], b"sample", sig.as_bytes()).unwrap());
        assert!(!signed_by_any(&[key], b"samplf", sig.as_bytes()).unwrap());
    }

    #[test]
    fn accepts_either_key_and_rejects_tampering() {
        let (primary, backup, other) = (TestKey::new(), TestKey::new(), TestKey::new());
        let keys = [primary.public(), backup.public()];
        let sig = primary.sign(b"manifest");
        assert!(signed_by_any(&keys, b"manifest", &sig).unwrap());
        assert!(signed_by_any(&keys, b"manifest", &backup.sign(b"manifest")).unwrap(), "备用密钥同样有效");
        assert!(signed_by_any(&keys, b"manifest", &[&sig[..], b"\r\n"].concat()).unwrap(), "允许行尾换行");
        assert!(!signed_by_any(&keys, b"Manifest", &sig).unwrap(), "清单被改动");
        assert!(!signed_by_any(&keys, b"manifest", &other.sign(b"manifest")).unwrap(), "未知密钥");
        assert!(!signed_by_any(&[], b"manifest", &sig).unwrap(), "没有内置公钥时一律拒绝");
        let mut bad = sig.clone();
        bad[5] = if bad[5] == b'0' { b'1' } else { b'0' };
        for sig in [&bad[..], &sig[..126], b"", b"\xff\xfe"] {
            assert!(!signed_by_any(&keys, b"manifest", sig).unwrap());
        }
    }

    pub(crate) fn json(version: &str, size: u64, sha256: &str) -> Value {
        serde_json::json!({
            "format": 2, "product": "TaskManagerLite", "version": version,
            "file": format!("TaskManagerLite-{version}-update.bin"), "size": size, "sha256": sha256,
        })
    }

    #[test]
    fn manifest_must_match_expected_release() {
        let version = Version::parse("0.6.0").unwrap();
        let good = json("0.6.0", 10, &"ab".repeat(32));
        let parse = |v: &Value| Manifest::parse(v.to_string().as_bytes(), &version);
        assert_eq!(parse(&good), Some(Manifest { size: 10, sha256: [0xab; 32] }));
        // 旧版本的合法清单不能冒充新版本。
        assert_eq!(parse(&json("0.5.0", 10, &"ab".repeat(32))), None);
        for (key, value) in [
            ("format", Value::from(1)),
            ("product", "Other".into()),
            ("file", r"..\evil.exe".into()),
            ("size", 0.into()),
            ("size", (MAX_PAYLOAD + 1).into()),
            ("size", (-1).into()),
            ("sha256", "zz".repeat(32).into()),
            ("sha256", "ab".into()),
        ] {
            let mut bad = good.clone();
            bad[key] = value;
            assert_eq!(parse(&bad), None, "{key}");
        }
        assert_eq!(Manifest::parse(b"{", &version), None);
    }
}
