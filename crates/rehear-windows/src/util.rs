//! Small Win32 helpers.

use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows::core::{HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// NUL-terminated UTF-16 string that keeps its buffer alive.
pub struct WString(Vec<u16>);

impl WString {
    pub fn new(s: impl AsRef<OsStr>) -> Self {
        let mut v: Vec<u16> = s.as_ref().encode_wide().collect();
        v.push(0);
        WString(v)
    }

    pub fn pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }

    pub fn as_slice_with_nul(&self) -> &[u16] {
        &self.0
    }
}

pub fn w(s: impl AsRef<OsStr>) -> WString {
    WString::new(s)
}

/// Copies `s` into a fixed UTF-16 buffer (truncating, always NUL-terminated).
pub fn copy_to_wide_buf(s: &str, buf: &mut [u16]) {
    let mut i = 0;
    for unit in s.encode_utf16() {
        if i + 1 >= buf.len() {
            break;
        }
        buf[i] = unit;
        i += 1;
    }
    buf[i] = 0;
    for b in buf.iter_mut().skip(i + 1) {
        *b = 0;
    }
}

/// Reads a NUL-terminated wide string.
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated UTF-16 string.
pub unsafe fn pcwstr_to_string(p: PCWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    p.to_string().unwrap_or_default()
}

/// Takes ownership of a `CoTaskMemAlloc`ated string.
///
/// # Safety
/// `p` must come from a COM API that transfers ownership to the caller.
pub unsafe fn take_co_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

/// # Safety
/// See [`take_co_string`].
pub unsafe fn take_co_path(p: PWSTR) -> PathBuf {
    if p.is_null() {
        return PathBuf::new();
    }
    let len = (0..).take_while(|&i| *p.0.add(i) != 0).count();
    let path = PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p.0, len)));
    CoTaskMemFree(Some(p.0 as *const _));
    path
}

pub fn path_to_wide(p: &Path) -> WString {
    WString::new(p.as_os_str())
}

/// Window handle that can cross threads. Only used with thread-safe calls
/// (`PostMessageW`), never to touch the window from another thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendHwnd(pub isize);

unsafe impl Send for SendHwnd {}
unsafe impl Sync for SendHwnd {}

impl SendHwnd {
    pub fn new(h: HWND) -> Self {
        SendHwnd(h.0 as isize)
    }
    pub fn hwnd(self) -> HWND {
        HWND(self.0 as *mut _)
    }
}

/// Performance counter in 100 ns units: the same clock as the `pu64QPCPosition`
/// timestamps WASAPI returns.
pub fn qpc_now_100ns() -> u64 {
    let mut count = 0i64;
    let mut freq = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    if freq <= 0 {
        return 0;
    }
    ((count as u128 * 10_000_000u128) / freq as u128) as u64
}

pub fn hresult_message(hr: HRESULT) -> String {
    let message = hr.message();
    let message = message.trim();
    if message.is_empty() {
        format!("0x{:08X}", hr.0 as u32)
    } else {
        format!("{message} (0x{:08X})", hr.0 as u32)
    }
}

pub fn error_message(e: &windows::core::Error) -> String {
    hresult_message(e.code())
}

#[inline]
pub fn loword(v: u32) -> u16 {
    (v & 0xFFFF) as u16
}
