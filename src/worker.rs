use crate::auth;
use crate::loaders;
use crate::mojang::{self, Progress, ProgressCb, VersionEntry, VersionManifest};
use crate::storage::{
    self, AppConfig, AppState, AuthSession, Instance, Loader, ModEntry,
};
use crate::sync::{self, CloudInstance, CloudManifest, SharePreview};
use reqwest::blocking::Client;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

pub enum Cmd {
    Init,
    ReloadAuth(bool),
    StartSignIn,
    CancelSignIn,
    StartOffline(String),
    OpenBrowser(String),
    SignOut,
    Launch(String),
    CreateInstance {
        name: String,
        mc_version: String,
        loader: Loader,
        loader_version: Option<String>,
        memory_mb: u32,
        copy_settings: bool,
    },
    DeleteInstance(String),
    RenameInstance(String, String),
    SetMemory(String, u32),
    SetLiveUpdates(String, bool),
    ScanMods(String),
    SyncPush,
    SyncPull,
    CreateShare(String),
    PreviewShare(String),
    CloneShare(SharePreview, bool),
    ApplySettings(String, crate::storage::SettingsProfile),
    SaveConfig(AppConfig),
    RegisterProtocol,
    FetchLoaderVersions(Loader, String),
    OpenFolder(String),
}

#[derive(Debug, Clone)]
pub enum Level { Info, Success, Warn, Error }

#[derive(Debug, Clone)]
pub enum Event {
    State(AppState),
    Toast(String, Level),
    Progress(Progress),
    Busy(bool, String),
    DeviceCode(String, String), // user_code, verification_uri
    AuthOk(String, bool, bool), // username, premium, offline
    AuthError(String),
    AuthRequired,
    Versions(Vec<VersionEntry>, String),
    LoaderVersions(Loader, Vec<String>),
    ShareLink(String),
    SharePreview(SharePreview),
    ModsScanned(String, Vec<ModEntry>),
    Launched(String),
    Avatar(String, Vec<u8>), // uuid, PNG bytes
}

pub struct Worker {
    client: Client,
    tx: mpsc::Sender<Event>,
    pub state: AppState,
    pub auth: Option<AuthSession>,
    backend_token: Option<String>,
    pub premium: bool,
    pub versions: Vec<VersionEntry>,
    pub latest: String,
    pub device: Option<auth::DeviceCodeResponse>,
    pub last_share: Option<SharePreview>,
}

fn progress_cb(tx: mpsc::Sender<Event>) -> Option<ProgressCb> {
    Some(Arc::new(Mutex::new(move |p: Progress| {
        let _ = tx.send(Event::Progress(p));
    })))
}

impl Worker {
    pub fn new(tx: mpsc::Sender<Event>) -> Self {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(90))
            .user_agent("KoiClient/1.0")
            .build()
            .expect("HTTP client");
        Self {
            client, tx,
            state: storage::load_state(),
            auth: storage::load_auth(),
            backend_token: None,
            premium: false,
            versions: Vec::new(),
            latest: "26.4.1".into(),
            device: None,
            last_share: None,
        }
    }

    fn emit(&self, e: Event) { let _ = self.tx.send(e); }
    fn toast(&self, msg: impl Into<String>, level: Level) { self.emit(Event::Toast(msg.into(), level)); }
    fn save(&self) { storage::save_state(&self.state); self.emit(Event::State(self.state.clone())); }
    fn busy(&self, on: bool, msg: &str) { self.emit(Event::Busy(on, msg.to_string())); }
    fn online_auth(&self) -> Result<&AuthSession, String> {
        let auth = self.auth.as_ref().ok_or_else(|| "Sign in is required".to_string())?;
        if auth.offline {
            return Err("This feature needs a Microsoft account (online mode).".to_string());
        }
        Ok(auth)
    }
    fn ensure_backend_auth(&mut self) -> Result<String, String> {
        if let Some(t) = &self.backend_token { return Ok(t.clone()); }
        let auth = self.online_auth()?;
        let reply = sync::backend_auth(&self.client, &auth.uuid, &auth.mc_token, &auth.username)?;
        self.premium = reply.premium;
        self.backend_token = Some(reply.token.clone());
        Ok(reply.token)
    }

    pub fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Init => self.init(),
            Cmd::ReloadAuth(premium) => {
                self.auth = storage::load_auth();
                self.premium = premium;
                self.backend_token = None;
                self.emit(Event::State(self.state.clone()));
                self.toast("Microsoft account connected", Level::Success);
            }
            Cmd::StartSignIn => self.start_sign_in(),
            Cmd::CancelSignIn => { self.device = None; }
            Cmd::StartOffline(name) => self.start_offline(&name),
            Cmd::OpenBrowser(url) => { let _ = open_url(&url); }
            Cmd::SignOut => {
                storage::clear_auth();
                self.auth = None;
                self.backend_token = None;
                self.premium = false;
                self.toast("Signed out", Level::Info);
                self.emit(Event::AuthRequired);
            }
            Cmd::Launch(id) => self.launch(&id),
            Cmd::CreateInstance { name, mc_version, loader, loader_version, memory_mb, copy_settings } => {
                self.create_instance(name, mc_version, loader, loader_version, memory_mb, copy_settings);
            }
            Cmd::DeleteInstance(id) => self.delete_instance(&id),
            Cmd::RenameInstance(id, name) => {
                if let Some(i) = self.state.instances.iter_mut().find(|i| i.id == id) {
                    i.name = name;
                    self.save();
                    self.toast("Instance renamed", Level::Success);
                }
            }
            Cmd::SetMemory(id, mb) => {
                if let Some(i) = self.state.instances.iter_mut().find(|i| i.id == id) {
                    i.memory_mb = mb;
                    self.save();
                }
            }
            Cmd::SetLiveUpdates(id, on) => {
                if let Some(i) = self.state.instances.iter_mut().find(|i| i.id == id) {
                    i.live_updates = on;
                    self.save();
                    self.toast(if on { "Live mod updates enabled" } else { "Pinned snapshot locked" }, Level::Success);
                }
            }
            Cmd::ScanMods(id) => self.scan_mods(&id),
            Cmd::SyncPush => self.sync_push(),
            Cmd::SyncPull => self.sync_pull(),
            Cmd::CreateShare(id) => self.create_share(&id),
            Cmd::PreviewShare(token) => self.preview_share(&token),
            Cmd::CloneShare(preview, copy_settings) => self.clone_share(&preview, copy_settings),
            Cmd::ApplySettings(id, profile) => {
                sync::apply_settings(&id, &profile);
                self.state.settings_profile = profile;
                self.save();
                self.toast("Settings profile applied", Level::Success);
            }
            Cmd::SaveConfig(cfg) => {
                self.state.config = cfg;
                self.backend_token = None;
                self.save();
                self.toast("Settings saved", Level::Success);
            }
            Cmd::RegisterProtocol => match sync::register_protocol() {
                Ok(_) => self.toast("koiclient:// invite links registered", Level::Success),
                Err(e) => self.toast(e, Level::Error),
            },
            Cmd::FetchLoaderVersions(loader, mc) => {
                let list = loaders::loader_versions(&self.client, loader, &mc);
                self.emit(Event::LoaderVersions(loader, list));
            }
            Cmd::OpenFolder(id) => {
                let p = storage::instance_dir(&id);
                let _ = open_folder(&p);
            }
        }
    }

    fn init(&mut self) {
        self.busy(true, "Checking Minecraft versions...");
        match mojang::fetch_version_manifest(&self.client) {
            Ok(VersionManifest { latest, versions }) => {
                self.latest = latest.release.clone();
                let list: Vec<VersionEntry> = versions.into_iter()
                    .filter(|v| {
                        let ok_release = v.id.starts_with("1.21.") || v.id.starts_with("26.");
                        ok_release && (v.kind == "release" || v.kind == "snapshot")
                    })
                    .take(120)
                    .collect();
                self.versions = list.clone();
                self.emit(Event::Versions(list, latest.release));
            }
            Err(e) => self.toast(e, Level::Warn),
        }
        if let Some(mut session) = self.auth.clone() {
            if !session.offline && session.expires_at <= storage::now() + 300 {
                self.busy(true, "Refreshing Microsoft session...");
                match auth::refresh_session(&self.client, &session.ms_refresh_token) {
                    Ok(fresh) => {
                        storage::save_auth(&fresh);
                        self.auth = Some(fresh.clone());
                        session = fresh;
                        self.toast("Microsoft session refreshed", Level::Info);
                    }
                    Err(e) => {
                        storage::clear_auth();
                        self.auth = None;
                        self.backend_token = None;
                        self.emit(Event::AuthError(format!("Session expired: {e}")));
                        self.emit(Event::AuthRequired);
                        self.busy(false, "");
                        return;
                    }
                }
            }
            self.emit(Event::State(self.state.clone()));
            if session.offline {
                self.premium = false;
                self.backend_token = None;
                self.emit(Event::AuthOk(session.username.clone(), false, true));
            } else {
                let _ = self.ensure_backend_auth();
                if let Some(a) = &self.auth {
                    self.emit(Event::AuthOk(a.username.clone(), self.premium, a.offline));
                }
                self.fetch_avatar();
            }
        } else {
            self.emit(Event::AuthRequired);
        }
        self.busy(false, "");
    }

    fn fetch_avatar(&self) {
        let Some(auth) = &self.auth else { return };
        let uuid = auth.uuid.clone();
        let client = self.client.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let url = format!("https://mc-heads.net/avatar/{uuid}/64");
            if let Ok(r) = client.get(&url).send() {
                if let Ok(bytes) = r.bytes() {
                    let _ = tx.send(Event::Avatar(uuid, bytes.to_vec()));
                }
            }
        });
    }

    fn start_sign_in(&mut self) {
        self.busy(true, "Requesting Microsoft device code...");
        let device = match auth::start_device_code(&self.client) {
            Ok(d) => d,
            Err(e) => {
                self.busy(false, "");
                self.emit(Event::AuthError(e.clone()));
                self.toast(e, Level::Error);
                return;
            }
        };
        self.device = Some(device.clone());
        let url = device.verification_uri_complete.clone().unwrap_or_else(|| device.verification_uri.clone());
        self.emit(Event::DeviceCode(device.user_code.clone(), url.clone()));
        let _ = open_url(&url);
        let tx = self.tx.clone();
        let client = self.client.clone();
        thread::spawn(move || {
            match auth::poll_device_code(&client, &device, None) {
                Ok(session) => {
                    storage::save_auth(&session);
                    let mut premium = false;
                    if let Ok(reply) = sync::backend_auth(&client, &session.uuid, &session.mc_token, &session.username) {
                        premium = reply.premium;
                    }
                    let uuid = session.uuid.clone();
                    if let Ok(r) = client.get(format!("https://mc-heads.net/avatar/{uuid}/64")).send() {
                        if let Ok(bytes) = r.bytes() {
                            let _ = tx.send(Event::Avatar(uuid, bytes.to_vec()));
                        }
                    }
                    let _ = tx.send(Event::Busy(false, String::new()));
                    let _ = tx.send(Event::AuthOk(session.username, premium, false));
                }
                Err(e) => {
                    let _ = tx.send(Event::Busy(false, String::new()));
                    let _ = tx.send(Event::AuthError(e.clone()));
                    let _ = tx.send(Event::Toast(e, Level::Error));
                }
            }
        });
    }

    fn start_offline(&mut self, name: &str) {
        let username = name.trim();
        if username.is_empty() {
            self.toast("Enter a username for offline mode".to_string(), Level::Warn);
            return;
        }
        if !(3..=16).contains(&username.len()) || !username.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            self.toast("Offline username must be 3-16 characters (letters, numbers, _)".to_string(), Level::Warn);
            return;
        }
        let uuid = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, username.as_bytes()).simple().to_string();
        let session = AuthSession {
            mc_token: "offline".to_string(),
            ms_refresh_token: String::new(),
            username: username.to_string(),
            uuid,
            xuid: String::new(),
            expires_at: u64::MAX,
            offline: true,
        };
        storage::save_auth(&session);
        self.auth = Some(session.clone());
        self.premium = false;
        self.backend_token = None;
        self.emit(Event::AuthOk(session.username, false, true));
        self.toast("Offline mode enabled. Microsoft verification skipped.".to_string(), Level::Warn);
    }

    fn launch(&mut self, id: &str) {
        let Some(instance) = self.state.instances.iter().find(|i| i.id == id).cloned() else { return };
        let Some(mut auth) = self.auth.clone() else {
            self.toast("Sign in or choose offline mode to launch", Level::Error);
            self.emit(Event::AuthRequired);
            return;
        };
        if !auth.offline && auth.expires_at <= storage::now() + 120 {
            match auth::refresh_session(&self.client, &auth.ms_refresh_token) {
                Ok(fresh) => {
                    storage::save_auth(&fresh);
                    auth = fresh;
                    self.auth = Some(auth.clone());
                }
                Err(e) => {
                    self.toast(format!("Sign-in refresh failed: {e}"), Level::Error);
                    self.emit(Event::AuthRequired);
                    return;
                }
            }
        }
        let cb = progress_cb(self.tx.clone());
        self.busy(true, &format!("Preparing {}...", instance.name));
        let result = (|| -> Result<u32, String> {
            let manifest = mojang::fetch_version_manifest(&self.client)?;
            let version = loaders::resolve_version(&self.client, &manifest, &instance, &auth, &cb)?;
            let warnings = sync::sync_mods_for_instance(&self.client, &instance)?;
            for w in warnings { self.toast(w, Level::Warn); }
            let pid = mojang::launch(&version, &instance, &auth, self.state.config.java_path.as_deref(), &cb)?;
            Ok(pid)
        })();
        self.busy(false, "");
        match result {
            Ok(pid) => {
                if let Some(i) = self.state.instances.iter_mut().find(|i| i.id == id) {
                    i.last_played = storage::now();
                }
                self.save();
                self.emit(Event::Launched(format!("{} launched (PID {pid})", instance.name)));
            }
            Err(e) => self.toast(e, Level::Error),
        }
    }

    fn create_instance(
        &mut self,
        name: String,
        mc_version: String,
        loader: Loader,
        loader_version: Option<String>,
        memory_mb: u32,
        copy_settings: bool,
    ) {
        let dir = storage::sub("instances");
        let id = uuid::Uuid::new_v4().simple().to_string();
        let instance = Instance {
            id: id.clone(),
            name: name.trim().to_string(),
            mc_version,
            loader,
            loader_version,
            memory_mb,
            java_args: "-XX:+UseG1GC -XX:+ParallelRefProcEnabled".to_string(),
            live_updates: false,
            mods: Vec::new(),
            settings_profile_id: if copy_settings { Some("default".into()) } else { None },
            created_at: storage::now(),
            last_played: 0,
        };
        let _ = std::fs::create_dir_all(dir.join(&id).join("mods"));
        self.state.instances.push(instance.clone());
        if copy_settings {
            let profile = self.state.settings_profile.clone();
            sync::apply_settings(&id, &profile);
        }
        self.save();
        self.toast(format!("Created {}", instance.name), Level::Success);
    }

    fn delete_instance(&mut self, id: &str) {
        let _ = std::fs::remove_dir_all(storage::instance_dir(id));
        self.state.instances.retain(|i| i.id != id);
        self.save();
        self.toast("Instance deleted", Level::Info);
    }

    fn scan_mods(&mut self, id: &str) {
        let Some(instance) = self.state.instances.iter().find(|i| i.id == id).cloned() else { return };
        self.busy(true, "Identifying mods on Modrinth...");
        let mods = sync::scan_local_mods(&self.client, id, instance.loader);
        if let Some(i) = self.state.instances.iter_mut().find(|i| i.id == id) {
            i.mods = mods.clone();
        }
        self.save();
        self.busy(false, "");
        self.emit(Event::ModsScanned(id.to_string(), mods));
        self.toast("Mods scanned & matched with Modrinth", Level::Success);
    }

    fn build_manifest(&self) -> CloudManifest {
        CloudManifest {
            owner_uuid: self.auth.as_ref().map(|a| a.uuid.clone()).unwrap_or_default(),
            updated_at: storage::now(),
            instances: self.state.instances.iter().map(|i| CloudInstance {
                id: i.id.clone(), name: i.name.clone(), mc_version: i.mc_version.clone(),
                loader: i.loader, loader_version: i.loader_version.clone(),
                memory_mb: i.memory_mb, java_args: i.java_args.clone(),
                live_updates: i.live_updates, mods: i.mods.clone(),
            }).collect(),
            settings_profile: sync::collect_settings(
                self.state.instances.first().map(|i| i.id.as_str()).unwrap_or("")
            ),
            premium: self.premium,
        }
    }

    fn sync_push(&mut self) {
        self.busy(true, "Syncing to cloud...");
        let result = self.ensure_backend_auth().and_then(|token| {
            let manifest = self.build_manifest();
            sync::push_manifest(&self.client, &token, &manifest)
        });
        self.busy(false, "");
        match result {
            Ok(()) => {
                self.state.settings_profile = sync::collect_settings(
                    self.state.instances.first().map(|i| i.id.as_str()).unwrap_or("")
                );
                self.save();
                self.toast("Cloud sync complete ☁", Level::Success);
            }
            Err(e) => self.toast(e, Level::Error),
        }
    }

    fn sync_pull(&mut self) {
        self.busy(true, "Pulling cloud setup...");
        let result = self.ensure_backend_auth().and_then(|token| sync::pull_manifest(&self.client, &token));
        self.busy(false, "");
        match result {
            Ok(Some(manifest)) => {
                // Merge cloud instances by id/name, keep local ids
                for ci in manifest.instances {
                    if let Some(local) = self.state.instances.iter_mut()
                        .find(|i| i.id == ci.id || i.name.eq_ignore_ascii_case(&ci.name)) {
                        local.mc_version = ci.mc_version;
                        local.loader = ci.loader;
                        local.loader_version = ci.loader_version;
                        local.memory_mb = ci.memory_mb;
                        local.java_args = ci.java_args;
                        local.live_updates = ci.live_updates;
                        local.mods = ci.mods;
                    } else {
                        let id = if ci.id.is_empty() { uuid::Uuid::new_v4().simple().to_string() } else { ci.id };
                        let _ = std::fs::create_dir_all(storage::instance_dir(&id).join("mods"));
                        self.state.instances.push(Instance {
                            id, name: ci.name, mc_version: ci.mc_version, loader: ci.loader,
                            loader_version: ci.loader_version, memory_mb: ci.memory_mb,
                            java_args: ci.java_args, live_updates: ci.live_updates, mods: ci.mods,
                            settings_profile_id: Some("default".into()),
                            created_at: storage::now(), last_played: 0,
                        });
                    }
                }
                self.state.settings_profile = manifest.settings_profile.clone();
                if let Some(first) = self.state.instances.first() {
                    sync::apply_settings(&first.id, &manifest.settings_profile);
                }
                self.save();
                self.toast("Cloud setup pulled", Level::Success);
            }
            Ok(None) => self.toast("Nothing in your cloud yet — push first", Level::Info),
            Err(e) => self.toast(e, Level::Error),
        }
    }

    fn create_share(&mut self, id: &str) {
        let Some(instance) = self.state.instances.iter().find(|i| i.id == id).cloned() else { return };
        self.busy(true, "Creating invite link...");
        let profile = sync::collect_settings(&instance.id);
        let preview = SharePreview {
            token: String::new(),
            owner_name: self.auth.as_ref().map(|a| a.username.clone()).unwrap_or_default(),
            instance_name: instance.name.clone(),
            mc_version: instance.mc_version.clone(),
            loader: instance.loader,
            loader_version: instance.loader_version.clone(),
            mod_count: instance.mods.len(),
            created_at: storage::now(),
            settings_profile_name: profile.name.clone(),
            keybind_count: profile.keybinds.lines().filter(|l| !l.is_empty()).count(),
            shader_pack: profile.shaders.clone(),
            resource_pack_count: profile.resource_packs.len(),
            mods: instance.mods.clone(),
            settings: profile,
        };
        let result = self.ensure_backend_auth().and_then(|token| sync::create_share(&self.client, &token, &preview));
        self.busy(false, "");
        match result {
            Ok(link) => {
                let _ = clipboard_set(&link);
                self.emit(Event::ShareLink(link.clone()));
                self.toast("Invite link created & copied", Level::Success);
            }
            Err(e) => self.toast(e, Level::Error),
        }
    }

    fn preview_share(&mut self, token: &str) {
        let token = token.rsplit('/').next().unwrap_or(token).trim();
        self.busy(true, "Loading invite...");
        let result = sync::get_share(&self.client, token);
        self.busy(false, "");
        match result {
            Ok(preview) => {
                self.last_share = Some(preview.clone());
                self.emit(Event::SharePreview(preview));
            }
            Err(e) => self.toast(e, Level::Error),
        }
    }

    fn clone_share(&mut self, preview: &SharePreview, copy_settings: bool) {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let _ = std::fs::create_dir_all(storage::instance_dir(&id).join("mods"));
        let instance = Instance {
            id: id.clone(),
            name: format!("{} (shared)", preview.instance_name),
            mc_version: preview.mc_version.clone(),
            loader: preview.loader,
            loader_version: preview.loader_version.clone(),
            memory_mb: self.state.config.default_memory_mb,
            java_args: "-XX:+UseG1GC".into(),
            live_updates: true,
            mods: preview.mods.clone(),
            settings_profile_id: if copy_settings { Some("default".into()) } else { None },
            created_at: storage::now(),
            last_played: 0,
        };
        self.state.instances.push(instance);
        if copy_settings {
            sync::apply_settings(&id, &preview.settings);
            self.state.settings_profile = preview.settings.clone();
        }
        self.save();
        self.toast("Shared instance cloned — mods will download on launch", Level::Success);
    }
}

fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "start", "", url]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    Ok(())
}

fn clipboard_set(text: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-Command",
            &format!("Set-Clipboard -Value '{}'", text.replace('\'', "''"))])
            .creation_flags(0x08000000);
        let _ = cmd.output();
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let mut child = std::process::Command::new("pbcopy")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        if let Some(stdin) = child.stdin.as_mut() {
            use std::io::Write;
            stdin.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        }
        let _ = child.wait();
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for (bin, args) in [("wl-copy", vec![]), ("xclip", vec!["-selection", "clipboard"])] {
            if let Ok(mut child) = std::process::Command::new(bin).args(&args).stdin(std::process::Stdio::piped()).spawn() {
                if let Some(stdin) = child.stdin.as_mut() {
                    use std::io::Write;
                    let _ = stdin.write_all(text.as_bytes());
                }
                let _ = child.wait();
                return Ok(());
            }
        }
        return Err("No clipboard tool found (install wl-copy or xclip)".into());
    }
    #[allow(unreachable_code)]
    Ok(())
}

fn open_folder(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("explorer");
        cmd.arg(path.to_string_lossy().to_string()).creation_flags(0x08000000);
        cmd.spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(path).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(path).spawn()?;
    }
    Ok(())
}

pub fn spawn_worker(tx: mpsc::Sender<Event>) -> mpsc::Sender<Cmd> {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    thread::spawn(move || {
        let mut worker = Worker::new(tx.clone());
        while let Ok(cmd) = cmd_rx.recv() {
            let tx_clone = tx.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.handle(cmd)));
            if result.is_err() {
                let _ = tx_clone.send(Event::Toast("An internal error occurred".into(), Level::Error));
            }
        }
    });
    cmd_tx
}

pub fn default_progress_path() -> PathBuf { storage::sub("cache") }
