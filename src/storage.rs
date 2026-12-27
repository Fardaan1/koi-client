use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Loader {
    Vanilla,
    Fabric,
    NeoForge,
    Forge,
}

impl Loader {
    pub fn label(&self) -> &'static str {
        match self {
            Loader::Vanilla => "Vanilla",
            Loader::Fabric => "Fabric",
            Loader::NeoForge => "NeoForge",
            Loader::Forge => "Forge",
        }
    }
    pub fn all() -> [Loader; 4] {
        [Loader::Vanilla, Loader::Fabric, Loader::NeoForge, Loader::Forge]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModSource {
    Modrinth,
    CurseForge,
    Local,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModEntry {
    pub name: String,
    pub source: ModSource,
    pub project_id: String,
    pub file_id: String,
    pub sha512: String,
    pub filename: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: Loader,
    pub loader_version: Option<String>,
    pub memory_mb: u32,
    pub java_args: String,
    pub live_updates: bool,
    pub mods: Vec<ModEntry>,
    pub settings_profile_id: Option<String>,
    pub created_at: u64,
    pub last_played: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SettingsProfile {
    pub id: String,
    pub name: String,
    pub keybinds: String,      // contents of options.txt keybind lines / full file
    pub resource_packs: Vec<String>,
    pub shaders: Option<String>,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthSession {
    pub mc_token: String,
    pub ms_refresh_token: String,
    pub username: String,
    pub uuid: String,
    pub xuid: String,
    pub expires_at: u64,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub backend_url: String,
    pub curseforge_api_key: String,
    pub java_path: Option<String>,
    pub default_memory_mb: u32,
    pub protocol_registered: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            backend_url: "http://127.0.0.1:7610".to_string(),
            curseforge_api_key: String::new(),
            java_path: None,
            default_memory_mb: 4096,
            protocol_registered: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppState {
    pub config: AppConfig,
    pub instances: Vec<Instance>,
    pub settings_profile: SettingsProfile,
}

pub fn root() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var("LOCALAPPDATA")
            .ok()
            .map(PathBuf::from)
            .or_else(|| std::env::var("USERPROFILE").ok().map(|p| PathBuf::from(p).join("AppData").join("Local")))
    } else if cfg!(target_os = "macos") {
        std::env::var("HOME").ok().map(|p| PathBuf::from(p).join("Library").join("Application Support"))
    } else {
        std::env::var("XDG_DATA_HOME")
            .ok()
            .map(PathBuf::from)
            .or_else(|| std::env::var("HOME").ok().map(|p| PathBuf::from(p).join(".local").join("share")))
    };
    let p = base.unwrap_or_else(|| PathBuf::from(".")).join("KoiClient");
    let _ = fs::create_dir_all(&p);
    p
}

pub fn sub(path: &str) -> PathBuf {
    let p = root().join(path);
    let _ = fs::create_dir_all(&p);
    p
}

pub fn state_file() -> PathBuf { root().join("state.json") }
pub fn auth_file() -> PathBuf { root().join("auth.enc") }

pub fn load_state() -> AppState {
    let p = state_file();
    if let Ok(s) = fs::read_to_string(&p) {
        if let Ok(v) = serde_json::from_str(&s) {
            return v;
        }
    }
    AppState::default()
}

pub fn save_state(state: &AppState) {
    if let Ok(s) = serde_json::to_string_pretty(state) {
        let _ = fs::write(state_file(), s);
    }
}

#[cfg(windows)]
fn dpapi_protect(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};
    unsafe {
        let mut input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let ok = CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            0,
            &mut output,
        );
        if ok == 0 { return None; }
        let out = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        windows_sys::Win32::Foundation::LocalFree(output.pbData as _);
        Some(out)
    }
}

#[cfg(windows)]
fn dpapi_unprotect(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
    unsafe {
        let mut input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let ok = CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            0,
            &mut output,
        );
        if ok == 0 { return None; }
        let out = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        windows_sys::Win32::Foundation::LocalFree(output.pbData as _);
        Some(out)
    }
}

#[cfg(not(windows))]
fn dpapi_protect(data: &[u8]) -> Option<Vec<u8>> { Some(data.to_vec()) }
#[cfg(not(windows))]
fn dpapi_unprotect(data: &[u8]) -> Option<Vec<u8>> { Some(data.to_vec()) }

pub fn save_auth(session: &AuthSession) {
    if let Ok(json) = serde_json::to_vec(session) {
        if let Some(enc) = dpapi_protect(&json) {
            let _ = fs::write(auth_file(), B64.encode(enc));
        }
    }
}

pub fn load_auth() -> Option<AuthSession> {
    let raw = fs::read_to_string(auth_file()).ok()?;
    let enc = B64.decode(raw.trim()).ok()?;
    let dec = dpapi_unprotect(&enc)?;
    serde_json::from_slice(&dec).ok()
}

pub fn clear_auth() {
    let _ = fs::remove_file(auth_file());
}

pub fn instance_dir(id: &str) -> PathBuf {
    sub("instances").join(id)
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    hex::encode(Sha1::digest(bytes))
}

pub fn sha512_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha512};
    hex::encode(Sha512::digest(bytes))
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("part");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}
