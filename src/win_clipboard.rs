use std::path::Path;

#[cfg(windows)]
mod win_cb {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::copy_nonoverlapping;

    const GMEM_MOVEABLE: u32 = 0x0002;
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: isize) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(u_format: u32, h_mem: isize) -> isize;
        fn CloseClipboard() -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> isize;
        fn GlobalLock(h_mem: isize) -> *mut u8;
        fn GlobalUnlock(h_mem: isize) -> i32;
        fn GlobalFree(h_mem: isize) -> isize;
    }

    fn set_clipboard_bytes(format: u32, data: &[u8]) -> Result<(), String> {
        unsafe {
            if OpenClipboard(0) == 0 {
                return Err("Не удалось открыть буфер обмена".into());
            }
            EmptyClipboard();

            let hmem = GlobalAlloc(GMEM_MOVEABLE, data.len());
            if hmem == 0 {
                CloseClipboard();
                return Err("GlobalAlloc failed".into());
            }
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                GlobalFree(hmem);
                CloseClipboard();
                return Err("GlobalLock failed".into());
            }
            copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            GlobalUnlock(hmem);

            if SetClipboardData(format, hmem) == 0 {
                GlobalFree(hmem);
                CloseClipboard();
                return Err("SetClipboardData failed".into());
            }
            CloseClipboard();
            Ok(())
        }
    }

    pub fn copy_rgba_as_dib(w: u32, h: u32, rgba: &[u8]) -> Result<(), String> {
        if w == 0 || h == 0 || rgba.len() < (w as usize * h as usize * 4) {
            return Err("Некорректные размеры изображения".into());
        }
        let img_bytes = (w as usize) * (h as usize) * 4;
        let mut dib = Vec::with_capacity(40 + img_bytes);

        // BITMAPINFOHEADER (40 bytes)
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&(w as i32).to_le_bytes()); // biWidth
        dib.extend_from_slice(&(h as i32).to_le_bytes()); // biHeight (positive = bottom-up)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
        dib.extend_from_slice(&(img_bytes as u32).to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
        dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

        // Bottom-up BGRA
        let row_bytes = (w as usize) * 4;
        for y in (0..h as usize).rev() {
            let row = &rgba[y * row_bytes..(y + 1) * row_bytes];
            for px in row.chunks_exact(4) {
                dib.push(px[2]); // B
                dib.push(px[1]); // G
                dib.push(px[0]); // R
                dib.push(px[3]); // A
            }
        }

        set_clipboard_bytes(CF_DIB, &dib)
    }

    pub fn copy_hdrop(path: &std::path::Path) -> Result<(), String> {
        let s = path.to_string_lossy();
        let clean = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let wide: Vec<u16> = OsStr::new(clean).encode_wide().chain([0, 0]).collect();

        let mut buf = Vec::with_capacity(20 + wide.len() * 2);
        // DROPFILES (20 bytes)
        buf.extend_from_slice(&20u32.to_le_bytes()); // pFiles
        buf.extend_from_slice(&0i32.to_le_bytes()); // pt.x
        buf.extend_from_slice(&0i32.to_le_bytes()); // pt.y
        buf.extend_from_slice(&0i32.to_le_bytes()); // fNC
        buf.extend_from_slice(&1i32.to_le_bytes()); // fWide = TRUE
        for u in wide {
            buf.extend_from_slice(&u.to_le_bytes());
        }

        set_clipboard_bytes(CF_HDROP, &buf)
    }
}

pub fn copy_image_file_as_bitmap(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let decoded = crate::decoder::decode_full_image(path, 16384)?;
        if decoded.tiles.is_empty() && !decoded.anim_frames.is_empty() {
            return win_cb::copy_rgba_as_dib(
                decoded.orig_w,
                decoded.orig_h,
                &decoded.anim_frames[0].rgba,
            );
        }
        if decoded.tiles.len() == 1 {
            let t = &decoded.tiles[0];
            return win_cb::copy_rgba_as_dib(t.width, t.height, &t.rgba);
        }
        // Stitch multi-tile image into a single RGBA buffer
        let w = decoded.orig_w as usize;
        let h = decoded.orig_h as usize;
        let Some(total) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
            return Err("Слишком большое изображение".into());
        };
        let mut rgba = vec![0u8; total];
        for t in &decoded.tiles {
            let tw = t.width as usize;
            let th = t.height as usize;
            let tx = t.x as usize;
            let ty = t.y as usize;
            for row in 0..th {
                let dst_y = ty + row;
                if dst_y >= h {
                    break;
                }
                let copy_w = tw.min(w.saturating_sub(tx));
                let src_off = row * tw * 4;
                let dst_off = (dst_y * w + tx) * 4;
                // Never slice past either buffer, even if a tile somehow
                // arrived with a short pixel buffer.
                if src_off + copy_w * 4 > t.rgba.len() || dst_off + copy_w * 4 > rgba.len() {
                    continue;
                }
                rgba[dst_off..dst_off + copy_w * 4]
                    .copy_from_slice(&t.rgba[src_off..src_off + copy_w * 4]);
            }
        }
        win_cb::copy_rgba_as_dib(decoded.orig_w, decoded.orig_h, &rgba)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("Доступно только в Windows".into())
    }
}

pub fn copy_file_to_clipboard(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_cb::copy_hdrop(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("Доступно только в Windows".into())
    }
}

pub fn reveal_in_explorer(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let target = crate::archive::split_virtual_archive_path(path)
            .map(|(arch, _)| arch)
            .unwrap_or_else(|| path.to_path_buf());
        let s = target.to_string_lossy();
        let clean = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let _ = std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{clean}\""))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    if crate::archive::split_virtual_archive_path(path).is_some() {
        return Err("Нельзя удалить файл внутри архива".into());
    }
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;

        #[repr(C)]
        struct ShFileOpStructW {
            hwnd: isize,
            w_func: u32,
            p_from: *const u16,
            p_to: *const u16,
            f_flags: u16,
            f_any_operations_aborted: i32,
            h_name_mappings: isize,
            lpsz_progress_title: *const u16,
        }

        #[link(name = "shell32")]
        unsafe extern "system" {
            fn SHFileOperationW(lp_file_op: *mut ShFileOpStructW) -> i32;
        }

        const FO_DELETE: u32 = 3;
        const FOF_SILENT: u16 = 0x0004;
        const FOF_NOCONFIRMATION: u16 = 0x0010;
        const FOF_ALLOWUNDO: u16 = 0x0040;

        let s = path.to_string_lossy();
        let clean = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let wide: Vec<u16> = OsStr::new(clean).encode_wide().chain([0, 0]).collect();

        let mut op = ShFileOpStructW {
            hwnd: 0,
            w_func: FO_DELETE,
            p_from: wide.as_ptr(),
            p_to: std::ptr::null(),
            f_flags: FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT,
            f_any_operations_aborted: 0,
            h_name_mappings: 0,
            lpsz_progress_title: std::ptr::null(),
        };

        let rc = unsafe { SHFileOperationW(&mut op) };
        if rc == 0 && op.f_any_operations_aborted == 0 {
            Ok(())
        } else {
            Err(format!("Ошибка удаления в корзину (код {rc})"))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("Доступно только в Windows".into())
    }
}
