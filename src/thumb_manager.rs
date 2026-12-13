use crate::cache::{AppCache, CachedThumb};
use crate::decoder::{decode_thumbnail, THUMB_MAX_EDGE};
use crate::types::PhotoEntry;
use crossbeam_channel::{unbounded, Receiver};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use lru::LruCache;
use std::collections::{HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

const GPU_THUMB_CACHE_CAP: usize = 800;
const RAM_THUMB_CACHE_CAP: usize = 2500;
const MAX_PENDING_JOBS: usize = 160;

struct ThumbJob {
    id: u64,
    path: PathBuf,
    size: u64,
    modified: u64,
    generation: u64,
}

pub struct ThumbReady {
    pub id: u64,
    pub generation: u64,
    pub thumb: CachedThumb,
}

pub struct ThumbManager {
    // (file size, mtime) the texture was decoded from, so a file edited on
    // disk (same path, new content) is not served a stale GPU texture.
    gpu_cache: LruCache<u64, (u64, u64, TextureHandle)>,
    ram_cache: LruCache<u64, CachedThumb>,
    in_flight: HashSet<u64>,
    failed: HashSet<u64>,
    generation: Arc<AtomicU64>,
    job_queue: Arc<(Mutex<VecDeque<ThumbJob>>, Condvar)>,
    result_rx: Receiver<ThumbReady>,
}

impl ThumbManager {
    pub fn new(cache: Arc<AppCache>) -> Self {
        let generation = Arc::new(AtomicU64::new(1));
        let job_queue = Arc::new((Mutex::new(VecDeque::<ThumbJob>::new()), Condvar::new()));
        let (result_tx, result_rx) = unbounded::<ThumbReady>();
        let (db_write_tx, db_write_rx) = unbounded::<(u64, CachedThumb)>();

        // Background batch writer for redb
        let cache_writer = Arc::clone(&cache);
        std::thread::Builder::new()
            .name("thumb-db-writer".into())
            .spawn(move || {
                let mut batch = Vec::with_capacity(32);
                while let Ok(item) = db_write_rx.recv() {
                    batch.push(item);
                    while batch.len() < 32 {
                        match db_write_rx.try_recv() {
                            Ok(next) => batch.push(next),
                            Err(_) => break,
                        }
                    }
                    cache_writer.put_thumbs_batch(&batch);
                    batch.clear();
                }
            })
            .ok();

        // Worker pool for parallel thumbnail decoding
        let num_workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 12))
            .unwrap_or(4);

        for idx in 0..num_workers {
            let queue = Arc::clone(&job_queue);
            let current_gen = Arc::clone(&generation);
            let cache_reader = Arc::clone(&cache);
            let tx = result_tx.clone();
            let db_tx = db_write_tx.clone();

            std::thread::Builder::new()
                .name(format!("thumb-worker-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, cvar) = &*queue;
                            // Recover from a poisoned mutex instead of
                            // unwrapping: one panicking thread must not take
                            // down the whole thumbnail pool with it.
                            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                            while q.is_empty() {
                                q = cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                            }
                            q.pop_front()
                        };

                        let Some(job) = job else { continue };
                        if job.generation != current_gen.load(Ordering::Relaxed) {
                            continue;
                        }

                        // 1. Try disk cache first
                        if let Some(cached) = cache_reader.get_thumb(job.id, job.size, job.modified) {
                            let _ = tx.send(ThumbReady {
                                id: job.id,
                                generation: job.generation,
                                thumb: cached,
                            });
                            continue;
                        }

                        // 2. Decode and resize with SIMD.
                        // A decoder panic on a malformed file must be treated
                        // as a failed thumbnail, not kill this worker: enough
                        // bad files would otherwise exhaust the whole pool.
                        let decode_result = std::panic::catch_unwind(
                            std::panic::AssertUnwindSafe(|| {
                                decode_thumbnail(&job.path, THUMB_MAX_EDGE)
                            }),
                        );
                        match decode_result {
                            Err(_) => {
                                let _ = tx.send(ThumbReady {
                                    id: job.id,
                                    generation: job.generation,
                                    thumb: CachedThumb {
                                        size: job.size,
                                        modified: job.modified,
                                        orig_w: 0,
                                        orig_h: 0,
                                        thumb_w: 0,
                                        thumb_h: 0,
                                        dominant_rgb: [0, 0, 0],
                                        rgba: Vec::new(),
                                    },
                                });
                                continue;
                            }
                            Ok(Err(_)) => {
                                // Send a 0x0 sentinel so UI removes from in_flight and marks failed
                                let _ = tx.send(ThumbReady {
                                    id: job.id,
                                    generation: job.generation,
                                    thumb: CachedThumb {
                                        size: job.size,
                                        modified: job.modified,
                                        orig_w: 0,
                                        orig_h: 0,
                                        thumb_w: 0,
                                        thumb_h: 0,
                                        dominant_rgb: [0, 0, 0],
                                        rgba: Vec::new(),
                                    },
                                });
                                continue;
                            }
                            Ok(Ok(decoded)) => {
                                let cached = CachedThumb {
                                    size: job.size,
                                    modified: job.modified,
                                    orig_w: decoded.orig_w,
                                    orig_h: decoded.orig_h,
                                    thumb_w: decoded.width,
                                    thumb_h: decoded.height,
                                    dominant_rgb: decoded.dominant_rgb,
                                    rgba: decoded.rgba,
                                };
                                let _ = db_tx.send((job.id, cached.clone()));
                                let _ = tx.send(ThumbReady {
                                    id: job.id,
                                    generation: job.generation,
                                    thumb: cached,
                                });
                            }
                        }
                    }
                })
                .ok();
        }

        Self {
            gpu_cache: LruCache::new(NonZeroUsize::new(GPU_THUMB_CACHE_CAP).unwrap()),
            ram_cache: LruCache::new(NonZeroUsize::new(RAM_THUMB_CACHE_CAP).unwrap()),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            generation,
            job_queue,
            result_rx,
        }
    }

    pub fn clear_for_new_folder(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.in_flight.clear();
        self.failed.clear();
        let (lock, _) = &*self.job_queue;
        if let Ok(mut q) = lock.lock() {
            q.clear();
        }
    }

    /// Drains ready thumbnails from workers and updates PhotoEntry metadata (dimensions, dominant color).
    pub fn poll_ready(&mut self, photos: &mut [PhotoEntry], id_to_idx: &std::collections::HashMap<u64, usize>) -> bool {
        let cur_gen = self.generation.load(Ordering::Relaxed);
        let mut received_any = false;
        let mut count = 0;

        while count < 64 {
            let Ok(msg) = self.result_rx.try_recv() else {
                break;
            };
            self.in_flight.remove(&msg.id);
            if msg.generation != cur_gen {
                continue;
            }
            if msg.thumb.thumb_w == 0 || msg.thumb.thumb_h == 0 {
                self.failed.insert(msg.id);
                continue;
            }
            if let Some(&idx) = id_to_idx.get(&msg.id) {
                if let Some(entry) = photos.get_mut(idx) {
                    entry.width = msg.thumb.orig_w;
                    entry.height = msg.thumb.orig_h;
                    entry.dominant_color = Some(msg.thumb.dominant_rgb);
                }
            }
            self.ram_cache.put(msg.id, msg.thumb);
            received_any = true;
            count += 1;
        }
        received_any
    }

    /// Drops cached copies of one photo (e.g. after it was deleted), so a
    /// file later recreated at the same path cannot inherit the old pixels.
    pub fn evict(&mut self, id: u64) {
        self.gpu_cache.pop(&id);
        self.ram_cache.pop(&id);
        self.failed.remove(&id);
    }

    /// Allows previously-failed thumbnails to be retried (called after a
    /// rescan, when a file that was mid-copy or corrupt may have been fixed).
    pub fn forget_failures(&mut self) {
        self.failed.clear();
    }

    pub fn get_or_request(&mut self, entry: &PhotoEntry, ctx: &egui::Context) -> Option<&TextureHandle> {
        // Validate cached copies against the *current* file stamp: the id is
        // only a path hash, so an externally edited file (rescan picked up a
        // new size/mtime) must not be served the pre-edit thumbnail forever.
        let ram_stale = matches!(
            self.ram_cache.peek(&entry.id),
            Some(t) if t.size != entry.size || t.modified != entry.modified
        );
        let gpu_stale = matches!(
            self.gpu_cache.peek(&entry.id),
            Some((size, modified, _)) if *size != entry.size || *modified != entry.modified
        );
        if ram_stale || gpu_stale {
            self.ram_cache.pop(&entry.id);
            self.gpu_cache.pop(&entry.id);
            self.failed.remove(&entry.id);
        }

        if self.gpu_cache.contains(&entry.id) {
            return self.gpu_cache.get(&entry.id).map(|v| &v.2);
        }

        if let Some(thumb) = self.ram_cache.get(&entry.id) {
            let image = ColorImage::from_rgba_unmultiplied(
                [thumb.thumb_w as usize, thumb.thumb_h as usize],
                &thumb.rgba,
            );
            let tex = ctx.load_texture(
                format!("thumb_{}", entry.id),
                image,
                TextureOptions::LINEAR,
            );
            self.gpu_cache.put(entry.id, (entry.size, entry.modified, tex));
            return self.gpu_cache.get(&entry.id).map(|v| &v.2);
        }

        if !self.in_flight.contains(&entry.id) && !self.failed.contains(&entry.id) {
            self.in_flight.insert(entry.id);
            let cur_gen = self.generation.load(Ordering::Relaxed);
            let (lock, cvar) = &*self.job_queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            // Push visible requests to front so rapid scrolling always prioritizes current viewport
            q.push_front(ThumbJob {
                id: entry.id,
                path: entry.path.clone(),
                size: entry.size,
                modified: entry.modified,
                generation: cur_gen,
            });
            while q.len() > MAX_PENDING_JOBS {
                if let Some(dropped) = q.pop_back() {
                    self.in_flight.remove(&dropped.id);
                }
            }
            cvar.notify_one();
        }
        None
    }

    pub fn is_loading(&self) -> bool {
        !self.in_flight.is_empty()
    }
}
