use crate::types::{AppSettings, PhotoMetadata};
use redb::{Database, ReadableDatabase, TableDefinition};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const THUMBS_TABLE: TableDefinition<u64, &[u8]> = TableDefinition::new("thumbs");
const META_TABLE: TableDefinition<u64, &str> = TableDefinition::new("metadata");
const SETTINGS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("settings");

#[derive(Clone, Debug)]
pub struct CachedThumb {
    pub size: u64,
    pub modified: u64,
    pub orig_w: u32,
    pub orig_h: u32,
    pub thumb_w: u32,
    pub thumb_h: u32,
    pub dominant_rgb: [u8; 3],
    pub rgba: Vec<u8>,
}

pub struct AppCache {
    db: Arc<Database>,
}

impl AppCache {
    pub fn open() -> Result<Self, Box<dyn std::error::Error>> {
        let base_dir = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("picasso-rs");
        Self::open_in(&base_dir)
    }

    /// Opens (or creates) the cache database inside `base_dir`.
    pub fn open_in(base_dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(base_dir)?;
        let db_path = base_dir.join("cache.redb");
        let db = match Database::create(&db_path) {
            Ok(d) => d,
            Err(_) => {
                // Fallback to per-process cache if another instance holds the lock.
                // Remove stale session files from previous runs first (best effort:
                // files still opened by a live instance cannot be removed on
                // Windows and are simply skipped), otherwise every such launch
                // leaks one more .redb file forever.
                if let Ok(entries) = std::fs::read_dir(base_dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.starts_with("cache_session_") && name.ends_with(".redb") {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
                let fallback = base_dir.join(format!("cache_session_{}.redb", std::process::id()));
                Database::create(fallback)?
            }
        };

        // Ensure tables exist
        let write_txn = db.begin_write()?;
        {
            let _ = write_txn.open_table(THUMBS_TABLE)?;
            let _ = write_txn.open_table(META_TABLE)?;
            let _ = write_txn.open_table(SETTINGS_TABLE)?;
        }
        write_txn.commit()?;

        Ok(Self { db: Arc::new(db) })
    }

    pub fn load_settings(&self) -> AppSettings {
        let Ok(read_txn) = self.db.begin_read() else {
            return AppSettings::default();
        };
        let Ok(table) = read_txn.open_table(SETTINGS_TABLE) else {
            return AppSettings::default();
        };
        let Ok(Some(val)) = table.get("app_settings") else {
            return AppSettings::default();
        };
        let mut settings: AppSettings = serde_json::from_str(val.value()).unwrap_or_default();
        // A hand-edited/corrupt settings file must not break the grid layout:
        // clamp the thumbnail size to the range the UI slider can produce.
        if !settings.thumb_size.is_finite() || settings.thumb_size <= 0.0 {
            settings.thumb_size = AppSettings::default().thumb_size;
        } else {
            settings.thumb_size = settings.thumb_size.clamp(80.0, 280.0);
        }
        settings
    }

    pub fn save_settings(&self, settings: &AppSettings) {
        let Ok(json) = serde_json::to_string(settings) else {
            return;
        };
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(SETTINGS_TABLE) {
                let _ = table.insert("app_settings", json.as_str());
            }
            let _ = write_txn.commit();
        }
    }

    pub fn get_metadata(&self, path_id: u64) -> Option<PhotoMetadata> {
        let read_txn = self.db.begin_read().ok()?;
        let table = read_txn.open_table(META_TABLE).ok()?;
        let val = table.get(path_id).ok()??;
        serde_json::from_str(val.value()).ok()
    }

    pub fn set_metadata(&self, path_id: u64, meta: &PhotoMetadata) {
        let Ok(json) = serde_json::to_string(meta) else {
            return;
        };
        if let Ok(write_txn) = self.db.begin_write() {
            if let Ok(mut table) = write_txn.open_table(META_TABLE) {
                let _ = table.insert(path_id, json.as_str());
            }
            let _ = write_txn.commit();
        }
    }

    pub fn get_thumb(&self, path_id: u64, expected_size: u64, expected_modified: u64) -> Option<CachedThumb> {
        let read_txn = self.db.begin_read().ok()?;
        let table = read_txn.open_table(THUMBS_TABLE).ok()?;
        let guard = table.get(path_id).ok()??;
        let bytes = guard.value();
        // Header: 8 + 8 + 4 + 4 + 4 + 4 + 3 = 35 bytes
        if bytes.len() < 35 {
            return None;
        }
        let size = u64::from_le_bytes(bytes[0..8].try_into().ok()?);
        let modified = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
        if size != expected_size || modified != expected_modified {
            return None;
        }
        let orig_w = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
        let orig_h = u32::from_le_bytes(bytes[20..24].try_into().ok()?);
        let thumb_w = u32::from_le_bytes(bytes[24..28].try_into().ok()?);
        let thumb_h = u32::from_le_bytes(bytes[28..32].try_into().ok()?);
        let dominant_rgb = [bytes[32], bytes[33], bytes[34]];
        // Corrupt cache data must not overflow the multiplication and wrap
        // into a false-positive length match.
        let Some(expected_rgba_len) = (thumb_w as usize)
            .checked_mul(thumb_h as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return None;
        };
        let payload = &bytes[35..];
        if payload.len() != expected_rgba_len {
            return None;
        }
        Some(CachedThumb {
            size,
            modified,
            orig_w,
            orig_h,
            thumb_w,
            thumb_h,
            dominant_rgb,
            rgba: payload.to_vec(),
        })
    }

    pub fn put_thumbs_batch(&self, items: &[(u64, CachedThumb)]) {
        if items.is_empty() {
            return;
        }
        let Ok(write_txn) = self.db.begin_write() else {
            return;
        };
        if let Ok(mut table) = write_txn.open_table(THUMBS_TABLE) {
            for (path_id, thumb) in items {
                let mut buf = Vec::with_capacity(35 + thumb.rgba.len());
                buf.extend_from_slice(&thumb.size.to_le_bytes());
                buf.extend_from_slice(&thumb.modified.to_le_bytes());
                buf.extend_from_slice(&thumb.orig_w.to_le_bytes());
                buf.extend_from_slice(&thumb.orig_h.to_le_bytes());
                buf.extend_from_slice(&thumb.thumb_w.to_le_bytes());
                buf.extend_from_slice(&thumb.thumb_h.to_le_bytes());
                buf.extend_from_slice(&thumb.dominant_rgb);
                buf.extend_from_slice(&thumb.rgba);
                let _ = table.insert(*path_id, buf.as_slice());
            }
        }
        let _ = write_txn.commit();
    }

    pub fn remove_thumbs(&self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        let Ok(write_txn) = self.db.begin_write() else {
            return;
        };
        if let Ok(mut table) = write_txn.open_table(THUMBS_TABLE) {
            for id in ids {
                let _ = table.remove(*id);
            }
        }
        let _ = write_txn.commit();
    }

    pub fn clear_thumb_cache(&self) -> Result<(), String> {
        let write_txn = self.db.begin_write().map_err(|e| e.to_string())?;
        let _ = write_txn.delete_table(THUMBS_TABLE);
        let _ = write_txn.open_table(THUMBS_TABLE);
        write_txn.commit().map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "picasso-rs-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_thumb() -> CachedThumb {
        CachedThumb {
            size: 1234,
            modified: 5678,
            orig_w: 4,
            orig_h: 2,
            thumb_w: 2,
            thumb_h: 1,
            dominant_rgb: [10, 20, 30],
            rgba: vec![7u8; 2 * 1 * 4],
        }
    }

    #[test]
    fn thumb_roundtrip_and_invalidation() {
        let dir = temp_dir("thumbs");
        let cache = AppCache::open_in(&dir).unwrap();
        let thumb = sample_thumb();
        cache.put_thumbs_batch(&[(42, thumb.clone())]);

        let loaded = cache
            .get_thumb(42, thumb.size, thumb.modified)
            .expect("cached thumb");
        assert_eq!(loaded.thumb_w, 2);
        assert_eq!(loaded.thumb_h, 1);
        assert_eq!(loaded.dominant_rgb, [10, 20, 30]);
        assert_eq!(loaded.rgba, thumb.rgba);

        // Any change of size or mtime invalidates the entry
        assert!(cache.get_thumb(42, thumb.size + 1, thumb.modified).is_none());
        assert!(cache.get_thumb(42, thumb.size, thumb.modified + 1).is_none());

        cache.remove_thumbs(&[42]);
        assert!(cache.get_thumb(42, thumb.size, thumb.modified).is_none());

        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_thumb_dimensions_do_not_panic() {
        let dir = temp_dir("corrupt");
        let cache = AppCache::open_in(&dir).unwrap();
        let mut thumb = sample_thumb();
        thumb.thumb_w = u32::MAX;
        thumb.thumb_h = u32::MAX;
        thumb.rgba = vec![0u8; 8];
        cache.put_thumbs_batch(&[(9, thumb)]);
        // Length validation must use checked arithmetic and simply miss.
        assert!(cache.get_thumb(9, 1234, 5678).is_none());
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_and_settings_roundtrip() {
        let dir = temp_dir("meta");
        let cache = AppCache::open_in(&dir).unwrap();

        let mut settings = AppSettings::default();
        settings.thumb_size = 222.0;
        settings.sort_mode = crate::types::SortMode::SizeDesc;
        cache.save_settings(&settings);
        let loaded = cache.load_settings();
        assert_eq!(loaded.thumb_size, 222.0);
        assert_eq!(loaded.sort_mode, crate::types::SortMode::SizeDesc);

        // Out-of-range values from a hand-edited settings file are clamped.
        let mut wild = AppSettings::default();
        wild.thumb_size = 10000.0;
        cache.save_settings(&wild);
        assert_eq!(cache.load_settings().thumb_size, 280.0);

        let meta = PhotoMetadata {
            starred: true,
            caption: "test".into(),
            tags: vec!["a".into(), "b".into()],
        };
        cache.set_metadata(7, &meta);
        let loaded = cache.get_metadata(7).expect("metadata");
        assert!(loaded.starred);
        assert_eq!(loaded.caption, "test");
        assert_eq!(loaded.tags, vec!["a".to_string(), "b".to_string()]);
        assert!(cache.get_metadata(8).is_none());

        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_thumb_cache_removes_everything() {
        let dir = temp_dir("clear");
        let cache = AppCache::open_in(&dir).unwrap();
        let thumb = sample_thumb();
        cache.put_thumbs_batch(&[(1, thumb.clone()), (2, thumb.clone())]);
        assert!(cache.get_thumb(1, thumb.size, thumb.modified).is_some());

        cache.clear_thumb_cache().unwrap();
        assert!(cache.get_thumb(1, thumb.size, thumb.modified).is_none());
        assert!(cache.get_thumb(2, thumb.size, thumb.modified).is_none());

        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
