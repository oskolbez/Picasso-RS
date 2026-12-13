# Picasso RS

An ultra-fast, fully offline photo browser and viewer for Windows, written in Rust.

Picasso RS combines a folder browser with a lightweight image viewer inspired by classic desktop photo managers. It is designed to open large folders quickly, generate thumbnails in the background, and view full-resolution images without uploading anything anywhere: all scanning, decoding, caching, and settings storage happen locally on your machine.

## Highlights

- **Two programs in one release**
  - `picasso-rs.exe` — the main photo browser with a folder tree, thumbnail grid, search, stars, and a photo tray.
  - `picasso-viewer.exe` — a standalone, borderless overlay viewer for quickly opening a single image or archive.
- **Fast browsing of large folders** — background folder scanning in batches, a virtualized thumbnail grid, parallel thumbnail workers, and prefetching of neighbouring full images in the viewer.
- **Persistent thumbnail cache** — thumbnails, photo metadata (such as stars), and settings are stored in a local `redb` database and validated against file size and modification time, so edited files are re-decoded automatically.
- **Live folder watching** — the browser watches the current folder (debounced) and refreshes the listing when files are created, changed, or removed, while preserving the open viewer, selection, and tray where possible.
- **Full-resolution viewing** — zoom to fit, 100%, or fit-width; pan by dragging; temporary 90° rotation; EXIF summary display; and tiled rendering for images larger than a single GPU texture.
- **Archives as folders** — browse supported images inside `.zip` and `.cbz` files directly, and move between neighbouring folders/archives from the viewer.
- **Windows integration** — optional file associations for images and `.cbz` files, copy image/file to the Clipboard, “Show in Explorer”, and delete-to-Recycle-Bin actions.

## Programs

### `picasso-rs` — photo browser

The main window provides:

- A left sidebar with Quick Access folders (Pictures, Desktop, Documents, Downloads) and a drive/folder tree.
- A thumbnail grid with an adjustable thumbnail size (80–280 px, persisted), folder chips for subfolders and archives, and filename search.
- Sorting by name (natural, Explorer-style order: `2.jpg` before `10.jpg`), date, or file size, in ascending or descending order.
- A “starred only” filter. Stars are persisted per photo path in the local cache.
- A bottom **photo tray** for collecting photos (`+` badge or `T`), jumping to a tray photo, removing items, clearing the tray, or exporting copies of tray photos to a chosen folder. Export uniquifies duplicate filenames instead of overwriting them.
- A translucent in-app viewer overlay over the grid. At the first/last photo, navigation continues into the adjacent folder or archive.

You can start it with an optional path argument:

```text
picasso-rs.exe [folder | image-file | archive.zip/.cbz]
```

With no argument, it reopens the last used folder (falling back to your Pictures folder, then your home folder). Opening an image file starts the browser in that file’s folder with the image open in the viewer. Opening a `.zip`/`.cbz` browses the archive itself.

### `picasso-viewer` — standalone viewer

A small borderless viewer intended as a fast default image viewer:

- Starts as an overlay covering the current monitor’s work area, showing the photo over a dimmed snapshot of the desktop.
- Clicking the backdrop outside the photo and control pill switches to a normal windowed window; `F11` toggles between overlay and windowed modes, and maximising the windowed window returns to overlay mode.
- Supports the same zoom/pan/rotate controls and context menu as the in-app viewer, plus “Open in Picasso RS”, which launches `picasso-rs.exe` located next to `picasso-viewer.exe`.
- Navigates through other images in the same folder (or archive), and at the ends jumps to adjacent folders/archives.

```text
picasso-viewer.exe [image-file | archive.zip/.cbz]
```

With no argument, it shows a file picker for images and archives.

Both executables should normally be kept in the same folder: the viewer looks for `picasso-rs.exe` next to itself, and the browser looks for `picasso-viewer.exe` next to itself when applying file associations.

## Supported formats

Recognised by extension (`.jpg`, `.jpeg`, `.png`, `.webp`, `.gif`, `.bmp`, `.tif`, `.tiff`, `.heic`, `.heif`, `.avif`):

| Format | Notes |
| --- | --- |
| JPEG | Fast path: `zune-jpeg` for full images and DCT-scaled (1/2, 1/4, 1/8) decoding for thumbnails. Decoded by magic bytes, so misnamed files still work. |
| PNG, WebP, BMP, TIFF | Decoded with the Rust `image` crate. |
| GIF | First frame as a still image; animated GIFs are played in the viewer (bounded to 360 frames / 512 MiB of decoded animation data). |
| HEIC / HEIF / AVIF | Decoded via an optional external `ffmpeg` fallback (not bundled) — see below. Detection is by ISOBMFF brand, so HEIC/AVIF data renamed to `.png`/`.jpg` is still recognised. |

Archives: `.zip` and `.cbz` files are treated as browsable containers. Images inside archives can be viewed and copied, but cannot be deleted to the Recycle Bin from inside the archive.

EXIF orientation (all 8 orientations) is applied automatically, and an EXIF summary — camera, focal length, f-number, exposure, ISO, and date taken — can be shown in the viewer pill (toggleable in Settings).

## Optional: HEIC/AVIF via ffmpeg

HEIC/AVIF decoding requires an `ffmpeg` executable, looked for in this order:

1. Next to `picasso-rs.exe` / `picasso-viewer.exe`
2. On the `PATH`
3. Under `%LOCALAPPDATA%\ffmpeg\*\bin`

If `ffmpeg` is not found, HEIC/AVIF files are listed but shown as failed to decode; all other formats work without it. The ffmpeg fallback also acts as a last resort for other files the built-in decoders reject. It runs as a child process with a 60-second timeout.

## Keyboard shortcuts

### Browser grid

| Key | Action |
| --- | --- |
| `Enter` | Open the selected photo in the viewer |
| `Space` | Toggle star on the selected photo |
| `T` | Add/remove the selected photo from the tray |
| `Delete` | Move the selected photo to the Recycle Bin |
| `Ctrl+O` | Open a folder |

### Viewer (both the in-app overlay and the standalone viewer)

| Key | Action |
| --- | --- |
| `←` / `A` | Previous photo (or previous folder/archive at the start) |
| `→` / `D` | Next photo (or next folder/archive at the end) |
| `Esc` / `Enter` | Close the viewer (standalone viewer: exit) |
| `Space` | Toggle star (in-app viewer only) |
| `T` | Toggle tray (in-app viewer only) |
| `0` | Fit image to screen |
| `1` | View at 100% (original size) |
| `W` | Fit image width to screen |
| `+` / `=` | Zoom in |
| `-` | Zoom out |
| `↑` / `↓` (hold) | Zoom in / out continuously |
| `F11` | Toggle fullscreen (in-app) / overlay ↔ windowed (standalone) |
| `Ctrl+C` | Copy image to Clipboard as a bitmap |
| `Ctrl+Shift+C` | Copy file to Clipboard |
| `Ctrl+L` / `Ctrl+R` | Rotate view 90° left / right (display only; the file is not modified) |
| `Delete` | Move photo to the Recycle Bin |
| Mouse wheel | Zoom (with detents at fit-size and 100%) |
| Drag | Pan when zoomed |
| Double-click | Reset to fit-to-screen |
| Right-click | Context menu (copy, rotate, zoom, open in Picasso RS / Explorer, delete, captions) |

## Settings and file associations

Settings are available from the **Settings** button in the browser toolbar:

- **Windows file associations** — choose which extensions (`.jpg`, `.jpeg`, `.png`, `.webp`, `.gif`, `.bmp`, `.tif`, `.tiff`, `.heic`, `.heif`, `.avif`, `.cbz`) open with Picasso RS, and whether they open in the standalone viewer or the main browser. Applying registers the `PicassoRS.Viewer` ProgID under the current user’s registry keys; a button also opens Windows Settings → Default apps.
- **Viewer background dimming** for the in-app overlay (35–95%).
- **Show EXIF** information in the viewer.
- **Clear thumbnail cache**.

## Cache and privacy

Picasso RS works fully offline and stores its local data in:

```text
%LOCALAPPDATA%\picasso-rs\cache.redb
```

The `redb` database holds three tables: cached thumbnails, per-photo metadata (stars, captions, tags), and app settings. Thumbnail and metadata entries are keyed by a hash of the file path and validated against file size and modification time. If another instance holds the database lock, a per-session fallback database (`cache_session_<pid>.redb`) is used instead. In memory, thumbnails use LRU caches (2,500 RAM / 800 GPU entries) and full images use a 7-entry LRU with neighbour prefetch.

Nothing is uploaded, and no telemetry is collected. Deleting the `%LOCALAPPDATA%\picasso-rs` folder removes the cache and settings (stars included); the thumbnail cache alone can also be cleared from Settings.

## Building from source

### Prerequisites

- Windows, Rust (edition 2024) with the `stable-x86_64-pc-windows-gnullvm` toolchain:

  ```powershell
  rustup toolchain install stable-x86_64-pc-windows-gnullvm
  ```

- The build is fully offline once dependencies are in your local Cargo cache: it uses vendored/cached crates only (`--offline`), compiles two binaries, and embeds `assets/picasso-rs.ico` and `assets/picasso-viewer.ico` into them on Windows via `build.rs`.

### Commands

```powershell
cargo +stable-x86_64-pc-windows-gnullvm test --offline
cargo +stable-x86_64-pc-windows-gnullvm build --release --offline
```

Release outputs:

```text
target\release\picasso-rs.exe
target\release\picasso-viewer.exe
```

Optional test helpers: the decoder tests can be pointed at out-of-tree samples with the `PICASSO_RS_SAMPLE_IMAGE` and `PICASSO_RS_SAMPLE_HEIC` environment variables; they are skipped when unset.

### Project layout

```text
src/main.rs              Main browser application (picasso-rs)
src/bin/picasso_viewer.rs Standalone viewer (picasso-viewer)
src/decoder.rs           Image decoding, EXIF orientation, ffmpeg fallback
src/cache.rs             redb thumbnail/metadata/settings store
src/folder_scanner.rs    Background folder scanning and file watching
src/archive.rs           .zip/.cbz browsing and adjacent-container traversal
src/thumb_manager.rs     Parallel thumbnail workers and caches
src/ui/                  Grid, folder tree, tray, settings, viewer UI
src/win_assoc.rs         Windows file associations
src/win_clipboard.rs     Clipboard, Explorer reveal, Recycle Bin
assets/                  Icons embedded into the executables
build.rs                 Embeds the .ico files on Windows
```

## License

Released under the [MIT License](LICENSE). Copyright (c) 2026 Picasso RS contributors.

## Disclaimer

Independent open-source project inspired by Google Picasa 3; not affiliated with or endorsed by Google.
