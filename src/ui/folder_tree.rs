use crate::folder_scanner::{list_subdirectories, list_windows_drives};
use crate::ui::theme::{ACCENT_BLUE, TEXT_MUTED, TEXT_PRIMARY};
use eframe::egui::{self, RichText};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub struct FolderTreeState {
    drives: Vec<PathBuf>,
    quick_access: Vec<(&'static str, PathBuf)>,
    expanded: HashSet<PathBuf>,
    children_cache: HashMap<PathBuf, Vec<PathBuf>>,
}

impl FolderTreeState {
    pub fn new() -> Self {
        let mut quick_access = Vec::new();
        if let Some(p) = dirs::picture_dir() {
            quick_access.push(("Изображения", p));
        }
        if let Some(p) = dirs::desktop_dir() {
            quick_access.push(("Рабочий стол", p));
        }
        if let Some(p) = dirs::document_dir() {
            quick_access.push(("Документы", p));
        }
        if let Some(p) = dirs::download_dir() {
            quick_access.push(("Загрузки", p));
        }

        Self {
            drives: list_windows_drives(),
            quick_access,
            expanded: HashSet::new(),
            children_cache: HashMap::new(),
        }
    }

    pub fn refresh_folder(&mut self, _dir: &Path) {
        // Clearing only `dir` leaves its parent's cached listing stale
        // (a deleted/created subfolder would keep showing the old entry
        // in the tree). Listings are rebuilt lazily on expand, so drop all.
        self.children_cache.clear();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, current_folder: Option<&Path>) -> Option<PathBuf> {
        let mut clicked: Option<PathBuf> = None;

        egui::ScrollArea::both()
            .id_salt("folder_tree_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("БЫСТРЫЙ ДОСТУП")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(2.0);

                for (label, path) in &self.quick_access {
                    let is_selected = current_folder == Some(path.as_path());
                    let text = RichText::new(format!("📁  {label}"))
                        .size(13.0)
                        .color(if is_selected { ACCENT_BLUE } else { TEXT_PRIMARY });
                    if ui.selectable_label(is_selected, text).clicked() {
                        clicked = Some(path.clone());
                    }
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);
                ui.label(
                    RichText::new("ПАПКИ НА ДИСКАХ")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(2.0);

                let drives = self.drives.clone();
                for drive in drives {
                    self.render_node(ui, &drive, 0, current_folder, &mut clicked);
                }
            });

        clicked
    }

    fn render_node(
        &mut self,
        ui: &mut egui::Ui,
        path: &Path,
        depth: usize,
        current_folder: Option<&Path>,
        clicked: &mut Option<PathBuf>,
    ) {
        let is_expanded = self.expanded.contains(path);
        let is_selected = current_folder == Some(path);

        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if depth > 0 {
                ui.add_space((depth as f32) * 14.0);
            }

            let arrow = if is_expanded { "▾" } else { "▸" };
            if ui
                .add(
                    egui::Button::new(RichText::new(arrow).size(11.0).color(TEXT_MUTED))
                        .frame(false)
                        .min_size(egui::vec2(16.0, 18.0)),
                )
                .clicked()
            {
                if is_expanded {
                    self.expanded.remove(path);
                } else {
                    self.expanded.insert(path.to_path_buf());
                    self.children_cache
                        .entry(path.to_path_buf())
                        .or_insert_with(|| list_subdirectories(path));
                }
            }

            let label_text = RichText::new(format!("📁 {display_name}"))
                .size(12.5)
                .color(if is_selected { ACCENT_BLUE } else { TEXT_PRIMARY });
            if ui.selectable_label(is_selected, label_text).clicked() {
                *clicked = Some(path.to_path_buf());
            }
        });

        if is_expanded {
            let children = self
                .children_cache
                .entry(path.to_path_buf())
                .or_insert_with(|| list_subdirectories(path))
                .clone();
            for child in children {
                self.render_node(ui, &child, depth + 1, current_folder, clicked);
            }
        }
    }
}
