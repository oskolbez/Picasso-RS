use crate::types::AppSettings;
use crate::ui::theme::{ACCENT_BLUE, TEXT_MUTED, TEXT_PRIMARY, TRAY_GREEN};
use crate::win_assoc::{
    apply_associations, open_windows_default_apps, read_current_associations, ASSOC_EXTENSIONS,
};
use eframe::egui::{self, RichText};
use std::collections::HashMap;
use std::path::PathBuf;

pub struct SettingsModalState {
    pub open: bool,
    pub assoc_checks: HashMap<String, bool>,
    pub status_msg: Option<(String, bool)>, // (message, is_error)
}

impl SettingsModalState {
    pub fn new() -> Self {
        Self {
            open: false,
            assoc_checks: read_current_associations(),
            status_msg: None,
        }
    }

    pub fn open_modal(&mut self) {
        self.assoc_checks = read_current_associations();
        self.status_msg = None;
        self.open = true;
    }
}

pub enum SettingsAction {
    None,
    SaveSettings,
    ClearThumbCache,
}

pub fn render_settings_modal(
    ctx: &egui::Context,
    state: &mut SettingsModalState,
    settings: &mut AppSettings,
) -> SettingsAction {
    let mut action = SettingsAction::None;
    if !state.open {
        return action;
    }

    let mut open = state.open;
    egui::Window::new("Настройки Picasso RS")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .fixed_size(egui::vec2(480.0, 440.0))
        .show(ctx, |ui| {
            ui.add_space(4.0);

            // Section 1: File Associations
            ui.label(
                RichText::new("АССОЦИАЦИЯ ФОРМАТОВ В WINDOWS")
                    .size(11.5)
                    .strong()
                    .color(ACCENT_BLUE),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new("Выберите форматы изображений, которые будут открываться программой по двойному клику:")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);

            egui::Grid::new("assoc_ext_grid")
                .num_columns(4)
                .spacing([18.0, 6.0])
                .show(ui, |ui| {
                    for (idx, &ext) in ASSOC_EXTENSIONS.iter().enumerate() {
                        let checked = state
                            .assoc_checks
                            .entry(ext.to_string())
                            .or_insert(false);
                        ui.checkbox(checked, ext);
                        if (idx + 1) % 4 == 0 {
                            ui.end_row();
                        }
                    }
                });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Выбрать все").clicked() {
                    for &ext in ASSOC_EXTENSIONS {
                        state.assoc_checks.insert(ext.to_string(), true);
                    }
                }
                if ui.button("Снять все").clicked() {
                    for &ext in ASSOC_EXTENSIONS {
                        state.assoc_checks.insert(ext.to_string(), false);
                    }
                }
            });

            ui.add_space(8.0);
            ui.label(
                RichText::new("Открывать файлы через:")
                    .size(12.0)
                    .color(TEXT_PRIMARY),
            );
            let prev_standalone = settings.associate_with_standalone_viewer;
            ui.horizontal(|ui| {
                ui.radio_value(
                    &mut settings.associate_with_standalone_viewer,
                    true,
                    "Picasso Viewer (быстрый оверлей поверх стола)",
                );
            });
            ui.horizontal(|ui| {
                ui.radio_value(
                    &mut settings.associate_with_standalone_viewer,
                    false,
                    "Picasso RS (основное окно с папками)",
                );
            });
            if settings.associate_with_standalone_viewer != prev_standalone {
                action = SettingsAction::SaveSettings;
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Применить ассоциации").strong()).clicked() {
                    let target_exe = resolve_target_exe(settings.associate_with_standalone_viewer);
                    match target_exe {
                        Some(exe) => match apply_associations(&state.assoc_checks, &exe) {
                            Ok(count) => {
                                state.status_msg = Some((
                                    format!("Готово! Ассоциация применена для {count} форматов."),
                                    false,
                                ));
                            }
                            Err(e) => {
                                state.status_msg = Some((format!("Ошибка: {e}"), true));
                            }
                        },
                        None => {
                            state.status_msg = Some((
                                "Не найден picasso-viewer.exe рядом с picasso-rs.exe".into(),
                                true,
                            ));
                        }
                    }
                }

                if ui
                    .button("Параметры Windows...")
                    .on_hover_text("Открыть системный выбор приложений по умолчанию, если Windows удерживает старую программу")
                    .clicked()
                {
                    open_windows_default_apps();
                }
            });

            if let Some((msg, is_err)) = &state.status_msg {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(msg)
                        .size(12.0)
                        .color(if *is_err {
                            egui::Color32::LIGHT_RED
                        } else {
                            TRAY_GREEN
                        }),
                );
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(8.0);

            // Section 2: Viewer & Cache
            ui.label(
                RichText::new("ПРОСМОТРЩИК И КЭШ")
                    .size(11.5)
                    .strong()
                    .color(ACCENT_BLUE),
            );
            ui.add_space(6.0);

            let mut dim_pct = ((settings.viewer_dim_alpha as f32) / 255.0 * 100.0).round() as u32;
            ui.horizontal(|ui| {
                ui.label("Затемнение фона в просмотрщике:");
                if ui
                    .add(egui::Slider::new(&mut dim_pct, 35..=95).suffix("%"))
                    .changed()
                {
                    settings.viewer_dim_alpha = ((dim_pct as f32) / 100.0 * 255.0).round() as u8;
                    action = SettingsAction::SaveSettings;
                }
            });

            if ui
                .checkbox(
                    &mut settings.show_exif_in_viewer,
                    "Показывать EXIF (камера, выдержка, ISO) в просмотрщике",
                )
                .changed()
            {
                action = SettingsAction::SaveSettings;
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Очистить кэш миниатюр").clicked() {
                    action = SettingsAction::ClearThumbCache;
                    state.status_msg = Some(("Кэш миниатюр очищен.".into(), false));
                }
            });
        });

    state.open = open;
    action
}

fn resolve_target_exe(standalone: bool) -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    if !standalone {
        return Some(current);
    }
    let dir = current.parent()?;
    let viewer = dir.join("picasso-viewer.exe");
    if viewer.exists() {
        Some(viewer)
    } else {
        None
    }
}
