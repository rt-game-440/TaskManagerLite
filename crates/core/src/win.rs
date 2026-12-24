//! 各模块共用的 Windows 底层小件：宽字符串与内核句柄。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::{CloseHandle, HANDLE};

/// 转成以 NUL 结尾的 UTF-16，供 Win32 的宽字符接口使用。
/// 返回的缓冲区必须活得比取自它的指针久。
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// 独占的内核对象句柄，离开作用域时用 `CloseHandle` 关闭。
pub(crate) struct OwnedHandle(HANDLE);

// SAFETY: 内核对象句柄与创建它的线程无关，独占所有权可以整个移到别的线程。
unsafe impl Send for OwnedHandle {}

impl OwnedHandle {
    /// `h` 必须是打开成功、且没有其他持有者的句柄。调用方先按各接口的约定判掉失败值
    /// （有的返回 null，有的返回 `INVALID_HANDLE_VALUE`）。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_is_nul_terminated_utf16() {
        assert_eq!(wide("a中"), [0x61, 0x4E2D, 0]);
        assert_eq!(wide(OsStr::new("")), [0]);
    }
}
