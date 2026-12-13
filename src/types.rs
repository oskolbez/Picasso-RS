use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "heic", "heif", "avif",
];

#[inline]
pub fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            SUPPORTED_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

#[derive(Clone, Debug)]
pub struct PhotoEntry {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub name_lower: String,
    pub size: u64,
    pub modified: u64,
    pub starred: bool,
    pub in_tray: bool,
    pub caption: String,
    pub tags: Vec<String>,
    pub width: u32,
    pub height: u32,
    pub dominant_color: Option<[u8; 3]>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PhotoMetadata {
    pub starred: bool,
    pub caption: String,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ExifSummary {
    pub camera: Option<String>,
    pub iso: Option<String>,
    pub exposure: Option<String>,
    pub f_number: Option<String>,
    pub focal_length: Option<String>,
    pub date_taken: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortMode {
    NameAsc,
    NameDesc,
    DateDesc,
    DateAsc,
    SizeDesc,
    SizeAsc,
}

impl SortMode {
    pub fn label(self) -> &'static str {
        match self {
            SortMode::NameAsc => "Имя (А → Я)",
            SortMode::NameDesc => "Имя (Я → А)",
            SortMode::DateDesc => "Дата (новые)",
            SortMode::DateAsc => "Дата (старые)",
            SortMode::SizeDesc => "Размер (больше)",
            SortMode::SizeAsc => "Размер (меньше)",
        }
    }

    pub const ALL: [SortMode; 6] = [
        SortMode::NameAsc,
        SortMode::NameDesc,
        SortMode::DateDesc,
        SortMode::DateAsc,
        SortMode::SizeDesc,
        SortMode::SizeAsc,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Grid,
    Viewer,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub last_folder: Option<PathBuf>,
    pub thumb_size: f32,
    pub sort_mode: SortMode,
    pub viewer_dim_alpha: u8,
    pub show_exif_in_viewer: bool,
    pub associate_with_standalone_viewer: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            last_folder: dirs::picture_dir().or_else(dirs::home_dir),
            thumb_size: 160.0,
            sort_mode: SortMode::NameAsc,
            viewer_dim_alpha: 200,
            show_exif_in_viewer: true,
            associate_with_standalone_viewer: true,
        }
    }
}

/// Fast deterministic 64-bit FNV-1a hash for path keys (case-insensitive on Windows).
#[inline]
pub fn hash_path(path: &Path) -> u64 {
    let s = path.to_string_lossy();
    let clean = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in clean.bytes() {
        let norm = if cfg!(windows) { b.to_ascii_lowercase() } else { b };
        hash ^= norm as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} ГБ", b / GB)
    } else if b >= MB {
        format!("{:.1} МБ", b / MB)
    } else if b >= KB {
        format!("{:.0} КБ", b / KB)
    } else {
        format!("{bytes} Б")
    }
}

/// Case-insensitive substring filter used by the grid search box.
/// `query_lower` and `name_lower` are expected to be already lowercased.
pub fn name_matches_query(name_lower: &str, query_lower: &str) -> bool {
    query_lower.is_empty() || name_lower.contains(query_lower)
}

/// Natural (Explorer-style) string comparison so "2.jpg" < "10.jpg" < "100.jpg".
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ia = 0usize;
    let mut ib = 0usize;

    while ia < ab.len() && ib < bb.len() {
        let ca = ab[ia];
        let cb = bb[ib];
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let start_a = ia;
            while ia < ab.len() && ab[ia].is_ascii_digit() {
                ia += 1;
            }
            let start_b = ib;
            while ib < bb.len() && bb[ib].is_ascii_digit() {
                ib += 1;
            }
            let run_a = &ab[start_a..ia];
            let run_b = &bb[start_b..ib];

            let trim_a = run_a.iter().position(|&c| c != b'0').unwrap_or(run_a.len());
            let trim_b = run_b.iter().position(|&c| c != b'0').unwrap_or(run_b.len());
            let sig_a = &run_a[trim_a..];
            let sig_b = &run_b[trim_b..];

            match sig_a.len().cmp(&sig_b.len()) {
                Ordering::Equal => {}
                ord => return ord,
            }
            match sig_a.cmp(sig_b) {
                Ordering::Equal => {}
                ord => return ord,
            }
            // Same numeric value: fewer leading zeros first (like Windows Explorer)
            match run_a.len().cmp(&run_b.len()) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        } else {
            let ca_s = &a[ia..];
            let cb_s = &b[ib..];
            let ch_a = ca_s.chars().next().unwrap();
            let ch_b = cb_s.chars().next().unwrap();
            ia += ch_a.len_utf8();
            ib += ch_b.len_utf8();
            let la = ch_a.to_lowercase();
            let lb = ch_b.to_lowercase();
            match la.cmp(lb) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
    }

    ab.len().cmp(&bb.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;
    use std::path::Path;

    #[test]
    fn name_filter_matches_case_insensitive_substrings() {
        assert!(name_matches_query("img_0042.jpg", ""));
        assert!(name_matches_query("img_0042.jpg", "img_"));
        assert!(name_matches_query("img_0042.jpg", "0042"));
        assert!(name_matches_query("img_0042.jpg", ".jpg"));
        assert!(!name_matches_query("img_0042.jpg", "png"));
        assert!(!name_matches_query("img_0042.jpg", "42.jpg_"));
    }

    #[test]
    fn natural_cmp_orders_numbers_numerically() {
        assert_eq!(natural_cmp("2.jpg", "10.jpg"), Ordering::Less);
        assert_eq!(natural_cmp("10.jpg", "2.jpg"), Ordering::Greater);
        assert_eq!(natural_cmp("img2", "img10"), Ordering::Less);
        assert_eq!(natural_cmp("img10", "img2"), Ordering::Greater);
        assert_eq!(natural_cmp("img2", "img2"), Ordering::Equal);
        assert_eq!(natural_cmp("007", "7"), Ordering::Greater);
        assert_eq!(natural_cmp("1.jpg", "01.jpg"), Ordering::Less);
    }

    #[test]
    fn natural_cmp_is_case_insensitive() {
        assert_eq!(natural_cmp("Photo.JPG", "photo.jpg"), Ordering::Equal);
        assert_eq!(natural_cmp("a", "B"), Ordering::Less);
    }

    #[test]
    fn natural_cmp_falls_back_to_length() {
        assert_eq!(natural_cmp("abc", "abcd"), Ordering::Less);
        assert_eq!(natural_cmp("abcd", "abc"), Ordering::Greater);
        assert_eq!(natural_cmp("", ""), Ordering::Equal);
    }

    #[test]
    fn hash_path_is_deterministic_and_strips_prefix() {
        let plain = hash_path(Path::new(r"C:\Photos\One.JPG"));
        let prefixed = hash_path(Path::new(r"\\?\C:\Photos\One.JPG"));
        assert_eq!(plain, prefixed);
        assert_eq!(plain, hash_path(Path::new(r"C:\Photos\One.JPG")));
        assert_ne!(plain, hash_path(Path::new(r"C:\Photos\Two.JPG")));
    }

    #[test]
    fn hash_path_case_sensitivity_matches_platform() {
        let upper = hash_path(Path::new(r"C:\Photos\One.JPG"));
        let lower = hash_path(Path::new(r"c:\photos\one.jpg"));
        if cfg!(windows) {
            assert_eq!(upper, lower);
        } else {
            assert_ne!(upper, lower);
        }
    }
}
