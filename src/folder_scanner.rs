use crate::cache::AppCache;
use crate::types::{hash_path, is_supported_image, PhotoEntry};
use crossbeam_channel::{unbounded, Receiver, Sender};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

pub enum ScanMessage {
    Subfolders {
        generation: u64,
        folders: Vec<PathBuf>,
    },
    Batch {
        generation: u64,
        entries: Vec<PhotoEntry>,
    },
    Finished {
        generation: u64,
    },
    Error {
        generation: u64,
        message: String,
    },
}

pub struct FolderScanner {
    generation: Arc<AtomicU64>,
    tx: Sender<ScanMessage>,
    pub rx: Receiver<ScanMessage>,
    cache: Arc<AppCache>,
}

impl FolderScanner {
    pub fn new(cache: Arc<AppCache>) -> Self {
        let (tx, rx) = unbounded();
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            tx,
            rx,
            cache,
        }
    }

    pub fn scan_folder(&self, folder: PathBuf) -> u64 {
        let scan_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let current_gen = Arc::clone(&self.generation);
        let tx = self.tx.clone();
        let err_tx = tx.clone();
        let cache = Arc::clone(&self.cache);

        let spawn_result = std::thread::Builder::new()
            .name("folder-scanner".into())
            .spawn(move || {
                let read_dir = match std::fs::read_dir(&folder) {
                    Ok(rd) => rd,
                    Err(e) => {
                        let _ = tx.send(ScanMessage::Error {
                            generation: scan_gen,
                            message: format!("Не удалось открыть папку: {e}"),
                        });
                        return;
                    }
                };

                let mut batch = Vec::with_capacity(256);
                let mut subfolders = Vec::new();

                for entry_res in read_dir {
                    if current_gen.load(Ordering::Relaxed) != scan_gen {
                        return;
                    }
                    let Ok(entry) = entry_res else { continue };
                    let path = entry.path();

                    if let Ok(ft) = entry.file_type() {
                        if ft.is_dir() {
                            let name = entry.file_name();
                            let s = name.to_string_lossy();
                            if !s.starts_with('.')
                                && !s.starts_with('$')
                                && !s.eq_ignore_ascii_case("System Volume Information")
                            {
                                subfolders.push(path);
                            }
                            continue;
                        }
                        if ft.is_file() && crate::archive::is_archive_ext(&path) {
                            subfolders.push(path);
                            continue;
                        }
                    }

                    if !is_supported_image(&path) {
                        continue;
                    }
                    let Ok(meta) = entry.metadata() else { continue };
                    if !meta.is_file() {
                        continue;
                    }

                    let name = entry.file_name().to_string_lossy().into_owned();
                    let name_lower = name.to_lowercase();
                    let size = meta.len();
                    let modified = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);

                    let id = hash_path(&path);
                    let stored_meta = cache.get_metadata(id).unwrap_or_default();

                    batch.push(PhotoEntry {
                        id,
                        path,
                        name,
                        name_lower,
                        size,
                        modified,
                        starred: stored_meta.starred,
                        in_tray: false,
                        caption: stored_meta.caption,
                        tags: stored_meta.tags,
                        width: 0,
                        height: 0,
                        dominant_color: None,
                    });

                    if batch.len() >= 256 {
                        let send_batch = std::mem::replace(&mut batch, Vec::with_capacity(256));
                        if tx
                            .send(ScanMessage::Batch {
                                generation: scan_gen,
                                entries: send_batch,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }

                if current_gen.load(Ordering::Relaxed) != scan_gen {
                    return;
                }

                subfolders.sort_by(|a, b| {
                    let an = a.file_name().unwrap_or_default().to_string_lossy();
                    let bn = b.file_name().unwrap_or_default().to_string_lossy();
                    crate::types::natural_cmp(&an, &bn)
                });
                let _ = tx.send(ScanMessage::Subfolders {
                    generation: scan_gen,
                    folders: subfolders,
                });

                if !batch.is_empty() {
                    let _ = tx.send(ScanMessage::Batch {
                        generation: scan_gen,
                        entries: batch,
                    });
                }
                let _ = tx.send(ScanMessage::Finished {
                    generation: scan_gen,
                });
            });

        // If the thread cannot be spawned, nobody will ever send results for
        // this generation and the UI would spin on "scanning" forever.
        if let Err(e) = spawn_result {
            let _ = err_tx.send(ScanMessage::Error {
                generation: scan_gen,
                message: format!("Не удалось запустить поток сканирования: {e}"),
            });
        }

        scan_gen
    }
}

pub struct FolderWatcher {
    watcher: Option<RecommendedWatcher>,
    watched_path: Option<PathBuf>,
    pub rx: Receiver<()>,
    tx: Sender<()>,
}

impl FolderWatcher {
    pub fn new() -> Self {
        let (tx, rx) = unbounded();
        Self {
            watcher: None,
            watched_path: None,
            rx,
            tx,
        }
    }

    pub fn watch(&mut self, path: &Path) {
        if self.watched_path.as_deref() == Some(path) {
            return;
        }
        self.watcher = None;
        self.watched_path = None;

        let tx = self.tx.clone();
        if let Ok(mut w) = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            if let Ok(ev) = res {
                use notify::EventKind;
                match ev.kind {
                    EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_) => {
                        let _ = tx.send(());
                    }
                    _ => {}
                }
            }
        }) {
            if w.watch(path, RecursiveMode::NonRecursive).is_ok() {
                self.watcher = Some(w);
                self.watched_path = Some(path.to_path_buf());
            }
        }
    }
}

pub fn list_subdirectories(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            if !ft.is_dir() {
                return None;
            }
            let name = e.file_name();
            let s = name.to_string_lossy();
            if s.starts_with('.') || s.starts_with('$') || s.eq_ignore_ascii_case("System Volume Information") {
                return None;
            }
            Some(e.path())
        })
        .collect();

    dirs.sort_by(|a, b| {
        let an = a.file_name().unwrap_or_default().to_string_lossy();
        let bn = b.file_name().unwrap_or_default().to_string_lossy();
        crate::types::natural_cmp(&an, &bn)
    });
    dirs
}

pub fn list_windows_drives() -> Vec<PathBuf> {
    let mut drives = Vec::new();
    for letter in b'A'..=b'Z' {
        let root = PathBuf::from(format!("{}:\\", letter as char));
        if root.exists() {
            drives.push(root);
        }
    }
    drives
}
