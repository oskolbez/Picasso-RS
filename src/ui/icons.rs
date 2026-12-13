use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Response, Sense, Stroke, Vec2};

pub fn icon_button(
    ui: &mut egui::Ui,
    size: Vec2,
    tooltip: &str,
    enabled: bool,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);

    let bg = if !enabled {
        Color32::TRANSPARENT
    } else if resp.is_pointer_button_down_on() {
        Color32::from_rgba_unmultiplied(255, 255, 255, 45)
    } else if resp.hovered() {
        Color32::from_rgba_unmultiplied(255, 255, 255, 26)
    } else {
        Color32::TRANSPARENT
    };

    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(5), bg);
    }

    let fg = if !enabled {
        Color32::from_rgb(95, 95, 100)
    } else if resp.hovered() {
        Color32::WHITE
    } else {
        Color32::from_rgb(215, 215, 220)
    };

    draw(ui.painter(), rect, fg);
    resp.on_hover_text(tooltip)
}

pub fn draw_chevron_left(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let dx = 3.5;
    let dy = 6.0;
    let stroke = Stroke::new(1.8, color);
    painter.line_segment([Pos2::new(c.x + dx, c.y - dy), Pos2::new(c.x - dx, c.y)], stroke);
    painter.line_segment([Pos2::new(c.x - dx, c.y), Pos2::new(c.x + dx, c.y + dy)], stroke);
}

pub fn draw_chevron_right(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let dx = 3.5;
    let dy = 6.0;
    let stroke = Stroke::new(1.8, color);
    painter.line_segment([Pos2::new(c.x - dx, c.y - dy), Pos2::new(c.x + dx, c.y)], stroke);
    painter.line_segment([Pos2::new(c.x + dx, c.y), Pos2::new(c.x - dx, c.y + dy)], stroke);
}

pub fn draw_close(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let d = 5.0;
    let stroke = Stroke::new(1.8, color);
    painter.line_segment([Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)], stroke);
    painter.line_segment([Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)], stroke);
}

pub fn draw_fullscreen(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let o = 5.5;
    let l = 3.5;
    let s = Stroke::new(1.6, color);
    // Top-left
    painter.line_segment([Pos2::new(c.x - o, c.y - o + l), Pos2::new(c.x - o, c.y - o)], s);
    painter.line_segment([Pos2::new(c.x - o, c.y - o), Pos2::new(c.x - o + l, c.y - o)], s);
    // Top-right
    painter.line_segment([Pos2::new(c.x + o - l, c.y - o), Pos2::new(c.x + o, c.y - o)], s);
    painter.line_segment([Pos2::new(c.x + o, c.y - o), Pos2::new(c.x + o, c.y - o + l)], s);
    // Bottom-left
    painter.line_segment([Pos2::new(c.x - o, c.y + o - l), Pos2::new(c.x - o, c.y + o)], s);
    painter.line_segment([Pos2::new(c.x - o, c.y + o), Pos2::new(c.x - o + l, c.y + o)], s);
    // Bottom-right
    painter.line_segment([Pos2::new(c.x + o - l, c.y + o), Pos2::new(c.x + o, c.y + o)], s);
    painter.line_segment([Pos2::new(c.x + o, c.y + o), Pos2::new(c.x + o, c.y + o - l)], s);
}

pub fn draw_star(painter: &egui::Painter, rect: Rect, color: Color32, filled: bool) {
    let c = rect.center();
    let r_out = 6.5_f32;
    let r_in = 2.8_f32;
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let angle = -std::f32::consts::FRAC_PI_2 + (i as f32) * std::f32::consts::PI / 5.0;
        let r = if i % 2 == 0 { r_out } else { r_in };
        pts.push(Pos2::new(c.x + r * angle.cos(), c.y + r * angle.sin()));
    }
    if filled {
        painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
    } else {
        pts.push(pts[0]);
        painter.add(egui::Shape::line(pts, Stroke::new(1.4, color)));
    }
}

pub fn draw_plus_or_check(painter: &egui::Painter, rect: Rect, color: Color32, checked: bool) {
    let c = rect.center();
    let s = Stroke::new(1.8, color);
    if checked {
        painter.line_segment([Pos2::new(c.x - 4.5, c.y), Pos2::new(c.x - 1.5, c.y + 3.5)], s);
        painter.line_segment([Pos2::new(c.x - 1.5, c.y + 3.5), Pos2::new(c.x + 5.0, c.y - 4.0)], s);
    } else {
        painter.line_segment([Pos2::new(c.x - 5.0, c.y), Pos2::new(c.x + 5.0, c.y)], s);
        painter.line_segment([Pos2::new(c.x, c.y - 5.0), Pos2::new(c.x, c.y + 5.0)], s);
    }
}
