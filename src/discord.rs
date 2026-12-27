//! Discord Rich Presence over the local Discord IPC socket / named pipe.
//! Shows that the user is using Koi Client (and which Minecraft instance).
//! Silent no-op when Discord is not running or no app ID is configured.

use serde_json::json;

const DEFAULT_CLIENT_ID: &str = "123456789012345678";

struct Ipc {
    #[cfg(windows)]
    handle: isize,
    #[cfg(unix)]
    stream: std::os::unix::net::UnixStream,
}

impl Ipc {
    fn connect() -> Option<Self> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::Storage::FileSystem::{
                CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, OPEN_EXISTING,
            };
            for i in 0..10u32 {
                let path: Vec<u16> = format!(r"\\.\pipe\discord-ipc-{i}")
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let h = unsafe {
                    CreateFileW(
                        path.as_ptr(),
                        FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                        0,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        FILE_ATTRIBUTE_NORMAL,
                        std::ptr::null_mut(),
                    )
                };
                if h != INVALID_HANDLE_VALUE {
                    return Some(Self { handle: h as isize });
                }
            }
            let _ = CloseHandle;
            None
        }
        #[cfg(unix)]
        {
            use std::os::unix::net::UnixStream;
            let mut dirs: Vec<std::path::PathBuf> = Vec::new();
            if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
                dirs.push(std::path::PathBuf::from(xdg));
            }
            if let Ok(tmp) = std::env::var("TMPDIR") {
                dirs.push(std::path::PathBuf::from(tmp));
            }
            dirs.push(std::path::PathBuf::from("/tmp"));
            for dir in dirs {
                for i in 0..10u32 {
                    let path = dir.join(format!("discord-ipc-{i}"));
                    if let Ok(stream) = UnixStream::connect(&path) {
                        return Some(Self { stream });
                    }
                }
            }
            None
        }
    }

    fn write_frame(&mut self, opcode: u32, body: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(8 + body.len());
        frame.extend_from_slice(&opcode.to_le_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(body);
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::WriteFile;
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    self.handle as _,
                    frame.as_ptr(),
                    frame.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written as usize != frame.len() {
                return Err("write failed".into());
            }
        }
        #[cfg(unix)]
        {
            use std::io::Write;
            self.stream.write_all(&frame).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn read_frame(&mut self) -> Result<(u32, Vec<u8>), String> {
        let mut head = [0u8; 8];
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::ReadFile;
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.handle as _,
                    head.as_mut_ptr(),
                    8,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || read != 8 {
                return Err("read failed".into());
            }
        }
        #[cfg(unix)]
        {
            use std::io::Read;
            self.stream.read_exact(&mut head).map_err(|e| e.to_string())?;
        }
        let opcode = u32::from_le_bytes(head[0..4].try_into().unwrap());
        let len = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
        if len > 1_048_576 {
            return Err("frame too large".into());
        }
        let mut body = vec![0u8; len];
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::ReadFile;
            let mut read = 0u32;
            if len > 0 {
                let ok = unsafe {
                    ReadFile(
                        self.handle as _,
                        body.as_mut_ptr(),
                        len as u32,
                        &mut read,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 || read as usize != len {
                    return Err("read body failed".into());
                }
            }
        }
        #[cfg(unix)]
        {
            use std::io::Read;
            self.stream.read_exact(&mut body).map_err(|e| e.to_string())?;
        }
        Ok((opcode, body))
    }
}

#[cfg(windows)]
impl Drop for Ipc {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle as _);
        }
    }
}

fn send_presence(details: &str, state: &str, playing: bool) -> Result<(), String> {
    let client_id = std::env::var("KOI_DISCORD_APP_ID").unwrap_or_else(|_| DEFAULT_CLIENT_ID.to_string());
    let mut ipc = Ipc::connect().ok_or_else(|| "Discord IPC not found".to_string())?;
    ipc.write_frame(0, &serde_json::to_vec(&json!({ "v": 1, "client_id": client_id })).unwrap())?;
    let _ = ipc.read_frame()?;

    let mut activity = json!({
        "details": details,
        "state": state,
        "type": 0,
        "assets": {
            "large_image": "koi",
            "large_text": "Koi Client"
        }
    });
    if playing {
        activity["timestamps"] = json!({ "start": crate::storage::now() });
    }
    let payload = json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": std::process::id(), "activity": activity },
        "nonce": uuid::Uuid::new_v4().to_string()
    });
    ipc.write_frame(1, &serde_json::to_vec(&payload).unwrap())?;
    let _ = ipc.read_frame()?;
    Ok(())
}

/// Non-blocking Rich Presence update.
pub fn update(details: impl Into<String>, state: impl Into<String>, playing: bool) {
    let details = details.into();
    let state = state.into();
    std::thread::spawn(move || {
        let _ = send_presence(&details, &state, playing);
    });
}
