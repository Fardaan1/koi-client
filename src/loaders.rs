use crate::mojang::{
    ensure_java, fetch_version_json, Arguments, FileDownload, Library,
    LibraryDownloads, ProgressCb, Progress, VersionJson, VersionManifest,
};
use crate::storage::{instance_dir, sub, AuthSession, Instance, Loader};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

const FABRIC_META: &str = "https://meta.fabricmc.net/v2/versions/loader";
const FORGE_MAVEN: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml";
const NEOFORGE_MAVEN: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml";

#[derive(Debug, Clone, Deserialize)]
struct FabricProfile {
    id: String,
    #[serde(rename = "inheritsFrom")]
    inherits_from: String,
    #[serde(rename = "mainClass")]
    main_class: String,
    #[serde(default)]
    libraries: Vec<MavenLibrary>,
    #[serde(default)]
    arguments: Option<Arguments>,
}
#[derive(Debug, Clone, Deserialize)]
struct MavenLibrary {
    name: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha1: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    downloads: Option<LibraryDownloads>,
}

#[derive(Debug, Clone, Deserialize)]
struct InstallerVersion {
    id: String,
    #[serde(rename = "inheritsFrom", default)]
    inherits_from: Option<String>,
    #[serde(rename = "mainClass", default)]
    main_class: Option<String>,
    #[serde(default)]
    libraries: Vec<Library>,
    #[serde(default)]
    arguments: Option<Arguments>,
}

pub fn loader_versions(client: &Client, loader: Loader, mc_version: &str) -> Vec<String> {
    match loader {
        Loader::Vanilla => vec![mc_version.to_string()],
        Loader::Fabric => {
            let url = format!("{FABRIC_META}/{mc_version}");
            let Ok(resp) = client.get(&url).send() else { return vec![] };
            let Ok(list) = resp.json::<Vec<serde_json::Value>>() else { return vec![] };
            let mut stable = Vec::new();
            let mut unstable = Vec::new();
            for item in list {
                let Some(ld) = item.get("loader") else { continue };
                let Some(v) = ld.get("version").and_then(|x| x.as_str()) else { continue };
                let is_stable = ld.get("stable").and_then(|x| x.as_bool()).unwrap_or(false);
                if is_stable { stable.push(v.to_string()); } else { unstable.push(v.to_string()); }
            }
            stable.extend(unstable);
            stable.truncate(40);
            stable
        }
        Loader::NeoForge => {
            let Ok(resp) = client.get(NEOFORGE_MAVEN).send() else { return vec![] };
            let Ok(text) = resp.text() else { return vec![] };
            let major = mc_version.split('.').next().unwrap_or("");
            let minor = mc_version.split('.').nth(1).unwrap_or("");
            // Modern NeoForge versioning: 26.4.x for MC 26.4.x, 21.1.x for MC 1.21.1
            let prefix = if major == "1" && minor == "21" {
                "21.1.".to_string()
            } else {
                format!("{major}.{minor}.")
            };
            let mut list: Vec<String> = text.lines()
                .filter_map(|l| l.trim().strip_prefix("<version>").and_then(|s| s.strip_suffix("</version>")))
                .filter(|v| v.starts_with(&prefix) && !v.contains("snapshot"))
                .map(|s| s.to_string())
                .collect();
            list.sort_by(|a, b| cmp_version(b, a));
            list.truncate(40);
            list
        }
        Loader::Forge => {
            let Ok(resp) = client.get(FORGE_MAVEN).send() else { return vec![] };
            let Ok(text) = resp.text() else { return vec![] };
            let mut list: Vec<String> = text.lines()
                .filter_map(|l| l.trim().strip_prefix("<version>").and_then(|s| s.strip_suffix("</version>")))
                .filter(|v| v.starts_with(&format!("{mc_version}-")))
                .map(|s| s.trim_start_matches(&format!("{mc_version}-")).to_string())
                .collect();
            list.sort_by(|a, b| cmp_version(b, a));
            list.truncate(40);
            list
        }
    }
}

fn cmp_version(a: &str, b: &str) -> std::cmp::Ordering {
    let pa: Vec<u64> = a.split(|c: char| !c.is_ascii_digit()).filter_map(|s| s.parse().ok()).collect();
    let pb: Vec<u64> = b.split(|c: char| !c.is_ascii_digit()).filter_map(|s| s.parse().ok()).collect();
    for (x, y) in pa.iter().zip(pb.iter()) {
        let o = y.cmp(x);
        if o != std::cmp::Ordering::Equal { return o; }
    }
    pa.len().cmp(&pb.len())
}

fn parse_maven_lib(lib: &MavenLibrary) -> Option<Library> {
    if let Some(dls) = &lib.downloads {
        return Some(Library {
            name: lib.name.clone(),
            downloads: Some(dls.clone()),
            rules: vec![],
            natives: None,
        });
    }
    let parts: Vec<&str> = lib.name.split(':').collect();
    if parts.len() < 3 { return None; }
    let (group, artifact, version, classifier) = (parts[0], parts[1], parts[2], parts.get(3).copied());
    let base = lib.url.as_deref().unwrap_or("https://libraries.minecraft.net/");
    let base = if base.ends_with('/') { base.to_string() } else { format!("{base}/") };
    let file = if let Some(c) = classifier {
        format!("{artifact}-{version}-{c}.jar")
    } else {
        format!("{artifact}-{version}.jar")
    };
    let url = format!("{base}{}/{}/{}/{file}", group.replace('.', "/"), artifact, version);
    let dl = FileDownload {
        sha1: lib.sha1.clone().unwrap_or_default(),
        size: lib.size.unwrap_or(0),
        url,
        path: None,
        local: None,
    };
    Some(Library {
        name: lib.name.clone(),
        downloads: Some(LibraryDownloads {
            artifact: Some(dl),
            classifiers: HashMap::new(),
        }),
        rules: vec![],
        natives: None,
    })
}

fn merge(base: &VersionJson, overlay: VersionJson, extra_lib_dir: Option<PathBuf>) -> VersionJson {
    let mut libs = base.libraries.clone();
    for lib in overlay.libraries {
        if let Some(existing) = libs.iter_mut().find(|l| l.name == lib.name) {
            *existing = lib;
        } else {
            libs.push(lib);
        }
    }
    let jvm = base.arguments.as_ref().map(|a| a.jvm.clone()).unwrap_or_default()
        .into_iter().chain(overlay.arguments.as_ref().map(|a| a.jvm.clone()).unwrap_or_default())
        .collect();
    let game = base.arguments.as_ref().map(|a| a.game.clone()).unwrap_or_default()
        .into_iter().chain(overlay.arguments.as_ref().map(|a| a.game.clone()).unwrap_or_default())
        .collect();
    VersionJson {
        id: overlay.id,
        main_class: if overlay.main_class.is_empty() { base.main_class.clone() } else { overlay.main_class },
        assets: base.assets.clone(),
        asset_index: base.asset_index.clone(),
        java_version: base.java_version.clone(),
        downloads: base.downloads.clone(),
        libraries: libs,
        minecraft_arguments: None,
        arguments: Some(Arguments { game, jvm }),
        logging: base.logging.clone(),
        library_dir: extra_lib_dir,
    }
}

pub fn resolve_version(
    client: &Client,
    manifest: &VersionManifest,
    instance: &Instance,
    auth: &AuthSession,
    progress: &Option<ProgressCb>,
) -> Result<VersionJson, String> {
    let entry = manifest.versions.iter()
        .find(|v| v.id == instance.mc_version)
        .ok_or_else(|| format!("Minecraft {} not found in Mojang manifest", instance.mc_version))?;
    let vanilla = fetch_version_json(client, &entry.url)?;
    let merged = match instance.loader {
        Loader::Vanilla => vanilla,
        Loader::Fabric => {
            if let Some(cb) = progress {
                cb.lock().unwrap()(Progress { label: "Resolving Fabric loader...".into(), done: 0, total: 1 });
            }
            let lv = instance.loader_version.clone().unwrap_or_else(|| {
                loader_versions(client, Loader::Fabric, &instance.mc_version).first().cloned().unwrap_or_default()
            });
            if lv.is_empty() { return Err("No Fabric loader available for this version".into()); }
            let url = format!("{FABRIC_META}/{}/{lv}/profile/json", instance.mc_version);
            let resp = client.get(&url).send().map_err(|e| format!("Fabric meta failed: {e}"))?
                .error_for_status().map_err(|e| format!("Fabric loader unavailable: {e}"))?;
            let profile: FabricProfile = resp.json().map_err(|e| format!("Bad Fabric profile: {e}"))?;
            let libs = profile.libraries.iter().filter_map(parse_maven_lib).collect();
            let overlay = VersionJson {
                id: profile.id,
                main_class: profile.main_class,
                assets: None, asset_index: None, java_version: None, downloads: None,
                libraries: libs, minecraft_arguments: None, arguments: profile.arguments, logging: None,
                library_dir: None,
            };
            merge(&vanilla, overlay, None)
        }
        Loader::NeoForge | Loader::Forge => {
            install_forge_style(client, &vanilla, instance, progress)?
        }
    };
    let _ = instance_dir(&instance.id);
    Ok(merged)
}

fn install_forge_style(
    client: &Client,
    vanilla: &VersionJson,
    instance: &Instance,
    progress: &Option<ProgressCb>,
) -> Result<VersionJson, String> {
    let (installer_url, version_hint) = match instance.loader {
        Loader::NeoForge => {
            let lv = instance.loader_version.clone().unwrap_or_else(|| {
                loader_versions(client, Loader::NeoForge, &instance.mc_version).first().cloned().unwrap_or_default()
            });
            if lv.is_empty() { return Err("No NeoForge version available for this Minecraft version".into()); }
            (format!("https://maven.neoforged.net/releases/net/neoforged/neoforge/{lv}/neoforge-{lv}-installer.jar"), lv)
        }
        _ => {
            let lv = instance.loader_version.clone().unwrap_or_else(|| {
                loader_versions(client, Loader::Forge, &instance.mc_version).first().cloned().unwrap_or_default()
            });
            if lv.is_empty() { return Err("No Forge version available for this Minecraft version".into()); }
            let full = format!("{}-{}", instance.mc_version, lv);
            (format!("https://maven.minecraftforge.net/net/minecraftforge/forge/{full}/forge-{full}-installer.jar"), full)
        }
    };

    if let Some(cb) = progress {
        cb.lock().unwrap()(Progress { label: format!("Downloading {} installer...", instance.loader.label()), done: 0, total: 1 });
    }
    let installer_dir = sub("cache/installers");
    let installer_path = installer_dir.join(format!("{}.jar", version_hint.replace(['/', '\\', ':'], "_")));
    if !installer_path.exists() {
        let resp = client.get(&installer_url).send().map_err(|e| format!("Loader download failed: {e}"))?
            .error_for_status().map_err(|e| format!("Loader unavailable: {e}"))?;
        let bytes = resp.bytes().map_err(|e| e.to_string())?;
        crate::storage::write_atomic(&installer_path, &bytes).map_err(|e| e.to_string())?;
    }

    // Read id + mainClass from installer's version.json
    let file = fs::File::open(&installer_path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("Bad installer jar: {e}"))?;
    let mut version_text = String::new();
    {
        use std::io::Read;
        let mut v = zip.by_name("version.json").map_err(|_| "Installer has no version.json")?;
        v.read_to_string(&mut version_text).map_err(|e| e.to_string())?;
    }
    let installer_version: InstallerVersion = serde_json::from_str(&version_text).map_err(|e| e.to_string())?;

    let root = sub("forge-root");
    let marker = root.join("versions").join(&installer_version.id).join(".installed");
    if !marker.exists() {
        if let Some(cb) = progress {
            cb.lock().unwrap()(Progress { label: format!("Installing {} (one-time)...", instance.loader.label()), done: 0, total: 1 });
        }
        let java = ensure_java(client, vanilla.java_version.as_ref()
            .map(|j| j.component.as_str()).unwrap_or("java-runtime-delta"), progress)?;
        let status = std::process::Command::new(&java)
            .arg("-Djava.awt.headless=true")
            .arg("-jar").arg(&installer_path)
            .arg("--installClient").arg(&root)
            .output()
            .map_err(|e| format!("Failed to run loader installer: {e}"))?;
        if !status.status.success() {
            let msg = String::from_utf8_lossy(&status.stderr);
            let out = String::from_utf8_lossy(&status.stdout);
            return Err(format!("{} installer failed: {}", instance.loader.label(),
                if msg.trim().is_empty() { out.trim() } else { msg.trim() }));
        }
        let _ = fs::create_dir_all(marker.parent().unwrap());
        let _ = fs::write(&marker, "ok");
    }

    // Read the generated version json from the shared loader root
    let gen_path = root.join("versions").join(&installer_version.id).join(format!("{}.json", installer_version.id));
    let libs_root = root.join("libraries");
    let mut overlay = if gen_path.exists() {
        let text = fs::read_to_string(&gen_path).map_err(|e| e.to_string())?;
        let v: InstallerVersion = serde_json::from_str(&text).map_err(|e| format!("Bad generated version json: {e}"))?;
        VersionJson {
            id: v.id,
            main_class: v.main_class.unwrap_or_default(),
            assets: None, asset_index: None, java_version: None, downloads: None,
            libraries: v.libraries, minecraft_arguments: None, arguments: v.arguments, logging: None,
            library_dir: Some(libs_root.clone()),
        }
    } else {
        VersionJson {
            id: installer_version.id,
            main_class: installer_version.main_class.unwrap_or_default(),
            assets: None, asset_index: None, java_version: None, downloads: None,
            libraries: installer_version.libraries, minecraft_arguments: None,
            arguments: installer_version.arguments, logging: None,
            library_dir: Some(libs_root.clone()),
        }
    };

    // Point all installer libraries at locally installed files, and skip missing optional ones
    let mut local_libs = Vec::new();
    for mut lib in overlay.libraries {
        if !crate::mojang::rules_allow_pub(&lib.rules) { continue; }
        let path = lib.downloads.as_ref()
            .and_then(|d| d.artifact.as_ref())
            .and_then(|a| a.path.clone());
        if let Some(path) = path {
            let full = libs_root.join(&path);
            if full.exists() {
                if let Some(dls) = lib.downloads.as_mut() {
                    if let Some(art) = dls.artifact.as_mut() {
                        art.local = Some(full.clone());
                        if art.sha1.is_empty() { art.size = fs::metadata(&full).map(|m| m.len()).unwrap_or(0); }
                    }
                }
                local_libs.push(lib);
            }
        } else if let Some(art) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
            if !art.url.is_empty() { local_libs.push(lib); }
        }
    }
    overlay.libraries = local_libs;
    Ok(merge(vanilla, overlay, Some(libs_root)))
}
