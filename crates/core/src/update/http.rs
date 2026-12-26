//! 用系统自带的 WinHTTP 发 GET 请求：遵循系统代理，TLS 与证书校验交给系统，默认不允许从 HTTPS 跳转到 HTTP。

use windows::Win32::Networking::WinHttp::{
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::{PCWSTR, w};

use super::UpdateError;
use crate::error::SystemError;
use crate::win::wide;

pub(super) const GITHUB_API_HEADERS: &str = "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28";

/// 关闭 WinHTTP 句柄。
struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn last_error() -> UpdateError {
    net_error(windows::core::Error::from_thread())
}

pub(super) fn net_error(e: windows::core::Error) -> UpdateError {
    let hr = e.code().0;
    // HRESULT_FROM_WIN32：低 16 位是 Win32 / WinHTTP 错误码。
    let code = if (hr as u32) & 0xFFFF_0000 == 0x8007_0000 { (hr & 0xFFFF) as i32 } else { hr };
    match code {
        12002 => UpdateError::Timeout,
        // 12007 无法解析域名，12029 无法连接，12030 连接被中断，12031 连接被重置。
        12007 | 12029 | 12030 | 12031 => UpdateError::Unreachable(code),
        // 12175 安全连接失败，12037–12045 证书问题，12057 吊销检查失败。
        12175 | 12037..=12045 | 12057 => UpdateError::Secure(code),
        _ => UpdateError::Network(SystemError::Win32(code)),
    }
}

/// 状态码为 200 的响应，正文尚未读取。字段按声明顺序释放：先请求，后连接与会话。
pub(super) struct Response {
    request: Handle,
    _connect: Handle,
    _session: Handle,
}

impl Response {
    /// 读一段正文；返回 0 表示结束。
    pub(super) fn read(&mut self, buf: &mut [u8]) -> Result<usize, UpdateError> {
        let mut read = 0u32;
        unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read) }.map_err(net_error)?;
        Ok(read as usize)
    }

    /// 读完整个正文；超过 `limit` 视为异常响应。
    pub(super) fn read_all(mut self, limit: usize) -> Result<Vec<u8>, UpdateError> {
        let mut body = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let read = self.read(&mut buf)?;
            if read == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&buf[..read]);
            if body.len() > limit {
                return Err(UpdateError::BadResponse);
            }
        }
    }
}

/// 发一个 GET 请求并等到响应头；状态码不是 200 时返回错误。
pub(super) fn get(url: &str, version: &str, headers: Option<&str>) -> Result<Response, UpdateError> {
    let url_w: Vec<u16> = url.encode_utf16().collect();
    let mut parts = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };
    unsafe { WinHttpCrackUrl(&url_w, 0, &mut parts) }.map_err(|_| UpdateError::Network(SystemError::Win32(87)))?;
    let slice = |p: windows::core::PWSTR, len: u32| -> String {
        if p.is_null() { String::new() } else { String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p.0, len as usize) }) }
    };
    let host = wide(slice(parts.lpszHostName, parts.dwHostNameLength));
    let mut object = slice(parts.lpszUrlPath, parts.dwUrlPathLength);
    object.push_str(&slice(parts.lpszExtraInfo, parts.dwExtraInfoLength));
    if object.is_empty() {
        object.push('/');
    }
    let object = wide(&object);
    let secure = parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;

    let agent = wide(format!("TaskManagerLite/{version}"));
    let session = Handle(unsafe {
        WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0)
    });
    if session.0.is_null() {
        return Err(last_error());
    }
    // 解析、连接、发送、接收各 10 秒。
    unsafe { WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 10_000) }.map_err(net_error)?;
    let connect = Handle(unsafe { WinHttpConnect(session.0, PCWSTR(host.as_ptr()), parts.nPort, 0) });
    if connect.0.is_null() {
        return Err(last_error());
    }
    let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
    let request = Handle(unsafe {
        WinHttpOpenRequest(connect.0, w!("GET"), PCWSTR(object.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags)
    });
    if request.0.is_null() {
        return Err(last_error());
    }
    // User-Agent（GitHub 接口要求）由会话的 agent 字符串提供。
    if let Some(headers) = headers {
        let headers: Vec<u16> = headers.encode_utf16().collect();
        unsafe { WinHttpAddRequestHeaders(request.0, &headers, WINHTTP_ADDREQ_FLAG_ADD) }.map_err(net_error)?;
    }
    unsafe { WinHttpSendRequest(request.0, None, None, 0, 0, 0) }.map_err(net_error)?;
    unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }.map_err(net_error)?;

    let mut status = 0u32;
    let mut len = size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
    }
    .map_err(net_error)?;
    match status {
        200 => Ok(Response { request, _connect: connect, _session: session }),
        404 => Err(UpdateError::NoRelease),
        403 | 429 => Err(UpdateError::RateLimited),
        s => Err(UpdateError::Http(u16::try_from(s).unwrap_or(u16::MAX))),
    }
}