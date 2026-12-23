use crate::types::ExifSummary;
use exif::{In, Reader, Tag};
use fast_image_resize as fr;
use image::AnimationDecoder;
use jpeg_decoder::{Decoder as ScaledJpegDecoder, PixelFormat};
use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

pub const THUMB_MAX_EDGE: u32 = 224;

#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub orig_w: u32,
    pub orig_h: u32,
    pub rgba: Vec<u8>,
    pub dominant_rgb: [u8; 3],
}

fn parse_exif<R: std::io::BufRead + std::io::Seek>(reader: &mut R) -> (u16, ExifSummary) {
    let Ok(exif) = Reader::new().read_from_container(reader) else {
        return (1, ExifSummary::default());
    };

    let orientation = exif
        .get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .unwrap_or(1) as u16;

    let get_str = |tag: Tag| -> Option<String> {
        exif.get_field(tag, In::PRIMARY)
            .map(|f| f.display_value().with_unit(&exif).to_string())
            .map(|s| s.trim_matches('"').trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let make = get_str(Tag::Make);
    let model = get_str(Tag::Model);
    let camera = match (make, model) {
        (Some(mk), Some(md)) => {
            if md.to_lowercase().starts_with(&mk.to_lowercase()) {
                Some(md)
            } else {
                Some(format!("{mk} {md}"))
            }
        }
        (None, Some(md)) => Some(md),
        (Some(mk), None) => Some(mk),
        (None, None) => None,
    };

    let summary = ExifSummary {
        camera,
        iso: get_str(Tag::PhotographicSensitivity).map(|s| format!("ISO {s}")),
        exposure: get_str(Tag::ExposureTime),
        f_number: get_str(Tag::FNumber),
        focal_length: get_str(Tag::FocalLength),
        date_taken: get_str(Tag::DateTimeOriginal).or_else(|| get_str(Tag::DateTime)),
    };

    (orientation, summary)
}

pub fn read_exif_orientation_and_summary(path: &Path) -> (u16, ExifSummary) {
    if crate::archive::split_virtual_archive_path(path).is_some() {
        // Images inside .zip/.cbz need their EXIF orientation too (phone
        // photos in a comic archive would otherwise stay sideways). The
        // entry bytes are read once here for the header parse; the caller
        // reads them again for decoding, which is sequential, not concurrent.
        return match crate::archive::read_image_bytes(path) {
            Ok(bytes) => parse_exif(&mut Cursor::new(bytes)),
            Err(_) => (1, ExifSummary::default()),
        };
    }
    let Ok(file) = File::open(path) else {
        return (1, ExifSummary::default());
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    parse_exif(&mut reader)
}

/// Hard ceiling for a single full-resolution decode: 512 MP of RGBA is a
/// 2 GiB buffer. Anything above that is treated as undecodable instead of
/// attempting an allocation that will simply abort the process.
const MAX_DECODE_PIXELS: u64 = 512_000_000;

fn checked_rgba_len(w: u32, h: u32) -> Option<usize> {
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
}

/// Decoding limits matching our own MAX_DECODE_PIXELS ceiling. The image
/// crate's default max_alloc is 512 MiB (~128 MP RGBA), which rejects
/// perfectly legitimate huge scans/tall comics (e.g. a 3880x38506 PNG or a
/// 12208x17280 JPEG) that Explorer and ffmpeg decode fine. Our pixel-count
/// checks elsewhere enforce the real ceiling; this only stops the crate
/// from being stricter than that.
fn generous_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_PIXELS * 4 + 64 * 1024 * 1024);
    limits
}

/// True when `bytes` look like an ISOBMFF still-image file (HEIF/HEIC or
/// AVIF) by major/compatible brand — regardless of the file extension.
/// Phone photos renamed to `.png`/`.jpg` (hash-style names from certain
/// messengers/cloud exports) are exactly this case, and Windows Explorer
/// happily previews them via its HEIF codec while the `image` crate
/// cannot decode them at all.
fn looks_like_heif_avif(bytes: &[u8]) -> bool {
    const BRANDS: &[&[u8; 4]] = &[
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"hev1", b"hvc1",
        b"mif1", b"mif2", b"miaf", b"msf1", b"avif", b"avis",
    ];
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    // Major brand at 8..12, minor version at 12..16, then compatible brands.
    bytes[8..bytes.len().min(128)]
        .chunks(4)
        .any(|chunk| chunk.len() == 4 && BRANDS.iter().any(|brand| brand.as_slice() == chunk))
}

/// Locates an `ffmpeg` executable: next to our own .exe first (portable
/// installs), then PATH, then the default Gyan unpack location under
/// %LOCALAPPDATA%\ffmpeg\*\bin (not always on the PATH of GUI-launched
/// processes).
fn find_ffmpeg() -> Option<PathBuf> {
    #[cfg(windows)]
    const NAME: &str = "ffmpeg.exe";
    #[cfg(not(windows))]
    const NAME: &str = "ffmpeg";

    if let Ok(exe) = std::env::current_exe() {
        if let Some(candidate) = exe.parent().map(|dir| dir.join(NAME)) {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let base = Path::new(&local).join("ffmpeg");
        if let Ok(entries) = std::fs::read_dir(&base) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("bin").join(NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Decodes one still image with the external ffmpeg into raw RGBA, via a
/// PNG intermediate on stdout (which the `image` crate then parses with
/// its own allocation limits). Used only for formats the `image` crate
/// cannot handle (HEIF/AVIF) and as a last-resort fallback. Runs in a
/// child process with a hard timeout, so a hung/hostile ffmpeg can
/// neither wedge a worker thread nor take this process down with it.
///
/// `orient` is the EXIF orientation parsed by kamadak-exif (which *does*
/// understand HEIF containers). When it is a real rotation we pass
/// `-noautorotate` so ffmpeg returns stored pixels and our own
/// `apply_exif_orientation` performs the rotation exactly once; when it
/// is 1, ffmpeg's autorotation is left on to honour AVIF `irot` boxes,
/// which kamadak does not parse.
fn decode_with_ffmpeg(bytes: &[u8], orient: u16) -> Option<(u32, u32, Vec<u8>)> {
    let ffmpeg = find_ffmpeg()?;
    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.arg("-nostdin").arg("-v").arg("error");
    if (2..=8).contains(&orient) {
        cmd.arg("-noautorotate");
    }
    // NB: there is no "png" muxer in ffmpeg; PNG frames go through the
    // image2pipe muxer with the png encoder.
    cmd.args([
        "-i",
        "pipe:0",
        "-frames:v",
        "1",
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "pipe:1",
    ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;

    // Feed stdin and drain stdout on separate threads so a full pipe
    // buffer cannot deadlock the child, and poll the child for timeout.
    let input = bytes.to_vec();
    let writer = std::thread::spawn(move || {
        use std::io::Write as _;
        let _ = stdin.write_all(&input);
        let _ = stdin.flush();
        drop(stdin);
    });
    let reader = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut out = Vec::new();
        let mut stdout = stdout;
        let _ = stdout.read_to_end(&mut out);
        out
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break false,
        }
    };
    let _ = writer.join();
    let png_bytes = reader.join().ok()?;
    if !success || png_bytes.is_empty() {
        return None;
    }

    // Check dimensions from the PNG header *before* decoding, so an
    // absurd frame is rejected without attempting a multi-gigabyte
    // allocation; then decode with limits raised to our own ceiling
    // (the crate default of 512 MiB would reject >128 MP images that
    // ffmpeg just decoded successfully).
    let header_reader =
        image::ImageReader::with_format(Cursor::new(&png_bytes), image::ImageFormat::Png);
    let (w, h) = header_reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || w as u64 * h as u64 > MAX_DECODE_PIXELS {
        return None;
    }
    let mut reader =
        image::ImageReader::with_format(Cursor::new(&png_bytes), image::ImageFormat::Png);
    reader.limits(generous_limits());
    let img = reader.decode().ok()?;
    Some((w, h, img.to_rgba8().into_raw()))
}

fn decode_raw_rgba_from_bytes(bytes: &[u8], orient: u16) -> Result<(u32, u32, Vec<u8>, u16), String> {
    // Magic-byte JPEG detection (handles .png/.webp files that are actually JPEG!)
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        // catch_unwind: a zune panic on a hostile/oversized JPEG must fall
        // through to the ffmpeg fallback below instead of unwinding past
        // it (the worker-level catch would just mark the image failed).
        let zune_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
            let mut decoder = JpegDecoder::new_with_options(Cursor::new(bytes), options);
            // Parse headers first so a crafted JPEG claiming gigapixels in
            // a tiny file is rejected *before* the decoder allocates its
            // output buffer (allocation failure in Rust aborts the
            // process, it cannot be caught).
            if decoder.decode_headers().is_ok() {
                if let Some(info) = decoder.info() {
                    let pixel_count = info.width as u64 * info.height as u64;
                    if pixel_count > 0 && pixel_count <= MAX_DECODE_PIXELS {
                        if let Ok(pixels) = decoder.decode() {
                            if checked_rgba_len(info.width as u32, info.height as u32)
                                == Some(pixels.len())
                            {
                                return Some((info.width as u32, info.height as u32, pixels));
                            }
                        }
                    }
                }
            }
            None
        }));
        if let Ok(Some((w, h, pixels))) = zune_result {
            return Ok((w, h, pixels, orient));
        }
    }

    // Guess format from magic bytes rather than file extension. HEIF/AVIF
    // content (including phone photos renamed to .png/.jpg with hash-style
    // names) cannot be decoded by the `image` crate at all — route it
    // straight to ffmpeg, and use ffmpeg as a last resort for anything
    // else the crate rejects.
    let is_heif_avif = looks_like_heif_avif(bytes);
    let image_result = if is_heif_avif {
        Err("HEIF/AVIF is not supported by the image crate".to_string())
    } else {
        match image::ImageReader::new(Cursor::new(bytes)).with_guessed_format() {
            Ok(mut reader) => {
                reader.limits(generous_limits());
                reader
                    .decode()
                    .or_else(|_| image::load_from_memory(bytes))
                    .map_err(|e| e.to_string())
            }
            Err(_) => image::load_from_memory(bytes).map_err(|e| e.to_string()),
        }
    };

    let img = match image_result {
        Ok(img) => img,
        Err(e) => {
            if let Some((w, h, rgba)) = decode_with_ffmpeg(bytes, orient) {
                return Ok((w, h, rgba, orient));
            }
            return Err(if is_heif_avif {
                "HEIF/AVIF decode failed (ffmpeg fallback unavailable)".to_string()
            } else {
                e
            });
        }
    };

    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok((w, h, rgba.into_raw(), orient))
}

/// Picks the JPEG DCT downscale factor (1, 2, 4 or 8) for a thumbnail whose
/// longest edge should be at most `target`. The smallest decode that is still
/// at least as large as the target is chosen, so the final resize only has to
/// shrink a little and never upscales.
pub fn jpeg_scale_factor(orig_w: u32, orig_h: u32, target: u32) -> u32 {
    let long_edge = orig_w.max(orig_h);
    let target = target.max(1);
    for factor in [8u32, 4, 2] {
        if long_edge / factor >= target {
            return factor;
        }
    }
    1
}

/// Decodes a baseline/progressive JPEG straight into a DCT-scaled RGBA buffer.
/// Returns `(decoded_w, decoded_h, orig_w, orig_h, rgba)`.
fn decode_jpeg_scaled_rgba(
    bytes: &[u8],
    target_edge: u32,
) -> Option<(u32, u32, u32, u32, Vec<u8>)> {
    let mut decoder = ScaledJpegDecoder::new(Cursor::new(bytes));
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let (orig_w, orig_h) = (info.width as u32, info.height as u32);
    if orig_w == 0 || orig_h == 0 {
        return None;
    }

    let factor = jpeg_scale_factor(orig_w, orig_h, target_edge);
    if factor > 1 {
        // JPEG dimensions are 16-bit, so the reduced size always fits u16.
        decoder
            .scale(
                (orig_w / factor).max(1) as u16,
                (orig_h / factor).max(1) as u16,
            )
            .ok()?;
    }

    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (w, h) = (info.width as u32, info.height as u32);
    let pixel_count = (w as usize).checked_mul(h as usize)?;
    if pixel_count == 0 {
        return None;
    }
    let needed = |bpp: usize| pixel_count.checked_mul(bpp);
    let mut rgba = Vec::with_capacity(checked_rgba_len(w, h)?);
    match info.pixel_format {
        PixelFormat::RGB24 => {
            if pixels.len() < needed(3)? {
                return None;
            }
            for px in pixels.chunks_exact(3).take(pixel_count) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        PixelFormat::L8 => {
            if pixels.len() < pixel_count {
                return None;
            }
            for &l in pixels.iter().take(pixel_count) {
                rgba.extend_from_slice(&[l, l, l, 255]);
            }
        }
        PixelFormat::L16 => {
            if pixels.len() < needed(2)? {
                return None;
            }
            for px in pixels.chunks_exact(2).take(pixel_count) {
                let l = px[1]; // keep the high byte of the 16-bit sample
                rgba.extend_from_slice(&[l, l, l, 255]);
            }
        }
        PixelFormat::CMYK32 => {
            if pixels.len() < needed(4)? {
                return None;
            }
            for px in pixels.chunks_exact(4).take(pixel_count) {
                // Adobe-style inverted CMYK: stored value 255 means no ink.
                let k = px[3] as u16;
                rgba.push(((px[0] as u16 * k) / 255) as u8);
                rgba.push(((px[1] as u16 * k) / 255) as u8);
                rgba.push(((px[2] as u16 * k) / 255) as u8);
                rgba.push(255);
            }
        }
    }

    Some((w, h, orig_w, orig_h, rgba))
}

pub fn decode_thumbnail(path: &Path, max_edge: u32) -> Result<DecodedImage, String> {
    let (orientation, _) = read_exif_orientation_and_summary(path);
    let bytes = crate::archive::read_image_bytes(path)?;

    // JPEGs can be decoded directly at 1/2, 1/4 or 1/8 resolution, which is
    // dramatically cheaper than decoding millions of pixels just to shrink
    // them to a 224 px thumbnail. Other formats keep the full decode path.
    let jpeg_scaled = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        decode_jpeg_scaled_rgba(&bytes, max_edge)
    } else {
        None
    };

    let (w, h, full_w, full_h, rgba) = match jpeg_scaled {
        Some((w, h, full_w, full_h, rgba)) => (w, h, full_w, full_h, rgba),
        None => {
            let (w, h, rgba, _) = decode_raw_rgba_from_bytes(&bytes, orientation)?;
            (w, h, w, h, rgba)
        }
    };
    if w == 0 || h == 0 {
        return Err("Zero-sized image".into());
    }

    let (target_w, target_h) = fit_dimensions(w, h, max_edge);

    let resized_rgba = if target_w == w && target_h == h {
        rgba
    } else {
        resize_rgba_simd(w, h, rgba, target_w, target_h, fr::FilterType::Bilinear)?
    };

    let (final_w, final_h, final_rgba) =
        apply_exif_orientation(target_w, target_h, resized_rgba, orientation);

    let (orig_w, orig_h) = if orientation >= 5 && orientation <= 8 {
        (full_h, full_w)
    } else {
        (full_w, full_h)
    };

    let dominant_rgb = compute_dominant_rgb(&final_rgba);

    Ok(DecodedImage {
        width: final_w,
        height: final_h,
        orig_w,
        orig_h,
        rgba: final_rgba,
        dominant_rgb,
    })
}

#[derive(Clone, Debug)]
pub struct ImageTile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct AnimatedFrame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

#[derive(Clone, Debug)]
pub struct DecodedFullImage {
    pub orig_w: u32,
    pub orig_h: u32,
    pub tiles: Vec<ImageTile>,
    pub anim_frames: Vec<AnimatedFrame>,
}

fn try_decode_animated_gif(bytes: &[u8]) -> Option<DecodedFullImage> {
    if !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let gif_dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
    let mut frames_out = Vec::new();
    let mut orig_w = 0u32;
    let mut orig_h = 0u32;

    // Bound total animation memory: 360 large frames kept fully decoded in
    // RAM would otherwise let a crafted GIF exhaust memory. Frames whose
    // size differs from the first frame are also dropped, because the
    // viewer uploads every frame at the first frame's size.
    const MAX_ANIM_BYTES: u64 = 512 * 1024 * 1024;
    let mut total_bytes: u64 = 0;
    for frame_res in gif_dec.into_frames().take(360) {
        let Ok(frame) = frame_res else { break };
        let (num, den) = frame.delay().numer_denom_ms();
        let raw_ms = num.checked_div(den).unwrap_or(100);
        let delay_ms = if raw_ms < 20 { 100 } else { raw_ms };
        let buf = frame.into_buffer();
        if orig_w == 0 {
            orig_w = buf.width();
            orig_h = buf.height();
            if orig_w == 0
                || orig_w as u64 * orig_h as u64 > MAX_DECODE_PIXELS
            {
                return None;
            }
        } else if buf.width() != orig_w || buf.height() != orig_h {
            break;
        }
        total_bytes = total_bytes
            .saturating_add(buf.width() as u64 * buf.height() as u64 * 4);
        if total_bytes > MAX_ANIM_BYTES {
            break;
        }
        frames_out.push(AnimatedFrame {
            rgba: buf.into_raw(),
            delay_ms,
        });
    }

    if frames_out.len() > 1 && orig_w > 0 && orig_h > 0 {
        Some(DecodedFullImage {
            orig_w,
            orig_h,
            tiles: Vec::new(),
            anim_frames: frames_out,
        })
    } else {
        None
    }
}

pub fn decode_full_image(path: &Path, max_texture_edge: u32) -> Result<DecodedFullImage, String> {
    let bytes = crate::archive::read_image_bytes(path)?;
    if let Some(anim) = try_decode_animated_gif(&bytes) {
        return Ok(anim);
    }

    let (orient, _) = read_exif_orientation_and_summary(path);
    let (w, h, rgba, orientation) = decode_raw_rgba_from_bytes(&bytes, orient)?;
    if w == 0 || h == 0 {
        return Err("Zero-sized image".into());
    }

    let (final_w, final_h, final_rgba) =
        apply_exif_orientation(w, h, rgba, orientation);
    // Downstream tiling and the egui texture upload both assume an exact
    // w*h*4 buffer (ColorImage::from_rgba_unmultiplied panics otherwise).
    if checked_rgba_len(final_w, final_h) != Some(final_rgba.len()) {
        return Err("Decoded buffer size does not match image dimensions".into());
    }

    let max_edge = max_texture_edge.max(2048);

    // Fast path: fits in a single GPU texture at 100% original resolution!
    if final_w <= max_edge && final_h <= max_edge {
        return Ok(DecodedFullImage {
            orig_w: final_w,
            orig_h: final_h,
            tiles: vec![ImageTile {
                x: 0,
                y: 0,
                width: final_w,
                height: final_h,
                rgba: final_rgba,
            }],
            anim_frames: Vec::new(),
        });
    }

    // Tiled path for ultra-tall comics / panoramas exceeding GPU max_texture_side
    let mut tiles = Vec::new();
    let stride = (final_w as usize) * 4;
    let mut ty = 0u32;
    while ty < final_h {
        let th = (final_h - ty).min(max_edge);
        let mut tx = 0u32;
        while tx < final_w {
            let tw = (final_w - tx).min(max_edge);
            let mut tile_rgba = Vec::with_capacity((tw as usize) * (th as usize) * 4);
            let row_bytes = (tw as usize) * 4;
            let x_off = (tx as usize) * 4;
            for row in 0..th {
                let src_start = ((ty + row) as usize) * stride + x_off;
                tile_rgba.extend_from_slice(&final_rgba[src_start..src_start + row_bytes]);
            }
            tiles.push(ImageTile {
                x: tx,
                y: ty,
                width: tw,
                height: th,
                rgba: tile_rgba,
            });
            tx += tw;
        }
        ty += th;
    }

    Ok(DecodedFullImage {
        orig_w: final_w,
        orig_h: final_h,
        tiles,
        anim_frames: Vec::new(),
    })
}

#[inline]
fn fit_dimensions(w: u32, h: u32, max_edge: u32) -> (u32, u32) {
    if w <= max_edge && h <= max_edge {
        return (w, h);
    }
    if w >= h {
        let new_h = ((h as f64) * (max_edge as f64) / (w as f64)).round().max(1.0) as u32;
        (max_edge, new_h)
    } else {
        let new_w = ((w as f64) * (max_edge as f64) / (h as f64)).round().max(1.0) as u32;
        (new_w, max_edge)
    }
}

fn resize_rgba_simd(
    src_w: u32,
    src_h: u32,
    src_rgba: Vec<u8>,
    dst_w: u32,
    dst_h: u32,
    filter: fr::FilterType,
) -> Result<Vec<u8>, String> {
    let src_image = fr::images::Image::from_vec_u8(src_w, src_h, src_rgba, fr::PixelType::U8x4)
        .map_err(|e| e.to_string())?;
    let mut dst_image = fr::images::Image::new(dst_w, dst_h, fr::PixelType::U8x4);
    let mut resizer = fr::Resizer::new();
    let options = fr::ResizeOptions::new().resize_alg(fr::ResizeAlg::Convolution(filter));
    resizer
        .resize(&src_image, &mut dst_image, Some(&options))
        .map_err(|e| e.to_string())?;
    Ok(dst_image.into_vec())
}

fn apply_exif_orientation(w: u32, h: u32, rgba: Vec<u8>, orientation: u16) -> (u32, u32, Vec<u8>) {
    if orientation <= 1 || orientation > 8 {
        return (w, h, rgba);
    }
    // Defensive: never index past a short buffer (callers validate lengths,
    // but a mismatch here must degrade to "unrotated" instead of panicking).
    if checked_rgba_len(w, h) != Some(rgba.len()) {
        return (w, h, rgba);
    }
    let w_us = w as usize;
    let h_us = h as usize;
    let (new_w, new_h) = if orientation >= 5 {
        (h_us, w_us)
    } else {
        (w_us, h_us)
    };
    let mut out = vec![0u8; new_w * new_h * 4];

    for y in 0..h_us {
        for x in 0..w_us {
            let (nx, ny) = match orientation {
                2 => (w_us - 1 - x, y),
                3 => (w_us - 1 - x, h_us - 1 - y),
                4 => (x, h_us - 1 - y),
                5 => (y, x),
                6 => (h_us - 1 - y, x),
                7 => (h_us - 1 - y, w_us - 1 - x),
                8 => (y, w_us - 1 - x),
                _ => (x, y),
            };
            let src_idx = (y * w_us + x) * 4;
            let dst_idx = (ny * new_w + nx) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&rgba[src_idx..src_idx + 4]);
        }
    }
    (new_w as u32, new_h as u32, out)
}

fn compute_dominant_rgb(rgba: &[u8]) -> [u8; 3] {
    let mut r_sum: u64 = 0;
    let mut g_sum: u64 = 0;
    let mut b_sum: u64 = 0;
    let mut count: u64 = 0;
    // Sample every 4th pixel for speed
    for chunk in rgba.chunks_exact(16) {
        r_sum += chunk[0] as u64;
        g_sum += chunk[1] as u64;
        b_sum += chunk[2] as u64;
        count += 1;
    }
    if count == 0 {
        return [128, 128, 128];
    }
    [
        (r_sum / count) as u8,
        (g_sum / count) as u8,
        (b_sum / count) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered_rgba(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = (y * w + x + 1) as u8;
                out.extend_from_slice(&[v, v, v, v]);
            }
        }
        out
    }

    fn pixel(rgba: &[u8], w: u32, x: u32, y: u32) -> u8 {
        rgba[((y * w + x) * 4) as usize]
    }

    #[test]
    fn jpeg_scale_factor_prefers_largest_safe_downscale() {
        // 4000px long edge: 1/8 still gives 500px, comfortably above 224.
        assert_eq!(jpeg_scale_factor(4000, 3000, 224), 8);
        // 1000px: 1/8 = 125 < 224, 1/4 = 250 >= 224.
        assert_eq!(jpeg_scale_factor(1000, 800, 224), 4);
        // 448px: exactly 1/2 of the target edge.
        assert_eq!(jpeg_scale_factor(448, 224, 224), 2);
        // 400px: 1/2 = 200 < 224, so decode at full size.
        assert_eq!(jpeg_scale_factor(400, 300, 224), 1);
        // Already smaller than the target.
        assert_eq!(jpeg_scale_factor(120, 80, 224), 1);
        // Degenerate inputs must not panic.
        assert_eq!(jpeg_scale_factor(0, 0, 224), 1);
        assert_eq!(jpeg_scale_factor(1000, 800, 0), 8);
    }

    #[test]
    fn fit_dimensions_keeps_small_images_and_aspect_ratio() {
        assert_eq!(fit_dimensions(100, 50, 224), (100, 50));
        assert_eq!(fit_dimensions(448, 224, 224), (224, 112));
        assert_eq!(fit_dimensions(224, 448, 224), (112, 224));
        assert_eq!(fit_dimensions(1000, 10, 224), (224, 2));
    }

    #[test]
    fn exif_orientation_identity_and_invalid_values() {
        let src = numbered_rgba(3, 2);
        for orientation in [0, 1, 9, 42] {
            let (w, h, out) = apply_exif_orientation(3, 2, src.clone(), orientation);
            assert_eq!((w, h), (3, 2));
            assert_eq!(out, src);
        }
    }

    #[test]
    fn exif_orientation_short_buffer_is_returned_unchanged() {
        // A truncated RGBA buffer must not panic the rotation loop.
        let (w, h, out) = apply_exif_orientation(3, 2, vec![1, 2, 3], 6);
        assert_eq!((w, h), (3, 2));
        assert_eq!(out, vec![1, 2, 3]);
    }

    #[test]
    fn exif_orientation_rotates_180() {
        let (w, h, out) = apply_exif_orientation(3, 2, numbered_rgba(3, 2), 3);
        assert_eq!((w, h), (3, 2));
        // 3x2 numbered 1..6 read back-to-front
        assert_eq!(
            (0..6).map(|i| pixel(&out, w, i % 3, i / 3)).collect::<Vec<_>>(),
            vec![6, 5, 4, 3, 2, 1]
        );
    }

    #[test]
    fn exif_orientation_rotates_90_clockwise_and_swaps_dimensions() {
        let (w, h, out) = apply_exif_orientation(3, 2, numbered_rgba(3, 2), 6);
        assert_eq!((w, h), (2, 3));
        let rows: Vec<u8> = (0..3)
            .flat_map(|y| (0..2).map(move |x| (x, y)))
            .map(|(x, y)| pixel(&out, w, x, y))
            .collect();
        assert_eq!(rows, vec![4, 1, 5, 2, 6, 3]);
    }

    #[test]
    fn exif_orientation_rotates_90_counter_clockwise() {
        let (w, h, out) = apply_exif_orientation(3, 2, numbered_rgba(3, 2), 8);
        assert_eq!((w, h), (2, 3));
        let rows: Vec<u8> = (0..3)
            .flat_map(|y| (0..2).map(move |x| (x, y)))
            .map(|(x, y)| pixel(&out, w, x, y))
            .collect();
        assert_eq!(rows, vec![3, 6, 2, 5, 1, 4]);
    }

    #[test]
    fn exif_orientation_mirrors_horizontally() {
        let (w, h, out) = apply_exif_orientation(3, 2, numbered_rgba(3, 2), 2);
        assert_eq!((w, h), (3, 2));
        let rows: Vec<u8> = (0..2)
            .flat_map(|y| (0..3).map(move |x| (x, y)))
            .map(|(x, y)| pixel(&out, w, x, y))
            .collect();
        assert_eq!(rows, vec![3, 2, 1, 6, 5, 4]);
    }

    fn ftyp_bytes(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&[0, 0, 0, 24]); // box size (unused by the check)
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(major);
        v.extend_from_slice(&[0, 0, 0, 0]); // minor version
        for brand in compatible {
            v.extend_from_slice(*brand);
        }
        v
    }

    #[test]
    fn heif_avif_detection_by_brand_not_extension() {
        // Phone HEIC renamed to a hash-style .png name: major mif1 + heic compat.
        assert!(looks_like_heif_avif(&ftyp_bytes(b"mif1", &[b"heic"])));
        assert!(looks_like_heif_avif(&ftyp_bytes(b"heic", &[b"mif1"])));
        assert!(looks_like_heif_avif(&ftyp_bytes(b"avif", &[b"mif1", b"miaf"])));
        assert!(looks_like_heif_avif(&ftyp_bytes(b"avis", &[])));
        // Plain MP4 video must not be treated as a still image.
        assert!(!looks_like_heif_avif(&ftyp_bytes(b"mp42", &[b"mp42"])));
        assert!(!looks_like_heif_avif(&ftyp_bytes(b"isom", &[b"iso2"])));
        // PNG/JPEG signatures and truncated buffers.
        assert!(!looks_like_heif_avif(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"));
        assert!(!looks_like_heif_avif(&[0xFF, 0xD8, 0xFF]));
        assert!(!looks_like_heif_avif(&[]));
    }

    /// End-to-end: an AVIF file renamed to `.png` (the exact user scenario)
    /// must decode through the ffmpeg fallback for both thumbnail and
    /// full-image paths. Skips silently when ffmpeg (or its AVIF encoder)
    /// is unavailable — e.g. on CI without ffmpeg.
    #[test]
    fn ffmpeg_fallback_decodes_avif_disguised_as_png() {
        let Some(ffmpeg) = find_ffmpeg() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!(
            "picasso-rs-ffmpeg-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }

        // Source PNG (24x16 solid) encoded in-memory.
        let img = image::DynamicImage::ImageRgba8(
            image::RgbaImage::from_pixel(24, 16, image::Rgba([200u8, 30, 30, 255])),
        );
        let mut png_bytes = Vec::new();
        if img
            .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .is_err()
        {
            return;
        }
        let png_path = dir.join("src.png");
        let avif_path = dir.join("photo.avif");
        if std::fs::write(&png_path, &png_bytes).is_err() {
            return;
        }
        let encoded = Command::new(&ffmpeg)
            .args([
                "-v",
                "error",
                "-y",
                "-i",
                &png_path.to_string_lossy(),
                "-frames:v",
                "1",
                "-c:v",
                "libaom-av1",
                "-b:v",
                "50k",
                &avif_path.to_string_lossy(),
            ])
            .output();
        let Ok(encoded) = encoded else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        if !encoded.status.success() || !avif_path.is_file() {
            // This ffmpeg build cannot encode AVIF; nothing to test here.
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        // The disguise: same bytes, hash-style .png name.
        let disguised = dir.join("a94f31c8e07b9b2d.png");
        if std::fs::copy(&avif_path, &disguised).is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let raw = std::fs::read(&disguised).expect("read disguised avif");
        assert!(looks_like_heif_avif(&raw));

        let thumb = decode_thumbnail(&disguised, THUMB_MAX_EDGE)
            .expect("AVIF-disguised-as-PNG thumbnail must decode via ffmpeg");
        assert_eq!((thumb.width, thumb.height), (24, 16));
        assert_eq!(thumb.rgba.len(), 24 * 16 * 4);

        let full = decode_full_image(&disguised, 2048)
            .expect("AVIF-disguised-as-PNG full image must decode via ffmpeg");
        assert_eq!((full.orig_w, full.orig_h), (24, 16));
        assert_eq!(full.tiles.len(), 1);
        assert_eq!(full.tiles[0].rgba.len(), 24 * 16 * 4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Same check for a *real* HEIC sample, provided out-of-tree via the
    /// PICASSO_RS_SAMPLE_HEIC env var (e.g. kamadak-exif's tests/exif.heic,
    /// 64x64). Skipped when the variable is unset, so CI stays green
    /// without ffmpeg or sample files.
    #[test]
    fn ffmpeg_fallback_decodes_real_heic_sample_when_provided() {
        let Some(sample) = std::env::var_os("PICASSO_RS_SAMPLE_HEIC") else {
            return;
        };
        let Ok(bytes) = std::fs::read(&sample) else {
            return;
        };
        assert!(looks_like_heif_avif(&bytes), "sample is not HEIF/AVIF by brand");

        let dir = std::env::temp_dir().join(format!(
            "picasso-rs-heic-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        // The user scenario: HEIC bytes under a hash-style .png name.
        let disguised = dir.join("9f2c41ab77d03e51.png");
        if std::fs::write(&disguised, &bytes).is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let thumb = decode_thumbnail(&disguised, THUMB_MAX_EDGE)
            .expect("real HEIC thumbnail must decode via ffmpeg");
        assert_eq!((thumb.width, thumb.height), (64, 64));

        let full = decode_full_image(&disguised, 2048)
            .expect("real HEIC full image must decode via ffmpeg");
        assert_eq!((full.orig_w, full.orig_h), (64, 64));
        assert_eq!(full.tiles.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Generic out-of-tree sample check: PICASSO_RS_SAMPLE_IMAGE points at a
    /// file that previously failed to decode (e.g. a >128 MP JPEG that
    /// exceeds the image crate's default 512 MiB allocation limit, or a
    /// format zune-jpeg rejects). Skipped when the variable is unset.
    #[test]
    fn sample_image_decodes_when_provided() {
        let Some(sample) = std::env::var_os("PICASSO_RS_SAMPLE_IMAGE") else {
            return;
        };
        let path = PathBuf::from(sample);
        if !path.is_file() {
            return;
        }
        let thumb = decode_thumbnail(&path, THUMB_MAX_EDGE)
            .expect("sample thumbnail must decode");
        assert!(thumb.width > 0 && thumb.height > 0);
        assert_eq!(
            thumb.rgba.len(),
            thumb.width as usize * thumb.height as usize * 4
        );

        let full = decode_full_image(&path, 16384).expect("sample full image must decode");
        assert!(full.orig_w > 0 && full.orig_h > 0);
        assert!(!full.tiles.is_empty() || !full.anim_frames.is_empty());
        for tile in &full.tiles {
            assert_eq!(
                tile.rgba.len(),
                tile.width as usize * tile.height as usize * 4
            );
        }
    }
}
