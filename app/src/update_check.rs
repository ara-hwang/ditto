//! Asks GitHub, through WinHTTP and the system's proxy settings, whether a
//! newer Ditto release is out. Sends nothing about the user: only a plain
//! request for the latest release.

use std::ffi::c_void;
use std::io;

use ditto_core::update::{self, Release};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR};

const HOST: &str = "api.github.com";
const USER_AGENT: &str = "Ditto-Update-Check";
/// A release answer is a few kilobytes; stop reading well past that.
const MAX_ANSWER: usize = 1 << 20;
const TIMEOUT_MS: i32 = 15_000;

/// The newer release, if there is one.
pub fn check() -> io::Result<Option<Release>> {
    let answer = latest_release()?;
    Ok(update::newer_release(&answer, env!("CARGO_PKG_VERSION")))
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn latest_release() -> io::Result<String> {
    let path = update::LATEST_RELEASE_API
        .strip_prefix(&format!("https://{HOST}"))
        .ok_or_else(|| io::Error::other("Unexpected release address"))?;
    unsafe {
        let session = Handle::new(WinHttpOpen(
            &HSTRING::from(USER_AGENT),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS)
            .map_err(io::Error::other)?;
        let connection = Handle::new(WinHttpConnect(
            session.0,
            &HSTRING::from(HOST),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            &HSTRING::from("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let headers: Vec<u16> = "Accept: application/vnd.github+json\r\n"
            .encode_utf16()
            .collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(io::Error::other)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(io::Error::other)?;

        let mut status = 0u32;
        let mut length = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut length,
            std::ptr::null_mut(),
        )
        .map_err(io::Error::other)?;
        if status != 200 {
            return Err(io::Error::other(format!(
                "GitHub answered {status} for the latest release"
            )));
        }

        let mut body = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            )
            .map_err(io::Error::other)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
            if body.len() > MAX_ANSWER {
                return Err(io::Error::other("The release answer is too long"));
            }
        }
        String::from_utf8(body).map_err(io::Error::other)
    }
}
