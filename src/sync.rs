use crate::storage::{instance_dir, ModEntry, ModSource, SettingsProfile};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudInstance {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: crate::storage::Loader,
    pub loader_version: Option<String>,
    pub memory_mb: u32,
    pub java_args: String,
    pub live_updates: bool,
    pub mods: Vec<ModEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudManifest {
    pub owner_uuid: String,
    pub updated_at: u64,
    pub instances: Vec<CloudInstance>,
    pub settings_profile: SettingsProfile,
    pub premium: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthReply {
    pub token: String,
    pub premium: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharePreview {
    pub token: String,
    pub owner_name: String,
    pub instance_name: String,
    pub mc_version: String,
    pub loader: crate::storage::Loader,
    pub loader_version: Option<String>,
    pub mod_count: usize,
    pub created_at: u64,
    pub settings_profile_name: String,
    pub keybind_count: usize,
    pub shader_pack: Option<String>,
    pub resource_pack_count: usize,
    pub mods: Vec<ModEntry>,
    pub settings: SettingsProfile,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModrinthFile {
    pub filename: String,
    pub url: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub hashes: ModrinthHashes,
    pub size: u64,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModrinthHashes {
    #[serde(default)]
    pub sha512: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct ModrinthVersion {
    pub id: String,
    pub project_id: String,
    #[serde(default)]
    pub version_number: String,
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub loaders: Vec<String>,
    #[serde(default)]
    pub files: Vec<ModrinthFile>,
}

fn backend() -> String {
    crate::storage::load_state().config.backend_url.trim_end_matches('/').to_string()
}

pub fn backend_auth(client: &Client, uuid: &str, mc_token: &str, username: &str) -> Result<AuthReply, String> {
    let url = format!("{}/api/auth", backend());
    let resp = client.post(&url)
        .json(&serde_json::json!({ "uuid": uuid, "mc_token": mc_token, "username": username }))
        .send().map_err(|e| format!("Sync server unreachable ({e}). Set a sync backend URL in Settings to enable cloud sync."))?;
    if !resp.status().is_success() {
        let body = resp.text().unwrap_or_default();
        return Err(format!("Sync auth rejected: {body}"));
    }
    resp.json().map_err(|e| format!("Bad sync auth response: {e}"))
}

pub fn push_manifest(client: &Client, backend_token: &str, manifest: &CloudManifest) -> Result<(), String> {
    let url = format!("{}/api/manifest", backend());
    let resp = client.put(&url).bearer_auth(backend_token).json(manifest)
        .send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Cloud sync failed ({}): {}", resp.status(), resp.text().unwrap_or_default()));
    }
    Ok(())
}

pub fn pull_manifest(client: &Client, backend_token: &str) -> Result<Option<CloudManifest>, String> {
    let url = format!("{}/api/manifest", backend());
    let resp = client.get(&url).bearer_auth(backend_token).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Cloud pull failed ({}): {}", resp.status(), resp.text().unwrap_or_default()));
    }
    resp.json().map_err(|e| e.to_string())
}

pub fn create_share(client: &Client, backend_token: &str, preview: &SharePreview) -> Result<String, String> {
    let url = format!("{}/api/shares", backend());
    let resp = client.post(&url).bearer_auth(backend_token).json(preview)
        .send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Share creation failed ({}): {}", resp.status(), resp.text().unwrap_or_default()));
    }
    #[derive(Deserialize)]
    struct R { link: String }
    let r: R = resp.json().map_err(|e| e.to_string())?;
    Ok(r.link)
}

pub fn get_share(client: &Client, token: &str) -> Result<SharePreview, String> {
    let url = format!("{}/api/shares/{}", backend(), token);
    let resp = client.get(&url).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Invite link not found ({})", resp.status()));
    }
    resp.json().map_err(|e| e.to_string())
}

pub struct ResolvedMod {
    pub filename: String,
    pub url: String,
    pub sha512: String,
    pub dest: PathBuf,
}

pub fn modrinth_latest(
    client: &Client,
    project_id: &str,
    mc_version: &str,
    loader: crate::storage::Loader,
) -> Result<ModrinthFile, String> {
    let loader_str = match loader {
        crate::storage::Loader::Vanilla => "vanilla",
        crate::storage::Loader::Fabric => "fabric",
        crate::storage::Loader::NeoForge => "neoforge",
        crate::storage::Loader::Forge => "forge",
    };
    let url = format!(
        "https://api.modrinth.com/v2/project/{project_id}/version?game_versions=%5B%22{mc_version}%22%5D&loaders=%5B%22{loader_str}%22%5D"
    );
    let resp = client.get(&url).header("User-Agent", "KoiClient/1.0")
        .send().map_err(|e| format!("Modrinth unreachable: {e}"))?
        .error_for_status().map_err(|e| format!("Modrinth lookup failed: {e}"))?;
    let versions: Vec<ModrinthVersion> = resp.json().map_err(|e| e.to_string())?;
    let v = versions.first().ok_or("No compatible Modrinth version found")?;
    v.files.iter().find(|f| f.primary).or_else(|| v.files.first())
        .cloned().ok_or_else(|| "Modrinth version has no files".to_string())
}

pub fn modrinth_identify(client: &Client, sha512: &str) -> Result<ModrinthVersion, String> {
    let resp = client.post("https://api.modrinth.com/v2/versions")
        .header("User-Agent", "KoiClient/1.0")
        .json(&serde_json::json!({ "hashes": [sha512], "algorithm": "sha512" }))
        .send().map_err(|e| e.to_string())?
        .error_for_status().map_err(|e| format!("Modrinth hash lookup failed: {e}"))?;
    let map: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    let v = map.get(sha512).ok_or("Mod not found on Modrinth")?;
    serde_json::from_value(v.clone()).map_err(|e| e.to_string())
}

pub fn resolve_mod(
    client: &Client,
    entry: &ModEntry,
    mc_version: &str,
    loader: crate::storage::Loader,
    live_updates: bool,
) -> Result<ResolvedMod, String> {
    if entry.source != ModSource::Modrinth {
        return Err(match entry.source {
            ModSource::CurseForge => "CurseForge requires an API key (set in Settings)".to_string(),
            _ => "Local mod file must be copied manually".to_string(),
        });
    }
    let file = if live_updates {
        modrinth_latest(client, &entry.project_id, mc_version, loader)?
    } else if !entry.file_id.is_empty() {
        let resp = client.get(format!("https://api.modrinth.com/v2/project/{}/version/{}",
            entry.project_id, entry.file_id))
            .header("User-Agent", "KoiClient/1.0")
            .send().map_err(|e| e.to_string())?
            .error_for_status().map_err(|e| format!("Modrinth pinned version unavailable: {e}"))?;
        let mv: ModrinthVersion = resp.json().map_err(|e| e.to_string())?;
        mv.files.iter().find(|f| f.primary).or_else(|| mv.files.first())
            .cloned().ok_or_else(|| "Modrinth version has no files".to_string())?
    } else if !entry.sha512.is_empty() {
        let mv = modrinth_identify(client, &entry.sha512)?;
        mv.files.iter().find(|f| f.hashes.sha512 == entry.sha512 || f.primary)
            .cloned().ok_or_else(|| "Modrinth version has no files".to_string())?
    } else {
        modrinth_latest(client, &entry.project_id, mc_version, loader)?
    };
    Ok(ResolvedMod {
        filename: file.filename.clone(),
        url: file.url.clone(),
        sha512: file.hashes.sha512.clone(),
        dest: mod_file_path(&file.hashes.sha512, &file.filename),
    })
}

pub fn mod_file_path(hash: &str, filename: &str) -> PathBuf {
    let key = if hash.len() >= 16 { hash.to_string() } else { crate::storage::sha512_hex(filename.as_bytes()) };
    crate::storage::sub("cache/mods").join(&key[..2]).join(filename)
}

pub fn download_mod(client: &Client, url: &str, expected_sha512: &str, dest: &PathBuf) -> Result<(), String> {
    if dest.exists() {
        if let Ok(bytes) = fs::read(dest) {
            if expected_sha512.is_empty() || crate::storage::sha512_hex(&bytes) == expected_sha512 {
                return Ok(());
            }
        }
    }
    let resp = client.get(url).header("User-Agent", "KoiClient/1.0")
        .send().map_err(|e| format!("Mod download failed: {e}"))?
        .error_for_status().map_err(|e| format!("Mod download failed: {e}"))?;
    let bytes = resp.bytes().map_err(|e| e.to_string())?;
    if !expected_sha512.is_empty() && crate::storage::sha512_hex(&bytes) != expected_sha512 {
        return Err(format!("Checksum mismatch for mod {}", dest.display()));
    }
    crate::storage::write_atomic(dest, &bytes).map_err(|e| e.to_string())
}

pub fn sync_mods_for_instance(
    client: &Client,
    instance: &crate::storage::Instance,
) -> Result<Vec<String>, String> {
    let mods_dir = instance_dir(&instance.id).join("mods");
    let _ = fs::create_dir_all(&mods_dir);
    let mut warnings = Vec::new();
    let mut desired_hashes: std::collections::HashSet<String> = std::collections::HashSet::new();
    for entry in &instance.mods {
        match resolve_mod(client, entry, &instance.mc_version, instance.loader, instance.live_updates) {
            Ok(resolved) => {
                match download_mod(client, &resolved.url, &resolved.sha512, &resolved.dest)
                    .and_then(|_| {
                        let target = mods_dir.join(&resolved.filename);
                        let current = fs::read(&target).ok()
                            .map(|b| crate::storage::sha512_hex(&b))
                            .unwrap_or_default();
                        if current != resolved.sha512 {
                            fs::copy(&resolved.dest, &target).map_err(|e| e.to_string())?;
                        }
                        desired_hashes.insert(resolved.sha512);
                        Ok(())
                    }) {
                    Ok(()) => {}
                    Err(e) => warnings.push(format!("{}: {e}", entry.name)),
                }
            }
            Err(e) => warnings.push(format!("{}: {e}", entry.name)),
        }
    }
    // Remove stale Koi-managed jars (e.g. after a live update changed filename)
    let cache_root = crate::storage::sub("cache/mods");
    let mut cached_hashes: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Ok(buckets) = fs::read_dir(&cache_root) {
        for b in buckets.flatten() {
            if let Ok(files) = fs::read_dir(b.path()) {
                for f in files.flatten() {
                    if let Ok(bytes) = fs::read(f.path()) {
                        cached_hashes.insert(crate::storage::sha512_hex(&bytes));
                    }
                }
            }
        }
    }
    if !cached_hashes.is_empty() {
        if let Ok(entries) = fs::read_dir(&mods_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("jar") { continue; }
                if let Ok(bytes) = fs::read(&p) {
                    let h = crate::storage::sha512_hex(&bytes);
                    if cached_hashes.contains(&h) && !desired_hashes.contains(&h) {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        }
    }
    Ok(warnings)
}

/// Collects only safe, shareable settings from an instance's options.txt.
pub fn collect_settings(instance_id: &str) -> SettingsProfile {
    let path = instance_dir(instance_id).join("options.txt");
    let mut keybinds = String::new();
    let mut resource_packs = Vec::new();
    let mut shaders = None;
    if let Ok(text) = fs::read_to_string(&path) {
        for line in text.lines() {
            if line.starts_with("key_") {
                keybinds.push_str(line);
                keybinds.push('\n');
            } else if let Some(rest) = line.strip_prefix("resourcePacks:") {
                // parse ["vanilla","pack:..."] without untrusted escapes
                for part in rest.trim().trim_start_matches('[').trim_end_matches(']').split(',') {
                    let p = part.trim().trim_matches('"');
                    if !p.is_empty() && !p.contains('/') && !p.contains('\\') && p.len() < 120 {
                        resource_packs.push(p.to_string());
                    }
                }
            } else if let Some(rest) = line.strip_prefix("shaderPack:") {
                let p = rest.trim().trim_matches('"');
                if !p.is_empty() && !p.contains('/') && !p.contains('\\') && p.len() < 120 {
                    shaders = Some(p.to_string());
                }
            }
        }
    }
    SettingsProfile {
        id: "default".into(),
        name: "Koi Profile".into(),
        keybinds,
        resource_packs,
        shaders,
        updated_at: crate::storage::now(),
    }
}

/// Applies sanitized settings to an instance's options.txt without clobbering other lines.
pub fn apply_settings(instance_id: &str, profile: &SettingsProfile) {
    let path = instance_dir(instance_id).join("options.txt");
    let mut lines: Vec<String> = fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with("key_") && !l.starts_with("resourcePacks:") && !l.starts_with("shaderPack:"))
        .map(|s| s.to_string())
        .collect();
    for k in profile.keybinds.lines().filter(|l| !l.is_empty()) {
        lines.push(k.to_string());
    }
    lines.push(format!("resourcePacks:[{}]", profile.resource_packs.iter()
        .map(|p| format!("\"{}\"", p)).collect::<Vec<_>>().join(",")));
    if let Some(s) = &profile.shaders {
        lines.push(format!("shaderPack:\"{s}\""));
    }
    let _ = crate::storage::write_atomic(&path, format!("{}\n", lines.join("\n")).as_bytes());
}

pub fn scan_local_mods(client: &Client, instance_id: &str, loader: crate::storage::Loader) -> Vec<ModEntry> {
    let mods_dir = instance_dir(instance_id).join("mods");
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(&mods_dir) else { return out };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("jar") { continue; }
        let filename = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        let Ok(bytes) = fs::read(&p) else { continue };
        let hash = crate::storage::sha512_hex(&bytes);
        let mut entry = ModEntry {
            name: filename.trim_end_matches(".jar").to_string(),
            source: ModSource::Local,
            project_id: String::new(),
            file_id: String::new(),
            sha512: hash.clone(),
            filename: filename.clone(),
        };
        if let Ok(v) = modrinth_identify(client, &hash) {
            if let Some(f) = v.files.iter().find(|f| f.hashes.sha512 == hash) {
                entry.name = f.filename.trim_end_matches(".jar").to_string();
                entry.filename = f.filename.clone();
            }
            entry.source = ModSource::Modrinth;
            entry.project_id = v.project_id;
            entry.file_id = v.id;
        }
        let _ = loader;
        out.push(entry);
    }
    out
}

pub fn register_protocol() -> Result<(), String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe = exe.to_string_lossy().to_string();
        let cmd = format!("\"{exe}\" \"%1\"");
        let keys = [
            ("HKCU\\Software\\Classes\\koiclient", "URL Protocol", ""),
            ("HKCU\\Software\\Classes\\koiclient\\shell\\open\\command", "", cmd.as_str()),
        ];
        for (key, name, value) in keys {
            let mut args = vec!["add".to_string(), key.to_string()];
            if !name.is_empty() {
                args.push("/v".into()); args.push(name.into());
            } else {
                args.push("/ve".into());
            }
            args.push("/t".into()); args.push("REG_SZ".into());
            args.push("/d".into()); args.push(value.to_string());
            args.push("/f".into());
            use std::os::windows::process::CommandExt;
            let status = std::process::Command::new("reg")
                .args(&args)
                .creation_flags(0x08000000) // CREATE_NO_WINDOW
                .output()
                .map_err(|e| e.to_string())?;
            if !status.status.success() {
                return Err("Could not register koiclient:// links".into());
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("koiclient:// link registration is currently automatic only on Windows.".into())
    }
}
