use crate::thumb_manager::ThumbManager;
use crate::types::PhotoEntry;
pub use crate::ui::theme::ViewerZoomState as ViewerState;
use crate::ui::viewer_core::{
    apply_view_controls, draw_viewer_hud, paint_full_image, read_viewer_keys,
    render_viewer_context_menu, render_viewer_pill, viewer_geometry, ViewerImageManager,
    ViewerMenuAction, ViewerPillAction, ViewerPillOptions, ViewerTransform,
};
use eframe::egui::{self, Color32, Sense};
use std::time::Duration;

pub enum ViewerAction {
    None,
    Close,
    GoTo(usize),
    PrevContainer,
    NextContainer,
    ToggleStar(usize),
    ToggleTray(usize),
    ToggleFullscreen,
    Delete(usize),
    CopyImage(usize),
    CopyFile(usize),
}

pub fn render_viewer_overlay(
    ctx: &egui::Context,
    photos: &[PhotoEntry],
    filtered_indices: &[usize],
    current_f_idx: usize,
    viewer_state: &mut ViewerState,
    viewer_mgr: &mut ViewerImageManager,
    thumb_mgr: &mut ThumbManager,
    dim_alpha: u8,
    show_exif: bool,
) -> ViewerAction {
    let mut action = ViewerAction::None;
    let total = filtered_indices.len();
    if total == 0 || current_f_idx >= total {
        return ViewerAction::Close;
    }

    let max_tex_side = ctx.input(|i| i.max_texture_side).clamp(2048, 16384) as u32;
    let photo_idx = filtered_indices[current_f_idx];
    let entry = &photos[photo_idx];

    // Prefetch adjacent images at full native resolution
    if current_f_idx + 1 < total {
        viewer_mgr.prefetch(&photos[filtered_indices[current_f_idx + 1]], max_tex_side);
    }
    if current_f_idx + 2 < total {
        viewer_mgr.prefetch(&photos[filtered_indices[current_f_idx + 2]], max_tex_side);
    }
    if current_f_idx > 0 {
        viewer_mgr.prefetch(&photos[filtered_indices[current_f_idx - 1]], max_tex_side);
    }

    let keys = read_viewer_keys(ctx);

    if keys.toggle_fullscreen {
        action = ViewerAction::ToggleFullscreen;
    }
    if keys.close {
        action = ViewerAction::Close;
    } else if keys.go_prev {
        viewer_state.reset_view();
        if current_f_idx > 0 {
            action = ViewerAction::GoTo(current_f_idx - 1);
        } else {
            action = ViewerAction::PrevContainer;
        }
    } else if keys.go_next {
        viewer_state.reset_view();
        if current_f_idx + 1 < total {
            action = ViewerAction::GoTo(current_f_idx + 1);
        } else {
            action = ViewerAction::NextContainer;
        }
    }
    if keys.toggle_star {
        action = ViewerAction::ToggleStar(photo_idx);
    }
    if keys.delete {
        action = ViewerAction::Delete(photo_idx);
    }
    if keys.toggle_tray {
        action = ViewerAction::ToggleTray(photo_idx);
    }
    if keys.zoom_fit {
        viewer_state.reset_view();
        viewer_state.show_hud(keys.now);
    }
    if keys.rotate_left {
        viewer_state.rotation_quarters = (viewer_state.rotation_quarters + 3) % 4;
    }
    if keys.rotate_right {
        viewer_state.rotation_quarters = (viewer_state.rotation_quarters + 1) % 4;
    }
    if keys.copy_image {
        action = ViewerAction::CopyImage(photo_idx);
    }
    if keys.copy_file {
        action = ViewerAction::CopyFile(photo_idx);
    }

    let screen_rect = ctx.content_rect();

    egui::Area::new(egui::Id::NULL.with("picasso_viewer_overlay"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen_rect.min)
        .show(ctx, |ui| {
            ui.set_min_size(screen_rect.size());
            ui.set_max_size(screen_rect.size());

            // Picasso-style translucent dark veil over the underlying grid
            ui.painter().rect_filled(
                screen_rect,
                0.0,
                Color32::from_rgba_unmultiplied(10, 10, 14, dim_alpha),
            );

            let geom = viewer_geometry(screen_rect);
            let canvas_resp = ui.interact(
                screen_rect,
                ui.scope_id().with("viewer_canvas"),
                Sense::click_and_drag(),
            );

            // Request full image (or fall back to thumbnail while decoding)
            let full_opt = viewer_mgr.get_or_request(entry, true, max_tex_side);

            let mut transform = ViewerTransform::empty(&geom);
            let mut image_draw_rect: Option<egui::Rect> = None;
            let mut exif_summary = None;
            let mut dims_wh = (entry.width, entry.height);

            if let Some(full) = full_opt {
                dims_wh = (full.orig_w, full.orig_h);
                exif_summary = Some(full.exif.clone());
                transform = apply_view_controls(
                    viewer_state,
                    &geom,
                    full.orig_w,
                    full.orig_h,
                    &keys,
                    &canvas_resp,
                    ctx,
                    false,
                );
                image_draw_rect = Some(transform.shadow_rect);

                // Subtle drop shadow under floating photo (Picasso style)
                ui.painter().rect_filled(
                    transform
                        .shadow_rect
                        .translate(egui::Vec2::new(0.0, 6.0))
                        .expand(4.0),
                    egui::CornerRadius::same(2),
                    Color32::from_rgba_unmultiplied(0, 0, 0, 140),
                );

                let painter = ui.painter_at(screen_rect);
                if let Some(wait_ms) = paint_full_image(
                    &painter,
                    screen_rect,
                    full,
                    &transform,
                    viewer_state.rotation_quarters,
                    keys.now,
                ) {
                    ctx.request_repaint_after(Duration::from_millis(wait_ms as u64));
                }
            } else if let Some(thumb) = thumb_mgr.get_or_request(entry, ui.ctx()) {
                let tex_size = thumb.size_vec2();
                let fit_scale = (geom.avail_w / tex_size.x).min(geom.avail_h / tex_size.y);
                let draw_rect = egui::Rect::from_center_size(geom.view_center, tex_size * fit_scale);
                image_draw_rect = Some(draw_rect);
                ui.painter_at(screen_rect).image(
                    thumb.id(),
                    draw_rect,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else if viewer_mgr.is_failed(entry.id) {
                ui.painter().text(
                    geom.view_center,
                    egui::Align2::CENTER_CENTER,
                    "Не удалось декодировать изображение",
                    egui::FontId::proportional(15.0),
                    crate::ui::theme::TEXT_MUTED,
                );
            } else {
                ui.painter().text(
                    geom.view_center,
                    egui::Align2::CENTER_CENTER,
                    "Загрузка...",
                    egui::FontId::proportional(15.0),
                    crate::ui::theme::TEXT_MUTED,
                );
            }

            draw_viewer_hud(
                ctx,
                ui.painter(),
                &geom,
                transform.effective_zoom_pct,
                viewer_state,
                keys.now,
            );

            match render_viewer_context_menu(
                &canvas_resp,
                ctx,
                entry,
                viewer_state,
                transform.fit_scale,
                keys.now,
                false,
            ) {
                ViewerMenuAction::None => {}
                ViewerMenuAction::CopyImage => action = ViewerAction::CopyImage(photo_idx),
                ViewerMenuAction::CopyFile => action = ViewerAction::CopyFile(photo_idx),
                ViewerMenuAction::Delete => action = ViewerAction::Delete(photo_idx),
                ViewerMenuAction::OpenInApp => {}
            }

            let (pill_action, pill_interacted) = render_viewer_pill(
                ui,
                viewer_state,
                geom.pill_rect,
                ViewerPillOptions {
                    current_f_idx,
                    total,
                    entry,
                    dims_wh,
                    exif_summary: exif_summary.as_ref(),
                    show_exif,
                    effective_zoom_pct: transform.effective_zoom_pct,
                    computed_fit_scale: transform.fit_scale,
                    show_fullscreen: true,
                    show_tray_star: true,
                    show_open_in_app: false,
                },
                keys.now,
            );

            match pill_action {
                ViewerPillAction::None => {}
                ViewerPillAction::Prev => {
                    viewer_state.reset_view();
                    action = if current_f_idx > 0 {
                        ViewerAction::GoTo(current_f_idx - 1)
                    } else {
                        ViewerAction::PrevContainer
                    };
                }
                ViewerPillAction::Next => {
                    viewer_state.reset_view();
                    action = if current_f_idx + 1 < total {
                        ViewerAction::GoTo(current_f_idx + 1)
                    } else {
                        ViewerAction::NextContainer
                    };
                }
                ViewerPillAction::Close => action = ViewerAction::Close,
                ViewerPillAction::ToggleFullscreen => action = ViewerAction::ToggleFullscreen,
                ViewerPillAction::ToggleTray => action = ViewerAction::ToggleTray(photo_idx),
                ViewerPillAction::ToggleStar => action = ViewerAction::ToggleStar(photo_idx),
                ViewerPillAction::OpenInApp => {}
            }

            // Click on dark backdrop outside the photo & pill closes viewer
            if !pill_interacted && canvas_resp.clicked() {
                if let Some(pos) = canvas_resp.interact_pointer_pos() {
                    let on_image = image_draw_rect.map(|r| r.contains(pos)).unwrap_or(false);
                    let on_pill = geom.pill_rect.contains(pos);
                    if !on_image && !on_pill {
                        action = ViewerAction::Close;
                    }
                }
            }
        });

    action
}
