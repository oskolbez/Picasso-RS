//! Shared viewer internals used by both the in-app overlay (`ui::viewer`) and
//! the standalone `picasso-viewer` binary: full-image decoding/caching plus the
//! egui pieces (geometry, zoom/pan handling, tile painting, bottom pill and
//! context menu) that used to be duplicated between the two.

use crate::decoder::{
    decode_full_image, read_exif_orientation_and_summary, AnimatedFrame, ImageTile,
};
use crate::types::{format_file_size, ExifSummary, PhotoEntry};
use crate::ui::icons::{
    draw_chevron_left, draw_chevron_right, draw_close, draw_fullscreen, draw_plus_or_check,
    draw_star, icon_button,
};
use crate::ui::theme::{
    draw_viewer_toast, draw_zoom_hud, paint_rotated_tile, ViewerZoomState, ACCENT_BLUE, STAR_GOLD,
    TEXT_MUTED, TEXT_PRIMARY, TRAY_GREEN,
};
use crossbeam_channel::{unbounded, Receiver};
use eframe::egui::{
    self, Color32, CornerRadius, Key, Pos2, Rect, RichText, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use lru::LruCache;
use std::collections::{HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

// ---------------------------------------------------------------------------
// Full-resolution image decoding & caching
// ---------------------------------------------------------------------------

const VIEWER_CACHE_CAP: usize = 7;

pub struct ViewerTile {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub texture: TextureHandle,
}

pub struct ViewerAnimFrame {
    pub texture: TextureHandle,
    pub delay_ms: u32,
}

pub struct ViewerCacheEntry {
    pub tiles: Vec<ViewerTile>,
    pub anim_frames: Vec<ViewerAnimFrame>,
    pub total_anim_ms: u32,
    pub orig_w: u32,
    pub orig_h: u32,
    pub exif: ExifSummary,
    // Stamp of the file this entry was decoded from; a photo edited on disk
    // (same path id, new size/mtime after a rescan) must not keep showing
    // the pre-edit pixels.
    pub size: u64,
    pub modified: u64,
}

impl ViewerCacheEntry {
    pub fn current_anim_frame(&self, now_secs: f64) -> Option<(&TextureHandle, u32)> {
        if self.anim_frames.is_empty() || self.total_anim_ms == 0 {
            return None;
        }
        let elapsed_ms = ((now_secs * 1000.0) as u64 % self.total_anim_ms as u64) as u32;
        let mut acc = 0u32;
        for f in &self.anim_frames {
            acc = acc.saturating_add(f.delay_ms);
            if elapsed_ms < acc {
                let wait_ms = (acc - elapsed_ms).clamp(16, 250);
                return Some((&f.texture, wait_ms));
            }
        }
        self.anim_frames
            .last()
            .map(|f| (&f.texture, f.delay_ms.clamp(16, 250)))
    }
}

struct FullJob {
    id: u64,
    path: PathBuf,
    max_texture_edge: u32,
    size: u64,
    modified: u64,
}

struct FullImageLoaded {
    id: u64,
    orig_w: u32,
    orig_h: u32,
    tiles: Vec<ImageTile>,
    anim_frames: Vec<AnimatedFrame>,
    exif: ExifSummary,
    size: u64,
    modified: u64,
}

pub struct ViewerImageManager {
    cache: LruCache<u64, ViewerCacheEntry>,
    in_flight: HashSet<u64>,
    failed: HashSet<u64>,
    job_queue: Arc<(Mutex<VecDeque<FullJob>>, Condvar)>,
    result_rx: Receiver<Result<FullImageLoaded, u64>>,
}

impl ViewerImageManager {
    pub fn new() -> Self {
        let job_queue = Arc::new((Mutex::new(VecDeque::<FullJob>::new()), Condvar::new()));
        let (result_tx, result_rx) = unbounded::<Result<FullImageLoaded, u64>>();

        let full_workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 6))
            .unwrap_or(4);
        for idx in 0..full_workers {
            let queue = Arc::clone(&job_queue);
            let tx = result_tx.clone();
            std::thread::Builder::new()
                .name(format!("full-worker-{idx}"))
                .spawn(move || loop {
                    let job = {
                        let (lock, cvar) = &*queue;
                        // Recover from poisoned mutex instead of unwrapping.
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while q.is_empty() {
                            q = cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                        q.pop_front()
                    };
                    let Some(job) = job else { continue };
                    // A decoder panic on a malformed file becomes a failed
                    // load for this id only; it must not kill the worker.
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let (_, exif) = read_exif_orientation_and_summary(&job.path);
                        decode_full_image(&job.path, job.max_texture_edge).map(|d| (d, exif))
                    }));
                    match outcome {
                        Ok(Ok((decoded, exif))) => {
                            let _ = tx.send(Ok(FullImageLoaded {
                                id: job.id,
                                orig_w: decoded.orig_w,
                                orig_h: decoded.orig_h,
                                tiles: decoded.tiles,
                                anim_frames: decoded.anim_frames,
                                exif,
                                size: job.size,
                                modified: job.modified,
                            }));
                        }
                        _ => {
                            let _ = tx.send(Err(job.id));
                        }
                    }
                })
                .ok();
        }

        Self {
            cache: LruCache::new(NonZeroUsize::new(VIEWER_CACHE_CAP).unwrap()),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            job_queue,
            result_rx,
        }
    }

    pub fn poll_ready(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        while let Ok(res) = self.result_rx.try_recv() {
            match res {
                Ok(loaded) => {
                    self.in_flight.remove(&loaded.id);
                    // ColorImage::from_rgba_unmultiplied asserts exact buffer
                    // lengths and would panic the UI thread on a mismatch.
                    let pixels_match = |w: u32, h: u32, len: usize| {
                        w as u64 * h as u64 * 4 == len as u64
                    };
                    let valid = loaded
                        .tiles
                        .iter()
                        .all(|t| pixels_match(t.width, t.height, t.rgba.len()))
                        && loaded
                            .anim_frames
                            .iter()
                            .all(|f| pixels_match(loaded.orig_w, loaded.orig_h, f.rgba.len()));
                    if !valid {
                        self.failed.insert(loaded.id);
                        changed = true;
                        continue;
                    }
                    let mut tiles = Vec::with_capacity(loaded.tiles.len());
                    for (idx, tile) in loaded.tiles.into_iter().enumerate() {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [tile.width as usize, tile.height as usize],
                            &tile.rgba,
                        );
                        let texture = ctx.load_texture(
                            format!("full_{}_{}", loaded.id, idx),
                            image,
                            TextureOptions::LINEAR,
                        );
                        tiles.push(ViewerTile {
                            x: tile.x as f32,
                            y: tile.y as f32,
                            width: tile.width as f32,
                            height: tile.height as f32,
                            texture,
                        });
                    }
                    let mut anim_frames = Vec::with_capacity(loaded.anim_frames.len());
                    let mut total_anim_ms = 0u32;
                    for (idx, frame) in loaded.anim_frames.into_iter().enumerate() {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [loaded.orig_w as usize, loaded.orig_h as usize],
                            &frame.rgba,
                        );
                        let texture = ctx.load_texture(
                            format!("anim_{}_{}", loaded.id, idx),
                            image,
                            TextureOptions::LINEAR,
                        );
                        total_anim_ms = total_anim_ms.saturating_add(frame.delay_ms);
                        anim_frames.push(ViewerAnimFrame {
                            texture,
                            delay_ms: frame.delay_ms,
                        });
                    }
                    self.cache.put(
                        loaded.id,
                        ViewerCacheEntry {
                            tiles,
                            anim_frames,
                            total_anim_ms,
                            orig_w: loaded.orig_w,
                            orig_h: loaded.orig_h,
                            exif: loaded.exif,
                            size: loaded.size,
                            modified: loaded.modified,
                        },
                    );
                    changed = true;
                }
                Err(id) => {
                    self.in_flight.remove(&id);
                    self.failed.insert(id);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Evicts the cached entry if it was decoded from a different version
    /// of the file (size/mtime changed after an external edit). Returns
    /// true when a fresh entry remains cached.
    fn fresh_cached(&mut self, entry: &PhotoEntry) -> bool {
        if !self.cache.contains(&entry.id) {
            return false;
        }
        let stale = matches!(
            self.cache.peek(&entry.id),
            Some(v) if v.size != entry.size || v.modified != entry.modified
        );
        if stale {
            self.cache.pop(&entry.id);
            self.failed.remove(&entry.id);
            false
        } else {
            true
        }
    }

    pub fn get_or_request(
        &mut self,
        entry: &PhotoEntry,
        high_priority: bool,
        max_texture_edge: u32,
    ) -> Option<&ViewerCacheEntry> {
        if self.fresh_cached(entry) {
            return self.cache.get(&entry.id);
        }
        if !self.in_flight.contains(&entry.id) && !self.failed.contains(&entry.id) {
            self.in_flight.insert(entry.id);
            let (lock, cvar) = &*self.job_queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            let job = FullJob {
                id: entry.id,
                path: entry.path.clone(),
                max_texture_edge,
                size: entry.size,
                modified: entry.modified,
            };
            if high_priority {
                q.push_front(job);
            } else {
                q.push_back(job);
            }
            while q.len() > 3 {
                if let Some(dropped) = q.pop_back() {
                    self.in_flight.remove(&dropped.id);
                }
            }
            cvar.notify_one();
        }
        None
    }

    pub fn prefetch(&mut self, entry: &PhotoEntry, max_texture_edge: u32) {
        if !self.fresh_cached(entry)
            && !self.in_flight.contains(&entry.id)
            && !self.failed.contains(&entry.id)
        {
            self.in_flight.insert(entry.id);
            let (lock, cvar) = &*self.job_queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            if q.len() >= 3 {
                self.in_flight.remove(&entry.id);
                return;
            }
            q.push_back(FullJob {
                id: entry.id,
                path: entry.path.clone(),
                max_texture_edge,
                size: entry.size,
                modified: entry.modified,
            });
            cvar.notify_one();
        }
    }

    /// Allows previously-failed loads to be retried (after a rescan a file
    /// that failed mid-copy may have been completed in the meantime).
    pub fn forget_failures(&mut self) {
        self.failed.clear();
    }

    pub fn is_failed(&self, id: u64) -> bool {
        self.failed.contains(&id)
    }

    #[allow(dead_code)] // used by the standalone viewer
    pub fn is_loading(&self) -> bool {
        !self.in_flight.is_empty()
    }

    #[allow(dead_code)] // used by the main app
    pub fn clear(&mut self) {
        self.cache.clear();
        self.in_flight.clear();
        self.failed.clear();
        self.clear_queue();
    }

    /// Drops queued/in-flight bookkeeping after switching to another container.
    #[allow(dead_code)] // used by the standalone viewer
    pub fn clear_pending(&mut self) {
        self.in_flight.clear();
        self.failed.clear();
        self.clear_queue();
    }

    fn clear_queue(&mut self) {
        // Queued jobs for the previous container are useless; dropping them
        // keeps workers from spending seconds decoding stale full images.
        // (A job already popped by a worker may still finish and land in
        // the LRU cache, which is harmless: ids are path hashes.)
        let (lock, _) = &*self.job_queue;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

// ---------------------------------------------------------------------------
// Layout & input
// ---------------------------------------------------------------------------

pub struct ViewerGeometry {
    pub screen_rect: Rect,
    pub avail_w: f32,
    pub avail_h: f32,
    pub view_center: Pos2,
    pub pill_rect: Rect,
}

pub fn viewer_geometry(screen_rect: Rect) -> ViewerGeometry {
    let pad_x = 40.0_f32;
    let pad_top = 24.0_f32;
    let pad_bottom = 68.0_f32;
    let avail_w = (screen_rect.width() - pad_x * 2.0).max(64.0);
    let avail_h = (screen_rect.height() - pad_top - pad_bottom).max(64.0);
    let view_center = Pos2::new(
        screen_rect.center().x,
        screen_rect.min.y + pad_top + avail_h * 0.5,
    );
    let pill_w = (screen_rect.width() - 32.0).min(1020.0);
    let pill_rect = Rect::from_center_size(
        Pos2::new(screen_rect.center().x, screen_rect.max.y - 28.0),
        Vec2::new(pill_w, 40.0),
    );
    ViewerGeometry {
        screen_rect,
        avail_w,
        avail_h,
        view_center,
        pill_rect,
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ViewerKeys {
    pub go_prev: bool,
    pub go_next: bool,
    pub close: bool,
    #[allow(dead_code)] // only the in-app overlay has star/tray controls
    pub toggle_star: bool,
    #[allow(dead_code)] // only the in-app overlay has star/tray controls
    pub toggle_tray: bool,
    pub zoom_fit: bool,
    pub zoom_100: bool,
    pub zoom_width: bool,
    pub zoom_in: bool,
    pub zoom_out: bool,
    pub arrow_up_down: bool,
    pub arrow_down_down: bool,
    pub arrow_up_pressed: bool,
    pub arrow_down_pressed: bool,
    pub toggle_fullscreen: bool,
    pub copy_image: bool,
    pub copy_file: bool,
    pub rotate_left: bool,
    pub rotate_right: bool,
    pub delete: bool,
    pub now: f64,
    pub dt: f32,
}

pub fn read_viewer_keys(ctx: &egui::Context) -> ViewerKeys {
    ctx.input(|i| {
        let ctrl = i.modifiers.ctrl || i.modifiers.command;
        ViewerKeys {
            go_prev: i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::A),
            go_next: i.key_pressed(Key::ArrowRight) || i.key_pressed(Key::D),
            close: i.key_pressed(Key::Escape) || i.key_pressed(Key::Enter),
            toggle_star: i.key_pressed(Key::Space),
            toggle_tray: i.key_pressed(Key::T),
            zoom_fit: i.key_pressed(Key::Num0),
            zoom_100: i.key_pressed(Key::Num1),
            zoom_width: i.key_pressed(Key::W),
            zoom_in: i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals),
            zoom_out: i.key_pressed(Key::Minus),
            arrow_up_down: i.key_down(Key::ArrowUp),
            arrow_down_down: i.key_down(Key::ArrowDown),
            arrow_up_pressed: i.key_pressed(Key::ArrowUp),
            arrow_down_pressed: i.key_pressed(Key::ArrowDown),
            toggle_fullscreen: i.key_pressed(Key::F11),
            copy_image: ctrl && !i.modifiers.shift && i.key_pressed(Key::C),
            copy_file: ctrl && i.modifiers.shift && i.key_pressed(Key::C),
            rotate_left: ctrl && i.key_pressed(Key::L),
            rotate_right: ctrl && i.key_pressed(Key::R),
            delete: i.key_pressed(Key::Delete),
            now: i.time,
            dt: i.stable_dt.min(0.05),
        }
    })
}

#[derive(Clone, Copy)]
pub struct ViewerTransform {
    pub scale: f32,
    pub fit_scale: f32,
    pub effective_zoom_pct: f32,
    pub total_draw_rect: Rect,
    pub shadow_rect: Rect,
    pub center: Pos2,
}

impl ViewerTransform {
    pub fn empty(geom: &ViewerGeometry) -> Self {
        Self {
            scale: 1.0,
            fit_scale: 1.0,
            effective_zoom_pct: 100.0,
            total_draw_rect: Rect::from_center_size(geom.view_center, Vec2::ZERO),
            shadow_rect: Rect::from_center_size(geom.view_center, Vec2::ZERO),
            center: geom.view_center,
        }
    }
}

/// Applies keyboard/wheel/pointer zoom & pan to `view` and returns the resulting
/// on-screen transform. Only called once the full image dimensions are known.
#[allow(clippy::too_many_arguments)]
pub fn apply_view_controls(
    view: &mut ViewerZoomState,
    geom: &ViewerGeometry,
    orig_w: u32,
    orig_h: u32,
    keys: &ViewerKeys,
    canvas_resp: &egui::Response,
    ctx: &egui::Context,
    hud_on_double_click: bool,
) -> ViewerTransform {
    let full_size = Vec2::new(orig_w as f32, orig_h as f32);
    let eff_size = if view.rotation_quarters % 2 == 1 {
        Vec2::new(full_size.y, full_size.x)
    } else {
        full_size
    };

    let fit_scale = if orig_w > 0 && orig_h > 0 {
        (geom.avail_w / eff_size.x)
            .min(geom.avail_h / eff_size.y)
            .min(4.0)
    } else {
        1.0
    };

    if keys.zoom_100 {
        view.fit_mode = false;
        view.zoom = (1.0 / fit_scale).max(0.05);
        view.pan = Vec2::ZERO;
        view.show_hud(keys.now);
    }
    if keys.zoom_width && orig_w > 0 {
        view.fit_mode = false;
        // "Fit width" must use the *displayed* (possibly rotated) width and
        // height, otherwise it is wrong by a 90° rotation.
        let width_scale = (geom.avail_w / eff_size.x).min(1.0);
        view.zoom = (width_scale / fit_scale).max(0.05);
        let scaled_h = eff_size.y * width_scale;
        view.pan = Vec2::new(0.0, ((scaled_h - geom.avail_h) * 0.5).max(0.0));
        view.show_hud(keys.now);
    }
    if keys.zoom_in {
        view.apply_zoom_step(1.18, fit_scale, keys.now, false);
    }
    if keys.zoom_out {
        view.apply_zoom_step(1.0 / 1.18, fit_scale, keys.now, false);
    }
    if keys.arrow_up_down {
        let factor = (1.65 * keys.dt).exp().max(1.015);
        view.apply_zoom_step(factor, fit_scale, keys.now, !keys.arrow_up_pressed);
        ctx.request_repaint();
    }
    if keys.arrow_down_down {
        let factor = (-1.65 * keys.dt).exp().min(1.0 / 1.015);
        view.apply_zoom_step(factor, fit_scale, keys.now, !keys.arrow_down_pressed);
        ctx.request_repaint();
    }

    // Mouse wheel: Ctrl+wheel pans vertically (read from raw MouseWheel events
    // because egui diverts Ctrl+wheel out of smooth_scroll_delta into zoom_delta);
    // plain wheel zooms anchored at cursor.
    let (scroll_delta, ctrl_scroll_delta) = ctx.input(|i| {
        let mut plain = i.smooth_scroll_delta.y;
        let mut ctrl = 0.0_f32;
        if i.modifiers.ctrl {
            plain = 0.0;
            for ev in &i.events {
                if let egui::Event::MouseWheel { unit, delta, .. } = ev {
                    let mult = match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 48.0,
                        egui::MouseWheelUnit::Page => 300.0,
                    };
                    ctrl += delta.y * mult;
                }
            }
        }
        (plain, ctrl)
    });
    if ctrl_scroll_delta.abs() > 0.1 {
        view.fit_mode = false;
        view.pan.y += ctrl_scroll_delta;
    } else if scroll_delta.abs() > 0.1 {
        let old_zoom = if view.fit_mode { 1.0 } else { view.zoom };
        let old_pan = view.pan;
        let cursor = ctx.input(|i| i.pointer.hover_pos());
        let factor = (1.0 + scroll_delta * 0.0025).clamp(0.75, 1.35);
        view.apply_zoom_step(factor, fit_scale, keys.now, true);
        let new_zoom = if view.fit_mode { 1.0 } else { view.zoom };
        if (new_zoom - old_zoom).abs() > 1e-6 {
            if let Some(pos) = cursor.filter(|p| geom.screen_rect.contains(*p)) {
                let c_off = pos - geom.view_center;
                let ratio = new_zoom / old_zoom;
                view.pan = c_off - (c_off - old_pan) * ratio;
            }
        }
    }

    if canvas_resp.double_clicked() {
        view.reset_view();
        if hud_on_double_click {
            view.show_hud(keys.now);
        }
    }
    if canvas_resp.dragged() {
        view.fit_mode = false;
        view.pan += canvas_resp.drag_delta();
    }

    let scale = if view.fit_mode {
        fit_scale
    } else {
        fit_scale * view.zoom
    };
    let draw_size = full_size * scale;
    let eff_draw_size = eff_size * scale;
    let center = geom.view_center + view.pan;

    ViewerTransform {
        scale,
        fit_scale,
        effective_zoom_pct: scale * 100.0,
        total_draw_rect: Rect::from_center_size(center, draw_size),
        shadow_rect: Rect::from_center_size(center, eff_draw_size),
        center,
    }
}

/// Paints the decoded full image (animated frame or static tiles) and returns
/// the delay to the next animation frame, if any.
pub fn paint_full_image(
    painter: &egui::Painter,
    screen_rect: Rect,
    full: &ViewerCacheEntry,
    transform: &ViewerTransform,
    rotation_quarters: u8,
    now: f64,
) -> Option<u32> {
    if let Some((tex, wait_ms)) = full.current_anim_frame(now) {
        paint_rotated_tile(
            painter,
            tex.id(),
            transform.total_draw_rect,
            transform.center,
            rotation_quarters,
        );
        return Some(wait_ms);
    }

    for tile in &full.tiles {
        let tile_min = Pos2::new(
            transform.total_draw_rect.min.x + tile.x * transform.scale,
            transform.total_draw_rect.min.y + tile.y * transform.scale,
        );
        let tile_max = Pos2::new(
            transform.total_draw_rect.min.x + (tile.x + tile.width) * transform.scale,
            transform.total_draw_rect.min.y + (tile.y + tile.height) * transform.scale,
        );
        let tile_rect = Rect::from_min_max(tile_min, tile_max);
        if rotation_quarters % 4 != 0 || tile_rect.intersects(screen_rect) {
            paint_rotated_tile(
                painter,
                tile.texture.id(),
                tile_rect,
                transform.center,
                rotation_quarters,
            );
        }
    }
    None
}

pub fn draw_viewer_hud(
    ctx: &egui::Context,
    painter: &egui::Painter,
    geom: &ViewerGeometry,
    effective_zoom_pct: f32,
    view: &ViewerZoomState,
    now: f64,
) {
    draw_zoom_hud(
        ctx,
        painter,
        geom.view_center,
        effective_zoom_pct,
        view.hud_until,
        now,
    );
    draw_viewer_toast(
        ctx,
        painter,
        Pos2::new(geom.screen_rect.center().x, geom.screen_rect.min.y + 34.0),
        &view.toast_text,
        view.toast_until,
        now,
    );
}

// ---------------------------------------------------------------------------
// Bottom pill
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewerPillAction {
    #[default]
    None,
    Prev,
    Next,
    Close,
    ToggleFullscreen,
    ToggleTray,
    ToggleStar,
    OpenInApp,
}

pub struct ViewerPillOptions<'a> {
    pub current_f_idx: usize,
    pub total: usize,
    pub entry: &'a PhotoEntry,
    pub dims_wh: (u32, u32),
    pub exif_summary: Option<&'a ExifSummary>,
    pub show_exif: bool,
    pub effective_zoom_pct: f32,
    pub computed_fit_scale: f32,
    pub show_fullscreen: bool,
    pub show_tray_star: bool,
    pub show_open_in_app: bool,
}

/// Draws the floating bottom pill and returns `(action, interacted)`.
pub fn render_viewer_pill(
    ui: &mut egui::Ui,
    view: &mut ViewerZoomState,
    pill_rect: Rect,
    opts: ViewerPillOptions<'_>,
    now: f64,
) -> (ViewerPillAction, bool) {
    let mut action = ViewerPillAction::None;
    let mut pill_interacted = false;

    ui.painter().rect_filled(
        pill_rect,
        CornerRadius::same(8),
        Color32::from_rgba_unmultiplied(24, 24, 28, 232),
    );
    ui.painter().rect_stroke(
        pill_rect,
        CornerRadius::same(8),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(90, 90, 100, 140)),
        egui::StrokeKind::Inside,
    );

    let mut pill_ui = ui.new_child(
        egui::UiBuilder::new().max_rect(pill_rect.shrink2(Vec2::new(10.0, 4.0))),
    );
    pill_ui.horizontal_centered(|ui| {
        if icon_button(ui, Vec2::splat(28.0), "Предыдущее (←)", true, draw_chevron_left).clicked() {
            pill_interacted = true;
            action = ViewerPillAction::Prev;
        }

        ui.label(
            RichText::new(format!("{} / {}", opts.current_f_idx + 1, opts.total))
                .size(12.0)
                .color(TEXT_PRIMARY),
        );

        if icon_button(ui, Vec2::splat(28.0), "Следующее (→)", true, draw_chevron_right).clicked() {
            pill_interacted = true;
            action = ViewerPillAction::Next;
        }

        if view.show_captions {
            ui.separator();
            let (w, h) = opts.dims_wh;
            let info_str = if w > 0 {
                format!("{w}×{h} • {}", format_file_size(opts.entry.size))
            } else {
                format_file_size(opts.entry.size)
            };
            let mut extra_parts = Vec::new();
            if opts.show_exif {
                if let Some(exif) = opts.exif_summary {
                    if let Some(cam) = &exif.camera {
                        extra_parts.push(cam.clone());
                    }
                    if let Some(fl) = &exif.focal_length {
                        extra_parts.push(fl.clone());
                    }
                    if let Some(fn_) = &exif.f_number {
                        extra_parts.push(fn_.clone());
                    }
                    if let Some(exp) = &exif.exposure {
                        extra_parts.push(exp.clone());
                    }
                    if let Some(iso) = &exif.iso {
                        extra_parts.push(iso.clone());
                    }
                    if let Some(dt) = &exif.date_taken {
                        extra_parts.push(dt.clone());
                    }
                }
            }

            // Reserve space for left nav (~145px) and right controls (~340px)
            // so the caption never overlaps the buttons.
            let max_caption_w = (pill_rect.width() - 500.0).max(80.0);
            ui.allocate_ui_with_layout(
                Vec2::new(max_caption_w, 28.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_clip_rect(ui.max_rect().intersect(pill_rect));
                    ui.add(
                        egui::Label::new(
                            RichText::new(&opts.entry.name)
                                .strong()
                                .size(12.5)
                                .color(TEXT_PRIMARY),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&opts.entry.name);

                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("  {info_str}"))
                                .size(11.5)
                                .color(TEXT_MUTED),
                        )
                        .truncate(),
                    );

                    if !extra_parts.is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(" • {}", extra_parts.join(" • ")))
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                            )
                            .truncate(),
                        );
                    }
                },
            );
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icon_button(ui, Vec2::splat(28.0), "Закрыть (Esc)", true, draw_close).clicked() {
                pill_interacted = true;
                action = ViewerPillAction::Close;
            }

            if opts.show_fullscreen
                && icon_button(ui, Vec2::splat(28.0), "Полный экран (F11)", true, draw_fullscreen)
                    .clicked()
            {
                pill_interacted = true;
                action = ViewerPillAction::ToggleFullscreen;
            }

            if opts.show_open_in_app
                && icon_button(ui, Vec2::splat(28.0), "Открыть папку в Picasso RS", true, |p, r, c| {
                    draw_plus_or_check(p, r, c, false)
                })
                .clicked()
            {
                pill_interacted = true;
                action = ViewerPillAction::OpenInApp;
            }

            let is_100 = !view.fit_mode && (opts.effective_zoom_pct - 100.0).abs() < 1.0;
            let btn_100 = egui::Button::new(
                RichText::new("1:1")
                    .size(11.5)
                    .color(if is_100 { ACCENT_BLUE } else { TEXT_PRIMARY }),
            );
            if ui.add(btn_100).on_hover_text("Оригинал 100% (1)").clicked() {
                pill_interacted = true;
                view.fit_mode = false;
                view.zoom = (1.0 / opts.computed_fit_scale).max(0.05);
                view.pan = Vec2::ZERO;
                view.show_hud(now);
            }

            let btn_fit = egui::Button::new(
                RichText::new("По экрану")
                    .size(11.5)
                    .color(if view.fit_mode { ACCENT_BLUE } else { TEXT_PRIMARY }),
            );
            if ui.add(btn_fit).on_hover_text("Вписать в экран (0)").clicked() {
                pill_interacted = true;
                view.reset_view();
                view.show_hud(now);
            }

            ui.label(
                RichText::new(format!("{:.0}%", opts.effective_zoom_pct))
                    .size(11.5)
                    .color(TEXT_MUTED),
            );

            if ui
                .add(egui::Button::new(RichText::new("↺").size(13.0).color(TEXT_PRIMARY)))
                .on_hover_text("Повернуть влево (Ctrl+L)")
                .clicked()
            {
                pill_interacted = true;
                view.rotation_quarters = (view.rotation_quarters + 3) % 4;
            }
            if ui
                .add(egui::Button::new(RichText::new("↻").size(13.0).color(TEXT_PRIMARY)))
                .on_hover_text("Повернуть вправо (Ctrl+R)")
                .clicked()
            {
                pill_interacted = true;
                view.rotation_quarters = (view.rotation_quarters + 1) % 4;
            }

            if opts.show_tray_star {
                let in_tray = opts.entry.in_tray;
                if icon_button(ui, Vec2::splat(28.0), "В лоток (T)", true, |p, r, fg| {
                    draw_plus_or_check(p, r, if in_tray { TRAY_GREEN } else { fg }, in_tray);
                })
                .clicked()
                {
                    pill_interacted = true;
                    action = ViewerPillAction::ToggleTray;
                }

                let starred = opts.entry.starred;
                if icon_button(ui, Vec2::splat(28.0), "Звезда (Space)", true, |p, r, fg| {
                    draw_star(p, r, if starred { STAR_GOLD } else { fg }, starred);
                })
                .clicked()
                {
                    pill_interacted = true;
                    action = ViewerPillAction::ToggleStar;
                }
            }
        });
    });

    (action, pill_interacted)
}

// ---------------------------------------------------------------------------
// Context menu
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewerMenuAction {
    #[default]
    None,
    CopyImage,
    CopyFile,
    Delete,
    OpenInApp,
}

pub fn render_viewer_context_menu(
    canvas_resp: &egui::Response,
    ctx: &egui::Context,
    entry: &PhotoEntry,
    view: &mut ViewerZoomState,
    computed_fit_scale: f32,
    now: f64,
    show_open_in_app: bool,
) -> ViewerMenuAction {
    let mut action = ViewerMenuAction::None;

    canvas_resp.context_menu(|ui| {
        ui.set_min_width(220.0);
        if ui.button("Копировать изображение   Ctrl+C").clicked() {
            action = ViewerMenuAction::CopyImage;
            ui.close();
        }
        if ui.button("Копировать файл   Ctrl+Shift+C").clicked() {
            action = ViewerMenuAction::CopyFile;
            ui.close();
        }
        if ui.button("Копировать путь").clicked() {
            ctx.copy_text(entry.path.to_string_lossy().to_string());
            view.show_toast("Путь скопирован", now);
            ui.close();
        }
        ui.separator();
        if ui.button("Повернуть влево 90°   Ctrl+L").clicked() {
            view.rotation_quarters = (view.rotation_quarters + 3) % 4;
            ui.close();
        }
        if ui.button("Повернуть вправо 90°   Ctrl+R").clicked() {
            view.rotation_quarters = (view.rotation_quarters + 1) % 4;
            ui.close();
        }
        if ui.button("Вписать в экран   0").clicked() {
            view.reset_view();
            view.show_hud(now);
            ui.close();
        }
        if ui.button("Оригинал 100%   1").clicked() {
            view.fit_mode = false;
            view.zoom = (1.0 / computed_fit_scale).max(0.05);
            view.pan = Vec2::ZERO;
            view.show_hud(now);
            ui.close();
        }
        ui.separator();
        if show_open_in_app && ui.button("Открыть в Picasso RS").clicked() {
            action = ViewerMenuAction::OpenInApp;
            ui.close();
        }
        if ui.button("Показать в Проводнике").clicked() {
            crate::win_clipboard::reveal_in_explorer(&entry.path);
            ui.close();
        }
        if crate::archive::split_virtual_archive_path(&entry.path).is_none()
            && ui.button("Удалить в корзину   Del").clicked()
        {
            action = ViewerMenuAction::Delete;
            ui.close();
        }
        ui.separator();
        if ui
            .checkbox(&mut view.show_captions, "Показывать подписи")
            .changed()
        {
            ui.close();
        }
    });

    action
}
