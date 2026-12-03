//! Thin wrappers over the Windows APIs the collector needs: WinHTTP for the two
//! account endpoints (system TLS and proxy settings, no bundled TLS stack), the
//! process list, local-time formatting and file identity.
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE, SYSTEMTIME};
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

pub struct Response {
    pub status: u32,
    pub retry_after: Option<String>,
    pub body: Vec<u8>,
}

fn last_error(step: &str) -> String {
    format!("{step} failed (WinHTTP error {})", std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

/// One HTTP(S) GET. Errors are network-level failures; HTTP statuses are returned.
pub fn http_get(url: &str, agent: &str, headers: &[(&str, &str)], timeout_ms: i32) -> Result<Response, String> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("unsupported URL".into());
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let path = if path.is_empty() { "/" } else { path };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "bad port".to_string())?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    let loopback = host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost");
    unsafe {
        let agent_w = wide(agent);
        let access = if loopback { WINHTTP_ACCESS_TYPE_NO_PROXY } else { WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY };
        let mut session = Handle(WinHttpOpen(agent_w.as_ptr(), access, null(), null(), 0));
        if session.0.is_null() && !loopback {
            session = Handle(WinHttpOpen(agent_w.as_ptr(), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, null(), null(), 0));
        }
        if session.0.is_null() {
            return Err(last_error("open"));
        }
        WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
        let host_w = wide(host);
        let connect = Handle(WinHttpConnect(session.0, host_w.as_ptr(), port, 0));
        if connect.0.is_null() {
            return Err(last_error("connect"));
        }
        let verb = wide("GET");
        let path_w = wide(path);
        let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
        let request = Handle(WinHttpOpenRequest(connect.0, verb.as_ptr(), path_w.as_ptr(), null(), null(), null(), flags));
        if request.0.is_null() {
            return Err(last_error("request"));
        }
        let header_text: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let header_w = wide(&header_text);
        let (hp, hl) = if header_text.is_empty() { (null(), 0) } else { (header_w.as_ptr(), u32::MAX) };
        if WinHttpSendRequest(request.0, hp, hl, null(), 0, 0, 0) == 0 {
            return Err(last_error("send"));
        }
        if WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err(last_error("receive"));
        }
        let mut status: u32 = 0;
        let mut size = 4u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            &mut status as *mut u32 as *mut c_void,
            &mut size,
            null_mut(),
        ) == 0
        {
            return Err(last_error("status"));
        }
        let mut buf = [0u16; 128];
        let mut len = (buf.len() * 2) as u32;
        let retry_after = if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_RETRY_AFTER,
            null(),
            buf.as_mut_ptr() as *mut c_void,
            &mut len,
            null_mut(),
        ) != 0
        {
            Some(String::from_utf16_lossy(&buf[..(len as usize / 2)]))
        } else {
            None
        };
        let mut body = Vec::new();
        loop {
            let mut available = 0u32;
            if WinHttpQueryDataAvailable(request.0, &mut available) == 0 {
                return Err(last_error("read"));
            }
            if available == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + available as usize, 0);
            let mut read = 0u32;
            if WinHttpReadData(request.0, body[start..].as_mut_ptr() as *mut c_void, available, &mut read) == 0 {
                return Err(last_error("read"));
            }
            body.truncate(start + read as usize);
            if read == 0 || body.len() > 16 << 20 {
                break;
            }
        }
        Ok(Response { status, retry_after, body })
    }
}

/// Image names of running processes ("claude.exe", ...), or None if unavailable.
pub fn process_names() -> Option<Vec<String>> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return None;
        }
        let mut names = Vec::new();
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            let raw = &entry.szExeFile;
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            names.push(String::from_utf16_lossy(&raw[..end]));
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        Some(names)
    }
}

/// Local wall-clock time: (year, month, day, weekday 0=Sunday, hour, minute, second).
pub fn local_time(epoch: f64) -> Option<(u16, u16, u16, u16, u16, u16, u16)> {
    let ticks = ((epoch + 11_644_473_600.0) * 10_000_000.0) as u64;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) == 0 {
            return None;
        }
        Some((local.wYear, local.wMonth, local.wDay, local.wDayOfWeek, local.wHour, local.wMinute, local.wSecond))
    }
}

/// Volume serial and file index, which identify a file across renames.
pub fn file_identity(file: &std::fs::File) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) == 0 {
            return None;
        }
        Some(((info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64) ^ ((info.dwVolumeSerialNumber as u64) << 48))
    }
}
