//! Local named pipe between the engine (broker) and its clients (the stdio adapter, the live host).
//!
//! Access: the pipe's DACL allows this Windows user only and denies network logons, remote clients are rejected, the
//! first instance flag keeps another process from sitting on the name, both ends check that the other process runs the
//! same exe file, and the first line carries a token that only this user can decrypt (DPAPI). Programs already running
//! as this user could start the exe themselves, exactly as they can with the plain stdio server.

use std::io::{self, Read};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
use windows::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, WaitNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// One end of a pipe connection. Reads and writes may run on different threads (overlapped I/O).
pub struct Pipe {
    h: isize,
    read_event: isize,
    write_event: isize,
    write_lock: Mutex<()>,
}

impl Pipe {
    fn new(h: HANDLE) -> windows::core::Result<Arc<Pipe>> {
        let (r, w) = unsafe { (CreateEventW(None, true, false, None)?, CreateEventW(None, true, false, None)?) };
        Ok(Arc::new(Pipe { h: h.0 as _, read_event: r.0 as _, write_event: w.0 as _, write_lock: Mutex::new(()) }))
    }

    fn finish(&self, r: windows::core::Result<()>, ov: &OVERLAPPED) -> io::Result<usize> {
        if let Err(e) = r {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
        }
        let mut n = 0u32;
        unsafe { GetOverlappedResult(HANDLE(self.h as _), ov, &mut n, true) }.map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(n as usize)
    }

    /// Writes all of `data` (one or more whole lines).
    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        let _g = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut rest = data;
        while !rest.is_empty() {
            let mut ov = OVERLAPPED { hEvent: HANDLE(self.write_event as _), ..Default::default() };
            let r = unsafe { WriteFile(HANDLE(self.h as _), Some(rest), None, Some(&mut ov)) };
            let n = self.finish(r, &ov)?;
            if n == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            rest = &rest[n..];
        }
        Ok(())
    }

    /// Ends every pending read and write, so the threads using this pipe see an error and leave.
    pub fn abort(&self) {
        unsafe {
            let _ = CancelIoEx(HANDLE(self.h as _), None);
        }
    }

    pub fn client_pid(&self) -> u32 {
        let mut pid = 0;
        unsafe {
            let _ = GetNamedPipeClientProcessId(HANDLE(self.h as _), &mut pid);
        }
        pid
    }

    fn server_pid(&self) -> u32 {
        let mut pid = 0;
        unsafe {
            let _ = GetNamedPipeServerProcessId(HANDLE(self.h as _), &mut pid);
        }
        pid
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        for h in [self.h, self.read_event, self.write_event] {
            unsafe {
                let _ = CloseHandle(HANDLE(h as _));
            }
        }
    }
}

pub struct Reader(pub Arc<Pipe>);

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut ov = OVERLAPPED { hEvent: HANDLE(self.0.read_event as _), ..Default::default() };
        let r = unsafe { ReadFile(HANDLE(self.0.h as _), Some(buf), None, Some(&mut ov)) };
        self.0.finish(r, &ov)
    }
}

// ---------- identity ----------

/// The full path of a process's exe, lower case; empty when it can't be read.
pub fn exe_path(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if ok { String::from_utf16_lossy(&buf[..n as usize]).to_lowercase() } else { String::new() }
    }
}

/// Does this process run the same exe file as we do?
pub fn is_own_exe(pid: u32) -> bool {
    let p = exe_path(pid);
    !p.is_empty() && p == exe_path(std::process::id())
}

fn user_sid() -> windows::core::Result<String> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok)?;
        let mut buf = [0u64; 32];
        let mut n = 0;
        let r = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as _), std::mem::size_of_val(&buf) as u32, &mut n);
        let _ = CloseHandle(tok);
        r?;
        let mut s = PWSTR::null();
        ConvertSidToStringSidW((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid, &mut s)?;
        let text = s.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(s.0 as _)));
        Ok(text)
    }
}

/// One engine per Windows session; `DC_LIVE_INSTANCE` gives tests and development builds their own.
pub fn instance() -> String {
    let mut session = 0;
    unsafe {
        let _ = ProcessIdToSessionId(std::process::id(), &mut session);
    }
    let extra: String = std::env::var("DC_LIVE_INSTANCE").unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(40).collect();
    let mut name = format!("ComputerUseLive-{session}");
    if !extra.is_empty() {
        name.push('-');
        name.push_str(&extra);
    }
    name
}

fn pipe_name() -> HSTRING {
    HSTRING::from(format!(r"\\.\pipe\{}", instance()))
}

// ---------- the token ----------

fn token_path() -> io::Result<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?;
    let dir = std::path::PathBuf::from(base).join("ComputerUseLive");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(format!("{}.key", instance())))
}

fn dpapi(data: &[u8], protect: bool) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let r = if protect {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        r.map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Ok(v)
    }
}

/// 32 random bytes as hex.
pub fn random_token() -> String {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut b = [0u8; 32];
    let ok = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_ok();
    assert!(ok, "no random numbers");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Stores the token of this run of the engine, encrypted for this user.
fn store_token(t: &str) -> io::Result<()> {
    std::fs::write(token_path()?, dpapi(t.as_bytes(), true)?)
}

fn read_token() -> io::Result<String> {
    String::from_utf8(dpapi(&std::fs::read(token_path()?)?, false)?).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// Same length of time whether or not the first characters match.
pub fn same_token(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

// ---------- server and client ----------

/// Listens for clients until the process ends; Err when another engine already owns the name.
pub fn listen(token: &str, on_client: impl Fn(Arc<Pipe>) + Send + Sync + 'static) -> windows::core::Result<()> {
    let sddl = HSTRING::from(format!("D:P(D;;GA;;;NU)(A;;GA;;;{})", user_sid()?));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None)? };
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
    let name = pipe_name();
    let on_client = Arc::new(on_client);
    let mut first = FILE_FLAG_FIRST_PIPE_INSTANCE;
    loop {
        let h = unsafe { CreateNamedPipeW(&name, PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first, PIPE_REJECT_REMOTE_CLIENTS, 16, 65536, 65536, 0, Some(&sa)) };
        if h.is_invalid() {
            let e = windows::core::Error::from_win32();
            if first == Default::default() {
                // all instances are in use: wait for one to go
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            return Err(e);
        }
        if first != Default::default() {
            // the name is ours, so no other engine's token is overwritten; nobody is connected yet
            store_token(token).map_err(|_| windows::core::Error::from_win32())?;
        }
        first = Default::default();
        let p = Pipe::new(h)?;
        let mut ov = OVERLAPPED { hEvent: HANDLE(p.read_event as _), ..Default::default() };
        unsafe {
            if ConnectNamedPipe(h, Some(&mut ov)).is_err() && GetLastError() != ERROR_PIPE_CONNECTED {
                let mut n = 0;
                if GetOverlappedResult(h, &ov, &mut n, true).is_err() {
                    continue;
                }
            }
        }
        let f = on_client.clone();
        let _ = std::thread::Builder::new().name("pipe-client".into()).spawn(move || f(p));
    }
}

/// Connects to a running engine; the token to say hello with comes along. Err when there is none.
pub fn connect() -> io::Result<(Arc<Pipe>, String)> {
    let name = pipe_name();
    let h = loop {
        // identification only: the other end can never act as us
        match unsafe { CreateFileW(&name, (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, None) } {
            Ok(h) => break h,
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                if !unsafe { WaitNamedPipeW(&name, 2000) }.as_bool() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            Err(_) => return Err(io::ErrorKind::NotFound.into()),
        }
    };
    let p = Pipe::new(h).map_err(|_| io::Error::from(io::ErrorKind::Other))?;
    if !is_own_exe(p.server_pid()) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the pipe belongs to another program"));
    }
    Ok((p, read_token()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_and_compared_whole() {
        let (a, b) = (random_token(), random_token());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(same_token(&a, &a.clone()));
        assert!(!same_token(&a, &b));
        assert!(!same_token(&a, &a[..63]));
        assert!(!same_token("", &a));
    }

    #[test]
    fn dpapi_round_trip() {
        let e = dpapi(b"hello", true).unwrap();
        assert_ne!(e, b"hello");
        assert_eq!(dpapi(&e, false).unwrap(), b"hello");
        assert!(dpapi(b"not encrypted", false).is_err());
    }

    #[test]
    fn own_exe_is_recognised() {
        assert!(is_own_exe(std::process::id()));
        assert!(!is_own_exe(0));
    }
}
