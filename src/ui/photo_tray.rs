use crate::thumb_manager::ThumbManager;
use crate::types::PhotoEntry;
use crate::ui::theme::{BG_CARD, BORDER_SUBTLE, TEXT_MUTED, TEXT_PRIMARY, TRAY_GREEN};
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Vec2};

pub enum TrayAction {
    None,
    Remove(usize),
    ClearAll,
    ExportToFolder,
    JumpTo(usize),
}

pub fn render_photo_tray(
    ui: &mut egui::Ui,
    photos: &[PhotoEntry],
    tray_indices: &[usize],
    thumb_mgr: &mut ThumbManager,
) -> TrayAction {
    let mut action = TrayAction::None;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Лоток ({})", tray_indices.len()))
                .size(12.5)
                .strong()
                .color(TRAY_GREEN),
        );
        ui.separator();

        if ui
            .add_enabled(!tray_indices.is_empty(), egui::Button::new("Экспорт в папку..."))
            .clicked()
        {
            action = TrayAction::ExportToFolder;
        }
        if ui
            .add_enabled(!tray_indices.is_empty(), egui::Button::new("Очистить"))
            .clicked()
        {
            action = TrayAction::ClearAll;
        }

        ui.separator();

        egui::ScrollArea::horizontal()
            .id_salt("photo_tray_scroll")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                    for &photo_idx in tray_indices {
                        let Some(entry) = photos.get(photo_idx) else {
                            continue;
                        };
                        let thumb_sz = 38.0_f32;
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::splat(thumb_sz), Sense::click());
                        let painter = ui.painter_at(rect);
                        painter.rect_filled(rect, CornerRadius::same(2), BG_CARD);

                        if let Some(tex) = thumb_mgr.get_or_request(entry, ui.ctx()) {
                            let tex_size = tex.size_vec2();
                            let scale = (rect.width() / tex_size.x)
                                .min(rect.height() / tex_size.y)
                                .min(1.0);
                            let draw_rect = Rect::from_center_size(rect.center(), tex_size * scale);
                            painter.image(
                                tex.id(),
                                draw_rect,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        }
                        painter.rect_stroke(
                            rect,
                            CornerRadius::same(2),
                            Stroke::new(1.0, BORDER_SUBTLE),
                            egui::StrokeKind::Inside,
                        );

                        if resp.hovered() {
                            let close_rect = Rect::from_min_size(
                                Pos2::new(rect.max.x - 14.0, rect.min.y + 1.0),
                                Vec2::splat(13.0),
                            );
                            let close_resp = ui.interact(
                                close_rect,
                                ui.scope_id().with(("tray_rm", entry.id)),
                                Sense::click(),
                            );
                            painter.rect_filled(
                                close_rect,
                                CornerRadius::same(2),
                                Color32::from_rgba_unmultiplied(0, 0, 0, 190),
                            );
                            painter.text(
                                close_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "×",
                                egui::FontId::proportional(11.0),
                                TEXT_PRIMARY,
                            );
                            if close_resp.clicked() {
                                action = TrayAction::Remove(photo_idx);
                            } else if resp.clicked() {
                                action = TrayAction::JumpTo(photo_idx);
                            }
                        } else if resp.clicked() {
                            action = TrayAction::JumpTo(photo_idx);
                        }

                        resp.on_hover_text(&entry.name);
                    }
                    if tray_indices.is_empty() {
                        ui.label(
                            RichText::new("Нажмите + на фото или T, чтобы собрать снимки в лоток")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    }
                });
            });
    });

    action
}
