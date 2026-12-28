use crate::discord;
use crate::mojang::{Progress, VersionEntry};
use crate::storage::{self, AppConfig, AppState, Instance, Loader};
use crate::sync::SharePreview;
use crate::worker::{Cmd, Event, Level};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Margin, Pos2, Rect, Sense, TextureHandle, Vec2,
};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};

const LOGO_PNG: &[u8] = include_bytes!("../assets/koi-logo.png");
const BG_PNG: &[u8] = include_bytes!("../assets/background.png");
const MINECRAFTIA_TTF: &[u8] = include_bytes!("../assets/Minecraftia-Regular.ttf");

/// Minecraftia has a cap height of ~0.625 em (~0.73 em average advance).
/// Scale requested UI sizes up so glyphs stay crisp and readable at 1280x720
/// and 1920x1080 while keeping the pixel-font look.
fn fz(size: f32) -> f32 {
    (size * 1.15).round().max(14.0)
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "minecraftia".to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(MINECRAFTIA_TTF)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        let list = fonts.families.entry(family).or_default();
        list.insert(0, "minecraftia".to_owned());
    }
    ctx.set_fonts(fonts);
}

trait LerpColor {
    fn lerp(self, other: Color32, t: f32) -> Color32;
}
impl LerpColor for Color32 {
    fn lerp(self, other: Color32, t: f32) -> Color32 {
        let t = t.clamp(0.0, 1.0);
        Color32::from_rgba_unmultiplied(
            (self.r() as f32 + (other.r() as f32 - self.r() as f32) * t) as u8,
            (self.g() as f32 + (other.g() as f32 - self.g() as f32) * t) as u8,
            (self.b() as f32 + (other.b() as f32 - self.b() as f32) * t) as u8,
            (self.a() as f32 + (other.a() as f32 - self.a() as f32) * t) as u8,
        )
    }
}

fn fit_font(p: &egui::Painter, text: &str, size: f32, max_w: f32) -> egui::FontId {
    let mut font = egui::FontId::proportional(size);
    let max_w = max_w.max(10.0);
    let w = p.layout_no_wrap(text.to_owned(), font.clone(), WHITE).size().x;
    if w > max_w && w > 0.0 {
        font.size = (size * max_w / w).max(7.0);
    }
    font
}

fn paint_fitted_center(p: &egui::Painter, rect: Rect, text: &str, size: f32, col: Color32) {
    let font = fit_font(p, text, size, rect.width() - 10.0);
    p.with_clip_rect(rect).text(rect.center(), Align2::CENTER_CENTER, text, font, col);
}

fn paint_fitted_left(p: &egui::Painter, pos: Pos2, max_w: f32, h: f32, text: &str, size: f32, col: Color32) {
    let font = fit_font(p, text, size, max_w);
    let clip = Rect::from_min_size(Pos2::new(pos.x, pos.y - h * 0.5), Vec2::new(max_w, h));
    p.with_clip_rect(clip).text(pos, Align2::LEFT_CENTER, text, font, col);
}

const BG: Color32 = Color32::from_rgb(34, 32, 44);
const PANEL: Color32 = Color32::from_rgb(58, 55, 74);
const PANEL_HI: Color32 = Color32::from_rgb(78, 74, 98);
const ORANGE: Color32 = Color32::from_rgb(255, 140, 56);
const ORANGE_SOFT: Color32 = Color32::from_rgb(255, 198, 138);
const WHITE: Color32 = Color32::from_rgb(255, 253, 250);
const MUTED: Color32 = Color32::from_rgb(232, 228, 242);
const LINE: Color32 = Color32::from_rgb(148, 141, 172);
const GREEN: Color32 = Color32::from_rgb(118, 232, 164);
const RED: Color32 = Color32::from_rgb(255, 112, 112);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Tab {
    Home,
    Instances,
    Cloud,
    Premium,
    Settings,
}
impl Tab {
    fn label(&self) -> &'static str {
        match self {
            Tab::Home => "Home",
            Tab::Instances => "Instances",
            Tab::Cloud => "Cloud Sync",
            Tab::Premium => "Premium",
            Tab::Settings => "Settings",
        }
    }
    fn all() -> [Tab; 5] {
        [Tab::Home, Tab::Instances, Tab::Cloud, Tab::Premium, Tab::Settings]
    }
}

#[derive(Debug, Clone)]
enum Modal {
    Create,
    InstanceSettings(Instance),
    ShareLink(String),
    SharePreview(SharePreview),
    SettingsPrompt(Instance),
    Rename(String, String),
}

pub struct KoiApp {
    ctx: egui::Context,
    tx: Sender<Cmd>,
    rx: Receiver<Event>,
    state: AppState,
    authed: bool,
    username: String,
    premium: bool,
    offline: bool,
    versions: Vec<VersionEntry>,
    latest: String,
    loader_versions: HashMap<Loader, Vec<String>>,
    tab: Tab,
    tab_t: f32,
    selected_id: Option<String>,
    search: String,
    loader_filter: Option<Loader>,
    busy: Option<String>,
    progress: Progress,
    device_code: Option<(String, String)>,
    auth_error: Option<String>,
    offline_name: String,
    toasts: Vec<(String, Level, f32)>,
    logo: Option<TextureHandle>,
    background: Option<TextureHandle>,
    avatar: Option<(String, TextureHandle)>,
    modal: Option<Modal>,
    create_name: String,
    create_mc: String,
    create_loader: Loader,
    create_lv: String,
    create_mem: u32,
    create_copy_settings: bool,
    share_input: String,
    clone_copy_settings: bool,
    settings_backend: String,
    settings_java: String,
    settings_mem: u32,
    card_hover: HashMap<String, f32>,
    nav_hover: HashMap<Tab, f32>,
    time: f32,
}

impl KoiApp {
    pub fn new(cc: &eframe::CreationContext<'_>, tx: Sender<Cmd>, rx: Receiver<Event>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = PANEL;
        visuals.window_fill = PANEL;
        visuals.extreme_bg_color = PANEL;
        visuals.text_edit_bg_color = Some(PANEL_HI);
        visuals.widgets.inactive.weak_bg_fill = PANEL;
        visuals.widgets.inactive.bg_fill = PANEL_HI;
        visuals.widgets.hovered.bg_fill = PANEL_HI.lerp(WHITE, 0.08);
        visuals.widgets.active.bg_fill = PANEL_HI.lerp(WHITE, 0.12);
        visuals.widgets.inactive.fg_stroke.color = WHITE;
        visuals.widgets.hovered.fg_stroke.color = WHITE;
        visuals.widgets.active.fg_stroke.color = WHITE;
        visuals.selection.bg_fill = ORANGE;
        cc.egui_ctx.set_visuals(visuals);
        install_fonts(&cc.egui_ctx);
        let logo = load_texture(&cc.egui_ctx, "koi-logo", LOGO_PNG, [160, 160]);
        let background = load_background(&cc.egui_ctx);
        let state = AppState::default();
        let selected_id = state.instances.first().map(|i| i.id.clone());
        let _ = tx.send(Cmd::Init);
        let _ = tx.send(Cmd::RegisterProtocol);
        Self {
            ctx: cc.egui_ctx.clone(),
            tx, rx, state: state.clone(), authed: false, username: String::new(), premium: false, offline: false,
            versions: Vec::new(), latest: "26.4.1".into(), loader_versions: HashMap::new(),
            tab: Tab::Home, tab_t: 1.0, selected_id,
            search: String::new(), loader_filter: None, busy: None, progress: Progress::default(),
            device_code: None, auth_error: None, offline_name: String::new(), toasts: Vec::new(), logo, background, avatar: None,
            modal: None, create_name: String::new(), create_mc: "26.4.1".into(),
            create_loader: Loader::Fabric, create_lv: String::new(),
            create_mem: 4096, create_copy_settings: true,
            share_input: String::new(), clone_copy_settings: true,
            settings_backend: state.config.backend_url.clone(),
            settings_java: state.config.java_path.clone().unwrap_or_default(),
            settings_mem: state.config.default_memory_mb,
            card_hover: HashMap::new(), nav_hover: HashMap::new(), time: 0.0,
        }
    }

    fn send(&self, cmd: Cmd) { let _ = self.tx.send(cmd); }

    fn toast(&mut self, msg: String, level: Level) {
        self.toasts.push((msg, level, self.time));
        if self.toasts.len() > 4 { self.toasts.remove(0); }
    }

    fn selected_instance(&self) -> Option<Instance> {
        self.selected_id
            .as_ref()
            .and_then(|id| self.state.instances.iter().find(|i| &i.id == id))
            .or_else(|| self.state.instances.first())
            .cloned()
    }

    fn sync_discord(&self, playing: bool) {
        let (details, state) = match self.selected_instance() {
            Some(i) => (
                if playing { "Playing Minecraft with Koi Client".to_string() }
                else { "Using Koi Client".to_string() },
                format!("{} - {} {}", i.name, i.loader.label(), i.mc_version),
            ),
            None => ("Using Koi Client".to_string(), "In the launcher".to_string()),
        };
        discord::update(details, state, playing);
    }

    fn select_instance(&mut self, id: &str) {
        if self.state.instances.iter().any(|i| i.id == id) {
            self.selected_id = Some(id.to_string());
            self.sync_discord(false);
        }
    }

    fn cycle_instance(&mut self, dir: i32) {
        if self.state.instances.len() < 2 { return; }
        let cur = self.state.instances.iter()
            .position(|i| self.selected_id.as_deref() == Some(i.id.as_str()))
            .unwrap_or(0) as i32;
        let n = self.state.instances.len() as i32;
        let next = (cur + dir).rem_euclid(n) as usize;
        self.selected_id = Some(self.state.instances[next].id.clone());
        self.sync_discord(false);
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::State(s) => {
                    self.settings_backend = s.config.backend_url.clone();
                    self.settings_java = s.config.java_path.clone().unwrap_or_default();
                    self.settings_mem = s.config.default_memory_mb;
                    if let Some(id) = &self.selected_id {
                        if !s.instances.iter().any(|i| &i.id == id) {
                            self.selected_id = s.instances.first().map(|i| i.id.clone());
                        }
                    } else {
                        self.selected_id = s.instances.first().map(|i| i.id.clone());
                    }
                    self.state = s;
                }
                Event::Toast(msg, level) => self.toast(msg, level),
                Event::Progress(p) => self.progress = p,
                Event::Busy(on, msg) => self.busy = if on { Some(msg) } else { None },
                Event::DeviceCode(code, url) => { self.device_code = Some((code, url)); self.auth_error = None; }
                Event::AuthError(msg) => self.auth_error = Some(msg),
                Event::AuthOk(name, premium, offline) => {
                    self.authed = true;
                    self.username = name;
                    self.premium = premium;
                    self.offline = offline;
                    self.device_code = None;
                    self.auth_error = None;
                    self.sync_discord(false);
                    if !offline {
                        self.send(Cmd::ReloadAuth(premium));
                    }
                }
                Event::AuthRequired => { self.authed = false; self.username.clear(); self.premium = false; self.offline = false; }
                Event::Avatar(uuid, bytes) => {
                    if let Some(tex) = load_texture(&self.ctx, &format!("koi-avatar-{uuid}"), &bytes, [64, 64]) {
                        self.avatar = Some((uuid, tex));
                    }
                }
                Event::Versions(list, latest) => {
                    self.versions = list;
                    self.latest = latest.clone();
                    if self.create_mc == "26.4.1" { self.create_mc = latest; }
                }
                Event::LoaderVersions(loader, list) => {
                    let lv = list.first().cloned().unwrap_or_default();
                    self.loader_versions.insert(loader, list);
                    if loader == self.create_loader { self.create_lv = lv; }
                }
                Event::ShareLink(link) => self.modal = Some(Modal::ShareLink(link)),
                Event::SharePreview(p) => self.modal = Some(Modal::SharePreview(p)),
                Event::ModsScanned(_, mods) => self.toast(format!("Found {} mod entries", mods.len()), Level::Success),
                Event::Launched(msg) => {
                    self.toast(msg, Level::Success);
                    self.sync_discord(true);
                }
            }
        }
    }

    fn set_tab(&mut self, tab: Tab) {
        if tab != self.tab {
            self.tab = tab;
            self.tab_t = 0.0;
        }
    }
}

fn load_texture(ctx: &egui::Context, name: &str, bytes: &[u8], dims: [u32; 2]) -> Option<TextureHandle> {
    let img = image::load_from_memory(bytes).ok()?;
    let scaled = img.resize_exact(dims[0], dims[1], image::imageops::FilterType::Lanczos3).to_rgba8();
    let (w, h) = scaled.dimensions();
    let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], scaled.as_raw());
    Some(ctx.load_texture(name, ci, egui::TextureOptions::LINEAR))
}

fn load_background(ctx: &egui::Context) -> Option<TextureHandle> {
    // A user-supplied %LOCALAPPDATA%\KoiClient\background.png overrides the
    // bundled placeholder; replace assets/background.png to change the default.
    if let Ok(bytes) = std::fs::read(storage::root().join("background.png")) {
        if let Ok(img) = image::load_from_memory(&bytes) {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
            return Some(ctx.load_texture("koi-bg", ci, egui::TextureOptions::LINEAR));
        }
    }
    let img = image::load_from_memory(BG_PNG).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
    Some(ctx.load_texture("koi-bg", ci, egui::TextureOptions::LINEAR))
}

fn approach(cur: f32, target: f32, step: f32) -> f32 {
    if cur < target { (cur + step).min(target) } else { (cur - step).max(target) }
}
fn ease_out_cubic(t: f32) -> f32 { 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3) }
fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() }
    else { format!("{}..", s.chars().take(max.saturating_sub(2)).collect::<String>()) }
}

fn last_played_label(ts: u64) -> String {
    if ts == 0 { return "Never played".to_string(); }
    let secs = storage::now().saturating_sub(ts);
    if secs < 60 { "Played just now".to_string() }
    else if secs < 3600 { format!("Played {}m ago", secs / 60) }
    else if secs < 86400 { format!("Played {}h ago", secs / 3600) }
    else { format!("Played {}d ago", secs / 86400) }
}

fn paint_background(ctx: &egui::Context, bg: Option<&TextureHandle>) {
    let painter = ctx.layer_painter(egui::LayerId::background());
    let rect = ctx.screen_rect();
    painter.rect_filled(rect, 0.0, BG);
    if let Some(tex) = bg {
        let (tw, th) = (tex.size()[0] as f32, tex.size()[1] as f32);
        let screen_aspect = rect.width() / rect.height().max(1.0);
        let tex_aspect = tw / th.max(1.0);
        // Cover-fit UV crop so the image always fills the window without stretching.
        let uv = if screen_aspect > tex_aspect {
            let v = (1.0 - tex_aspect / screen_aspect) * 0.5;
            Rect::from_min_max(Pos2::new(0.0, v), Pos2::new(1.0, 1.0 - v))
        } else {
            let u = (1.0 - screen_aspect / tex_aspect) * 0.5;
            Rect::from_min_max(Pos2::new(u, 0.0), Pos2::new(1.0 - u, 1.0))
        };
        painter.image(tex.id(), rect, uv, Color32::WHITE);
    }
    // Light top-to-bottom scrim so artwork stays visible and white text stays crisp.
    const BANDS: usize = 48;
    let band_h = rect.height() / BANDS as f32;
    for i in 0..BANDS {
        let t = i as f32 / (BANDS - 1) as f32;
        let alpha = (0.0 + t * 50.0) as u8;
        let row = Rect::from_min_size(
            Pos2::new(rect.left(), rect.top() + i as f32 * band_h),
            Vec2::new(rect.width(), band_h + 1.0),
        );
        painter.rect_filled(row, 0.0, Color32::from_rgba_unmultiplied(16, 15, 24, alpha));
    }
}

fn glass_frame(radius: f32) -> Frame {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(52, 49, 68, 232))
        .stroke((1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 95)))
        .corner_radius(radius)
        .inner_margin(Margin::symmetric(18, 16))
}

// Painted vector icons: no Unicode glyphs that can render as empty boxes.
fn nav_icon(p: &egui::Painter, tab: Tab, c: Pos2, col: Color32) {
    let s = (1.2, col);
    let fill = col;
    match tab {
        Tab::Home => {
            p.line_segment([Pos2::new(c.x - 9.0, c.y - 1.0), c + Vec2::new(0.0, -9.0)], s);
            p.line_segment([c + Vec2::new(0.0, -9.0), Pos2::new(c.x + 9.0, c.y - 1.0)], s);
            p.rect_stroke(
                Rect::from_min_max(Pos2::new(c.x - 6.5, c.y - 1.0), Pos2::new(c.x + 6.5, c.y + 8.0)),
                1.0, s, egui::StrokeKind::Inside,
            );
            p.rect_filled(Rect::from_min_max(Pos2::new(c.x - 1.8, c.y + 2.5), Pos2::new(c.x + 1.8, c.y + 8.0)), 0.0, fill);
        }
        Tab::Instances => {
            p.rect_stroke(Rect::from_min_max(Pos2::new(c.x - 8.0, c.y - 8.0), Pos2::new(c.x + 3.0, c.y + 3.0)), 1.5, s, egui::StrokeKind::Inside);
            p.rect_filled(Rect::from_min_max(Pos2::new(c.x - 2.0, c.y - 2.0), Pos2::new(c.x + 9.0, c.y + 9.0)), 1.5, fill);
        }
        Tab::Cloud => {
            p.circle_filled(Pos2::new(c.x - 4.0, c.y + 1.0), 5.0, fill);
            p.circle_filled(Pos2::new(c.x + 2.0, c.y - 2.0), 6.0, fill);
            p.circle_filled(Pos2::new(c.x + 6.5, c.y + 2.0), 4.0, fill);
            p.rect_filled(Rect::from_min_max(Pos2::new(c.x - 8.0, c.y + 1.0), Pos2::new(c.x + 9.0, c.y + 7.0)), 2.0, fill);
        }
        Tab::Premium => {
            p.line_segment([Pos2::new(c.x, c.y - 9.0), Pos2::new(c.x + 3.0, c.y - 3.0)], s);
            p.line_segment([Pos2::new(c.x + 3.0, c.y - 3.0), Pos2::new(c.x + 9.0, c.y)], s);
            p.line_segment([Pos2::new(c.x + 9.0, c.y), Pos2::new(c.x + 3.0, c.y + 3.0)], s);
            p.line_segment([Pos2::new(c.x + 3.0, c.y + 3.0), Pos2::new(c.x, c.y + 9.0)], s);
            p.line_segment([Pos2::new(c.x, c.y + 9.0), Pos2::new(c.x - 3.0, c.y + 3.0)], s);
            p.line_segment([Pos2::new(c.x - 3.0, c.y + 3.0), Pos2::new(c.x - 9.0, c.y)], s);
            p.line_segment([Pos2::new(c.x - 9.0, c.y), Pos2::new(c.x - 3.0, c.y - 3.0)], s);
            p.line_segment([Pos2::new(c.x - 3.0, c.y - 3.0), Pos2::new(c.x, c.y - 9.0)], s);
        }
        Tab::Settings => {
            p.circle_stroke(c, 4.0, s);
            p.circle_filled(c, 1.5, fill);
            for k in 0..8 {
                let a = k as f32 * std::f32::consts::FRAC_PI_4;
                let dir = Vec2::new(a.cos(), a.sin());
                p.line_segment([c + dir * 6.5, c + dir * 9.5], s);
            }
        }
    }
}

fn sliders_icon(p: &egui::Painter, c: Pos2, col: Color32) {
    for (dy, knob) in [(-5.0, -3.0), (0.0, 4.0), (5.0, -1.0)] {
        let y = c.y + dy;
        p.line_segment([Pos2::new(c.x - 9.0, y), Pos2::new(c.x + 9.0, y)], (1.4, col));
        p.circle_filled(Pos2::new(c.x + knob, y), 2.6, col);
    }
}

fn arrow_icon(p: &egui::Painter, c: Pos2, dir: f32, col: Color32) {
    let s = (2.0, col);
    p.line_segment([Pos2::new(c.x - 4.0 * dir, c.y - 6.0), Pos2::new(c.x + 3.0 * dir, c.y)], s);
    p.line_segment([Pos2::new(c.x + 3.0 * dir, c.y), Pos2::new(c.x - 4.0 * dir, c.y + 6.0)], s);
}

impl eframe::App for KoiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.time = ctx.input(|i| i.time as f32);
        let dt = ctx.input(|i| i.stable_dt.min(0.05));
        self.tab_t = (self.tab_t + dt * 4.0).min(1.0);
        for v in self.card_hover.values_mut() { *v = approach(*v, 0.0, dt * 7.0); }
        for v in self.nav_hover.values_mut() { *v = approach(*v, 0.0, dt * 8.0); }
        self.toasts.retain(|(_, _, t)| self.time - *t < 4.5);
        self.drain_events();
        ctx.request_repaint();

        paint_background(ctx, self.background.as_ref());
        // Signed out: show only a blank screen with the Microsoft sign-in card.
        // The main menu is never rendered until sign-in succeeds.
        if !self.authed || self.device_code.is_some() {
            egui::CentralPanel::default().frame(Frame::NONE).show(ctx, |_| {});
            self.draw_toasts(ctx);
            self.draw_busy(ctx);
            self.auth_overlay(ctx);
            return;
        }
        let full = ctx.screen_rect();
        let nav_h = 84.0;
        let content = Rect::from_min_max(full.min, Pos2::new(full.right(), full.bottom() - nav_h));
        let (_, slots) = nav_rects(full);

        egui::CentralPanel::default().frame(Frame::NONE).show(ctx, |ui| {
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(content), |ui| {
                ui.set_clip_rect(content);
                ui.vertical(|ui| {
                    self.topbar(ui);
                    let center = ui.available_rect_before_wrap();
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(center), |ui| {
                        ui.set_clip_rect(center);
                        let ease = ease_out_cubic(self.tab_t);
                        ui.add_space((1.0 - ease) * 10.0);
                        match self.tab {
                            Tab::Home => self.home_view(ui, center),
                            Tab::Instances => self.library_view(ui),
                            Tab::Cloud => self.cloud_view(ui),
                            Tab::Premium => self.premium_view(ui),
                            Tab::Settings => self.settings_view(ui),
                        }
                    });
                });
            });

            // Bottom navigation, painted on the same layer as the rest of the UI.
            self.paint_bottom_nav(ui, slots);
        });
        self.draw_modals(ctx);
        self.draw_toasts(ctx);
        self.draw_busy(ctx);
    }
}

fn nav_rects(full: Rect) -> (Rect, [Rect; 5]) {
    let nav_h = 84.0;
    let avail = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - nav_h), full.max);
    let bar_w = (avail.width() * 0.68).clamp(440.0, 700.0).min(avail.width() - 24.0);
    let bar_h = 64.0;
    let bar = Rect::from_center_size(
        Pos2::new(avail.center().x, avail.bottom() - bar_h * 0.5 - 8.0),
        Vec2::new(bar_w, bar_h),
    );
    let pad = 7.0;
    let slot = (bar.width() - pad * 2.0) / 5.0;
    let slots = std::array::from_fn(|i| {
        Rect::from_min_size(
            Pos2::new(bar.left() + pad + i as f32 * slot, bar.top() + 6.0),
            Vec2::new(slot, bar.height() - 12.0),
        )
    });
    (bar, slots)
}

impl KoiApp {
    fn topbar(&mut self, ui: &mut egui::Ui) {
        Frame::NONE.inner_margin(Margin { left: 26, right: 26, top: 16, bottom: 10 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(tex) = &self.logo {
                    ui.add(egui::Image::new((tex.id(), Vec2::splat(38.0))).corner_radius(9.0));
                }
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new("KOI CLIENT").size(fz(16.0)).strong().color(WHITE).extra_letter_spacing(1.2));
                    ui.label(egui::RichText::new("MINECRAFT LAUNCHER").size(fz(8.5)).strong().color(ORANGE_SOFT).extra_letter_spacing(1.8));
                });
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if self.authed {
                        if ghost_button(ui, "Sign out", Vec2::new(76.0, 30.0)).clicked() {
                            self.send(Cmd::SignOut);
                        }
                        ui.add_space(10.0);
                        self.avatar(ui);
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(short(&self.username, 18)).size(fz(12.5)).strong().color(WHITE));
                        if self.premium {
                            ui.add_space(8.0);
                            pill(ui, "PRO", ORANGE);
                        } else if self.offline {
                            ui.add_space(8.0);
                            pill(ui, "OFFLINE", MUTED);
                        }
                    } else if accent_button(ui, "Sign in", Vec2::new(104.0, 36.0)).clicked() {
                        self.send(Cmd::StartSignIn);
                    }
                });
            });
        });
    }

    fn avatar(&self, ui: &mut egui::Ui) {
        let size = 36.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        if let Some((_, tex)) = &self.avatar {
            ui.add(egui::Image::new((tex.id(), Vec2::splat(size))).corner_radius(9.0));
        } else {
            ui.painter().rect_filled(rect, 9.0, PANEL_HI);
            ui.painter().rect_stroke(rect, 9.0, (1.0, ORANGE), egui::StrokeKind::Inside);
            let initials: String = self.username.chars().take(2).collect::<String>().to_uppercase();
            paint_fitted_center(ui.painter(), rect, &initials, fz(12.0), ORANGE_SOFT);
        }
    }

    fn paint_bottom_nav(&mut self, ui: &mut egui::Ui, slots: [Rect; 5]) {
        let dt = ui.input(|i| i.stable_dt.min(0.05));
        let (bar, _) = nav_rects(ui.ctx().screen_rect());
        {
            let p = ui.painter();
            p.rect_filled(bar, 20.0, Color32::from_rgba_unmultiplied(50, 47, 64, 240));
            p.rect_stroke(bar, 20.0, (1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 95)), egui::StrokeKind::Inside);
        }
        for (tab, r) in Tab::all().iter().zip(slots) {
            let resp = ui.allocate_rect(r, Sense::click());
            let hover = self.nav_hover.entry(*tab).or_insert(0.0);
            *hover = approach(*hover, if resp.hovered() { 1.0 } else { 0.0 }, dt * 10.0);
            let hover = *hover;
            let selected = self.tab == *tab;
            let p = ui.painter();
            if selected {
                p.rect_filled(r, 14.0, WHITE);
            } else if hover > 0.01 {
                p.rect_filled(r, 14.0, Color32::from_rgba_unmultiplied(255, 255, 255, (22.0 * hover) as u8));
            }
            let col = if selected { Color32::from_rgb(20, 16, 14) }
                else { WHITE.lerp(ORANGE_SOFT, hover) };
            nav_icon(p, *tab, Pos2::new(r.center().x, r.top() + 16.0), col);
            let label_rect = Rect::from_min_size(Pos2::new(r.left() + 4.0, r.bottom() - 23.0),
                Vec2::new(r.width() - 8.0, 22.0));
            paint_fitted_center(p, label_rect, tab.label(), fz(10.5), col);
            if resp.clicked() { self.set_tab(*tab); }
        }
    }

    fn home_view(&mut self, ui: &mut egui::Ui, center: Rect) {
        let Some(inst) = self.selected_instance() else {
            self.empty_home(ui, center);
            return;
        };
        let avail = ui.available_size();
        let has_arrows = self.state.instances.len() > 1;
        let max_w = (avail.x - if has_arrows { 220.0 } else { 80.0 }).clamp(340.0, 900.0);
        let top_pad = ((avail.y - 340.0) * 0.30).clamp(12.0, 130.0);
        let title_size = if avail.x > 1500.0 { 52.0 } else if avail.x > 1100.0 { 44.0 } else { 36.0 };
        let play_w = (avail.x * 0.24).clamp(220.0, 360.0);

        ui.vertical_centered(|ui| {
            ui.set_max_width(max_w);
            ui.add_space(top_pad);
            ui.label(egui::RichText::new(&inst.name).size(fz(title_size)).strong().color(WHITE));
            ui.add_space(8.0);
            let mods_part = if inst.mods.is_empty() { String::new() }
                else { format!(" with {} {}", inst.mods.len(), if inst.mods.len() == 1 { "mod" } else { "mods" }) };
            ui.label(egui::RichText::new(format!("{} {}{}. {}", inst.loader.label(), inst.mc_version, mods_part, last_played_label(inst.last_played)))
                .size(fz(14.0)).color(MUTED));
            ui.add_space(26.0);

            // Big white pill Play button + round dark sliders button
            ui.horizontal(|ui| {
                ui.add_space(0.0);
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(play_w, 56.0), Sense::click());
                let hover = ui.ctx().animate_bool(resp.id, resp.hovered());
                ui.painter().rect_filled(rect, 28.0, WHITE.lerp(ORANGE_SOFT, hover * 0.22));
                paint_fitted_center(ui.painter(), rect, "Play", fz(19.0), Color32::from_rgb(20, 16, 14));
                if resp.clicked() {
                    self.send(Cmd::Launch(inst.id.clone()));
                }
                ui.add_space(12.0);
                let (srect, sresp) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::click());
                let shover = ui.ctx().animate_bool(sresp.id, sresp.hovered());
                ui.painter().rect_filled(srect, 28.0, Color32::from_rgba_unmultiplied(52, 49, 68, 230).lerp(PANEL_HI, shover));
                ui.painter().rect_stroke(srect, 28.0, (1.0, LINE.lerp(ORANGE_SOFT, shover)), egui::StrokeKind::Inside);
                sliders_icon(ui.painter(), srect.center(), WHITE.lerp(ORANGE_SOFT, shover));
                if sresp.clicked() {
                    self.modal = Some(Modal::InstanceSettings(inst.clone()));
                }
            });
            ui.add_space(34.0);
            self.thumbnail_row(ui, avail.x);
        });

        if has_arrows {
            // Round dark arrows at the left/right edges, vertically centered.
            let btn = 46.0;
            let cy = center.center().y;
            for (x, dir) in [(center.left() + 20.0, -1.0), (center.right() - 20.0 - btn, 1.0)] {
                let r = Rect::from_min_size(Pos2::new(x, cy - btn * 0.5), Vec2::splat(btn));
                let resp = ui.allocate_rect(r, Sense::click());
                let hover = ui.ctx().animate_bool(resp.id, resp.hovered());
                let p = ui.painter();
                p.circle_filled(r.center(), btn * 0.5, Color32::from_rgba_unmultiplied(40, 38, 52, 225).lerp(PANEL_HI, hover));
                p.circle_stroke(r.center(), btn * 0.5, (1.0, LINE.lerp(ORANGE_SOFT, hover)));
                arrow_icon(p, r.center(), dir, WHITE.lerp(ORANGE_SOFT, hover));
                if resp.clicked() { self.cycle_instance(dir as i32); }
            }
        }
    }

    fn empty_home(&mut self, ui: &mut egui::Ui, center: Rect) {
        let avail = ui.available_size();
        let top_pad = ((avail.y - 210.0) * 0.35).clamp(24.0, 150.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width((avail.x - 80.0).clamp(300.0, 720.0));
            ui.add_space(top_pad);
            ui.label(egui::RichText::new("Create your first instance")
                .size(fz(if avail.x > 1400.0 { 44.0 } else { 34.0 })).strong().color(WHITE));
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Vanilla, Fabric, NeoForge or Forge - 1.21.x up to the latest 26.4.1.")
                .size(fz(14.0)).color(MUTED));
            ui.add_space(28.0);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new((avail.x * 0.24).clamp(210.0, 320.0), 52.0), Sense::click());
            let hover = ui.ctx().animate_bool(resp.id, resp.hovered());
            ui.painter().rect_filled(rect, 26.0, WHITE.lerp(ORANGE_SOFT, hover * 0.25));
            paint_fitted_center(ui.painter(), rect, "+  Create Instance", fz(16.0), Color32::from_rgb(20, 16, 14));
            if resp.clicked() { self.open_create_modal(); }
        });
        let _ = center;
    }

    fn thumbnail_row(&mut self, ui: &mut egui::Ui, avail_w: f32) {
        let thumb = Vec2::new(116.0, 76.0);
        let gap = 12.0;
        let count = self.state.instances.len();
        let mut show = self.state.instances.clone();
        if show.len() > 8 { show.truncate(8); }
        let row_w = (show.len() + 1) as f32 * (thumb.x + gap);
        let draw = |ui: &mut egui::Ui, app: &mut KoiApp| {
            ui.horizontal(|ui| {
                for inst in &show {
                    let selected = app.selected_instance().map(|s| s.id == inst.id).unwrap_or(false);
                    let (r, resp) = ui.allocate_exact_size(thumb, Sense::click());
                    let hv = app.card_hover.entry(inst.id.clone()).or_insert(0.0);
                    *hv = approach(*hv, if resp.hovered() { 1.0 } else { 0.0 }, 0.12);
                    let p = ui.painter();
                    p.rect_filled(r, 12.0, Color32::from_rgba_unmultiplied(54, 51, 70, 232).lerp(PANEL_HI, *hv));
                    p.rect_stroke(r, 12.0,
                        if selected { (2.2, WHITE) } else { (1.0, LINE.lerp(ORANGE_SOFT, *hv * 0.6)) },
                        egui::StrokeKind::Inside);
                    p.rect_filled(Rect::from_min_size(r.min + Vec2::new(12.0, 10.0), Vec2::new(14.0, 3.0)), 1.5, ORANGE);
                    let inner_w = r.width() - 20.0;
                    paint_fitted_left(p, Pos2::new(r.left() + 10.0, r.top() + 26.0), inner_w, 18.0,
                        &short(&inst.name, 16), fz(11.5), WHITE);
                    paint_fitted_left(p, Pos2::new(r.left() + 10.0, r.top() + 45.0), inner_w, 16.0,
                        &format!("{} {}", inst.loader.label(), short(&inst.mc_version, 10)),
                        fz(9.5), ORANGE_SOFT);
                    paint_fitted_left(p, Pos2::new(r.left() + 10.0, r.bottom() - 12.0), inner_w, 16.0,
                        &format!("{} mods", inst.mods.len()), fz(9.0), MUTED);
                    if resp.clicked() { app.select_instance(&inst.id); }
                    if resp.double_clicked() { app.send(Cmd::Launch(inst.id.clone())); }
                    resp.context_menu(|ui| {
                        ui.style_mut().visuals.panel_fill = PANEL_SOLID();
                        app.instance_context_menu(ui, inst);
                    });
                }
                // Create tile
                let (r, resp) = ui.allocate_exact_size(thumb, Sense::click());
                let p = ui.painter();
                p.rect_filled(r, 12.0, Color32::from_rgba_unmultiplied(50, 47, 64, 215));
                p.rect_stroke(r, 12.0, (1.0, LINE), egui::StrokeKind::Inside);
                paint_fitted_center(p, r, "+ New", fz(12.0), MUTED);
                if resp.clicked() { app.open_create_modal(); }
            });
        };
        if row_w <= avail_w - 24.0 {
            ui.vertical_centered(|ui| draw(ui, self));
        } else {
            ui.vertical_centered(|ui| {
                egui::ScrollArea::horizontal().max_width((avail_w - 24.0).max(200.0)).show(ui, |ui| draw(ui, self));
            });
        }
        let _ = count;
    }

    fn instance_context_menu(&mut self, ui: &mut egui::Ui, inst: &Instance) {
        ui.style_mut().visuals.panel_fill = PANEL_SOLID();
        menu_header(ui, "KOI CONTEXT ACTIONS");
        let id = inst.id.clone();
        if menu_item(ui, "Sync instance to Cloud", "PRO", self.premium) {
            self.send(Cmd::SyncPush);
            ui.close_menu();
        }
        if menu_item(ui, "Create one-click Invite Link", "PRO", self.premium) {
            self.send(Cmd::CreateShare(id.clone()));
            ui.close_menu();
        }
        let live_label = if inst.live_updates { "Disable Live Mod Updates" } else { "Enable Live Mod Updates" };
        if menu_item(ui, live_label, "PRO", self.premium) {
            self.send(Cmd::SetLiveUpdates(id.clone(), !inst.live_updates));
            ui.close_menu();
        }
        if menu_item(ui, "Copy your saved settings?", "PRO", self.premium) {
            self.modal = Some(Modal::SettingsPrompt(inst.clone()));
            ui.close_menu();
        }
        ui.separator();
        if menu_item(ui, "Scan & match mods (Modrinth)", "", true) {
            self.send(Cmd::ScanMods(id.clone()));
            ui.close_menu();
        }
        if menu_item(ui, "Open instance folder", "", true) {
            self.send(Cmd::OpenFolder(id.clone()));
            ui.close_menu();
        }
        if menu_item(ui, "Rename instance", "", true) {
            self.modal = Some(Modal::Rename(id.clone(), inst.name.clone()));
            ui.close_menu();
        }
        ui.separator();
        if menu_item(ui, "Delete instance", "", true) {
            self.send(Cmd::DeleteInstance(id));
            ui.close_menu();
        }
        if !self.premium {
            ui.add_space(4.0);
            ui.label(egui::RichText::new("Premium required for cloud actions").size(fz(11.0)).color(ORANGE_SOFT));
            if ui.small_button("Explore Premium").clicked() {
                self.set_tab(Tab::Premium);
                ui.close_menu();
            }
        }
    }

    fn library_view(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.set_max_width(1040.0);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search instances...")
                        .desired_width(240.0));
                    ui.add_space(8.0);
                    for (label, fl) in [("All", None), ("Vanilla", Some(Loader::Vanilla)), ("Fabric", Some(Loader::Fabric)),
                        ("NeoForge", Some(Loader::NeoForge)), ("Forge", Some(Loader::Forge))] {
                        let active = self.loader_filter == fl;
                        let btn = egui::Button::new(egui::RichText::new(label).size(fz(11.5)).color(if active { BG } else { WHITE }))
                            .fill(if active { ORANGE } else { PANEL_HI })
                            .corner_radius(8.0);
                        if ui.add(btn).clicked() { self.loader_filter = fl; }
                        ui.add_space(4.0);
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if accent_button(ui, "+  New Instance", Vec2::new(140.0, 34.0)).clicked() {
                            self.open_create_modal();
                        }
                    });
                });
                ui.add_space(14.0);
                let list: Vec<Instance> = self.state.instances.iter()
                    .filter(|i| self.loader_filter.map_or(true, |l| i.loader == l))
                    .filter(|i| self.search.is_empty() || i.name.to_lowercase().contains(&self.search.to_lowercase()))
                    .cloned().collect();
                if list.is_empty() {
                    glass_frame(14.0).show(ui, |ui| {
                        ui.label(egui::RichText::new("No instances match your filters.").size(fz(13.0)).color(MUTED));
                    });
                }
                for inst in list {
                    self.instance_card(ui, &inst);
                    ui.add_space(10.0);
                }
                let resp = ui.allocate_response(Vec2::new(ui.available_width(), 60.0), Sense::click());
                resp.context_menu(|ui| {
                    menu_header(ui, "QUICK ACTIONS");
                    if menu_item(ui, "Create new instance", "", true) {
                        self.open_create_modal(); ui.close_menu();
                    }
                    if menu_item(ui, "Pull cloud setup", "PRO", self.premium) {
                        self.send(Cmd::SyncPull); ui.close_menu();
                    }
                    if menu_item(ui, "Paste an invite link...", "PRO", self.premium) {
                        self.set_tab(Tab::Cloud); ui.close_menu();
                    }
                });
            });
        });
    }

    fn instance_card(&mut self, ui: &mut egui::Ui, inst: &Instance) {
        let h = 80.0;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
        let hv = self.card_hover.entry(inst.id.clone()).or_insert(0.0);
        *hv = approach(*hv, if resp.hovered() { 1.0 } else { 0.0 }, 0.09);
        let p = ui.painter();
        p.rect_filled(rect, 14.0, Color32::from_rgba_unmultiplied(54, 51, 70, 232).lerp(PANEL_HI, *hv));
        p.rect_stroke(rect, 14.0, (1.0, LINE.lerp(ORANGE_SOFT, *hv * 0.7)), egui::StrokeKind::Inside);
        p.rect_filled(Rect::from_min_size(rect.min, Vec2::new(4.0, rect.height())), 2.0,
            if *hv > 0.05 { ORANGE } else { LINE });

        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(18.0, 10.0))), |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(&inst.name).size(fz(15.0)).strong().color(WHITE));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        pill(ui, inst.loader.label(), ORANGE);
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(&inst.mc_version).size(fz(11.5)).color(MUTED));
                        ui.add_space(10.0);
                        ui.label(egui::RichText::new(format!("{} mods", inst.mods.len())).size(fz(11.5)).color(MUTED));
                        if inst.live_updates {
                            ui.add_space(8.0);
                            pill(ui, "LIVE", GREEN);
                        }
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if accent_button(ui, "Play", Vec2::new(96.0, 34.0)).clicked() || resp.double_clicked() {
                        self.send(Cmd::Launch(inst.id.clone()));
                    }
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new(format!("{} MB", inst.memory_mb)).size(fz(11.0)).color(MUTED));
                });
            });
        });
        resp.context_menu(|ui| self.instance_context_menu(ui, inst));
    }

    fn cloud_view(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.set_max_width(1040.0);
                ui.add_space(12.0);
                glass_frame(16.0).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new("CLOUD SYNC").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                            ui.add_space(4.0);
                            ui.label(egui::RichText::new(if self.premium { "Your setup follows you everywhere" } else { "Activate Premium to sync across PCs" })
                                .size(fz(17.0)).strong().color(WHITE));
                            ui.add_space(5.0);
                            ui.label(egui::RichText::new("Lightweight manifests in the cloud - .jars pulled from Modrinth on demand")
                                .size(fz(11.5)).color(MUTED));
                        });
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ghost_button(ui, "Pull", Vec2::new(88.0, 36.0)).clicked() { self.send(Cmd::SyncPull); }
                            ui.add_space(8.0);
                            if accent_button(ui, "Push to Cloud", Vec2::new(142.0, 36.0)).clicked() { self.send(Cmd::SyncPush); }
                        });
                    });
                });
                ui.add_space(16.0);
                glass_frame(16.0).show(ui, |ui| {
                    ui.label(egui::RichText::new("JOIN A FRIEND'S SETUP").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let btn_w = 126.0;
                        ui.add(egui::TextEdit::singleline(&mut self.share_input)
                            .hint_text("Paste koiclient://share/<token> or token...")
                            .desired_width((ui.available_width() - btn_w - 10.0).max(140.0)));
                        if accent_button(ui, "Preview Invite", Vec2::new(btn_w, 34.0)).clicked() && !self.share_input.trim().is_empty() {
                            let s = self.share_input.clone();
                            self.send(Cmd::PreviewShare(s));
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Tip: right-click any instance to create a one-click Invite Link").size(fz(11.0)).color(MUTED));
                });
                ui.add_space(16.0);
                ui.label(egui::RichText::new("WHAT SYNCS").size(fz(10.5)).strong().color(ORANGE_SOFT).extra_letter_spacing(2.0));
                ui.add_space(8.0);
                for (title, desc) in [
                    ("Mod manifests", "Project ID + file ID + SHA-512 pinned snapshots, or opt-in live updates"),
                    ("Keybinds", "Sanitized key_ lines from options.txt"),
                    ("Shaders & Resource Packs", "Pack names and enabled lists - no sensitive data uploaded"),
                    ("Instance settings", "Loader, MC version, RAM, JVM flags"),
                ] {
                    glass_frame(12.0).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.painter().circle_filled(ui.cursor().min + Vec2::new(5.0, 11.0), 3.0, ORANGE);
                            ui.add_space(16.0);
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(title).size(fz(13.5)).strong().color(WHITE));
                                ui.label(egui::RichText::new(desc).size(fz(11.5)).color(MUTED));
                            });
                        });
                    });
                    ui.add_space(8.0);
                }
            });
        });
    }

    fn premium_view(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.set_max_width(1040.0);
                ui.add_space(12.0);
                glass_frame(18.0).show(ui, |ui| {
                    pill(ui, if self.premium { "PREMIUM ACTIVE" } else { "KOI PREMIUM" }, ORANGE);
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("One setup. Every PC. Instantly shareable.").size(fz(23.0)).strong().color(WHITE));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Right-click any instance to sync, create invite links, toggle live mod updates or copy saved settings.")
                        .size(fz(12.0)).color(MUTED));
                    ui.add_space(14.0);
                    if accent_button(ui, if self.premium { "Sync now" } else { "Activate / Sync" }, Vec2::new(150.0, 36.0)).clicked() {
                        self.send(Cmd::SyncPush);
                    }
                });
                ui.add_space(16.0);
                for (title, desc) in [
                    ("Cross-PC Cloud Sync", "Your instance manifests, keybinds, shaders and resource packs stay identical on every machine."),
                    ("One-Click Invite Links", "Share koiclient://share/<token>. Friends preview the exact mod list before cloning."),
                    ("Live Mod Updates", "Switch between pinned snapshots and automatic latest-compatible Modrinth updates."),
                    ("Online + Offline", "Use Microsoft sign-in for verified online play, or offline mode for local/singleplayer use."),
                ] {
                    glass_frame(14.0).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.painter().circle_filled(ui.cursor().min + Vec2::new(6.0, 12.0), 4.0, ORANGE);
                            ui.add_space(18.0);
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(title).size(fz(14.0)).strong().color(WHITE));
                                ui.label(egui::RichText::new(desc).size(fz(11.5)).color(MUTED));
                            });
                        });
                    });
                    ui.add_space(9.0);
                }
            });
        });
    }

    fn settings_view(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.set_max_width(760.0);
                ui.add_space(12.0);
                glass_frame(16.0).show(ui, |ui| {
                    ui.label(egui::RichText::new("GENERAL").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("Cloud sync backend URL").size(fz(12.0)).color(WHITE));
                    ui.add(egui::TextEdit::singleline(&mut self.settings_backend).desired_width(ui.available_width()));
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Custom Java path (blank = auto-download Mojang runtime)").size(fz(12.0)).color(WHITE));
                    ui.add(egui::TextEdit::singleline(&mut self.settings_java).desired_width(ui.available_width()));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Default memory").size(fz(12.0)).color(WHITE));
                        ui.add_space(12.0);
                        ui.add(egui::Slider::new(&mut self.settings_mem, 1024..=16384).step_by(512.0).suffix(" MB"));
                    });
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if accent_button(ui, "Save Settings", Vec2::new(140.0, 34.0)).clicked() {
                            let cfg = AppConfig {
                                backend_url: self.settings_backend.clone(),
                                curseforge_api_key: self.state.config.curseforge_api_key.clone(),
                                java_path: if self.settings_java.trim().is_empty() { None } else { Some(self.settings_java.trim().to_string()) },
                                default_memory_mb: self.settings_mem,
                                protocol_registered: true,
                            };
                            self.send(Cmd::SaveConfig(cfg));
                        }
                        ui.add_space(10.0);
                        if ghost_button(ui, "Register koiclient:// links", Vec2::new(190.0, 34.0)).clicked() {
                            self.send(Cmd::RegisterProtocol);
                        }
                    });
                });
                ui.add_space(16.0);
                glass_frame(16.0).show(ui, |ui| {
                    ui.label(egui::RichText::new("ABOUT").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(format!("Koi Client v{} - Pure Rust native launcher", env!("CARGO_PKG_VERSION")))
                        .size(fz(12.5)).strong().color(WHITE));
                    ui.label(egui::RichText::new("Microsoft sign-in or offline mode - Mods resolved via Modrinth API")
                        .size(fz(11.0)).color(MUTED));
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("Replace the background by putting background.png in %LOCALAPPDATA%\\KoiClient")
                        .size(fz(11.0)).color(MUTED));
                });
            });
        });
    }

    fn open_create_modal(&mut self) {
        self.create_name.clear();
        self.create_mc = self.latest.clone();
        self.create_loader = Loader::Fabric;
        self.create_lv.clear();
        self.create_mem = self.state.config.default_memory_mb;
        self.create_copy_settings = !self.state.settings_profile.keybinds.is_empty();
        let lv = self.loaders_for(self.create_loader);
        self.create_lv = lv.first().cloned().unwrap_or_default();
        if self.create_loader != Loader::Vanilla {
            self.send(Cmd::FetchLoaderVersions(self.create_loader, self.create_mc.clone()));
        }
        self.modal = Some(Modal::Create);
    }

    fn loaders_for(&self, loader: Loader) -> Vec<String> {
        self.loader_versions.get(&loader).cloned().unwrap_or_else(|| {
            if loader == Loader::Vanilla { vec![self.create_mc.clone()] } else { Vec::new() }
        })
    }

    fn draw_modals(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.modal.clone() else { return };
        match modal {
            Modal::Create => {
                let mut open = true;
                egui::Window::new("New Instance").open(&mut open)
                    .collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(glass_frame(18.0)).show(ctx, |ui| {
                        ui.set_width(430.0);
                        ui.label(egui::RichText::new("CREATE INSTANCE").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                        ui.add_space(10.0);
                        ui.label(egui::RichText::new("Name").size(fz(11.5)).color(MUTED));
                        ui.add(egui::TextEdit::singleline(&mut self.create_name).hint_text("My Fabric World"));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(200.0);
                                ui.label(egui::RichText::new("Minecraft version").size(fz(11.5)).color(MUTED));
                                egui::ComboBox::from_id_salt("mc_ver")
                                    .selected_text(&self.create_mc)
                                    .width(192.0)
                                    .show_ui(ui, |ui| {
                                        for v in &self.versions {
                                            if ui.selectable_label(&self.create_mc == &v.id, &v.id).clicked() {
                                                self.create_mc = v.id.clone();
                                                self.send(Cmd::FetchLoaderVersions(self.create_loader, self.create_mc.clone()));
                                                self.create_lv.clear();
                                            }
                                        }
                                    });
                            });
                            ui.vertical(|ui| {
                                ui.set_width(196.0);
                                ui.label(egui::RichText::new("Loader").size(fz(11.5)).color(MUTED));
                                ui.horizontal_wrapped(|ui| {
                                    for l in Loader::all() {
                                        let on = self.create_loader == l;
                                        if ui.add(egui::Button::new(egui::RichText::new(l.label()).size(fz(11.0))
                                            .color(if on { BG } else { WHITE }))
                                            .fill(if on { ORANGE } else { PANEL_HI })
                                            .corner_radius(8.0)).clicked() {
                                            self.create_loader = l;
                                            self.create_lv.clear();
                                            self.send(Cmd::FetchLoaderVersions(l, self.create_mc.clone()));
                                        }
                                    }
                                });
                            });
                        });
                        ui.add_space(8.0);
                        if self.create_loader != Loader::Vanilla {
                            let lv = self.loaders_for(self.create_loader);
                            ui.label(egui::RichText::new(format!("{} version", self.create_loader.label())).size(fz(11.5)).color(MUTED));
                            if lv.is_empty() {
                                ui.label(egui::RichText::new("Loading compatible versions...").size(fz(11.0)).color(ORANGE_SOFT));
                            } else {
                                egui::ComboBox::from_id_salt("loader_ver").selected_text(&self.create_lv).width(410.0)
                                    .show_ui(ui, |ui| {
                                        for v in &lv {
                                            if ui.selectable_label(&self.create_lv == v, v).clicked() { self.create_lv = v.clone(); }
                                        }
                                    });
                            }
                            ui.add_space(6.0);
                        }
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Memory").size(fz(11.5)).color(MUTED));
                            ui.add(egui::Slider::new(&mut self.create_mem, 1024..=16384).step_by(512.0).suffix(" MB"));
                        });
                        ui.add_space(8.0);
                        ui.checkbox(&mut self.create_copy_settings, "Copy your saved settings? (keybinds, shaders, resource packs)");
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            let name = if self.create_name.trim().is_empty() {
                                format!("{} {}", self.create_mc, self.create_loader.label())
                            } else { self.create_name.trim().to_string() };
                            if accent_button(ui, "Create Instance", Vec2::new(156.0, 38.0)).clicked() {
                                self.send(Cmd::CreateInstance {
                                    name, mc_version: self.create_mc.clone(), loader: self.create_loader,
                                    loader_version: if self.create_loader == Loader::Vanilla { None } else if self.create_lv.is_empty() { None } else { Some(self.create_lv.clone()) },
                                    memory_mb: self.create_mem, copy_settings: self.create_copy_settings,
                                });
                                self.modal = None;
                            }
                            ui.add_space(8.0);
                            if ghost_button(ui, "Cancel", Vec2::new(90.0, 38.0)).clicked() { self.modal = None; }
                        });
                    });
                if !open { self.modal = None; }
            }
            Modal::InstanceSettings(inst) => {
                let mut open = true;
                let mut mem = inst.memory_mb;
                let mut live = inst.live_updates;
                egui::Window::new(format!("Instance Settings - {}", short(&inst.name, 28))).open(&mut open)
                    .collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(glass_frame(18.0)).show(ctx, |ui| {
                        ui.set_width(420.0);
                        ui.label(egui::RichText::new("INSTANCE SETTINGS").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                        ui.add_space(10.0);
                        ui.label(egui::RichText::new(format!("{} {}  |  {} mods", inst.loader.label(), inst.mc_version, inst.mods.len()))
                            .size(fz(12.5)).color(MUTED));
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Memory").size(fz(12.0)).color(WHITE));
                            ui.add(egui::Slider::new(&mut mem, 1024..=16384).step_by(512.0).suffix(" MB"));
                        });
                        if mem != inst.memory_mb { self.send(Cmd::SetMemory(inst.id.clone(), mem)); }
                        ui.add_space(6.0);
                        if ui.checkbox(&mut live, "Live mod updates (opt-in)").changed() {
                            self.send(Cmd::SetLiveUpdates(inst.id.clone(), live));
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ghost_button(ui, "Open folder", Vec2::new(100.0, 34.0)).clicked() {
                                self.send(Cmd::OpenFolder(inst.id.clone()));
                            }
                            ui.add_space(6.0);
                            if ghost_button(ui, "Scan mods", Vec2::new(96.0, 34.0)).clicked() {
                                self.send(Cmd::ScanMods(inst.id.clone()));
                            }
                            ui.add_space(6.0);
                            if accent_button(ui, "Done", Vec2::new(80.0, 34.0)).clicked() { self.modal = None; }
                        });
                    });
                if !open { self.modal = None; }
            }
            Modal::ShareLink(link) => {
                let mut open = true;
                let mut link_copy = link.clone();
                egui::Window::new("Invite Link Ready").open(&mut open)
                    .collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(glass_frame(18.0)).show(ctx, |ui| {
                        ui.set_width(460.0);
                        ui.label(egui::RichText::new("ONE-CLICK INVITE").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                        ui.add_space(10.0);
                        ui.label(egui::RichText::new("Share this link with anyone:").size(fz(12.5)).color(WHITE));
                        ui.add_space(8.0);
                        ui.add(egui::TextEdit::multiline(&mut link_copy).desired_width(430.0).desired_rows(2).font(egui::TextStyle::Monospace));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ghost_button(ui, "Copy link", Vec2::new(100.0, 34.0)).clicked() {
                                ctx.output_mut(|o| o.copied_text = link.clone());
                            }
                            ui.add_space(8.0);
                            if accent_button(ui, "Done", Vec2::new(100.0, 34.0)).clicked() { self.modal = None; }
                        });
                    });
                if !open { self.modal = None; }
            }
            Modal::SharePreview(p) => {
                let mut open = true;
                egui::Window::new("Invite Preview").open(&mut open)
                    .collapsible(false).resizable(true).anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(glass_frame(18.0)).show(ctx, |ui| {
                        ui.set_width(460.0);
                        ui.label(egui::RichText::new("SHARED INSTANCE").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(&p.instance_name).size(fz(20.0)).strong().color(WHITE));
                        ui.label(egui::RichText::new(format!("Shared by {} - {} - {}", p.owner_name, p.mc_version, p.loader.label()))
                            .size(fz(11.5)).color(MUTED));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            pill(ui, &format!("{} mods", p.mod_count), ORANGE);
                            ui.add_space(6.0);
                            pill(ui, &format!("{} keybinds", p.keybind_count), MUTED);
                            if let Some(s) = &p.shader_pack { ui.add_space(6.0); pill(ui, &format!("Shader: {s}"), ORANGE_SOFT); }
                        });
                        ui.add_space(10.0);
                        ui.label(egui::RichText::new("Mods included").size(fz(12.0)).strong().color(WHITE));
                        egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                            for m in &p.mods {
                                ui.label(egui::RichText::new(format!("- {}", m.name)).size(fz(11.0)).color(MUTED));
                            }
                        });
                        ui.add_space(8.0);
                        ui.checkbox(&mut self.clone_copy_settings, "Copy your saved settings from this invite?");
                        ui.add_space(10.0);
                        if accent_button(ui, "Clone Instance", Vec2::new(150.0, 36.0)).clicked() {
                            let copy = self.clone_copy_settings;
                            self.send(Cmd::CloneShare(p.clone(), copy));
                            self.modal = None;
                            self.set_tab(Tab::Home);
                        }
                    });
                if !open { self.modal = None; }
            }
            Modal::SettingsPrompt(inst) => {
                let mut open = true;
                egui::Window::new("Copy your saved settings?").open(&mut open)
                    .collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(glass_frame(18.0)).show(ctx, |ui| {
                        ui.set_width(400.0);
                        ui.label(egui::RichText::new("SETTINGS PROFILE").size(fz(10.5)).strong().color(ORANGE).extra_letter_spacing(2.0));
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(format!("Apply your saved keybinds, shaders and resource packs to \"{}\"?", inst.name))
                            .size(fz(12.5)).color(WHITE));
                        ui.add_space(14.0);
                        if accent_button(ui, "Yes, copy settings", Vec2::new(160.0, 36.0)).clicked() {
                            self.send(Cmd::ApplySettings(inst.id.clone(), self.state.settings_profile.clone()));
                            self.modal = None;
                        }
                        ui.add_space(6.0);
                        if ghost_button(ui, "No, keep defaults", Vec2::new(150.0, 34.0)).clicked() { self.modal = None; }
                    });
                if !open { self.modal = None; }
            }
            Modal::Rename(id, mut name) => {
                let mut open = true;
                egui::Window::new("Rename Instance").open(&mut open)
                    .collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(glass_frame(18.0)).show(ctx, |ui| {
                        ui.set_width(340.0);
                        ui.add(egui::TextEdit::singleline(&mut name).desired_width(310.0));
                        ui.add_space(12.0);
                        if accent_button(ui, "Save", Vec2::new(100.0, 34.0)).clicked() && !name.trim().is_empty() {
                            self.send(Cmd::RenameInstance(id, name.trim().to_string()));
                            self.modal = None;
                        }
                    });
                if !open { self.modal = None; }
            }
        }
    }

    fn auth_overlay(&mut self, ctx: &egui::Context) {
        let screen = ctx.screen_rect();
        ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("koi_auth")))
            .rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(18, 17, 28, 105));
        egui::Window::new("Koi Client Sign In").title_bar(false)
            .collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(Frame::new()
                .fill(PANEL_HI)
                .stroke((2.0, Color32::from_rgba_unmultiplied(255, 166, 96, 210)))
                .corner_radius(22.0)
                .inner_margin(Margin::symmetric(32, 28)))
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.vertical_centered(|ui| {
                    if let Some(tex) = &self.logo {
                        ui.add(egui::Image::new((tex.id(), Vec2::splat(100.0))).corner_radius(18.0));
                    }
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new("KOI CLIENT").size(fz(26.0)).strong().color(WHITE));
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("Microsoft sign-in or offline mode")
                        .size(fz(12.0)).strong().color(ORANGE_SOFT));
                    ui.add_space(12.0);
                });
                if let Some(err) = self.auth_error.clone() {
                    let (r, _) = ui.allocate_exact_size(Vec2::new(356.0, 86.0), Sense::hover());
                    ui.painter().rect_filled(r, 10.0, Color32::from_rgba_unmultiplied(130, 38, 42, 238));
                    ui.painter().rect_stroke(r, 10.0, (1.0, RED), egui::StrokeKind::Inside);
                    ui.allocate_ui_at_rect(r.shrink(10.0), |ui| {
                        egui::ScrollArea::vertical().max_height(66.0).show(ui, |ui| {
                            ui.add(egui::Label::new(
                                egui::RichText::new(&err).size(fz(11.0)).color(Color32::from_rgb(255, 210, 210)),
                            ).wrap());
                        });
                    });
                    ui.add_space(10.0);
                }
                if let Some((code, url)) = self.device_code.clone() {
                    ui.vertical_centered(|ui| {
                        ui.label(egui::RichText::new("Enter this code in your browser:").size(fz(13.0)).color(WHITE));
                        ui.add_space(8.0);
                        let (r, _) = ui.allocate_exact_size(Vec2::new(230.0, 48.0), Sense::hover());
                        ui.painter().rect_filled(r, 10.0, PANEL_HI);
                        ui.painter().rect_stroke(r, 10.0, (1.5, ORANGE), egui::StrokeKind::Inside);
                        paint_fitted_center(ui.painter(), r, &code, fz(23.0), ORANGE_SOFT);
                        ui.add_space(12.0);
                        if accent_button(ui, "Open Microsoft Sign-In", Vec2::new(240.0, 40.0)).clicked() {
                            self.send(Cmd::OpenBrowser(url.clone()));
                        }
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new("Waiting for approval...").size(fz(12.0)).color(MUTED));
                        ui.add_space(6.0);
                        if ghost_button(ui, "Cancel / Try Again", Vec2::new(190.0, 30.0)).clicked() {
                            self.auth_error = None;
                            self.send(Cmd::CancelSignIn);
                        }
                    });
                } else {
                    ui.vertical_centered(|ui| {
                        ui.label(egui::RichText::new("Sign in with Microsoft for online mode and cloud features, or use offline mode.")
                            .size(fz(13.0)).color(MUTED));
                        ui.add_space(20.0);
                        if accent_button(ui, "Sign in with Microsoft", Vec2::new(250.0, 44.0)).clicked() {
                            self.auth_error = None;
                            self.send(Cmd::StartSignIn);
                        }
                        ui.add_space(16.0);
                        ui.separator();
                        ui.add_space(12.0);
                        ui.label(egui::RichText::new("Offline mode").size(fz(11.5)).strong().color(WHITE));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new("Play without Microsoft. Multiplayer servers with online-mode will not accept offline sessions.")
                            .size(fz(10.5)).color(MUTED));
                        ui.add_space(10.0);
                        ui.add(egui::TextEdit::singleline(&mut self.offline_name)
                            .hint_text("Username (3-16: A-Z, 0-9, _)")
                            .desired_width(250.0)
                            .char_limit(16));
                        ui.add_space(10.0);
                        if ghost_button(ui, "Continue Offline", Vec2::new(180.0, 36.0)).clicked() {
                            self.auth_error = None;
                            self.send(Cmd::StartOffline(self.offline_name.clone()));
                        }
                        ui.add_space(16.0);
                        ui.label(egui::RichText::new("Your session is stored encrypted on this PC.")
                            .size(fz(11.0)).color(MUTED));
                    });
                }
            });
    }

    fn draw_toasts(&mut self, ctx: &egui::Context) {
        let mut y = ctx.screen_rect().bottom() - 100.0;
        for (msg, level, born) in self.toasts.clone() {
            let age = self.time - born;
            let alpha = ((1.0 - (age - 3.4).clamp(0.0, 1.1) / 1.1) * 255.0) as u8;
            let col = match level { Level::Success => GREEN, Level::Warn => ORANGE_SOFT, Level::Error => RED, Level::Info => WHITE };
            let width = (short(&msg, 68).chars().count() as f32 * fz(12.0) + 54.0).clamp(230.0, 640.0);
            let rect = Rect::from_min_size(Pos2::new(ctx.screen_rect().right() - width - 20.0, y - 44.0), Vec2::new(width, 38.0));
            let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("koi_toast")));
            p.rect_filled(rect, 12.0, Color32::from_rgba_unmultiplied(58, 55, 74, alpha));
            p.rect_stroke(rect, 12.0, (1.0, col.gamma_multiply(alpha as f32 / 255.0)), egui::StrokeKind::Inside);
            p.rect_filled(Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height())), 2.0, col);
            paint_fitted_left(&p, Pos2::new(rect.left() + 14.0, rect.center().y),
                rect.width() - 26.0, rect.height(), &short(&msg, 68), fz(12.0), col);
            y -= 46.0;
        }
    }

    fn draw_busy(&mut self, ctx: &egui::Context) {
        let Some(msg) = self.busy.clone() else { return };
        let screen = ctx.screen_rect();
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("koi_busy")));
        p.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(18, 17, 28, 110));
        let r = Rect::from_center_size(screen.center(), Vec2::new(370.0, 98.0));
        p.rect_filled(r, 16.0, PANEL);
        p.rect_stroke(r, 16.0, (1.0, ORANGE.gamma_multiply(0.65)), egui::StrokeKind::Inside);
        paint_fitted_center(&p, Rect::from_min_size(Pos2::new(r.left() + 16.0, r.top() + 14.0),
            Vec2::new(r.width() - 32.0, 28.0)), &msg, fz(13.5), WHITE);
        let bar = Rect::from_min_size(Pos2::new(r.left() + 22.0, r.bottom() - 30.0), Vec2::new(r.width() - 44.0, 6.0));
        p.rect_filled(bar, 3.0, LINE);
        let frac = if self.progress.total > 0 {
            (self.progress.done as f32 / self.progress.total as f32).clamp(0.02, 1.0)
        } else {
            0.15 + 0.85 * ((self.time * 1.1).sin() * 0.5 + 0.5)
        };
        p.rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * frac, bar.height())), 3.0, ORANGE);
        if !self.progress.label.is_empty() {
            paint_fitted_center(&p, Rect::from_min_size(Pos2::new(r.left() + 12.0, r.bottom() - 22.0),
                Vec2::new(r.width() - 24.0, 20.0)), &self.progress.label, fz(10.0), MUTED);
        }
    }
}

fn PANEL_SOLID() -> Color32 { PANEL }

fn accent_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hover = ui.ctx().animate_bool(resp.id, resp.hovered());
    let col = WHITE.lerp(ORANGE_SOFT, hover * 0.28);
    let p = ui.painter();
    if hover > 0.02 {
        p.rect_filled(rect.expand(2.0), 13.0, Color32::from_rgba_premultiplied(255, 118, 40, (34.0 * hover) as u8));
    }
    p.rect_filled(rect, rect.height() * 0.5, col);
    paint_fitted_center(p, rect, label, fz(12.5), Color32::from_rgb(20, 16, 14));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn ghost_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hover = ui.ctx().animate_bool(resp.id, resp.hovered());
    let p = ui.painter();
    p.rect_filled(rect, 11.0, PANEL_HI.lerp(Color32::from_rgb(102, 96, 130), hover));
    p.rect_stroke(rect, 11.0, (1.0, LINE.lerp(ORANGE_SOFT, hover * 0.6)), egui::StrokeKind::Inside);
    paint_fitted_center(p, rect, label, fz(11.5), WHITE.lerp(ORANGE_SOFT, hover));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn pill(ui: &mut egui::Ui, text: &str, col: Color32) {
    let w = text.chars().count() as f32 * fz(10.0) + 20.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 22.0), Sense::hover());
    ui.painter().rect_filled(rect, 11.0, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 40));
    ui.painter().rect_stroke(rect, 11.0, (0.9, col.gamma_multiply(0.6)), egui::StrokeKind::Inside);
    paint_fitted_center(ui.painter(), rect, text, fz(10.0), col);
}

fn menu_header(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(fz(10.0)).strong().color(ORANGE).extra_letter_spacing(1.4));
    ui.add_space(4.0);
}

fn menu_item(ui: &mut egui::Ui, label: &str, tag: &str, enabled: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(268.0, 30.0), Sense::click());
    let hover = ui.ctx().animate_bool(resp.id, resp.hovered());
    let p = ui.painter();
    if hover > 0.01 {
        p.rect_filled(rect, 8.0, Color32::from_rgba_unmultiplied(255, 118, 40, (32.0 * hover) as u8));
    }
    let tc = if enabled { WHITE.lerp(ORANGE_SOFT, hover) } else { MUTED };
    p.circle_filled(Pos2::new(rect.left() + 12.0, rect.center().y), 2.5, if enabled { ORANGE } else { LINE });
    let tag_w = if tag.is_empty() { 0.0 } else {
        p.layout_no_wrap(tag.to_owned(), fit_font(p, tag, fz(9.0), 90.0), WHITE).size().x + 6.0
    };
    paint_fitted_left(p, Pos2::new(rect.left() + 24.0, rect.center().y),
        rect.width() - 32.0 - tag_w, rect.height(), label, fz(11.5), tc);
    if !tag.is_empty() {
        let tag_rect = Rect::from_min_size(
            Pos2::new(rect.right() - 6.0 - tag_w, rect.center().y - 11.0),
            Vec2::new(tag_w, 22.0));
        paint_fitted_center(p, tag_rect, tag, fz(9.0), if enabled { ORANGE_SOFT } else { MUTED });
    }
    resp.clicked() && enabled
}
