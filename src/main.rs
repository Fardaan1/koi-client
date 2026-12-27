mod auth;
mod discord;
mod loaders;
mod mojang;
mod storage;
mod sync;
mod ui;
mod worker;

use eframe::egui;
use std::sync::mpsc;
use worker::{Cmd, Event};

const ICON_PNG: &[u8] = include_bytes!("../assets/koi-logo.png");

fn main() -> eframe::Result {
    let share_arg = std::env::args().find(|a| a.starts_with("koiclient://share/"));
    let (ev_tx, ev_rx) = mpsc::channel::<Event>();
    let cmd_tx = worker::spawn_worker(ev_tx);
    cmd_tx.send(Cmd::Init).ok();
    if let Some(link) = share_arg {
        cmd_tx.send(Cmd::PreviewShare(link)).ok();
    }
    maybe_start_local_server();

    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).ok().map(std::sync::Arc::new);

    // Optional KOI_WINDOW_SIZE=WxH override for layout testing.
    let inner_size: [f32; 2] = std::env::var("KOI_WINDOW_SIZE").ok()
        .and_then(|s| {
            let mut parts = s.split('x');
            Some([parts.next()?.parse().ok()?, parts.next()?.parse().ok()?])
        })
        .unwrap_or([1280.0, 720.0]);

    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Koi Client")
            .with_inner_size(inner_size)
            .with_min_inner_size([900.0, 600.0])
            .with_icon(icon.expect("embedded Koi logo")),
        ..Default::default()
    };

    eframe::run_native(
        "Koi Client",
        opts,
        Box::new(move |cc| Ok(Box::new(ui::KoiApp::new(cc, cmd_tx.clone(), ev_rx)))),
    )
}

fn maybe_start_local_server() {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_millis(600))
        .build()
        .ok();
    if let Some(c) = client {
        if c.get("http://127.0.0.1:7610/api/health").send().is_ok() {
            return;
        }
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let server = exe.with_file_name(if cfg!(windows) { "koi-server.exe" } else { "koi-server" });
    if server.exists() {
        let mut cmd = std::process::Command::new(&server);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let _ = cmd.spawn();
    }
}
