#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// This binary reuses modules written for the main app (types, theme, ...);
// their main-app-only items legitimately are unused here.
#![allow(dead_code)]

const _: () = assert!(include_bytes!("../../assets/picasso-viewer-48.rgba").len() == 48 * 48 * 4);

#[path = "../archive.rs"]
mod archive;
#[path = "../decoder.rs"]
mod decoder;
#[path = "../types.rs"]
mod types;
#[path = "../ui/icons.rs"]
pub mod icons;
#[path = "../ui/theme.rs"]
pub mod theme;
#[path = "../ui/viewer_core.rs"]
mod viewer_core;
#[path = "../win_clipboard.rs"]
mod win_clipboard;

// `viewer_core` is shared with the main app, where it lives under `ui`.
// Mirror that path here so its `crate::ui::{icons, theme}` references resolve.
mod ui {
    pub use crate::{icons, theme};
}

use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui::{
    self, Color32, CornerRadius, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2,
};
use icons::{draw_close, icon_button};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use theme::{setup_fonts_and_theme, ViewerZoomState};
use types::{hash_path, is_supported_image, natural_cmp, PhotoEntry};
use viewer_core::{
    apply_view_controls, draw_viewer_hud, paint_full_image, read_viewer_keys,
    render_viewer_context_menu, render_viewer_pill, viewer_geometry, ViewerImageManager,
    ViewerMenuAction, ViewerPillAction, ViewerPillOptions, ViewerTransform,
};
use win_clipboard::{
    copy_file_to_clipboard, copy_image_file_as_bitmap, move_to_recycle_bin,
};

#[cfg(windows)]
fn get_monitor_work_area_px(px: i32, py: i32) -> Option<(i32, i32, i32, i32)> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromRect(lprc: *const Rect, dw_flags: u32) -> isize;
        fn GetMonitorInfoW(h_monitor: isize, lpmi: *mut MonitorInfo) -> i32;
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    let probe = Rect {
        left: px,
        top: py,
        right: px + 1,
        bottom: py + 1,
    };
    unsafe {
        let hmon = MonitorFromRect(&probe, MONITOR_DEFAULTTONEAREST);
        if hmon == 0 {
            return None;
        }
        let mut mi = MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
            rc_monitor: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            rc_work: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            dw_flags: 0,
        };
        if GetMonitorInfoW(hmon, &mut mi) != 0
            && mi.rc_work.right > mi.rc_work.left
            && mi.rc_work.bottom > mi.rc_work.top
        {
            Some((
                mi.rc_work.left,
                mi.rc_work.top,
                mi.rc_work.right - mi.rc_work.left,
                mi.rc_work.bottom - mi.rc_work.top,
            ))
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn get_cursor_pos_px() -> (i32, i32) {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(lp_point: *mut Point) -> i32;
    }
    let mut pt = Point { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut pt);
    }
    (pt.x, pt.y)
}

#[cfg(windows)]
fn get_work_area_px() -> Option<(i32, i32, i32, i32)> {
    let (cx, cy) = get_cursor_pos_px();
    if let Some(r) = get_monitor_work_area_px(cx, cy) {
        return Some(r);
    }
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(
            ui_action: u32,
            ui_param: u32,
            pv_param: *mut Rect,
            f_win_ini: u32,
        ) -> i32;
    }
    const SPI_GETWORKAREA: u32 = 0x0030;
    let mut r = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r, 0) };
    if ok != 0 && r.right > r.left && r.bottom > r.top {
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    } else {
        None
    }
}

#[cfg(windows)]
fn get_work_area_logical() -> Option<(Pos2, Vec2)> {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDpiForSystem() -> u32;
    }
    let (x, y, w, h) = get_work_area_px()?;
    let dpi = unsafe { GetDpiForSystem() };
    let scale = if dpi >= 96 { (dpi as f32) / 96.0 } else { 1.0 };
    Some((
        Pos2::new((x as f32) / scale, (y as f32) / scale),
        Vec2::new((w as f32) / scale, (h as f32) / scale),
    ))
}

#[cfg(windows)]
fn capture_dimmed_work_area(dim_factor: f32) -> Option<(u32, u32, Vec<u8>)> {
    use core::ffi::c_void;
    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }
    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 3],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDC(hwnd: isize) -> isize;
        fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: isize) -> isize;
        fn CreateCompatibleBitmap(hdc: isize, cx: i32, cy: i32) -> isize;
        fn SelectObject(hdc: isize, h: isize) -> isize;
        fn BitBlt(hdc: isize, x: i32, y: i32, cx: i32, cy: i32, hdc_src: isize, x1: i32, y1: i32, rop: u32) -> i32;
        fn GetDIBits(hdc: isize, hbm: isize, start: u32, c_lines: u32, lpv_bits: *mut c_void, lpbmi: *mut BitmapInfo, usage: u32) -> i32;
        fn DeleteObject(ho: isize) -> i32;
        fn DeleteDC(hdc: isize) -> i32;
    }

    const SRCCOPY: u32 = 0x00CC0020;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;

    let (wx, wy, ww, wh) = get_work_area_px()?;
    if ww <= 0 || wh <= 0 {
        return None;
    }

    unsafe {
        let screen_dc = GetDC(0);
        if screen_dc == 0 {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, ww, wh);
        let old = SelectObject(mem_dc, bmp);
        BitBlt(mem_dc, 0, 0, ww, wh, screen_dc, wx, wy, SRCCOPY);
        SelectObject(mem_dc, old);

        let mut bmi = BitmapInfo {
            bmi_header: BitmapInfoHeader {
                bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                bi_width: ww,
                bi_height: -wh, // top-down
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: 0,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            bmi_colors: [0; 3],
        };

        let mut pixels = vec![0u8; (ww as usize) * (wh as usize) * 4];
        let lines = GetDIBits(
            mem_dc,
            bmp,
            0,
            wh as u32,
            pixels.as_mut_ptr() as *mut c_void,
            &mut bmi,
            DIB_RGB_COLORS,
        );

        DeleteObject(bmp);
        DeleteDC(mem_dc);
        ReleaseDC(0, screen_dc);

        if lines == 0 {
            return None;
        }

        // Convert BGRA -> RGBA and dim colors in-place
        let scale = (dim_factor.clamp(0.05, 1.0) * 256.0) as u32;
        for px in pixels.chunks_exact_mut(4) {
            let b = px[0] as u32;
            let g = px[1] as u32;
            let r = px[2] as u32;
            px[0] = ((r * scale) >> 8) as u8;
            px[1] = ((g * scale) >> 8) as u8;
            px[2] = ((b * scale) >> 8) as u8;
            px[3] = 255;
        }

        Some((ww as u32, wh as u32, pixels))
    }
}

fn main() -> eframe::Result<()> {
    let target_file = std::env::args_os().nth(1).map(PathBuf::from).or_else(|| {
        rfd::FileDialog::new()
            .set_title("Открыть изображение или архив")
            .add_filter(
                "Изображения и архивы",
                &[
                    "jpg",
                    "jpeg",
                    "png",
                    "webp",
                    "gif",
                    "bmp",
                    "tif",
                    "tiff",
                    "heic",
                    "heif",
                    "avif",
                    "zip",
                    "cbz",
                ],
            )
            .pick_file()
    });

    let Some(initial_path) = target_file else {
        return Ok(());
    };

    // Capture dimmed desktop snapshot BEFORE creating the window
    #[cfg(windows)]
    let bg_capture = capture_dimmed_work_area(0.32);
    #[cfg(not(windows))]
    let bg_capture: Option<(u32, u32, Vec<u8>)> = None;

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Picasso Viewer")
        .with_decorations(false)
        .with_icon(std::sync::Arc::new(egui::IconData {
            rgba: include_bytes!("../../assets/picasso-viewer-48.rgba").to_vec(),
            width: 48,
            height: 48,
        }));

    #[cfg(windows)]
    if let Some((pos, size)) = get_work_area_logical() {
        viewport = viewport.with_position(pos).with_inner_size(size);
    }

    let mut options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    options.wgpu_options.surface = eframe::SurfaceConfig::LOW_LATENCY;

    eframe::run_native(
        "Picasso Viewer",
        options,
        Box::new(move |cc| {
            setup_fonts_and_theme(&cc.egui_ctx);
            let bg_tex = bg_capture.map(|(w, h, rgba)| {
                let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                cc.egui_ctx
                    .load_texture("desktop_bg", img, TextureOptions::NEAREST)
            });
            Ok(Box::new(StandaloneViewerApp::new(initial_path, bg_tex)))
        }),
    )
}

fn scan_dir_images(dir: &Path) -> Vec<PhotoEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !is_supported_image(&path) {
            continue;
        }
        let Ok(m) = entry.metadata() else { continue };
        if !m.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let name_lower = name.to_lowercase();
        let modified = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        list.push(PhotoEntry {
            id: hash_path(&path),
            path,
            name,
            name_lower,
            size: m.len(),
            modified,
            starred: false,
            in_tray: false,
            caption: String::new(),
            tags: Vec::new(),
            width: 0,
            height: 0,
            dominant_color: None,
        });
    }
    list.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    list
}

struct StandaloneViewerApp {
    bg_tex: Option<TextureHandle>,
    current_container: PathBuf,
    photos: Vec<PhotoEntry>,
    current_idx: usize,
    view: ViewerZoomState,
    sized_to_monitor: bool,
    windowed_mode: bool,

    viewer_mgr: ViewerImageManager,
    dir_rx: Receiver<Vec<PhotoEntry>>,
    initial_id: u64,
    bg_tx: Sender<BgResult>,
    bg_rx: Receiver<BgResult>,
    adjacent_pending: bool,
    pending_deletes: HashSet<u64>,
}

/// Results of clipboard/trash work moved off the UI thread.
enum BgResult {
    CopyImage(Result<(), String>),
    CopyFile(Result<(), String>),
    Deleted {
        path_id: u64,
        result: Result<(), String>,
    },
    Adjacent {
        from: PathBuf,
        direction: i32,
        target: Option<(PathBuf, Vec<PhotoEntry>)>,
    },
}

impl StandaloneViewerApp {
    fn new(initial_path: PathBuf, bg_tex: Option<TextureHandle>) -> Self {
        let initial_id = hash_path(&initial_path);
        let name = initial_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let meta = std::fs::metadata(&initial_path).ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let initial_entry = PhotoEntry {
            id: initial_id,
            path: initial_path.clone(),
            name_lower: name.to_lowercase(),
            name,
            size,
            modified,
            starred: false,
            in_tray: false,
            caption: String::new(),
            tags: Vec::new(),
            width: 0,
            height: 0,
            dominant_color: None,
        };

        // Background directory scan for Left/Right navigation in the same folder
        let (dir_tx, dir_rx): (Sender<Vec<PhotoEntry>>, Receiver<Vec<PhotoEntry>>) = unbounded();
        let is_arch = archive::is_archive_file(&initial_path);
        let current_container = if is_arch {
            initial_path.clone()
        } else {
            initial_path
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."))
        };

        let mut initial_photos = vec![initial_entry];
        if is_arch {
            if let Ok(arch_list) = archive::list_archive_images(&initial_path) {
                if !arch_list.is_empty() {
                    initial_photos = arch_list;
                }
            }
        } else if let Some(parent) = initial_path.parent().map(|p| p.to_path_buf()) {
            std::thread::Builder::new()
                .name("viewer-dir-scan".into())
                .spawn(move || {
                    let list = scan_dir_images(&parent);
                    if !list.is_empty() {
                        let _ = dir_tx.send(list);
                    }
                })
                .ok();
        }

        let (bg_tx, bg_rx) = unbounded();
        Self {
            bg_tex,
            current_container,
            photos: initial_photos,
            current_idx: 0,
            view: ViewerZoomState::default(),
            sized_to_monitor: false,
            windowed_mode: false,
            viewer_mgr: ViewerImageManager::new(),
            dir_rx,
            initial_id,
            bg_tx,
            bg_rx,
            adjacent_pending: false,
            pending_deletes: HashSet::new(),
        }
    }

    fn reset_view(&mut self) {
        self.view.reset();
    }

    fn spawn_bg<F>(&self, task: F)
    where
        F: FnOnce() -> BgResult + Send + 'static,
    {
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("viewer-bg-task".into())
            .spawn(move || {
                let _ = tx.send(task());
            })
            .ok();
    }

    fn copy_current_image(&mut self) {
        let Some(path) = self.photos.get(self.current_idx).map(|p| p.path.clone()) else {
            return;
        };
        self.spawn_bg(move || BgResult::CopyImage(copy_image_file_as_bitmap(&path)));
    }

    fn copy_current_file(&mut self) {
        let Some(path) = self.photos.get(self.current_idx).map(|p| p.path.clone()) else {
            return;
        };
        self.spawn_bg(move || BgResult::CopyFile(copy_file_to_clipboard(&path)));
    }

    fn delete_current_to_trash(&mut self) {
        let Some(entry) = self.photos.get(self.current_idx) else {
            return;
        };
        if !self.pending_deletes.insert(entry.id) {
            return;
        }
        let path = entry.path.clone();
        let path_id = entry.id;
        self.spawn_bg(move || BgResult::Deleted {
            path_id,
            result: move_to_recycle_bin(&path),
        });
    }

    fn poll_bg(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        while let Ok(res) = self.bg_rx.try_recv() {
            match res {
                BgResult::CopyImage(result) => {
                    let msg = match result {
                        Ok(()) => "Изображение скопировано в буфер".to_string(),
                        Err(e) => e,
                    };
                    self.view.show_toast(msg, now);
                }
                BgResult::CopyFile(result) => {
                    let msg = match result {
                        Ok(()) => "Файл скопирован в буфер".to_string(),
                        Err(e) => e,
                    };
                    self.view.show_toast(msg, now);
                }
                BgResult::Deleted { path_id, result } => {
                    self.pending_deletes.remove(&path_id);
                    match result {
                        Ok(()) => {
                            if let Some(idx) = self.photos.iter().position(|p| p.id == path_id) {
                                self.photos.remove(idx);
                                if idx < self.current_idx {
                                    self.current_idx -= 1;
                                } else if self.current_idx >= self.photos.len()
                                    && !self.photos.is_empty()
                                {
                                    self.current_idx = self.photos.len() - 1;
                                }
                            }
                            if self.photos.is_empty() {
                                // Last photo of the container is gone: look
                                // for the next container in the background.
                                // ui() must not index the empty list or close
                                // the window before that search completes.
                                self.jump_adjacent_container_async(1);
                                self.view.show_toast("Удалено в корзину", now);
                                ctx.request_repaint();
                            } else {
                                self.reset_view();
                                if self.windowed_mode {
                                    if let Some(p) = self.photos.get(self.current_idx) {
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                                            "{} — Picasso Viewer",
                                            p.name
                                        )));
                                    }
                                }
                                self.view.show_toast("Удалено в корзину", now);
                                ctx.request_repaint();
                            }
                        }
                        Err(e) => self.view.show_toast(e, now),
                    }
                }
                BgResult::Adjacent {
                    from,
                    direction,
                    target,
                } => {
                    self.adjacent_pending = false;
                    // The container changed while the search was running.
                    if self.current_container != from {
                        continue;
                    }
                    let Some((container, list)) = target else {
                        continue;
                    };
                    if list.is_empty() {
                        continue;
                    }
                    let label = container
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.current_container = container;
                    self.current_idx = if direction > 0 { 0 } else { list.len() - 1 };
                    self.photos = list;
                    self.viewer_mgr.clear_pending();
                    self.reset_view();
                    if self.windowed_mode {
                        if let Some(p) = self.photos.get(self.current_idx) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                                "{} — Picasso Viewer",
                                p.name
                            )));
                        }
                    }
                    let arrow = if direction > 0 { "→" } else { "←" };
                    self.view.show_toast(format!("{arrow} {label}"), now);
                    ctx.request_repaint();
                }
            }
        }
    }

    /// Searches for the neighbouring non-empty container off the UI thread.
    /// The search opens/stat's many folders (and zip central directories),
    /// so doing it synchronously here froze the viewer for hundreds of ms
    /// on keypress. The result is applied in poll_bg (BgResult::Adjacent).
    fn jump_adjacent_container_async(&mut self, direction: i32) {
        if self.adjacent_pending {
            return;
        }
        self.adjacent_pending = true;
        let from = self.current_container.clone();
        self.spawn_bg(move || {
            let target = archive::find_adjacent_container(&from, direction).and_then(|c| {
                let list = if archive::is_archive_file(&c) {
                    archive::list_archive_images(&c).unwrap_or_default()
                } else {
                    scan_dir_images(&c)
                };
                if list.is_empty() {
                    None
                } else {
                    Some((c, list))
                }
            });
            BgResult::Adjacent {
                from,
                direction,
                target,
            }
        });
    }

    fn enter_windowed_mode(&mut self, ctx: &egui::Context) {
        self.windowed_mode = true;
        self.view.reset();
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));

        let (cx, cy) = if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
            let ppp = ctx.pixels_per_point().max(1.0);
            (
                (outer.center().x * ppp).round() as i32,
                (outer.center().y * ppp).round() as i32,
            )
        } else {
            get_cursor_pos_px()
        };
        let ppp = ctx.pixels_per_point().max(1.0);
        let (work_pos, work_size) = get_monitor_work_area_px(cx, cy)
            .map(|(x, y, w, h)| {
                (
                    Pos2::new(x as f32 / ppp, y as f32 / ppp),
                    Vec2::new(w as f32 / ppp, h as f32 / ppp),
                )
            })
            .or_else(get_work_area_logical)
            .unwrap_or((Pos2::ZERO, Vec2::new(1280.0, 800.0)));

        let win_w = (work_size.x * 0.72).clamp(680.0, 1180.0);
        let win_h = (work_size.y * 0.78).clamp(520.0, 860.0);
        let pos = Pos2::new(
            work_pos.x + (work_size.x - win_w) * 0.5,
            work_pos.y + (work_size.y - win_h) * 0.5,
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(win_w, win_h)));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        if let Some(p) = self.photos.get(self.current_idx) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                "{} — Picasso Viewer",
                p.name
            )));
        }
    }

    fn enter_overlay_mode(&mut self, ctx: &egui::Context) {
        self.windowed_mode = false;
        self.view.reset();
        #[cfg(windows)]
        let target_area = {
            let ppp = ctx.pixels_per_point().max(1.0);
            let (cx, cy) = if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                (
                    (outer.center().x * ppp).round() as i32,
                    (outer.center().y * ppp).round() as i32,
                )
            } else {
                get_cursor_pos_px()
            };
            get_monitor_work_area_px(cx, cy)
                .map(|(x, y, w, h)| {
                    (
                        Pos2::new(x as f32 / ppp, y as f32 / ppp),
                        Vec2::new(w as f32 / ppp, h as f32 / ppp),
                    )
                })
                .or_else(get_work_area_logical)
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
        #[cfg(windows)]
        if let Some((pos, size)) = target_area {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
            "Picasso Viewer".to_owned(),
        ));
    }

    fn poll(&mut self, ctx: &egui::Context) {
        self.poll_bg(ctx);

        if let Ok(list) = self.dir_rx.try_recv() {
            // Only adopt the background directory scan while still showing
            // the initial single photo. If the user already navigated,
            // jumped to another container, or deleted the initial photo,
            // replacing the list now would resurrect/reset their position.
            let still_initial = self.photos.len() == 1
                && self.photos.first().map(|p| p.id) == Some(self.initial_id);
            if still_initial && !list.is_empty() {
                if let Some(pos) = list.iter().position(|p| p.id == self.initial_id) {
                    self.photos = list;
                    self.current_idx = pos;
                }
            }
        }

        let viewer_changed = self.viewer_mgr.poll_ready(ctx);
        if viewer_changed || self.viewer_mgr.is_loading() || self.adjacent_pending {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn open_in_picasso_rs(path: &Path) {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let main_exe = dir.join("picasso-rs.exe");
                if main_exe.exists() {
                    let _ = std::process::Command::new(main_exe).arg(path).spawn();
                }
            }
        }
    }
}

impl eframe::App for StandaloneViewerApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);

        // The list can be empty while a background adjacent-container
        // search runs after deleting the last photo, or permanently if
        // that search finds nothing. Never index into it in either case:
        // close only once no search is pending anymore.
        if self.photos.is_empty() || self.current_idx >= self.photos.len() {
            if !self.adjacent_pending {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }

        // Re-size to the monitor work area using the *runtime*
        // pixels_per_point on the first frame (the viewport was sized
        // pre-launch with the system DPI, which differs on mixed-DPI
        // multi-monitor setups). enter_overlay_mode does exactly this.
        if !self.sized_to_monitor {
            self.sized_to_monitor = true;
            self.enter_overlay_mode(&ctx);
        }

        // If user clicked Maximize (□) in windowed mode, return to Picasso overlay mode
        if self.windowed_mode && ctx.input(|i| i.viewport().maximized == Some(true)) {
            self.enter_overlay_mode(&ctx);
        }

        let max_tex_side = ctx.input(|i| i.max_texture_side).clamp(2048, 16384) as u32;
        let total = self.photos.len();
        let keys = read_viewer_keys(&ctx);

        if keys.toggle_fullscreen {
            if self.windowed_mode {
                self.enter_overlay_mode(&ctx);
            } else {
                self.enter_windowed_mode(&ctx);
            }
        }
        if keys.close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if keys.go_prev {
            if self.current_idx > 0 {
                self.current_idx -= 1;
                self.reset_view();
                if self.windowed_mode {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                        "{} — Picasso Viewer",
                        self.photos[self.current_idx].name
                    )));
                }
                ctx.request_repaint();
            } else {
                self.jump_adjacent_container_async(-1);
            }
        }
        if keys.go_next {
            if self.current_idx + 1 < total {
                self.current_idx += 1;
                self.reset_view();
                if self.windowed_mode {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                        "{} — Picasso Viewer",
                        self.photos[self.current_idx].name
                    )));
                }
                ctx.request_repaint();
            } else {
                self.jump_adjacent_container_async(1);
            }
        }
        if keys.zoom_fit {
            self.reset_view();
            self.view.show_hud(keys.now);
        }
        if keys.rotate_left {
            self.view.rotation_quarters = (self.view.rotation_quarters + 3) % 4;
        }
        if keys.rotate_right {
            self.view.rotation_quarters = (self.view.rotation_quarters + 1) % 4;
        }
        if keys.copy_image {
            self.copy_current_image();
        }
        if keys.copy_file {
            self.copy_current_file();
        }
        if keys.delete {
            self.delete_current_to_trash();
        }

        // Prefetch current and neighbors
        if let Some(cur) = self.photos.get(self.current_idx).cloned() {
            self.viewer_mgr.get_or_request(&cur, true, max_tex_side);
        }
        if self.current_idx + 1 < total {
            let next = self.photos[self.current_idx + 1].clone();
            self.viewer_mgr.prefetch(&next, max_tex_side);
        }
        if self.current_idx > 0 {
            let prev = self.photos[self.current_idx - 1].clone();
            self.viewer_mgr.prefetch(&prev, max_tex_side);
        }

        let entry = self.photos[self.current_idx].clone();
        let screen_rect = ctx.content_rect();

        // Draw dimmed desktop snapshot in overlay mode, or clean dark canvas in windowed mode
        if !self.windowed_mode {
            if let Some(bg) = &self.bg_tex {
                ui.painter().image(
                    bg.id(),
                    screen_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                ui.painter()
                    .rect_filled(screen_rect, 0.0, Color32::from_rgb(14, 14, 18));
            }
        } else {
            ui.painter()
                .rect_filled(screen_rect, 0.0, Color32::from_rgb(28, 30, 34));
        }

        let canvas_resp = ui.interact(
            screen_rect,
            ui.scope_id().with("sv_canvas"),
            Sense::click_and_drag(),
        );
        let geom = viewer_geometry(screen_rect);

        let mut dims_wh = (0u32, 0u32);
        let mut exif_summary = None;
        let mut image_draw_rect: Option<Rect> = None;
        let mut transform = ViewerTransform::empty(&geom);

        if let Some(full) = self.viewer_mgr.get_or_request(&entry, true, max_tex_side) {
            dims_wh = (full.orig_w, full.orig_h);
            exif_summary = Some(full.exif.clone());
            transform = apply_view_controls(
                &mut self.view,
                &geom,
                full.orig_w,
                full.orig_h,
                &keys,
                &canvas_resp,
                &ctx,
                true,
            );
            image_draw_rect = Some(transform.shadow_rect);

            ui.painter().rect_filled(
                transform.shadow_rect.translate(Vec2::new(0.0, 6.0)).expand(4.0),
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(0, 0, 0, 140),
            );

            let painter = ui.painter_at(screen_rect);
            if let Some(wait_ms) = paint_full_image(
                &painter,
                screen_rect,
                full,
                &transform,
                self.view.rotation_quarters,
                keys.now,
            ) {
                ctx.request_repaint_after(Duration::from_millis(wait_ms as u64));
            }
        } else if self.viewer_mgr.is_failed(entry.id) {
            ui.painter().text(
                geom.view_center,
                egui::Align2::CENTER_CENTER,
                "Не удалось декодировать изображение",
                egui::FontId::proportional(15.0),
                theme::TEXT_MUTED,
            );
        } else {
            ui.painter().text(
                geom.view_center,
                egui::Align2::CENTER_CENTER,
                "Загрузка...",
                egui::FontId::proportional(15.0),
                theme::TEXT_MUTED,
            );
        }

        draw_viewer_hud(
            &ctx,
            ui.painter(),
            &geom,
            transform.effective_zoom_pct,
            &self.view,
            keys.now,
        );

        match render_viewer_context_menu(
            &canvas_resp,
            &ctx,
            &entry,
            &mut self.view,
            transform.fit_scale,
            keys.now,
            true,
        ) {
            ViewerMenuAction::None => {}
            ViewerMenuAction::CopyImage => self.copy_current_image(),
            ViewerMenuAction::CopyFile => self.copy_current_file(),
            ViewerMenuAction::Delete => self.delete_current_to_trash(),
            ViewerMenuAction::OpenInApp => Self::open_in_picasso_rs(&entry.path),
        }

        let (pill_action, pill_interacted) = render_viewer_pill(
            ui,
            &mut self.view,
            geom.pill_rect,
            ViewerPillOptions {
                current_f_idx: self.current_idx,
                total,
                entry: &entry,
                dims_wh,
                exif_summary: exif_summary.as_ref(),
                show_exif: true,
                effective_zoom_pct: transform.effective_zoom_pct,
                computed_fit_scale: transform.fit_scale,
                show_fullscreen: false,
                show_tray_star: false,
                show_open_in_app: true,
            },
            keys.now,
        );

        match pill_action {
            ViewerPillAction::None => {}
            ViewerPillAction::Prev => {
                if self.current_idx > 0 {
                    self.current_idx -= 1;
                    self.reset_view();
                } else {
                    self.jump_adjacent_container_async(-1);
                }
            }
            ViewerPillAction::Next => {
                if self.current_idx + 1 < total {
                    self.current_idx += 1;
                    self.reset_view();
                } else {
                    self.jump_adjacent_container_async(1);
                }
            }
            ViewerPillAction::Close => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            ViewerPillAction::OpenInApp => {
                Self::open_in_picasso_rs(&entry.path);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ViewerPillAction::ToggleFullscreen
            | ViewerPillAction::ToggleTray
            | ViewerPillAction::ToggleStar => {}
        }

        // Top-right close button (only in borderless overlay mode; windowed mode has native titlebar)
        if !self.windowed_mode {
            let top_close_rect = Rect::from_min_size(
                Pos2::new(screen_rect.max.x - 42.0, screen_rect.min.y + 10.0),
                Vec2::splat(30.0),
            );
            let mut top_close_ui = ui.new_child(egui::UiBuilder::new().max_rect(top_close_rect));
            let top_close_clicked = icon_button(
                &mut top_close_ui,
                Vec2::splat(30.0),
                "Закрыть (Esc)",
                true,
                draw_close,
            )
            .clicked();
            if top_close_clicked {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }

        if !self.windowed_mode && !pill_interacted && canvas_resp.clicked() {
            if let Some(pos) = canvas_resp.interact_pointer_pos() {
                let on_image = image_draw_rect.map(|r| r.contains(pos)).unwrap_or(false);
                let on_pill = geom.pill_rect.contains(pos);
                if !on_image && !on_pill {
                    self.enter_windowed_mode(&ctx);
                }
            }
        }
    }
}
