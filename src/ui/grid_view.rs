use crate::thumb_manager::ThumbManager;
use crate::types::{format_file_size, PhotoEntry};
use crate::ui::theme::{
    ACCENT_BLUE, BG_CANVAS, BG_CARD, BORDER_SUBTLE, STAR_GOLD, TEXT_MUTED, TEXT_PRIMARY,
};
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use std::path::PathBuf;

pub enum GridAction {
    None,
    Select(usize),
    OpenViewer(usize),
    ToggleStar(usize),
    ToggleTray(usize),
    RevealInExplorer(usize),
    CopyImage(usize),
    CopyFile(usize),
    Delete(usize),
    OpenFolder(PathBuf),
    GoUpFolder,
}

pub fn render_grid(
    ui: &mut egui::Ui,
    photos: &[PhotoEntry],
    filtered_indices: &[usize],
    subfolders: &[PathBuf],
    has_parent: bool,
    thumb_size: f32,
    selected_filtered_idx: Option<usize>,
    thumb_manager: &mut ThumbManager,
) -> GridAction {
    let mut action = GridAction::None;

    if filtered_indices.is_empty() && subfolders.is_empty() && !has_parent {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Нет изображений, подходящих под фильтр, или папка пуста")
                    .size(14.0)
                    .color(TEXT_MUTED),
            );
        });
        return action;
    }

    let avail_width = ui.available_width().max(thumb_size + 16.0);
    let spacing = 10.0_f32;
    let cell_w = thumb_size;
    let footer_h = 20.0_f32;
    let cell_h = thumb_size + footer_h;

    let cols = ((avail_width + spacing) / (cell_w + spacing))
        .floor()
        .max(1.0) as usize;
    let total_rows = filtered_indices.len().div_ceil(cols);

    egui::ScrollArea::vertical()
        .id_salt("photo_grid_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Folder navigation strip (like Explorer)
            if has_parent || !subfolders.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                    if has_parent {
                        let up_btn = egui::Button::new(
                            RichText::new("⬆  .. (Вверх)").size(12.5).color(TEXT_PRIMARY),
                        )
                        .fill(BG_CARD)
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .min_size(Vec2::new(110.0, 32.0));
                        if ui.add(up_btn).clicked() {
                            action = GridAction::GoUpFolder;
                        }
                    }
                    for folder in subfolders {
                        let name = folder
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| folder.to_string_lossy().into_owned());
                        let label = truncate_name(&name, 24);
                        let btn = egui::Button::new(
                            RichText::new(format!("📁  {label}"))
                                .size(12.5)
                                .color(TEXT_PRIMARY),
                        )
                        .fill(BG_CARD)
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .min_size(Vec2::new(140.0, 32.0));
                        let resp = ui.add(btn);
                        if resp.clicked() {
                            action = GridAction::OpenFolder(folder.clone());
                        }
                        resp.on_hover_text(name);
                    }
                });

                if !filtered_indices.is_empty() {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                }
            }

            if filtered_indices.is_empty() {
                if !subfolders.is_empty() {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new("В этой папке нет изображений — откройте одну из подпапок выше")
                            .size(13.0)
                            .color(TEXT_MUTED),
                    );
                }
                return;
            }

            // Virtualized rows inside the scroll area
            let row_height = cell_h + spacing;
            let clip_rect = ui.clip_rect();
            let (full_rect, _) = ui.allocate_exact_size(
                Vec2::new(avail_width, (total_rows as f32) * row_height),
                Sense::hover(),
            );

            let visible_top = (clip_rect.min.y - full_rect.min.y).max(0.0);
            let visible_bottom = (clip_rect.max.y - full_rect.min.y).max(0.0);
            let first_row = ((visible_top / row_height).floor() as usize).min(total_rows);
            let last_row = ((visible_bottom / row_height).ceil() as usize).min(total_rows);

            for row in first_row..last_row {
                let start = row * cols;
                let end = (start + cols).min(filtered_indices.len());
                let row_y = full_rect.min.y + (row as f32) * row_height;

                for (col_idx, f_idx) in (start..end).enumerate() {
                    let photo_idx = filtered_indices[f_idx];
                    let entry = &photos[photo_idx];
                    let is_selected = selected_filtered_idx == Some(f_idx);

                    let cell_x = full_rect.min.x + (col_idx as f32) * (cell_w + spacing);
                    let rect = Rect::from_min_size(Pos2::new(cell_x, row_y), Vec2::new(cell_w, cell_h));
                    let resp = ui.interact(
                        rect,
                        ui.scope_id().with(("cell", entry.id)),
                        Sense::click(),
                    );

                    let painter = ui.painter_at(rect);
                    let thumb_rect = Rect::from_min_size(rect.min, Vec2::new(cell_w, thumb_size));

                    // Card background
                    painter.rect_filled(thumb_rect, CornerRadius::same(2), BG_CARD);

                    // Draw thumbnail or placeholder
                    if let Some(tex) = thumb_manager.get_or_request(entry, ui.ctx()) {
                        let tex_size = tex.size_vec2();
                        let scale = (thumb_rect.width() / tex_size.x)
                            .min(thumb_rect.height() / tex_size.y)
                            .min(1.0);
                        let draw_size = tex_size * scale;
                        let draw_rect = Rect::from_center_size(thumb_rect.center(), draw_size);
                        painter.image(
                            tex.id(),
                            draw_rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        painter.rect_filled(
                            thumb_rect.shrink(6.0),
                            CornerRadius::same(2),
                            BG_CANVAS,
                        );
                    }

                    // Border (selection or hover)
                    let border_stroke = if is_selected {
                        Stroke::new(2.0, ACCENT_BLUE)
                    } else if resp.hovered() {
                        Stroke::new(1.5, Color32::from_rgb(130, 130, 130))
                    } else {
                        Stroke::new(1.0, BORDER_SUBTLE)
                    };
                    painter.rect_stroke(
                        thumb_rect,
                        CornerRadius::same(2),
                        border_stroke,
                        egui::StrokeKind::Inside,
                    );

                    // Top-right Star badge
                    let star_rect = Rect::from_min_size(
                        Pos2::new(thumb_rect.max.x - 24.0, thumb_rect.min.y + 4.0),
                        Vec2::new(20.0, 20.0),
                    );
                    let star_resp = ui.interact(
                        star_rect,
                        ui.scope_id().with(("star", entry.id)),
                        Sense::click(),
                    );
                    if entry.starred || resp.hovered() || star_resp.hovered() {
                        let bg = Color32::from_rgba_unmultiplied(20, 20, 20, 170);
                        painter.rect_filled(star_rect, CornerRadius::same(3), bg);
                        let color = if entry.starred {
                            STAR_GOLD
                        } else {
                            Color32::from_rgb(175, 175, 175)
                        };
                        painter.text(
                            star_rect.center(),
                            Align2::CENTER_CENTER,
                            if entry.starred { "★" } else { "☆" },
                            FontId::proportional(14.0),
                            color,
                        );
                    }

                    // Top-left Tray badge
                    let tray_rect = Rect::from_min_size(
                        Pos2::new(thumb_rect.min.x + 4.0, thumb_rect.min.y + 4.0),
                        Vec2::new(20.0, 20.0),
                    );
                    let tray_resp = ui.interact(
                        tray_rect,
                        ui.scope_id().with(("tray", entry.id)),
                        Sense::click(),
                    );
                    if entry.in_tray || resp.hovered() || tray_resp.hovered() {
                        let bg = if entry.in_tray {
                            Color32::from_rgba_unmultiplied(35, 90, 65, 220)
                        } else {
                            Color32::from_rgba_unmultiplied(20, 20, 20, 170)
                        };
                        painter.rect_filled(tray_rect, CornerRadius::same(3), bg);
                        painter.text(
                            tray_rect.center(),
                            Align2::CENTER_CENTER,
                            if entry.in_tray { "✓" } else { "+" },
                            FontId::proportional(13.0),
                            if entry.in_tray { Color32::WHITE } else { TEXT_PRIMARY },
                        );
                    }

                    // Filename footer
                    let footer_rect = Rect::from_min_size(
                        Pos2::new(rect.min.x, thumb_rect.max.y + 2.0),
                        Vec2::new(cell_w, footer_h - 2.0),
                    );
                    let truncated = truncate_name(&entry.name, (cell_w / 7.0) as usize);
                    painter.text(
                        Pos2::new(footer_rect.center().x, footer_rect.center().y),
                        Align2::CENTER_CENTER,
                        truncated,
                        FontId::proportional(11.5),
                        if is_selected { Color32::WHITE } else { TEXT_MUTED },
                    );

                    // Interactions
                    if star_resp.clicked() {
                        action = GridAction::ToggleStar(photo_idx);
                    } else if tray_resp.clicked() {
                        action = GridAction::ToggleTray(photo_idx);
                    } else if resp.double_clicked() {
                        action = GridAction::OpenViewer(f_idx);
                    } else if resp.clicked() {
                        action = GridAction::Select(f_idx);
                    }

                    // Hover tooltip with dimensions & file size
                    resp.clone().on_hover_ui_at_pointer(|ui| {
                        ui.label(RichText::new(&entry.name).strong());
                        let dims = if entry.width > 0 {
                            format!("{} × {} px  •  {}", entry.width, entry.height, format_file_size(entry.size))
                        } else {
                            format_file_size(entry.size)
                        };
                        ui.label(RichText::new(dims).size(11.5).color(TEXT_MUTED));
                    });

                    // Right-click context menu
                    resp.context_menu(|ui| {
                        if ui.button("Открыть просмотр (Enter)").clicked() {
                            action = GridAction::OpenViewer(f_idx);
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Копировать изображение").clicked() {
                            action = GridAction::CopyImage(photo_idx);
                            ui.close();
                        }
                        if ui.button("Копировать файл").clicked() {
                            action = GridAction::CopyFile(photo_idx);
                            ui.close();
                        }
                        if ui.button("Копировать путь").clicked() {
                            ui.ctx().copy_text(entry.path.to_string_lossy().to_string());
                            ui.close();
                        }
                        ui.separator();
                        let star_lbl = if entry.starred {
                            "Убрать звезду (Space)"
                        } else {
                            "Пометить звездой (Space)"
                        };
                        if ui.button(star_lbl).clicked() {
                            action = GridAction::ToggleStar(photo_idx);
                            ui.close();
                        }
                        let tray_lbl = if entry.in_tray {
                            "Убрать из лотка (T)"
                        } else {
                            "Добавить в лоток (T)"
                        };
                        if ui.button(tray_lbl).clicked() {
                            action = GridAction::ToggleTray(photo_idx);
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Показать в Проводнике").clicked() {
                            action = GridAction::RevealInExplorer(photo_idx);
                            ui.close();
                        }
                        if crate::archive::split_virtual_archive_path(&entry.path).is_none()
                            && ui.button("Удалить в корзину").clicked()
                        {
                            action = GridAction::Delete(photo_idx);
                            ui.close();
                        }
                    });
                }
            }
        });

    action
}

fn truncate_name(name: &str, max_chars: usize) -> String {
    let max_c = max_chars.max(10);
    let count = name.chars().count();
    if count <= max_c {
        return name.to_owned();
    }
    let keep = max_c.saturating_sub(1);
    let mut s: String = name.chars().take(keep).collect();
    s.push('…');
    s
}
