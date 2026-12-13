use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Visuals};

pub const BG_DARKEST: Color32 = Color32::from_rgb(24, 24, 24);
pub const BG_BAR: Color32 = Color32::from_rgb(30, 30, 30);
pub const BG_CANVAS: Color32 = Color32::from_rgb(35, 35, 35);
pub const BG_PANEL: Color32 = Color32::from_rgb(44, 44, 44);
pub const BG_CARD: Color32 = Color32::from_rgb(49, 49, 49);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(62, 62, 62);
pub const ACCENT_BLUE: Color32 = Color32::from_rgb(74, 144, 226);
pub const STAR_GOLD: Color32 = Color32::from_rgb(245, 184, 46);
pub const TRAY_GREEN: Color32 = Color32::from_rgb(82, 183, 136);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(232, 232, 232);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(156, 156, 156);

pub fn setup_fonts_and_theme(ctx: &egui::Context) {
    // Load Windows Segoe UI + Segoe UI Symbol for crisp Cyrillic, Latin & symbols
    let mut fonts = FontDefinitions::default();
    if let Ok(bytes) = std::fs::read("C:\\Windows\\Fonts\\segoeui.ttf") {
        fonts.font_data.insert(
            "segoe_ui".to_owned(),
            std::sync::Arc::new(FontData::from_owned(bytes)),
        );
        if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
            family.insert(0, "segoe_ui".to_owned());
        }
    }
    if let Ok(bytes) = std::fs::read("C:\\Windows\\Fonts\\seguisym.ttf") {
        fonts.font_data.insert(
            "segoe_sym".to_owned(),
            std::sync::Arc::new(FontData::from_owned(bytes)),
        );
        if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
            family.push("segoe_sym".to_owned());
        }
    }
    ctx.set_fonts(fonts);

    let mut visuals = Visuals::dark();
    visuals.window_fill = BG_PANEL;
    visuals.panel_fill = BG_PANEL;
    visuals.extreme_bg_color = BG_DARKEST;
    visuals.faint_bg_color = BG_CARD;
    visuals.code_bg_color = BG_BAR;

    visuals.widgets.noninteractive.bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);

    visuals.widgets.inactive.bg_fill = BG_CARD;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(3);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(64, 64, 64);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_BLUE);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(3);

    visuals.widgets.active.bg_fill = Color32::from_rgb(56, 94, 140);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_BLUE);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(3);

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(74, 144, 226, 90);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT_BLUE);

    ctx.set_visuals(visuals);
}

pub struct ViewerZoomState {
    pub zoom: f32,
    pub pan: egui::Vec2,
    pub fit_mode: bool,
    pub hud_until: f64,
    pub detent_lock_until: f64,
    pub detent_dir: i8,
    pub show_captions: bool,
    pub rotation_quarters: u8,
    pub toast_text: String,
    pub toast_until: f64,
}

impl Default for ViewerZoomState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            fit_mode: true,
            hud_until: 0.0,
            detent_lock_until: 0.0,
            detent_dir: 0,
            show_captions: true,
            rotation_quarters: 0,
            toast_text: String::new(),
            toast_until: 0.0,
        }
    }
}

impl ViewerZoomState {
    pub fn reset(&mut self) {
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.fit_mode = true;
        self.detent_lock_until = 0.0;
        self.detent_dir = 0;
        self.rotation_quarters = 0;
    }

    pub fn reset_view(&mut self) {
        self.reset();
    }

    pub fn show_hud(&mut self, now: f64) {
        self.hud_until = now + 1.15;
    }

    pub fn show_toast(&mut self, msg: impl Into<String>, now: f64) {
        self.toast_text = msg.into();
        self.toast_until = now + 1.5;
    }

    /// Zooms by `factor` while snapping and pausing at two anchor stops:
    /// fit-to-screen (`zoom == 1.0`) and 1:1 actual pixels (`zoom == 1.0 / fit_scale`).
    pub fn apply_zoom_step(
        &mut self,
        factor: f32,
        fit_scale: f32,
        now: f64,
        is_wheel_inertia: bool,
    ) {
        let dir: i8 = if factor > 1.0001 {
            1
        } else if factor < 0.9999 {
            -1
        } else {
            return;
        };

        self.show_hud(now);

        if is_wheel_inertia && now < self.detent_lock_until && dir == self.detent_dir {
            return;
        }

        let old_zoom = if self.fit_mode { 1.0 } else { self.zoom };
        let new_zoom = (old_zoom * factor).clamp(0.05, 20.0);

        let z_fit = 1.0_f32;
        let z_100 = (1.0 / fit_scale.max(0.01)).clamp(0.05, 20.0);
        let anchors = [z_fit, z_100];
        let eps = 0.002_f32;

        if dir > 0 {
            let hit = anchors
                .iter()
                .copied()
                .filter(|&a| old_zoom < a - eps && new_zoom >= a - eps)
                .fold(None::<f32>, |acc, a| Some(acc.map_or(a, |m| m.min(a))));
            if let Some(target) = hit {
                self.zoom = target;
                self.fit_mode = (target - z_fit).abs() < 1e-4;
                if self.fit_mode {
                    self.pan = egui::Vec2::ZERO;
                }
                self.detent_lock_until = now + 0.25;
                self.detent_dir = 1;
                return;
            }
        } else {
            let hit = anchors
                .iter()
                .copied()
                .filter(|&a| old_zoom > a + eps && new_zoom <= a + eps)
                .fold(None::<f32>, |acc, a| Some(acc.map_or(a, |m| m.max(a))));
            if let Some(target) = hit {
                self.zoom = target;
                self.fit_mode = (target - z_fit).abs() < 1e-4;
                if self.fit_mode {
                    self.pan = egui::Vec2::ZERO;
                }
                self.detent_lock_until = now + 0.25;
                self.detent_dir = -1;
                return;
            }
        }

        self.fit_mode = false;
        self.zoom = new_zoom;
        self.detent_lock_until = 0.0;
        self.detent_dir = 0;
    }
}

pub fn draw_zoom_hud(
    ctx: &egui::Context,
    painter: &egui::Painter,
    center: egui::Pos2,
    effective_zoom_pct: f32,
    hud_until: f64,
    now: f64,
) {
    if now >= hud_until {
        return;
    }
    ctx.request_repaint();
    let remaining = (hud_until - now) as f32;
    let alpha = (remaining / 0.35).clamp(0.0, 1.0);
    let bg_a = (195.0 * alpha).round() as u8;
    let border_a = (42.0 * alpha).round() as u8;
    let text_a = (255.0 * alpha).round() as u8;

    let hud_rect = egui::Rect::from_center_size(center, egui::Vec2::new(104.0, 42.0));
    painter.rect_filled(
        hud_rect,
        CornerRadius::same(10),
        Color32::from_rgba_unmultiplied(18, 20, 24, bg_a),
    );
    painter.rect_stroke(
        hud_rect,
        CornerRadius::same(10),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, border_a)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        hud_rect.center(),
        egui::Align2::CENTER_CENTER,
        format!("{:.0}%", effective_zoom_pct),
        egui::FontId::proportional(19.0),
        Color32::from_rgba_unmultiplied(245, 247, 250, text_a),
    );
}

pub fn draw_viewer_toast(
    ctx: &egui::Context,
    painter: &egui::Painter,
    top_center: egui::Pos2,
    text: &str,
    toast_until: f64,
    now: f64,
) {
    if now >= toast_until || text.is_empty() {
        return;
    }
    ctx.request_repaint();
    let remaining = (toast_until - now) as f32;
    let alpha = (remaining / 0.35).clamp(0.0, 1.0);
    let w = (text.chars().count() as f32 * 8.2 + 32.0).clamp(140.0, 420.0);
    let rect = egui::Rect::from_center_size(top_center, egui::Vec2::new(w, 32.0));
    painter.rect_filled(
        rect,
        CornerRadius::same(8),
        Color32::from_rgba_unmultiplied(24, 28, 36, (210.0 * alpha).round() as u8),
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(74, 144, 226, (160.0 * alpha).round() as u8),
        ),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(12.5),
        Color32::from_rgba_unmultiplied(240, 244, 248, (255.0 * alpha).round() as u8),
    );
}

pub fn paint_rotated_tile(
    painter: &egui::Painter,
    tex_id: egui::TextureId,
    tile_rect: egui::Rect,
    pivot: egui::Pos2,
    rot_quarters: u8,
) {
    let q = rot_quarters % 4;
    if q == 0 {
        painter.image(
            tex_id,
            tile_rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        return;
    }
    let rot = |p: egui::Pos2| -> egui::Pos2 {
        let r = p - pivot;
        match q {
            1 => egui::Pos2::new(pivot.x - r.y, pivot.y + r.x),
            2 => egui::Pos2::new(pivot.x - r.x, pivot.y - r.y),
            _ => egui::Pos2::new(pivot.x + r.y, pivot.y - r.x),
        }
    };
    let mut mesh = egui::Mesh::with_texture(tex_id);
    let corners = [
        (tile_rect.left_top(), egui::Pos2::new(0.0, 0.0)),
        (tile_rect.right_top(), egui::Pos2::new(1.0, 0.0)),
        (tile_rect.right_bottom(), egui::Pos2::new(1.0, 1.0)),
        (tile_rect.left_bottom(), egui::Pos2::new(0.0, 1.0)),
    ];
    for (p, uv) in corners {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: rot(p),
            uv,
            color: Color32::WHITE,
        });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
}
