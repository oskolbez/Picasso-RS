use crate::types::{hash_path, is_supported_image, natural_cmp, PhotoEntry};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub fn is_archive_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("zip") || e.eq_ignore_ascii_case("cbz"))
            .unwrap_or(false)
}

pub fn is_archive_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("zip") || e.eq_ignore_ascii_case("cbz"))
        .unwrap_or(false)
}

/// If `path` points inside a `.zip`/`.cbz` file (e.g. `C:\Manga\ch1.cbz\001.jpg`),
/// returns `(archive_file_path, inner_entry_name)`.
pub fn split_virtual_archive_path(path: &Path) -> Option<(PathBuf, String)> {
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if is_archive_ext(parent) && parent.is_file() {
            if let Ok(rel) = path.strip_prefix(parent) {
                let inner = rel.to_string_lossy().replace('\\', "/");
                if !inner.is_empty() {
                    return Some((parent.to_path_buf(), inner));
                }
            }
            return None;
        }
        cur = parent;
    }
    None
}

/// Reads raw image bytes from disk or from inside a `.zip`/`.cbz` archive.
pub fn read_image_bytes(path: &Path) -> Result<Vec<u8>, String> {
    if let Some((archive_path, inner_name)) = split_virtual_archive_path(path) {
        let file = File::open(&archive_path).map_err(|e| e.to_string())?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
        let mut entry = archive.by_name(&inner_name).map_err(|e| e.to_string())?;
        // entry.size() is attacker-controlled metadata from the zip header;
        // never pre-allocate gigabytes based on it. read_to_end grows the
        // buffer to the actually-decompressed size.
        let mut buf = Vec::with_capacity((entry.size() as usize).min(64 * 1024 * 1024));
        entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        return Ok(buf);
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

pub fn list_archive_images(archive_path: &Path) -> Result<Vec<PhotoEntry>, String> {
    let file = File::open(archive_path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let archive_mod = std::fs::metadata(archive_path)
        .and_then(|m| m.modified())
        .and_then(|t| t.duration_since(UNIX_EPOCH).map_err(|_| std::io::ErrorKind::Other.into()))
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut entries = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index(i) else { continue };
        if entry.is_dir() {
            continue;
        }
        let inner_name = entry.name().to_string();
        let inner_path = Path::new(&inner_name);
        if !is_supported_image(inner_path) {
            continue;
        }
        let file_name = inner_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| inner_name.clone());
        let virtual_path = archive_path.join(inner_name.replace('/', std::path::MAIN_SEPARATOR_STR));
        // A zip may legally contain entries that differ only by case
        // ("A.jpg" vs "a.jpg"), which hash_path intentionally conflates on
        // Windows. Disambiguate such ids so the in-memory map and the
        // thumbnail/viewer caches do not merge two different images.
        let mut id = hash_path(&virtual_path);
        let mut dup = 0u32;
        while !seen_ids.insert(id) {
            dup = dup.saturating_add(1);
            id = hash_path(&PathBuf::from(format!(
                "{}#{dup}",
                virtual_path.to_string_lossy()
            )));
        }
        entries.push(PhotoEntry {
            id,
            path: virtual_path,
            name_lower: file_name.to_lowercase(),
            name: file_name,
            size: entry.size(),
            modified: archive_mod,
            starred: false,
            in_tray: false,
            caption: String::new(),
            tags: Vec::new(),
            width: 0,
            height: 0,
            dominant_color: None,
        });
    }

    entries.sort_by(|a, b| {
        let ap = a.path.to_string_lossy();
        let bp = b.path.to_string_lossy();
        natural_cmp(&ap, &bp)
    });
    Ok(entries)
}

fn should_skip_name(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
        || name.eq_ignore_ascii_case("System Volume Information")
}

/// Lists naturally-sorted subdirectories and `.zip`/`.cbz` archives inside `dir`.
pub fn list_container_children(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if should_skip_name(&name) {
                return None;
            }
            let p = e.path();
            if p.is_dir() || is_archive_file(&p) {
                Some(p)
            } else {
                None
            }
        })
        .collect();

    items.sort_by(|a, b| {
        let an = a.file_name().unwrap_or_default().to_string_lossy();
        let bn = b.file_name().unwrap_or_default().to_string_lossy();
        natural_cmp(&an, &bn)
    });
    items
}

pub fn container_has_images(container: &Path) -> bool {
    if is_archive_file(container) {
        let Ok(file) = File::open(container) else {
            return false;
        };
        let Ok(mut archive) = zip::ZipArchive::new(file) else {
            return false;
        };
        for i in 0..archive.len() {
            if let Ok(entry) = archive.by_index(i) {
                if !entry.is_dir() && is_supported_image(Path::new(entry.name())) {
                    return true;
                }
            }
        }
        return false;
    }
    let Ok(rd) = std::fs::read_dir(container) else {
        return false;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() && is_supported_image(&p) {
            return true;
        }
    }
    false
}

fn find_first_non_empty_in_subtree(root: &Path, forward: bool, depth_left: usize) -> Option<PathBuf> {
    if is_archive_file(root) {
        return if container_has_images(root) {
            Some(root.to_path_buf())
        } else {
            None
        };
    }
    if forward && container_has_images(root) {
        return Some(root.to_path_buf());
    }
    if depth_left > 0 {
        let mut children = list_container_children(root);
        if !forward {
            children.reverse();
        }
        for child in children {
            if let Some(found) = find_first_non_empty_in_subtree(&child, forward, depth_left - 1) {
                return Some(found);
            }
        }
    }
    if !forward && container_has_images(root) {
        return Some(root.to_path_buf());
    }
    None
}

/// Hierarchical DFS folder/archive traversal (pre-order, naturally sorted):
/// - `direction > 0`: enters subfolders/archives first; when exhausted, moves to next sibling
///   and walks up parent directories until a non-empty folder/archive is found.
/// - `direction < 0`: moves to previous sibling's deepest last subfolder/archive, or parent.
pub fn find_adjacent_container(current: &Path, direction: i32) -> Option<PathBuf> {
    if direction > 0 {
        // 1. Subfolders / archives inside current directory
        if current.is_dir() {
            for child in list_container_children(current) {
                if let Some(found) = find_first_non_empty_in_subtree(&child, true, 4) {
                    return Some(found);
                }
            }
        }

        // 2. Walk up parents and check subsequent siblings
        let mut node = current.to_path_buf();
        for _ in 0..5 {
            let Some(parent) = node.parent() else { break };
            // Don't traverse across top-level drive root (e.g. C:\Users -> C:\Windows)
            if parent.parent().is_none() {
                break;
            }
            let siblings = list_container_children(parent);
            if let Some(idx) = siblings.iter().position(|s| s == &node) {
                for sib in &siblings[idx + 1..] {
                    if let Some(found) = find_first_non_empty_in_subtree(sib, true, 4) {
                        return Some(found);
                    }
                }
            }
            node = parent.to_path_buf();
        }
        None
    } else {
        // Backward: walk up parents and check preceding siblings in reverse
        let mut node = current.to_path_buf();
        for _ in 0..5 {
            let Some(parent) = node.parent() else { break };
            if parent.parent().is_none() {
                break;
            }
            let siblings = list_container_children(parent);
            if let Some(idx) = siblings.iter().position(|s| s == &node) {
                for sib in siblings[..idx].iter().rev() {
                    if let Some(found) = find_first_non_empty_in_subtree(sib, false, 4) {
                        return Some(found);
                    }
                }
            }
            if container_has_images(parent) {
                return Some(parent.to_path_buf());
            }
            node = parent.to_path_buf();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn archive_listing_dedupes_case_variant_ids_and_reads_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "picasso-rs-archive-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("test.cbz");

        {
            let file = File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            for (name, bytes) in [
                ("A.jpg", &b"upper"[..]),
                ("a.jpg", &b"lower"[..]),
                ("sub/b.png", &b"bee"[..]),
                ("notes.txt", &b"skip"[..]),
            ] {
                writer.start_file(name, options).unwrap();
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
        }

        let entries = list_archive_images(&zip_path).unwrap();
        // notes.txt is not an image; A.jpg/a.jpg are distinct zip entries
        // and must not collapse onto one id (hash_path is case-insensitive).
        assert_eq!(entries.len(), 3);
        let ids: std::collections::HashSet<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), 3);

        let upper = entries.iter().find(|e| e.name == "A.jpg").unwrap();
        assert_eq!(read_image_bytes(&upper.path).unwrap(), b"upper");
        let nested = entries.iter().find(|e| e.name == "b.png").unwrap();
        assert_eq!(read_image_bytes(&nested.path).unwrap(), b"bee");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
