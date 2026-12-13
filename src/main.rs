#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod archive;
mod cache;
mod decoder;
mod folder_scanner;
mod thumb_manager;
mod types;
mod ui;
mod win_assoc;
mod win_clipboard;

use cache::AppCache;
use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui::{self, Key, RichText};
use folder_scanner::{FolderScanner, FolderWatcher, ScanMessage};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thumb_manager::ThumbManager;
use types::{
    name_matches_query, natural_cmp, AppSettings, PhotoEntry, PhotoMetadata, SortMode, ViewMode,
};
use ui::folder_tree::FolderTreeState;
use ui::grid_view::{render_grid, GridAction};
use ui::photo_tray::{render_photo_tray, TrayAction};
use ui::settings_modal::{render_settings_modal, SettingsAction, SettingsModalState};
use ui::theme::{
    setup_fonts_and_theme, ACCENT_BLUE, BG_BAR, BG_CANVAS, BG_PANEL, STAR_GOLD, TEXT_MUTED,
    TEXT_PRIMARY,
};
use ui::viewer::{render_viewer_overlay, ViewerAction, ViewerState};
use ui::viewer_core::ViewerImageManager;

const _: () = assert!(include_bytes!("../assets/picasso-rs-48.rgba").len() == 48 * 48 * 4);

fn main() -> eframe::Result<()> {
    let cache = match AppCache::open() {
        Ok(cache) => Arc::new(cache),
        Err(err) => {
            rfd::MessageDialog::new()
                .set_title("Picasso RS")
                .set_description(format!(
                    "Не удалось открыть локальную базу кэша:\n{err}\n\nПриложение будет закрыто."
                ))
                .set_level(rfd::MessageLevel::Error)
                .show();
            return Ok(());
        }
    };

    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Picasso RS — Быстрый офлайн-просмотрщик")
            .with_inner_size([1320.0, 840.0])
            .with_min_inner_size([820.0, 560.0])
            .with_icon(std::sync::Arc::new(egui::IconData {
                rgba: include_bytes!("../assets/picasso-rs-48.rgba").to_vec(),
                width: 48,
                height: 48,
            })),
        ..Default::default()
    };
    options.wgpu_options.surface = eframe::SurfaceConfig::LOW_LATENCY;

    eframe::run_native(
        "Picasso RS",
        options,
        Box::new(move |cc| {
            setup_fonts_and_theme(&cc.egui_ctx);
            Ok(Box::new(PicassoApp::new(cache)))
        }),
    )
}

struct PicassoApp {
    cache: Arc<AppCache>,
    settings: AppSettings,
    scanner: FolderScanner,
    watcher: FolderWatcher,
    thumb_mgr: ThumbManager,
    viewer_mgr: ViewerImageManager,
    folder_tree: FolderTreeState,

    current_folder: Option<PathBuf>,
    scan_generation: u64,
    scanning: bool,
    scan_error: Option<String>,

    photos: Vec<PhotoEntry>,
    subfolders: Vec<PathBuf>,
    filtered_subfolders: Vec<PathBuf>,
    id_to_idx: HashMap<u64, usize>,
    filtered_indices: Vec<usize>,
    tray_indices: Vec<usize>,

    search_query: String,
    starred_only: bool,
    view_mode: ViewMode,
    is_fullscreen: bool,
    decorations_hidden: bool,
    selected_filtered_idx: Option<usize>,
    pending_open_file: Option<PathBuf>,
    pending_viewer_jump: Option<bool>,
    viewer_state: ViewerState,
    settings_modal: SettingsModalState,
    status_toast: Option<(String, Instant)>,
    last_watch_refresh: Instant,
    watch_pending: bool,
    pending_deletes: HashSet<u64>,

    bg_tx: Sender<BackgroundResult>,
    bg_rx: Receiver<BackgroundResult>,
    rescan_restore: Option<RescanRestore>,
    staged_photos: Vec<PhotoEntry>,
    staged_subfolders: Vec<PathBuf>,
}

/// State captured before an in-place rescan so the UI can be restored afterwards.
struct RescanRestore {
    selected_id: Option<u64>,
    tray_ids: HashSet<u64>,
}

/// Results of work moved off the UI thread.
enum BackgroundResult {
    CopyImage(Result<(), String>),
    CopyFile(Result<(), String>),
    ExportTray {
        copied: usize,
        failed: usize,
        dest: PathBuf,
    },
    DeletedToTrash {
        id: u64,
        result: Result<(), String>,
    },
    AdjacentContainer {
        from: PathBuf,
        direction: i32,
        target: Option<PathBuf>,
    },
}

impl PicassoApp {
    fn new(cache: Arc<AppCache>) -> Self {
        let settings = cache.load_settings();
        let scanner = FolderScanner::new(Arc::clone(&cache));
        let watcher = FolderWatcher::new();
        let thumb_mgr = ThumbManager::new(Arc::clone(&cache));
        let viewer_mgr = ViewerImageManager::new();
        let folder_tree = FolderTreeState::new();
        let (bg_tx, bg_rx) = unbounded();

        let arg_path = std::env::args_os().nth(1).map(PathBuf::from);
        let (initial_folder, pending_open_file) = match arg_path {
            // Opening a .zip/.cbz directly (e.g. when associated with the
            // main app instead of the standalone viewer) should show the
            // archive itself, not silently land in its parent folder.
            Some(p) if archive::is_archive_file(&p) => (Some(p), None),
            Some(p) if p.is_file() => (p.parent().map(|d| d.to_path_buf()), Some(p)),
            Some(p) if p.is_dir() => (Some(p), None),
            _ => (
                settings
                    .last_folder
                    .clone()
                    .filter(|p| p.is_dir())
                    .or_else(dirs::picture_dir)
                    .or_else(dirs::home_dir),
                None,
            ),
        };

        let mut app = Self {
            cache,
            settings,
            scanner,
            watcher,
            thumb_mgr,
            viewer_mgr,
            folder_tree,
            current_folder: None,
            scan_generation: 0,
            scanning: false,
            scan_error: None,
            photos: Vec::new(),
            subfolders: Vec::new(),
            filtered_subfolders: Vec::new(),
            id_to_idx: HashMap::new(),
            filtered_indices: Vec::new(),
            tray_indices: Vec::new(),
            search_query: String::new(),
            starred_only: false,
            view_mode: ViewMode::Grid,
            is_fullscreen: false,
            decorations_hidden: false,
            selected_filtered_idx: None,
            pending_open_file,
            pending_viewer_jump: None,
            viewer_state: ViewerState::default(),
            settings_modal: SettingsModalState::new(),
            status_toast: None,
            last_watch_refresh: Instant::now(),
            watch_pending: false,
            pending_deletes: HashSet::new(),
            bg_tx,
            bg_rx,
            rescan_restore: None,
            staged_photos: Vec::new(),
            staged_subfolders: Vec::new(),
        };

        if let Some(folder) = initial_folder {
            app.open_folder(folder);
        }
        app
    }

    fn open_folder(&mut self, folder: PathBuf) {
        self.load_folder(folder, false);
    }

    /// Re-scans the current folder after a filesystem change while keeping the
    /// open viewer, the selected photo and the tray intact.
    fn refresh_current_folder(&mut self) {
        if self.scanning {
            return;
        }
        if let Some(folder) = self.current_folder.clone() {
            self.load_folder(folder, true);
        }
    }

    fn load_folder(&mut self, folder: PathBuf, preserve_state: bool) {
        let is_arch = archive::is_archive_file(&folder);
        if !folder.is_dir() && !is_arch {
            return;
        }
        let preserve = preserve_state
            && !self.scanning
            && self.current_folder.as_ref() == Some(&folder);

        self.current_folder = Some(folder.clone());
        // Only persist on an actual change: watcher-triggered rescans of the
        // same folder would otherwise rewrite the settings row every time.
        if self.settings.last_folder.as_ref() != Some(&folder) {
            self.settings.last_folder = Some(folder.clone());
            self.cache.save_settings(&self.settings);
        }
        self.scan_error = None;
        if is_arch {
            // Watch the archive's parent directory (non-recursively) so
            // replacing the .cbz/.zip file refreshes the listing. Watching
            // the previous folder instead would rescan on unrelated changes
            // and miss changes to this archive.
            if let Some(parent) = folder.parent() {
                self.watcher.watch(parent);
            }
        }

        if preserve {
            self.rescan_restore = Some(self.capture_restore_state());
            self.staged_photos.clear();
            self.staged_subfolders.clear();

            if is_arch {
                match archive::list_archive_images(&folder) {
                    Ok(items) => {
                        // Archives have no subfolders: do not carry over the
                        // previous directory's folder chips into this view.
                        self.finish_rescan(items, Vec::new());
                    }
                    Err(e) => {
                        self.rescan_restore = None;
                        self.scan_error = Some(e);
                    }
                }
            } else {
                self.scanning = true;
                self.watcher.watch(&folder);
                self.scan_generation = self.scanner.scan_folder(folder);
            }
            return;
        }

        // Real folder change (or explicit reload): full reset.
        self.rescan_restore = None;
        self.staged_photos.clear();
        self.staged_subfolders.clear();

        self.photos.clear();
        self.subfolders.clear();
        self.filtered_subfolders.clear();
        self.id_to_idx.clear();
        self.filtered_indices.clear();
        self.tray_indices.clear();
        self.selected_filtered_idx = None;
        self.view_mode = ViewMode::Grid;

        self.thumb_mgr.clear_for_new_folder();

        if is_arch {
            self.scanning = false;
            // Mirror the directory path below: never carry the previous
            // container's full-size viewer cache into an archive view.
            self.viewer_mgr.clear();
            match archive::list_archive_images(&folder) {
                Ok(items) => {
                    for (idx, p) in items.into_iter().enumerate() {
                        self.id_to_idx.insert(p.id, idx);
                        self.photos.push(p);
                    }
                }
                Err(e) => {
                    self.scan_error = Some(e);
                }
            }
            self.rebuild_filtered_and_sorted();
            if let Some(forward) = self.pending_viewer_jump.take() {
                if !self.filtered_indices.is_empty() {
                    self.selected_filtered_idx =
                        Some(if forward { 0 } else { self.filtered_indices.len() - 1 });
                    self.viewer_state.reset_view();
                    self.view_mode = ViewMode::Viewer;
                }
            }
            return;
        }

        self.scanning = true;
        self.viewer_mgr.clear();
        self.watcher.watch(&folder);
        self.scan_generation = self.scanner.scan_folder(folder);
    }

    fn capture_restore_state(&self) -> RescanRestore {
        let selected_id = self
            .selected_filtered_idx
            .and_then(|f| self.filtered_indices.get(f))
            .and_then(|&p| self.photos.get(p))
            .map(|p| p.id);
        let tray_ids = self
            .tray_indices
            .iter()
            .filter_map(|&i| self.photos.get(i))
            .map(|p| p.id)
            .collect();
        RescanRestore {
            selected_id,
            tray_ids,
        }
    }

    /// Swaps in the freshly scanned listing and restores selection/tray by photo id.
    fn finish_rescan(&mut self, photos: Vec<PhotoEntry>, subfolders: Vec<PathBuf>) {
        let Some(restore) = self.rescan_restore.take() else {
            return;
        };

        // Drop thumbnails of files that no longer exist in this folder.
        let new_ids: HashSet<u64> = photos.iter().map(|p| p.id).collect();
        let removed_ids: Vec<u64> = self
            .photos
            .iter()
            .map(|p| p.id)
            .filter(|id| !new_ids.contains(id))
            .collect();
        self.cache.remove_thumbs(&removed_ids);
        for id in &removed_ids {
            self.thumb_mgr.evict(*id);
        }
        // Files that failed to decode may have been fixed/copied completely
        // in the meantime: let the fresh scan retry them instead of keeping
        // the stale "failed" marks forever. Stamp validation in the caches
        // handles the actually-changed files.
        self.thumb_mgr.forget_failures();
        self.viewer_mgr.forget_failures();

        self.photos = photos;
        self.subfolders = subfolders;
        self.id_to_idx.clear();
        for (i, p) in self.photos.iter().enumerate() {
            self.id_to_idx.insert(p.id, i);
        }

        self.apply_restored_state(restore);
        self.scanning = false;
    }

    fn apply_restored_state(&mut self, restore: RescanRestore) {
        for p in &mut self.photos {
            p.in_tray = restore.tray_ids.contains(&p.id);
        }
        self.tray_indices = self
            .photos
            .iter()
            .enumerate()
            .filter(|(_, p)| p.in_tray)
            .map(|(i, _)| i)
            .collect();

        let prev_selected = self.selected_filtered_idx;
        self.rebuild_filtered_and_sorted();

        let Some(selected_id) = restore.selected_id else {
            return;
        };
        let Some(&photo_idx) = self.id_to_idx.get(&selected_id) else {
            // The selected photo disappeared: keep the viewer at a nearby position.
            if self.view_mode == ViewMode::Viewer {
                if self.filtered_indices.is_empty() {
                    self.view_mode = ViewMode::Grid;
                    self.selected_filtered_idx = None;
                } else if let Some(sel) = prev_selected {
                    self.selected_filtered_idx = Some(sel.min(self.filtered_indices.len() - 1));
                    self.viewer_state.reset_view();
                }
            }
            return;
        };
        if let Some(f_idx) = self.filtered_indices.iter().position(|&i| i == photo_idx) {
            self.selected_filtered_idx = Some(f_idx);
        }
    }

    fn rebuild_filtered_and_sorted(&mut self) {
        let q = self.search_query.trim().to_lowercase();
        let starred_only = self.starred_only;

        self.filtered_subfolders = if q.is_empty() {
            self.subfolders.clone()
        } else {
            self.subfolders
                .iter()
                .filter(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().to_lowercase().contains(&q))
                        .unwrap_or(false)
                })
                .cloned()
                .collect()
        };

        let mut indices: Vec<usize> = self
            .photos
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                if starred_only && !p.starred {
                    return false;
                }
                if !name_matches_query(&p.name_lower, &q) {
                    return false;
                }
                true
            })
            .map(|(i, _)| i)
            .collect();

        let sort_mode = self.settings.sort_mode;
        indices.sort_by(|&a, &b| {
            let pa = &self.photos[a];
            let pb = &self.photos[b];
            match sort_mode {
                SortMode::NameAsc => natural_cmp(&pa.name, &pb.name),
                SortMode::NameDesc => natural_cmp(&pb.name, &pa.name),
                SortMode::DateDesc => pb.modified.cmp(&pa.modified).then_with(|| natural_cmp(&pa.name, &pb.name)),
                SortMode::DateAsc => pa.modified.cmp(&pb.modified).then_with(|| natural_cmp(&pa.name, &pb.name)),
                SortMode::SizeDesc => pb
                    .size
                    .cmp(&pa.size)
                    .then_with(|| natural_cmp(&pa.name, &pb.name)),
                SortMode::SizeAsc => pa
                    .size
                    .cmp(&pb.size)
                    .then_with(|| natural_cmp(&pa.name, &pb.name)),
            }
        });

        self.filtered_indices = indices;
        if let Some(sel) = self.selected_filtered_idx {
            if sel >= self.filtered_indices.len() {
                self.selected_filtered_idx = if self.filtered_indices.is_empty() {
                    None
                } else {
                    Some(self.filtered_indices.len() - 1)
                };
            }
        }
    }

    fn toggle_star(&mut self, photo_idx: usize) {
        if let Some(entry) = self.photos.get_mut(photo_idx) {
            entry.starred = !entry.starred;
            let meta = PhotoMetadata {
                starred: entry.starred,
                caption: entry.caption.clone(),
                tags: entry.tags.clone(),
            };
            self.cache.set_metadata(entry.id, &meta);
            if self.starred_only {
                self.rebuild_filtered_and_sorted();
            }
        }
    }

    fn toggle_tray(&mut self, photo_idx: usize) {
        if let Some(entry) = self.photos.get_mut(photo_idx) {
            entry.in_tray = !entry.in_tray;
            if entry.in_tray {
                if !self.tray_indices.contains(&photo_idx) {
                    self.tray_indices.push(photo_idx);
                }
            } else {
                self.tray_indices.retain(|&i| i != photo_idx);
            }
        }
    }

    fn clear_tray(&mut self) {
        for &idx in &self.tray_indices {
            if let Some(entry) = self.photos.get_mut(idx) {
                entry.in_tray = false;
            }
        }
        self.tray_indices.clear();
    }

    fn export_tray_to_folder(&mut self) {
        if self.tray_indices.is_empty() {
            return;
        }
        let Some(dest_dir) = rfd::FileDialog::new()
            .set_title("Выберите папку для экспорта копий")
            .pick_folder()
        else {
            return;
        };

        let items: Vec<(PathBuf, String)> = self
            .tray_indices
            .iter()
            .filter_map(|&idx| self.photos.get(idx))
            .map(|p| (p.path.clone(), p.name.clone()))
            .collect();
        if items.is_empty() {
            return;
        }

        // Copy files off the UI thread; the result arrives as a toast.
        self.spawn_background(move || {
            let mut copied = 0usize;
            let mut failed = 0usize;
            let mut used_names = std::collections::HashSet::new();
            for (path, name) in items {
                // Never copy a file onto itself (exporting into the same
                // folder): fs::copy would truncate the source first.
                // Archive entries can also repeat the same file name from
                // different inner folders; uniquify instead of overwriting.
                let mut dest_name = name.clone();
                let mut suffix = 1u32;
                while !used_names.insert(dest_name.to_lowercase()) {
                    suffix += 1;
                    let stem = std::path::Path::new(&name)
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| name.clone());
                    let ext = std::path::Path::new(&name)
                        .extension()
                        .map(|s| format!(".{}", s.to_string_lossy()))
                        .unwrap_or_default();
                    dest_name = format!("{stem} ({suffix}){ext}");
                }
                let dest_path = dest_dir.join(&dest_name);
                let same_file = match (std::fs::canonicalize(&path), std::fs::canonicalize(&dest_path)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => path == dest_path,
                };
                if same_file || std::fs::copy(&path, &dest_path).is_ok() {
                    copied += 1;
                } else {
                    failed += 1;
                }
            }
            BackgroundResult::ExportTray {
                copied,
                failed,
                dest: dest_dir,
            }
        });
    }

    fn reveal_in_explorer(&self, photo_idx: usize) {
        if let Some(entry) = self.photos.get(photo_idx) {
            win_clipboard::reveal_in_explorer(&entry.path);
        }
    }

    fn spawn_background<F>(&self, task: F)
    where
        F: FnOnce() -> BackgroundResult + Send + 'static,
    {
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("bg-task".into())
            .spawn(move || {
                let _ = tx.send(task());
            })
            .ok();
    }

    fn copy_image_to_clipboard(&mut self, photo_idx: usize) {
        let Some(path) = self.photos.get(photo_idx).map(|p| p.path.clone()) else {
            return;
        };
        self.spawn_background(move || {
            BackgroundResult::CopyImage(win_clipboard::copy_image_file_as_bitmap(&path))
        });
    }

    fn copy_file_to_clipboard(&mut self, photo_idx: usize) {
        let Some(path) = self.photos.get(photo_idx).map(|p| p.path.clone()) else {
            return;
        };
        self.spawn_background(move || {
            BackgroundResult::CopyFile(win_clipboard::copy_file_to_clipboard(&path))
        });
    }

    fn delete_photo_to_trash(&mut self, photo_idx: usize) {
        let Some(entry) = self.photos.get(photo_idx) else {
            return;
        };
        // Ignore repeated Delete presses while the trash operation is
        // already running: a second worker would only fail on the now
        // missing file and overwrite the success toast with an error.
        if !self.pending_deletes.insert(entry.id) {
            return;
        }
        let path = entry.path.clone();
        let id = entry.id;
        self.spawn_background(move || BackgroundResult::DeletedToTrash {
            id,
            result: win_clipboard::move_to_recycle_bin(&path),
        });
    }

    fn jump_to_adjacent_container(&mut self, direction: i32) {
        let Some(current) = self.current_folder.clone() else {
            return;
        };
        self.spawn_background(move || {
            let target = archive::find_adjacent_container(&current, direction);
            BackgroundResult::AdjacentContainer {
                from: current,
                direction,
                target,
            }
        });
    }

    fn remove_photo_by_id(&mut self, id: u64) {
        let Some(photo_idx) = self.id_to_idx.get(&id).copied() else {
            return;
        };
        let selected_id = self
            .selected_filtered_idx
            .and_then(|f| self.filtered_indices.get(f))
            .and_then(|&p| self.photos.get(p))
            .map(|p| p.id);
        let old_filtered_idx = self.selected_filtered_idx;

        self.photos.remove(photo_idx);
        self.id_to_idx.clear();
        for (i, p) in self.photos.iter().enumerate() {
            self.id_to_idx.insert(p.id, i);
        }
        self.tray_indices.clear();
        for (i, p) in self.photos.iter().enumerate() {
            if p.in_tray {
                self.tray_indices.push(i);
            }
        }
        self.cache.remove_thumbs(&[id]);
        self.thumb_mgr.evict(id);
        self.rebuild_filtered_and_sorted();

        match selected_id {
            Some(sel_id) if sel_id != id => {
                if let Some(&p_idx) = self.id_to_idx.get(&sel_id) {
                    if let Some(f_idx) = self.filtered_indices.iter().position(|&i| i == p_idx) {
                        self.selected_filtered_idx = Some(f_idx);
                    }
                }
            }
            Some(_) => {
                // The deleted photo was selected: keep a nearby selection in the grid.
                self.selected_filtered_idx = if self.filtered_indices.is_empty() {
                    None
                } else {
                    Some(old_filtered_idx.unwrap_or(0).min(self.filtered_indices.len() - 1))
                };
            }
            None => {
                // Nothing was selected; deleting must not invent a selection.
                self.selected_filtered_idx = None;
            }
        }

        if self.filtered_indices.is_empty() && self.view_mode == ViewMode::Viewer {
            self.view_mode = ViewMode::Grid;
        }
        self.viewer_state.reset_view();
    }

    fn handle_background_result(&mut self, result: BackgroundResult, now: f64) {
        match result {
            BackgroundResult::CopyImage(res) => {
                let msg = match res {
                    Ok(()) => "Изображение скопировано в буфер".to_string(),
                    Err(e) => e,
                };
                self.viewer_state.show_toast(msg.clone(), now);
                self.status_toast = Some((msg, Instant::now()));
            }
            BackgroundResult::CopyFile(res) => {
                let msg = match res {
                    Ok(()) => "Файл скопирован в буфер".to_string(),
                    Err(e) => e,
                };
                self.viewer_state.show_toast(msg.clone(), now);
                self.status_toast = Some((msg, Instant::now()));
            }
            BackgroundResult::ExportTray {
                copied,
                failed,
                dest,
            } => {
                let msg = if failed == 0 {
                    format!("Экспортировано {copied} фото в {}", dest.display())
                } else {
                    format!("Экспортировано {copied} фото, ошибок: {failed}")
                };
                self.status_toast = Some((msg, Instant::now()));
            }
            BackgroundResult::DeletedToTrash { id, result } => {
                self.pending_deletes.remove(&id);
                match result {
                Ok(()) => {
                    self.remove_photo_by_id(id);
                    self.viewer_state.show_toast("Удалено в корзину", now);
                    self.status_toast = Some(("Удалено в корзину".into(), Instant::now()));
                }
                Err(e) => {
                    self.viewer_state.show_toast(e.clone(), now);
                    self.status_toast = Some((e, Instant::now()));
                }
                }
            },
            BackgroundResult::AdjacentContainer {
                from,
                direction,
                target,
            } => {
                // The folder may have changed while the search was running.
                if self.current_folder.as_ref() != Some(&from) {
                    return;
                }
                let Some(target) = target else {
                    return;
                };
                let label = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.pending_viewer_jump = Some(direction > 0);
                self.open_folder(target);
                self.viewer_state.show_toast(
                    if direction > 0 {
                        format!("→ {label}")
                    } else {
                        format!("← {label}")
                    },
                    now,
                );
            }
        }
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        while let Ok(result) = self.bg_rx.try_recv() {
            self.handle_background_result(result, now);
        }

        let mut need_refilter = false;
        let mut processed_batches = 0;

        while processed_batches < 4 {
            let Ok(msg) = self.scanner.rx.try_recv() else {
                break;
            };
            match msg {
                ScanMessage::Subfolders { generation, folders } => {
                    if generation != self.scan_generation {
                        continue;
                    }
                    if self.rescan_restore.is_some() {
                        // Keep the old listing visible until the rescan completes.
                        self.staged_subfolders = folders;
                    } else {
                        self.subfolders = folders;
                        need_refilter = true;
                    }
                }
                ScanMessage::Batch { generation, entries } => {
                    if generation != self.scan_generation {
                        continue;
                    }
                    if self.rescan_restore.is_some() {
                        self.staged_photos.extend(entries);
                        processed_batches += 1;
                        continue;
                    }
                    let base = self.photos.len();
                    for (offset, entry) in entries.into_iter().enumerate() {
                        self.id_to_idx.insert(entry.id, base + offset);
                        self.photos.push(entry);
                    }
                    need_refilter = true;
                    processed_batches += 1;
                }
                ScanMessage::Finished { generation, .. } => {
                    if generation != self.scan_generation {
                        continue;
                    }
                    if self.rescan_restore.is_some() {
                        let photos = std::mem::take(&mut self.staged_photos);
                        let subfolders = std::mem::take(&mut self.staged_subfolders);
                        self.finish_rescan(photos, subfolders);
                    } else {
                        self.scanning = false;
                        need_refilter = true;
                    }
                }
                ScanMessage::Error { generation, message } => {
                    if generation == self.scan_generation {
                        self.scanning = false;
                        self.scan_error = Some(message);
                        if self.rescan_restore.is_some() {
                            // Keep the old listing and view state on failure.
                            self.rescan_restore = None;
                            self.staged_photos.clear();
                            self.staged_subfolders.clear();
                        }
                    }
                }
            }
        }

        if need_refilter {
            self.rebuild_filtered_and_sorted();
            if let Some(target_file) = &self.pending_open_file {
                let target_id = types::hash_path(target_file);
                if let Some(&p_idx) = self.id_to_idx.get(&target_id) {
                    if let Some(f_idx) = self.filtered_indices.iter().position(|&i| i == p_idx) {
                        self.selected_filtered_idx = Some(f_idx);
                        self.viewer_state.reset_view();
                        self.view_mode = ViewMode::Viewer;
                        self.pending_open_file = None;
                    }
                } else if !self.scanning {
                    self.pending_open_file = None;
                }
            }
            if !self.scanning {
                if let Some(forward) = self.pending_viewer_jump.take() {
                    if !self.filtered_indices.is_empty() {
                        self.selected_filtered_idx =
                            Some(if forward { 0 } else { self.filtered_indices.len() - 1 });
                        self.viewer_state.reset_view();
                        self.view_mode = ViewMode::Viewer;
                    }
                }
            }
        }

        // Check filesystem watcher (debounced). Events are latched into
        // watch_pending *before* the debounce check: simply draining the
        // channel here used to drop any change that arrived within 600 ms
        // of the previous refresh (including the first 600 ms after
        // startup) with no later event ever re-triggering the rescan.
        while self.watcher.rx.try_recv().is_ok() {
            self.watch_pending = true;
        }
        if self.watch_pending
            && !self.scanning
            && self.last_watch_refresh.elapsed() > Duration::from_millis(600)
        {
            self.watch_pending = false;
            self.last_watch_refresh = Instant::now();
            if let Some(folder) = self.current_folder.clone() {
                self.folder_tree.refresh_folder(&folder);
                // Same folder: rescan in place so viewer/tray/selection survive.
                self.refresh_current_folder();
            }
        }

        // Expire the status toast so it does not linger past its lifetime
        // on an otherwise idle UI.
        if let Some((_, at)) = &self.status_toast {
            if at.elapsed() >= Duration::from_secs(5) {
                self.status_toast = None;
            }
        }

        let thumbs_updated = self.thumb_mgr.poll_ready(&mut self.photos, &self.id_to_idx);
        let viewer_updated = self.viewer_mgr.poll_ready(ctx);

        if self.scanning || self.thumb_mgr.is_loading() || thumbs_updated || viewer_updated {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.watch_pending && !self.scanning {
            // Wake up once the debounce window has elapsed.
            let remaining = Duration::from_millis(600)
                .saturating_sub(self.last_watch_refresh.elapsed())
                .max(Duration::from_millis(16));
            ctx.request_repaint_after(remaining);
        } else if self.status_toast.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

impl eframe::App for PicassoApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_background(&ctx);

        // Global Ctrl+O shortcut
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::O)) {
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Открыть папку с фотографиями")
                .pick_folder()
            {
                self.open_folder(folder);
            }
        }

        // Sync window decorations with viewer overlay so system X button doesn't accidentally close the app
        let want_hidden = self.view_mode == ViewMode::Viewer;
        if want_hidden != self.decorations_hidden && !self.is_fullscreen {
            self.decorations_hidden = want_hidden;
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(!want_hidden));
        }

        // Top toolbar
        egui::Panel::top("top_toolbar")
            .exact_size(42.0)
            .frame(egui::Frame::NONE.fill(BG_BAR).inner_margin(egui::Margin::symmetric(10, 6)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let parent_dir = self
                        .current_folder
                        .as_ref()
                        .and_then(|p| p.parent())
                        .map(|p| p.to_path_buf());
                    if ui
                        .add_enabled(parent_dir.is_some(), egui::Button::new("⬆ Вверх"))
                        .on_hover_text("На уровень выше")
                        .clicked()
                    {
                        if let Some(p) = parent_dir {
                            self.open_folder(p);
                        }
                    }

                    if ui.button("📂 Открыть папку").clicked() {
                        if let Some(folder) = rfd::FileDialog::new()
                            .set_title("Открыть папку с фотографиями")
                            .pick_folder()
                        {
                            self.open_folder(folder);
                        }
                    }

                    if let Some(folder) = &self.current_folder {
                        ui.label(
                            RichText::new(folder.to_string_lossy().as_ref())
                                .size(12.5)
                                .color(TEXT_PRIMARY),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("⚙ Настройки").clicked() {
                            self.settings_modal.open_modal();
                        }

                        ui.separator();

                        // Thumbnail size slider
                        let mut sz = self.settings.thumb_size;
                        let slider = egui::Slider::new(&mut sz, 80.0..=280.0)
                            .show_value(false)
                            .step_by(8.0);
                        let slider_resp = ui.add_sized([96.0, 18.0], slider);
                        if slider_resp.changed() {
                            self.settings.thumb_size = sz;
                        }
                        // Persist when the drag ends (or on a discrete
                        // keyboard change), not on every mousemove frame;
                        // previously the size was never saved at all and
                        // reset on every restart.
                        if slider_resp.drag_stopped()
                            || (slider_resp.changed() && !slider_resp.dragged())
                        {
                            self.cache.save_settings(&self.settings);
                        }
                        ui.label(RichText::new("Размер:").size(12.0).color(TEXT_MUTED));

                        ui.separator();

                        // Sort dropdown
                        let prev_sort = self.settings.sort_mode;
                        egui::ComboBox::from_id_salt("sort_combo")
                            .selected_text(self.settings.sort_mode.label())
                            .width(130.0)
                            .show_ui(ui, |ui| {
                                for mode in SortMode::ALL {
                                    ui.selectable_value(
                                        &mut self.settings.sort_mode,
                                        mode,
                                        mode.label(),
                                    );
                                }
                            });
                        if self.settings.sort_mode != prev_sort {
                            self.cache.save_settings(&self.settings);
                            self.rebuild_filtered_and_sorted();
                        }

                        ui.separator();

                        // Starred filter toggle
                        let star_btn = ui.selectable_label(
                            self.starred_only,
                            RichText::new("★ Избранные").color(if self.starred_only {
                                STAR_GOLD
                            } else {
                                TEXT_PRIMARY
                            }),
                        );
                        if star_btn.clicked() {
                            self.starred_only = !self.starred_only;
                            self.rebuild_filtered_and_sorted();
                        }

                        // Search box
                        let search_resp = ui.add_sized(
                            [160.0, 22.0],
                            egui::TextEdit::singleline(&mut self.search_query)
                                .hint_text("Поиск по имени..."),
                        );
                        if search_resp.changed() {
                            self.rebuild_filtered_and_sorted();
                        }
                    });
                });
            });

        // Bottom status bar + Photo Tray
        egui::Panel::bottom("bottom_tray_panel")
            .exact_size(58.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_BAR)
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                match render_photo_tray(ui, &self.photos, &self.tray_indices, &mut self.thumb_mgr)
                {
                    TrayAction::None => {}
                    TrayAction::Remove(idx) => self.toggle_tray(idx),
                    TrayAction::ClearAll => self.clear_tray(),
                    TrayAction::ExportToFolder => self.export_tray_to_folder(),
                    TrayAction::JumpTo(photo_idx) => {
                        if !self.filtered_indices.contains(&photo_idx) {
                            // The tray photo is currently filtered out by the
                            // search/star filter: clear the filters so the
                            // click does not silently do nothing.
                            self.search_query.clear();
                            self.starred_only = false;
                            self.rebuild_filtered_and_sorted();
                        }
                        if let Some(f_idx) = self.filtered_indices.iter().position(|&i| i == photo_idx) {
                            self.selected_filtered_idx = Some(f_idx);
                            self.viewer_state.reset_view();
                            self.view_mode = ViewMode::Viewer;
                        }
                    }
                }
            });

        egui::Panel::bottom("status_strip")
            .exact_size(22.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(10, 2)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let count_text = if self.scanning {
                        format!(
                            "Сканирование... найдено {} фото",
                            self.photos.len()
                        )
                    } else if self.filtered_indices.len() == self.photos.len() {
                        format!("Фото в папке: {}  •  Папок: {}", self.photos.len(), self.subfolders.len())
                    } else {
                        format!(
                            "Показано: {} из {}",
                            self.filtered_indices.len(),
                            self.photos.len()
                        )
                    };
                    ui.label(RichText::new(count_text).size(11.5).color(TEXT_MUTED));

                    if let Some((msg, at)) = &self.status_toast {
                        if at.elapsed() < Duration::from_secs(5) {
                            ui.separator();
                            ui.label(RichText::new(msg).size(11.5).color(ACCENT_BLUE));
                        }
                    }

                    if let Some(err) = &self.scan_error {
                        ui.separator();
                        ui.label(RichText::new(err).size(11.5).color(egui::Color32::LIGHT_RED));
                    }
                });
            });

        // Left folder tree sidebar
        egui::Panel::left("folder_tree_panel")
            .default_size(235.0)
            .size_range(160.0..=420.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(6, 6)),
            )
            .show(ui, |ui| {
                if let Some(new_folder) =
                    self.folder_tree.ui(ui, self.current_folder.as_deref())
                {
                    // Clicking the already-open folder in the tree must not
                    // full-reset the view (losing viewer/tray/selection).
                    if self.current_folder.as_deref() != Some(new_folder.as_path()) {
                        self.open_folder(new_folder);
                    }
                }
            });

        let has_parent = self
            .current_folder
            .as_ref()
            .and_then(|p| p.parent())
            .is_some();

        // Main center area (always renders the grid so the Picasso overlay floats cleanly over it)
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_CANVAS).inner_margin(egui::Margin::same(10)))
            .show(ui, |ui| {
                if self.view_mode == ViewMode::Grid && !ctx.egui_wants_keyboard_input() {
                    if let Some(sel) = self.selected_filtered_idx {
                        let (enter, space, t_key, delete_key) = ui.input(|i| {
                            (
                                i.key_pressed(Key::Enter),
                                i.key_pressed(Key::Space),
                                i.key_pressed(Key::T),
                                i.key_pressed(Key::Delete),
                            )
                        });
                        if enter && sel < self.filtered_indices.len() {
                            self.viewer_state.reset_view();
                            self.view_mode = ViewMode::Viewer;
                        } else if space {
                            if let Some(&p_idx) = self.filtered_indices.get(sel) {
                                self.toggle_star(p_idx);
                            }
                        } else if delete_key {
                            if let Some(&p_idx) = self.filtered_indices.get(sel) {
                                self.delete_photo_to_trash(p_idx);
                            }
                        } else if t_key {
                            if let Some(&p_idx) = self.filtered_indices.get(sel) {
                                self.toggle_tray(p_idx);
                            }
                        }
                    }
                }

                match render_grid(
                    ui,
                    &self.photos,
                    &self.filtered_indices,
                    &self.filtered_subfolders,
                    has_parent,
                    self.settings.thumb_size,
                    self.selected_filtered_idx,
                    &mut self.thumb_mgr,
                ) {
                    GridAction::None => {}
                    GridAction::Select(f_idx) => {
                        self.selected_filtered_idx = Some(f_idx);
                    }
                    GridAction::OpenViewer(f_idx) => {
                        self.selected_filtered_idx = Some(f_idx);
                        self.viewer_state.reset_view();
                        self.view_mode = ViewMode::Viewer;
                    }
                    GridAction::ToggleStar(p_idx) => self.toggle_star(p_idx),
                    GridAction::ToggleTray(p_idx) => self.toggle_tray(p_idx),
                    GridAction::RevealInExplorer(p_idx) => self.reveal_in_explorer(p_idx),
                    GridAction::CopyImage(p_idx) => self.copy_image_to_clipboard(p_idx),
                    GridAction::CopyFile(p_idx) => self.copy_file_to_clipboard(p_idx),
                    GridAction::Delete(p_idx) => self.delete_photo_to_trash(p_idx),
                    GridAction::OpenFolder(folder) => self.open_folder(folder),
                    GridAction::GoUpFolder => {
                        if let Some(parent) = self
                            .current_folder
                            .as_ref()
                            .and_then(|p| p.parent())
                            .map(|p| p.to_path_buf())
                        {
                            self.open_folder(parent);
                        }
                    }
                }
            });

        // Translucent Picasso-style floating viewer overlay
        if self.view_mode == ViewMode::Viewer {
            let current_f_idx = self.selected_filtered_idx.unwrap_or(0);
            match render_viewer_overlay(
                &ctx,
                &self.photos,
                &self.filtered_indices,
                current_f_idx,
                &mut self.viewer_state,
                &mut self.viewer_mgr,
                &mut self.thumb_mgr,
                self.settings.viewer_dim_alpha,
                self.settings.show_exif_in_viewer,
            ) {
                ViewerAction::None => {}
                ViewerAction::Close => {
                    self.view_mode = ViewMode::Grid;
                    if self.is_fullscreen {
                        self.is_fullscreen = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                    }
                    ctx.request_repaint();
                }
                ViewerAction::GoTo(new_f_idx) => {
                    self.selected_filtered_idx = Some(new_f_idx);
                    ctx.request_repaint();
                }
                ViewerAction::PrevContainer => {
                    self.jump_to_adjacent_container(-1);
                    ctx.request_repaint();
                }
                ViewerAction::NextContainer => {
                    self.jump_to_adjacent_container(1);
                    ctx.request_repaint();
                }
                ViewerAction::ToggleStar(p_idx) => self.toggle_star(p_idx),
                ViewerAction::ToggleTray(p_idx) => self.toggle_tray(p_idx),
                ViewerAction::CopyImage(p_idx) => self.copy_image_to_clipboard(p_idx),
                ViewerAction::CopyFile(p_idx) => self.copy_file_to_clipboard(p_idx),
                ViewerAction::Delete(p_idx) => {
                    self.delete_photo_to_trash(p_idx);
                    ctx.request_repaint();
                }
                ViewerAction::ToggleFullscreen => {
                    self.is_fullscreen = !self.is_fullscreen;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.is_fullscreen));
                }
            }
        }

        // Settings modal
        match render_settings_modal(&ctx, &mut self.settings_modal, &mut self.settings) {
            SettingsAction::None => {}
            SettingsAction::SaveSettings => {
                self.cache.save_settings(&self.settings);
            }
            SettingsAction::ClearThumbCache => {
                let _ = self.cache.clear_thumb_cache();
                self.thumb_mgr.clear_for_new_folder();
                if let Some(folder) = self.current_folder.clone() {
                    self.open_folder(folder);
                }
            }
        }
    }
}
