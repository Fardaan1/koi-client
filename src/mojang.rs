use crate::auth::client_id;
use crate::storage::{instance_dir, sha1_hex, sub, write_atomic, AuthSession, Instance};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

pub const VERSION_MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
pub const JAVA_RUNTIMES: &str =
    "https://piston-meta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

#[derive(Debug, Clone, Deserialize)]
pub struct VersionManifest {
    pub latest: Latest,
    pub versions: Vec<VersionEntry>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Latest {
    pub release: String,
    pub snapshot: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct VersionEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VersionJson {
    pub id: String,
    #[serde(rename = "mainClass")]
    pub main_class: String,
    #[serde(default)]
    pub assets: Option<String>,
    #[serde(rename = "assetIndex", default)]
    pub asset_index: Option<AssetIndexRef>,
    #[serde(rename = "javaVersion", default)]
    pub java_version: Option<JavaVersion>,
    #[serde(default)]
    pub downloads: Option<Downloads>,
    #[serde(default)]
    pub libraries: Vec<Library>,
    #[serde(rename = "minecraftArguments", default)]
    pub minecraft_arguments: Option<String>,
    #[serde(default)]
    pub arguments: Option<Arguments>,
    #[serde(default)]
    pub logging: Option<Logging>,
    #[serde(skip)]
    pub library_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssetIndexRef {
    pub id: String,
    pub sha1: String,
    pub url: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct JavaVersion {
    pub component: String,
    #[serde(rename = "majorVersion")]
    pub major_version: u32,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Downloads {
    pub client: Option<FileDownload>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct FileDownload {
    pub sha1: String,
    pub size: u64,
    pub url: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(skip)]
    pub local: Option<PathBuf>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Library {
    pub name: String,
    #[serde(default)]
    pub downloads: Option<LibraryDownloads>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub natives: Option<HashMap<String, String>>,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LibraryDownloads {
    pub artifact: Option<FileDownload>,
    #[serde(default)]
    pub classifiers: HashMap<String, FileDownload>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Rule {
    pub action: String,
    #[serde(default)]
    pub os: Option<OsRule>,
    #[serde(default)]
    pub features: Option<HashMap<String, bool>>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct OsRule {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Arguments {
    #[serde(default)]
    pub game: Vec<Arg>,
    #[serde(default)]
    pub jvm: Vec<Arg>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Arg {
    Str(String),
    Conditional { rules: Vec<Rule>, value: ArgValue },
}
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ArgValue {
    One(String),
    Many(Vec<String>),
}
#[derive(Debug, Clone, Deserialize)]
pub struct Logging {
    pub client: Option<LoggingClient>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct LoggingClient {
    pub argument: String,
    pub file: FileDownload,
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub label: String,
    pub done: u64,
    pub total: u64,
}

pub type ProgressCb = Arc<Mutex<dyn FnMut(Progress) + Send>>;

fn cached_object(file: &FileDownload, progress: &Option<ProgressCb>) -> Result<PathBuf, String> {
    if let Some(local) = &file.local {
        if local.exists() { return Ok(local.clone()); }
    }
    let dir = sub("cache/objects");
    let target = dir.join(&file.sha1);
    if target.exists() {
        if let Ok(m) = fs::metadata(&target) {
            if file.size == 0 || m.len() == file.size {
                return Ok(target);
            }
        }
    }
    static SHARED: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
    let client = SHARED.get_or_init(|| {
        Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .http1_only()
            .build()
            .expect("reqwest client")
    });
    let mut buf = Vec::with_capacity(file.size as usize);
    let mut last_err = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            thread::sleep(std::time::Duration::from_millis(250 * (1 << (attempt - 1))));
        }
        buf.clear();
        let mut resp = match client.get(&file.url).send() {
            Ok(r) => match r.error_for_status() {
                Ok(r) => r,
                Err(e) => { last_err = format!("Download {} failed: {e}", file.url); continue; }
            },
            Err(e) => {
                let mut chain = e.to_string();
                let mut cur: &dyn std::error::Error = &e;
                while let Some(s) = cur.source() { chain.push_str(&format!(" <- {s}")); cur = s; }
                last_err = format!("Download {} failed: {chain}", file.url);
                continue;
            }
        };
        let mut chunk = [0u8; 128 * 1024];
        let mut read_err = None;
        loop {
            match resp.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(cb) = progress {
                        let mut f = cb.lock().unwrap();
                        f(Progress { label: String::new(), done: buf.len() as u64, total: file.size });
                    }
                }
                Err(e) => { read_err = Some(format!("Download interrupted: {e}")); break; }
            }
        }
        if let Some(e) = read_err { last_err = e; continue; }
        if !file.sha1.is_empty() && sha1_hex(&buf) != file.sha1 {
            last_err = format!("Checksum failed for {}", file.url);
            continue;
        }
        break;
    }
    if !file.sha1.is_empty() && sha1_hex(&buf) != file.sha1 {
        return Err(last_err);
    }
    if buf.is_empty() && file.size > 0 {
        return Err(if last_err.is_empty() { format!("Empty download for {}", file.url) } else { last_err });
    }
    write_atomic(&target, &buf).map_err(|e| e.to_string())?;
    Ok(target)
}

fn link_or_copy(src: &Path, dst: &Path) -> Result<(), String> {
    if dst.exists() {
        return Ok(());
    }
    if let Some(p) = dst.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    {
        if std::fs::hard_link(src, dst).is_ok() {
            return Ok(());
        }
    }
    fs::copy(src, dst).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn fetch_version_manifest(client: &Client) -> Result<VersionManifest, String> {
    let resp = client
        .get(VERSION_MANIFEST)
        .send()
        .map_err(|e| format!("Could not reach Mojang: {e}"))?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    resp.json().map_err(|e| format!("Bad version manifest: {e}"))
}

pub fn fetch_version_json(client: &Client, url: &str) -> Result<VersionJson, String> {
    let resp = client
        .get(url)
        .send()
        .map_err(|e| format!("Version metadata failed: {e}"))?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    resp.json().map_err(|e| format!("Bad version JSON: {e}"))
}

pub fn os_name() -> &'static str {
    if cfg!(target_os = "windows") { "windows" }
    else if cfg!(target_os = "macos") { "osx" }
    else { "linux" }
}

pub fn os_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") { "x64" }
    else if cfg!(target_arch = "aarch64") { "arm64" }
    else if cfg!(target_arch = "x86") { "x86" }
    else { "x64" }
}

pub fn rules_allow_pub(rules: &[Rule]) -> bool { rules_allow(rules) }

fn rules_allow(rules: &[Rule]) -> bool {
    if rules.is_empty() { return true; }
    let mut allowed = false;
    for rule in rules {
        let mut ok = true;
        if let Some(os) = &rule.os {
            if let Some(name) = &os.name { if name != os_name() { ok = false; } }
            if let Some(arch) = &os.arch { if arch != os_arch() { ok = false; } }
        }
        if let Some(features) = &rule.features {
            // No optional launcher features are enabled (demo, custom resolution, etc.).
            if features.values().any(|&v| v) { ok = false; }
        }
        if ok {
            allowed = rule.action == "allow";
        }
    }
    allowed
}

fn arg_strings(args: &[Arg]) -> Vec<String> {
    let mut out = Vec::new();
    for arg in args {
        match arg {
            Arg::Str(s) => out.push(s.clone()),
            Arg::Conditional { rules, value } if rules_allow(rules) => match value {
                ArgValue::One(s) => out.push(s.clone()),
                ArgValue::Many(v) => out.extend(v.clone()),
            },
            _ => {}
        }
    }
    out
}

#[derive(Debug, Deserialize)]
struct RuntimeAll {
    #[serde(default, rename = "windows-x64", alias = "windows_x64")]
    windows_x64: HashMap<String, Vec<RuntimeEntry>>,
    #[serde(default, rename = "windows-arm64", alias = "windows_arm64")]
    windows_arm64: HashMap<String, Vec<RuntimeEntry>>,
    #[serde(default)]
    linux: HashMap<String, Vec<RuntimeEntry>>,
    #[serde(default, rename = "mac-os", alias = "mac_os")]
    mac_os: HashMap<String, Vec<RuntimeEntry>>,
    #[serde(default, rename = "mac-os-arm64", alias = "mac_os_arm64")]
    mac_os_arm64: HashMap<String, Vec<RuntimeEntry>>,
}
#[derive(Debug, Deserialize)]
struct RuntimeEntry {
    manifest: FileDownload,
    version: RuntimeMeta,
}
#[derive(Debug, Deserialize)]
struct RuntimeMeta {
    name: String,
}
#[derive(Debug, Deserialize)]
struct RuntimeManifest {
    files: HashMap<String, RuntimeFile>,
}
#[derive(Debug, Deserialize)]
struct RuntimeFile {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    downloads: Option<RuntimeFileDownloads>,
    #[serde(default)]
    executable: Option<bool>,
}
#[derive(Debug, Deserialize)]
struct RuntimeFileDownloads {
    #[serde(default)]
    lzma: Option<FileDownload>,
    #[serde(default)]
    raw: Option<FileDownload>,
}

pub fn ensure_java(
    client: &Client,
    component: &str,
    progress: &Option<ProgressCb>,
) -> Result<PathBuf, String> {
    let all: RuntimeAll = client
        .get(JAVA_RUNTIMES)
        .send()
        .map_err(|e| format!("Java runtime list failed: {e}"))?
        .json()
        .map_err(|e| format!("Bad Java runtime list: {e}"))?;
    let platform = match (os_name(), os_arch()) {
        ("windows", "arm64") => &all.windows_arm64,
        ("windows", _) => &all.windows_x64,
        ("linux", _) => &all.linux,
        ("osx", "arm64") => &all.mac_os_arm64,
        _ => &all.mac_os,
    };
    let entry = platform
        .get(component)
        .and_then(|v| v.first())
        .ok_or_else(|| format!("No Mojang Java runtime for {component} on this platform"))?;
    let dest = sub("cache/jre").join(component);
    let marker = dest.join(".installed");
    let java_exe = if cfg!(target_os = "windows") {
        dest.join("bin/javaw.exe")
    } else {
        dest.join("bin/java")
    };
    if marker.exists() && java_exe.exists() {
        return Ok(java_exe);
    }
    if let Some(cb) = progress {
        cb.lock().unwrap()(Progress { label: format!("Downloading Java {component}..."), done: 0, total: 1 });
    }
    let manifest: RuntimeManifest = client
        .get(&entry.manifest.url)
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| format!("Bad Java runtime manifest: {e}"))?;
    // Fetch all runtime files first, in parallel, then unpack them into the JRE dir.
    let mut pending: Vec<(String, FileDownload, bool)> = Vec::new();
    for (rel, file) in &manifest.files {
        if file.kind != "file" { continue; }
        let dl = file.downloads.as_ref().and_then(|d| d.raw.as_ref());
        let Some(dl) = dl else { continue };
        // Runtime manifest paths are relative to the runtime root (e.g. "bin/javaw.exe").
        if rel.starts_with('/') || rel.contains("..") { continue; }
        let out = dest.join(rel);
        if out.exists() { continue; }
        pending.push((rel.clone(), dl.clone(), file.executable.unwrap_or(false)));
    }
    download_parallel(&pending.iter().map(|(_, dl, _)| dl.clone()).collect::<Vec<_>>(), progress)?;
    for (rel, dl, executable) in &pending {
        let out = dest.join(rel);
        let bytes = fs::read(sub("cache/objects").join(&dl.sha1)).map_err(|e| e.to_string())?;
        write_atomic(&out, &bytes).map_err(|e| e.to_string())?;
        if *executable {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&out, fs::Permissions::from_mode(0o755));
            }
        }
    }
    if !java_exe.exists() {
        return Err(format!("Java runtime {component} downloaded without {}", java_exe.display()));
    }
    let _ = fs::write(marker, &entry.version.name);
    Ok(java_exe)
}

pub fn ensure_version_files(
    client: &Client,
    version: &VersionJson,
    instance: &Instance,
    progress: &Option<ProgressCb>,
) -> Result<(PathBuf, Vec<PathBuf>, PathBuf), String> {
    if let Some(cb) = progress {
        cb.lock().unwrap()(Progress { label: format!("Preparing Minecraft {}", version.id), done: 0, total: 1 });
    }
    let game_dir = instance_dir(&instance.id);
    let natives_dir = game_dir.join("natives");
    fs::create_dir_all(&natives_dir).map_err(|e| e.to_string())?;

    // Client jar
    let client_dl = version
        .downloads
        .as_ref()
        .and_then(|d| d.client.as_ref())
        .ok_or("Version has no client download")?;
    let jar_cache = cached_object(client_dl, progress)?;
    let client_jar = sub("versions").join(&version.id).join("client.jar");
    link_or_copy(&jar_cache, &client_jar)?;

    // Asset index + assets (parallel)
    let assets_id = version.asset_index.as_ref().map(|a| a.id.clone()).unwrap_or_default();
    let assets_root = sub("assets");
    if let Some(idx) = &version.asset_index {
        let idx_path = assets_root.join("indexes").join(format!("{}.json", idx.id));
        if !idx_path.exists() {
            let bytes = fs::read(cached_object(&FileDownload {
                sha1: idx.sha1.clone(),
                size: 0,
                url: idx.url.clone(),
                path: None,
                local: None,
            }, progress)?).map_err(|e| e.to_string())?;
            write_atomic(&idx_path, &bytes).map_err(|e| e.to_string())?;
        }
        #[derive(Deserialize)]
        struct AssetIndex { objects: HashMap<String, AssetObj> }
        #[derive(Deserialize)]
        struct AssetObj { hash: String, size: u64 }
        let idx_text = fs::read_to_string(&idx_path).map_err(|e| e.to_string())?;
        let parsed: AssetIndex = serde_json::from_str(&idx_text).map_err(|e| e.to_string())?;
        let files: Vec<FileDownload> = parsed.objects.values().map(|o| FileDownload {
            sha1: o.hash.clone(), size: o.size,
            url: format!("https://resources.download.minecraft.net/{}/{}", &o.hash[..2], o.hash),
            path: None, local: None,
        }).collect();
        download_parallel(&files, progress)?;
        for f in &files {
            if f.sha1.len() < 2 { continue; }
            let cached = sub("cache/objects").join(&f.sha1);
            let dst = assets_root.join("objects").join(&f.sha1[..2]).join(&f.sha1);
            if cached.exists() { link_or_copy(&cached, &dst)?; }
        }
    }

    // Libraries + natives (parallel)
    let mut lib_files: Vec<FileDownload> = Vec::new();
    let mut native_files: Vec<(String, FileDownload)> = Vec::new();
    let native_classifier_suffix = match (os_name(), os_arch()) {
        ("windows", "x64") => "natives-windows",
        ("windows", "arm64") => "natives-windows-arm64",
        ("windows", "x86") => "natives-windows-x86",
        ("linux", "x64") => "natives-linux",
        ("linux", "arm64") => "natives-linux-arm64",
        ("osx", "arm64") => "natives-macos-arm64",
        _ => "natives-macos",
    };
    for lib in &version.libraries {
        if !rules_allow(&lib.rules) { continue; }
        let Some(dls) = &lib.downloads else { continue };
        if let Some(art) = &dls.artifact {
            if art.local.is_none() && !art.url.is_empty() {
                lib_files.push(art.clone());
            }
        }
        if let Some(natives) = &lib.natives {
            if let Some(classifier_tpl) = natives.get(os_name()) {
                let classifier = classifier_tpl.replace("${arch}", if os_arch() == "x64" { "64" } else { "32" });
                let key = [classifier.as_str(), native_classifier_suffix]
                    .into_iter()
                    .find(|k| dls.classifiers.contains_key(*k))
                    .map(|k| k.to_string())
                    .unwrap_or_else(|| native_classifier_suffix.to_string());
                if let Some(dl) = dls.classifiers.get(&key) {
                    native_files.push((key, dl.clone()));
                }
            }
        }
    }
    download_parallel(&lib_files, progress)?;
    let mut classpath = Vec::new();
    for lib in &version.libraries {
        if let Some(art) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
            if let Some(local) = &art.local {
                if local.exists() {
                    classpath.push(local.clone());
                    continue;
                }
            }
        }
    }
    for dl in &lib_files {
        let cached = cached_object(dl, progress)?;
        let dst = sub("libraries").join(&dl.sha1).join("lib.jar");
        link_or_copy(&cached, &dst)?;
        classpath.push(dst);
    }
    download_parallel(&native_files.iter().map(|(_, d)| d.clone()).collect::<Vec<_>>(), progress)?;
    for (_, dl) in &native_files {
        let cached = cached_object(dl, progress)?;
        if let Ok(file) = fs::File::open(&cached) {
            if let Ok(mut archive) = zip::ZipArchive::new(file) {
                for i in 0..archive.len() {
                    if let Ok(mut entry) = archive.by_index(i) {
                        let name = entry.name().to_string();
                        if name.ends_with('/') || name.contains("META-INF") { continue; }
                        if name.ends_with(".dll") || name.ends_with(".so") || name.ends_with(".dylib") {
                            let file_name = Path::new(&name).file_name().unwrap_or_default();
                            let out = natives_dir.join(file_name);
                            if let Ok(mut w) = fs::File::create(&out) {
                                let _ = std::io::copy(&mut entry, &mut w);
                            }
                        }
                    }
                }
            }
        }
    }

    // Log4j config
    if let Some(logging) = &version.logging {
        if let Some(c) = &logging.client {
            let dst = assets_root.join("log_configs").join(
                Path::new(&c.file.url).file_name().unwrap_or_default()
            );
            if !dst.exists() {
                let bytes = fs::read(cached_object(&c.file, progress)?).map_err(|e| e.to_string())?;
                write_atomic(&dst, &bytes).map_err(|e| e.to_string())?;
            }
        }
    }

    classpath.push(client_jar.clone());
    // Instance mods (mods folder)
    let mods_dir = game_dir.join("mods");
    let _ = fs::create_dir_all(&mods_dir);
    if let Ok(entries) = fs::read_dir(&mods_dir) {
        let mut extras: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jar"))
            .collect();
        extras.sort();
        classpath.extend(extras);
    }

    Ok((client_jar, classpath, natives_dir))
}

fn download_parallel(files: &[FileDownload], progress: &Option<ProgressCb>) -> Result<(), String> {
    if let Ok(()) = download_parallel_inner(files, progress) {
        return Ok(());
    }
    // Some networks/AV tools abort concurrent TLS connections to the MC CDN.
    // Retry sequentially; files already downloaded are served from cache.
    let total = files.len();
    for (i, dl) in files.iter().enumerate() {
        cached_object(dl, &None)?;
        if let Some(cb) = progress {
            cb.lock().unwrap()(Progress {
                label: "Downloading assets & libraries".into(),
                done: (i + 1) as u64,
                total: total as u64,
            });
        }
    }
    Ok(())
}

fn download_parallel_inner(files: &[FileDownload], progress: &Option<ProgressCb>) -> Result<(), String> {
    let total = files.len();
    if total == 0 { return Ok(()); }
    let done = Arc::new(Mutex::new(0usize));
    let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    thread::scope(|s| {
        let mut handles = Vec::new();
        for f in files.chunks((total / 6).clamp(1, 12)) {
            let done = done.clone();
            let err = first_err.clone();
            handles.push(s.spawn(move || {
                for dl in f {
                    if err.lock().unwrap().is_some() { return; }
                    if let Err(e) = cached_object(dl, &None) {
                        let mut guard = err.lock().unwrap();
                        if guard.is_none() { *guard = Some(e); }
                        return;
                    }
                    let mut d = done.lock().unwrap();
                    *d += 1;
                    if let Some(cb) = progress {
                        cb.lock().unwrap()(Progress {
                            label: "Downloading assets & libraries".into(),
                            done: *d as u64,
                            total: total as u64,
                        });
                    }
                }
            }));
        }
        for h in handles { let _ = h.join(); }
    });
    if let Some(e) = first_err.lock().unwrap().take() {
        return Err(e);
    }
    Ok(())
}

fn substitute(s: &str, map: &HashMap<&str, String>) -> String {
    let mut out = s.to_string();
    for (k, v) in map {
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

pub fn launch(
    version: &VersionJson,
    instance: &Instance,
    auth: &AuthSession,
    java_override: Option<&str>,
    progress: &Option<ProgressCb>,
) -> Result<u32, String> {
    let (_, classpath, natives_dir) = ensure_version_files(&Client::new(), version, instance, progress)?;
    let jre = version.java_version.as_ref().map(|j| j.component.clone());
    let java = match java_override {
        Some(p) if !p.is_empty() && Path::new(p).exists() => PathBuf::from(p),
        _ => ensure_java(&Client::new(), jre.as_deref().unwrap_or("java-runtime-delta"), progress)?,
    };
    let game_dir = instance_dir(&instance.id);
    let assets_root = sub("assets");
    let cp_sep = if cfg!(target_os = "windows") { ";" } else { ":" };
    let cp = classpath.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>().join(cp_sep);
    let mut vars: HashMap<&str, String> = HashMap::from([
        ("auth_player_name", auth.username.clone()),
        ("auth_uuid", auth.uuid.clone()),
        ("auth_access_token", auth.mc_token.clone()),
        ("auth_xuid", auth.xuid.clone()),
        ("clientid", client_id()),
        ("user_type", if auth.offline { "legacy".to_string() } else { "msa".to_string() }),
        ("version_name", version.id.clone()),
        ("version_type", "KoiClient".to_string()),
        ("game_directory", game_dir.to_string_lossy().to_string()),
        ("assets_root", assets_root.to_string_lossy().to_string()),
        ("assets_index_name", version.asset_index.as_ref().map(|a| a.id.clone()).unwrap_or_default()),
        ("natives_directory", natives_dir.to_string_lossy().to_string()),
        ("launcher_name", "Koi Client".to_string()),
        ("launcher_version", env!("CARGO_PKG_VERSION").to_string()),
        ("classpath", cp),
        ("classpath_separator", cp_sep.to_string()),
        ("library_directory", version.library_dir.clone().unwrap_or_else(|| sub("libraries")).to_string_lossy().to_string()),
        ("game_assets", assets_root.to_string_lossy().to_string()),
        ("resolution_width", "1280".to_string()),
        ("resolution_height", "720".to_string()),
        ("quickPlayPath", String::new()),
        ("quickPlaySingleplayer", String::new()),
        ("quickPlayMultiplayer", String::new()),
        ("quickPlayRealms", String::new()),
        ("path", assets_root.join("log_configs/client-1.21.2.xml").to_string_lossy().to_string()),
    ]);
    if let Some(logging) = &version.logging {
        if let Some(c) = &logging.client {
            let p = assets_root.join("log_configs").join(
                Path::new(&c.file.url).file_name().unwrap_or_default()
            );
            vars.insert("path", p.to_string_lossy().to_string());
        }
    }

    // Modern versions resolve native libraries into subfolders under natives_directory.
    if let Some(args) = &version.arguments {
        for a in arg_strings(&args.jvm) {
            if let Some(rest) = a.strip_prefix("-Djava.library.path=${natives_directory}/") {
                let _ = fs::create_dir_all(natives_dir.join(rest.trim_end_matches('}')));
            } else if let Some(rest) = a.strip_prefix("-Dorg.lwjgl.system.SharedLibraryExtractPath=${natives_directory}/") {
                let _ = fs::create_dir_all(natives_dir.join(rest.trim_end_matches('}')));
            }
        }
    }

    let mut cmd = std::process::Command::new(&java);
    cmd.current_dir(&game_dir);
    cmd.arg(format!("-Xmx{}M", instance.memory_mb));
    for arg in instance.java_args.split_whitespace() {
        if !arg.is_empty() { cmd.arg(arg); }
    }
    if let Some(logging) = &version.logging {
        if let Some(c) = &logging.client {
            for arg in c.argument.split_whitespace() {
                cmd.arg(substitute(arg, &vars));
            }
        }
    }

    if let Some(args) = &version.arguments {
        for a in arg_strings(&args.jvm) {
            cmd.arg(substitute(&a, &vars));
        }
        cmd.arg(&version.main_class);
        for a in arg_strings(&args.game) {
            cmd.arg(substitute(&a, &vars));
        }
    } else if let Some(legacy) = &version.minecraft_arguments {
        cmd.arg("-Djava.library.path").arg(&natives_dir);
        cmd.arg("-cp").arg(vars.get("classpath").unwrap());
        cmd.arg(&version.main_class);
        for a in legacy.split_whitespace() {
            cmd.arg(substitute(a, &vars));
        }
    } else {
        return Err("Version JSON has no launch arguments".into());
    }

    let log_path = sub("logs").join("last-launch.log");
    let _ = fs::create_dir_all(log_path.parent().unwrap());
    let log = fs::File::create(&log_path).ok();
    if let Some(log) = &log {
        cmd.stdout(std::process::Stdio::from(log.try_clone().map_err(|e| e.to_string())?));
        cmd.stderr(std::process::Stdio::from(log.try_clone().map_err(|e| e.to_string())?));
    }

    let mut child = cmd.spawn().map_err(|e| format!("Failed to start Java ({}): {e}", java.display()))?;
    // Catch immediate crashes so the user sees the real reason instead of a silent close.
    let mut exited = None;
    for _ in 0..20 {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            exited = Some(status);
            break;
        }
        thread::sleep(std::time::Duration::from_millis(100));
    }
    if let Some(status) = exited {
        let text = fs::read_to_string(&log_path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = lines.iter().rev().take(6).rev().cloned().collect::<Vec<_>>().join(" | ");
        return Err(format!(
            "Minecraft exited immediately ({status}): {} (full log: {})",
            if tail.is_empty() { "no error output".to_string() } else { tail },
            log_path.display()
        ));
    }
    Ok(child.id())
}
