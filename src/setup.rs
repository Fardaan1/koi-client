//! Koi Client installer.
//! Extracts the embedded platform payload into a private app folder, hides the
//! local sync server, and creates a visible Desktop / Start Menu launcher.
//!
//! Usage:
//!   koi-setup                         install + launch Koi Client
//!   koi-setup --no-launch             install without launching
//!   koi-setup --dir <path>             custom install directory
//!   koi-setup --uninstall [--dir ...]  remove Koi Client

use std::fs;
use std::io::Cursor;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const PAYLOAD: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/payload/koi-payload.zip"));

fn client_name() -> &'static str {
    if cfg!(windows) { "koi-client.exe" } else { "koi-client" }
}
fn server_name() -> &'static str {
    if cfg!(windows) { "koi-server.exe" } else { ".koi-server" }
}

fn default_install_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::var("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Local")).unwrap_or_else(|_| PathBuf::from(".")));
        base.join("KoiClient").join("app")
    }
    #[cfg(not(windows))]
    {
        let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
        home.join(".local").join("share").join("KoiClient").join("app")
    }
}

fn ps(script: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(0x08000000)
            .output()?;
        if !out.status.success() {
            eprintln!("PowerShell helper: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
    }
    #[cfg(not(windows))]
    {
        let _ = script;
    }
    Ok(())
}

fn q(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

fn safe_join(base: &Path, name: &str) -> Option<PathBuf> {
    let rel = Path::new(name);
    if rel.is_absolute() || rel.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
        return None;
    }
    Some(base.join(rel))
}

fn hide_file(path: &Path, hidden: u32) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
            INVALID_FILE_ATTRIBUTES,
        };
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attrs != INVALID_FILE_ATTRIBUTES {
            let want = (attrs & !(FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) | hidden;
            unsafe { SetFileAttributesW(wide.as_ptr(), want); }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, hidden);
    }
}

fn install(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create install dir: {e}"))?;

    // Extract embedded binaries.
    let mut archive = zip::ZipArchive::new(Cursor::new(PAYLOAD))
        .map_err(|e| format!("open embedded payload: {e}"))?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| format!("payload entry: {e}"))?;
        let Some(dest) = safe_join(dir, entry.name()) else { continue };
        if entry.is_dir() {
            fs::create_dir_all(&dest).map_err(|e| format!("create dir: {e}"))?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
        }
        let mut data = Vec::with_capacity(entry.size() as usize);
        std::io::Read::read_to_end(&mut entry, &mut data).map_err(|e| format!("read payload: {e}"))?;
        fs::write(&dest, &data).map_err(|e| format!("write {}: {e}", dest.display()))?;
    }

    // Hide the local sync service and keep the launcher visible & executable.
    #[cfg(windows)]
    {
        let srv = dir.join("koi-server.exe");
        if srv.exists() {
            use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};
            hide_file(&srv, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
        }
        // Keep a hidden copy of the installer for uninstall.
        if let Ok(exe) = std::env::current_exe() {
            let un = dir.join("koi-uninstall.exe");
            if fs::copy(&exe, &un).is_ok() {
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
                hide_file(&un, FILE_ATTRIBUTE_HIDDEN);
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let plain = dir.join("koi-server");
        let hidden = dir.join(".koi-server");
        if plain.exists() && !hidden.exists() {
            let _ = fs::rename(&plain, &hidden);
        }
        for name in [client_name(), ".koi-server", "koi-server"] {
            let p = dir.join(name);
            if p.exists() {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            let un = dir.join(".koi-uninstall");
            if fs::copy(&exe, &un).is_ok() {
                let _ = fs::set_permissions(&un, fs::Permissions::from_mode(0o755));
            }
        }
    }

    create_shortcuts(dir)?;
    register_uninstall(dir)?;
    Ok(())
}

fn shortcut_paths() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut paths = Vec::new();
        if let Ok(desktop) = std::env::var("USERPROFILE") {
            paths.push(PathBuf::from(desktop).join("Desktop").join("Koi Client.lnk"));
        }
        if let Ok(appdata) = std::env::var("APPDATA") {
            paths.push(PathBuf::from(appdata).join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Koi Client.lnk"));
        }
        paths
    }
    #[cfg(target_os = "linux")]
    {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
        vec![
            home.join(".local").join("bin").join("koi-client"),
            home.join(".local").join("share").join("applications").join("koi-client.desktop"),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
        vec![home.join("Applications").join("Koi Client.command")]
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    { Vec::new() }
}

fn create_shortcuts(dir: &Path) -> Result<(), String> {
    let exe = dir.join(client_name());
    #[cfg(windows)]
    {
        let mut script = String::from("$w = New-Object -ComObject WScript.Shell\n");
        for link in shortcut_paths() {
            if let Some(parent) = link.parent() { let _ = fs::create_dir_all(parent); }
            script.push_str(&format!(
                "$s = $w.CreateShortcut('{}')\n$s.TargetPath = '{}'\n$s.WorkingDirectory = '{}'\n$s.Description = 'Koi Client - Minecraft Launcher'\n$s.Save()\n",
                q(&link), q(&exe), q(dir)
            ));
        }
        ps(&script).map_err(|e| format!("shortcut creation: {e}"))?;
    }
    #[cfg(target_os = "linux")]
    {
        let wrapper = &shortcut_paths()[0];
        if let Some(parent) = wrapper.parent() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
        fs::write(wrapper, format!("#!/bin/sh\nexec '{}' \"$@\"\n", exe.display())).map_err(|e| e.to_string())?;
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(wrapper, fs::Permissions::from_mode(0o755));
        let desktop = &shortcut_paths()[1];
        if let Some(parent) = desktop.parent() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
        fs::write(desktop, format!(
            "[Desktop Entry]\nType=Application\nName=Koi Client\nComment=Minecraft Launcher\nExec='{}'\nTerminal=false\nCategories=Game;\n",
            exe.display()
        )).map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "macos")]
    {
        let launcher = &shortcut_paths()[0];
        if let Some(parent) = launcher.parent() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
        fs::write(launcher, format!("#!/bin/sh\ncd '{}'\nexec '{}' \"$@\"\n", dir.display(), exe.display())).map_err(|e| e.to_string())?;
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(launcher, fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

fn register_uninstall(dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let key = r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\KoiClient";
        let uninstaller = dir.join("koi-uninstall.exe");
        let cmd = format!("\"{}\" --uninstall --dir \"{}\"", uninstaller.display(), dir.display());
        let script = format!(
            "New-Item -Path '{key}' -Force | Out-Null\nNew-ItemProperty -Path '{key}' -Name DisplayName -Value 'Koi Client' -Force | Out-Null\nNew-ItemProperty -Path '{key}' -Name DisplayVersion -Value '1.0.0' -Force | Out-Null\nNew-ItemProperty -Path '{key}' -Name UninstallString -Value '{}' -Force | Out-Null\nNew-ItemProperty -Path '{key}' -Name InstallLocation -Value '{}' -Force | Out-Null\n",
            cmd.replace('\'', "''"), q(dir)
        );
        ps(&script).map_err(|e| format!("uninstall registry: {e}"))?;
    }
    #[cfg(not(windows))]
    { let _ = dir; }
    Ok(())
}

fn uninstall(dir: &Path) {
    for link in shortcut_paths() {
        let _ = fs::remove_file(&link);
    }
    #[cfg(windows)]
    {
        let _ = ps("Remove-Item -Path 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\KoiClient' -Recurse -Force -ErrorAction SilentlyContinue");
    }
    let _ = fs::remove_dir_all(dir);
    #[cfg(windows)]
    {
        // Windows cannot delete the currently running executable; clean up the
        // leftover hidden uninstall copy in a short-lived hidden helper.
        let clean = dir.display().to_string();
        let clean = clean.trim_end_matches(['\\', '/']);
        let mut c = Command::new("cmd");
        c.current_dir(std::env::temp_dir());
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000); // CREATE_NO_WINDOW
        c.raw_arg(format!(" /C ping -n 2 127.0.0.1 >nul & rmdir /S /Q \"{clean}\""));
        let _ = c.spawn();
    }
    println!("Koi Client uninstalled.");
}

fn launch(dir: &Path) -> std::io::Result<()> {
    let exe = dir.join(client_name());
    let mut cmd = Command::new(&exe);
    cmd.current_dir(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000008); // DETACHED_PROCESS
    }
    cmd.spawn().map(|_| ())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let uninstall_flag = args.iter().any(|a| a == "--uninstall");
    let no_launch = args.iter().any(|a| a == "--no-launch");
    let custom = args.windows(2)
        .find(|w| w[0] == "--dir")
        .map(|w| PathBuf::from(&w[1]));
    let dir = custom.unwrap_or_else(default_install_dir);

    if uninstall_flag {
        uninstall(&dir);
        return;
    }
    if let Err(e) = install(&dir) {
        eprintln!("Koi Client setup failed: {e}");
        std::process::exit(1);
    }
    println!("Koi Client installed to {}", dir.display());
    println!("Launcher shortcut created; local sync service hidden.");
    if !no_launch {
        let _ = launch(&dir);
    }
}
