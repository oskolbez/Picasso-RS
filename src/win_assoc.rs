use std::collections::HashMap;
use std::path::Path;

pub const ASSOC_EXTENSIONS: &[&str] = &[
    ".jpg", ".jpeg", ".png", ".webp", ".gif", ".bmp", ".tif", ".tiff", ".heic", ".heif", ".avif",
    ".cbz",
];

const PROG_ID: &str = "PicassoRS.Viewer";

#[cfg(windows)]
mod winapi_reg {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    type HKEY = isize;
    const HKEY_CURRENT_USER: HKEY = -0x7FFF_FFFF; // 0x80000001
    const KEY_READ: u32 = 0x20019;
    const KEY_WRITE: u32 = 0x20006;
    const REG_SZ: u32 = 1;
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0x0000;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegCreateKeyExW(
            h_key: HKEY,
            lp_sub_key: *const u16,
            reserved: u32,
            lp_class: *const u16,
            dw_options: u32,
            sam_desired: u32,
            lp_security_attributes: *const core::ffi::c_void,
            phk_result: *mut HKEY,
            lpdw_disposition: *mut u32,
        ) -> i32;

        fn RegOpenKeyExW(
            h_key: HKEY,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut HKEY,
            ) -> i32;

        fn RegSetValueExW(
            h_key: HKEY,
            lp_value_name: *const u16,
            reserved: u32,
            dw_type: u32,
            lp_data: *const u8,
            cb_data: u32,
        ) -> i32;

        fn RegQueryValueExW(
            h_key: HKEY,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;

        fn RegDeleteValueW(h_key: HKEY, lp_value_name: *const u16) -> i32;
        fn RegCloseKey(h_key: HKEY) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHChangeNotify(w_event_id: i32, u_flags: u32, dw_item1: *const core::ffi::c_void, dw_item2: *const core::ffi::c_void);
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    pub fn set_hkcu_str(subkey: &str, name: Option<&str>, value: &str) -> Result<(), String> {
        let sub_w = to_wide(subkey);
        let mut hkey: HKEY = 0;
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                sub_w.as_ptr(),
                0,
                null(),
                0,
                KEY_WRITE,
                null(),
                &mut hkey,
                null_mut(),
            )
        };
        if rc != 0 {
            return Err(format!("RegCreateKeyExW({subkey}) failed: {rc}"));
        }
        let name_w = name.map(to_wide);
        let name_ptr = name_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null());
        let val_w = to_wide(value);
        let bytes = unsafe {
            std::slice::from_raw_parts(val_w.as_ptr() as *const u8, val_w.len() * 2)
        };
        let rc2 = unsafe {
            RegSetValueExW(
                hkey,
                name_ptr,
                0,
                REG_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if rc2 != 0 {
            return Err(format!("RegSetValueExW({subkey}) failed: {rc2}"));
        }
        Ok(())
    }

    pub fn get_hkcu_str(subkey: &str, name: Option<&str>) -> Option<String> {
        let sub_w = to_wide(subkey);
        let mut hkey: HKEY = 0;
        let rc = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, sub_w.as_ptr(), 0, KEY_READ, &mut hkey)
        };
        if rc != 0 {
            return None;
        }
        let name_w = name.map(to_wide);
        let name_ptr = name_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null());
        let mut buf = vec![0u16; 512];
        let mut cb = (buf.len() * 2) as u32;
        let mut ty = 0u32;
        let rc2 = unsafe {
            RegQueryValueExW(
                hkey,
                name_ptr,
                null_mut(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut cb,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if rc2 != 0 || ty != REG_SZ {
            return None;
        }
        let len = (cb as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    pub fn delete_hkcu_val(subkey: &str, name: Option<&str>) {
        let sub_w = to_wide(subkey);
        let mut hkey: HKEY = 0;
        let rc = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, sub_w.as_ptr(), 0, KEY_WRITE, &mut hkey)
        };
        if rc == 0 {
            let name_w = name.map(to_wide);
            let name_ptr = name_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null());
            unsafe {
                RegDeleteValueW(hkey, name_ptr);
                RegCloseKey(hkey);
            }
        }
    }

    pub fn notify_assoc_changed() {
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, null(), null());
        }
    }
}

pub fn read_current_associations() -> HashMap<String, bool> {
    let mut map = HashMap::new();
    #[cfg(windows)]
    {
        for &ext in ASSOC_EXTENSIONS {
            let key = format!("Software\\Classes\\{ext}");
            let is_ours = winapi_reg::get_hkcu_str(&key, None)
                .map(|v| v == PROG_ID)
                .unwrap_or(false);
            map.insert(ext.to_string(), is_ours);
        }
    }
    map
}

pub fn apply_associations(
    selected: &HashMap<String, bool>,
    target_exe: &Path,
) -> Result<usize, String> {
    #[cfg(windows)]
    {
        let exe_str = target_exe.to_string_lossy();
        let clean_exe = exe_str.strip_prefix(r"\\?\").unwrap_or(&exe_str);

        // 1. Register ProgID
        winapi_reg::set_hkcu_str(
            &format!("Software\\Classes\\{PROG_ID}"),
            None,
            "Picasso RS Photo Viewer",
        )?;
        winapi_reg::set_hkcu_str(
            &format!("Software\\Classes\\{PROG_ID}\\DefaultIcon"),
            None,
            &format!("\"{clean_exe}\",0"),
        )?;
        winapi_reg::set_hkcu_str(
            &format!("Software\\Classes\\{PROG_ID}\\shell\\open\\command"),
            None,
            &format!("\"{clean_exe}\" \"%1\""),
        )?;

        // 2. Register Capabilities for Windows Default Apps
        winapi_reg::set_hkcu_str(
            "Software\\PicassoRS\\Capabilities",
            Some("ApplicationName"),
            "Picasso RS Photo Viewer",
        )?;
        winapi_reg::set_hkcu_str(
            "Software\\PicassoRS\\Capabilities",
            Some("ApplicationDescription"),
            "Быстрый офлайн-просмотрщик изображений на Rust",
        )?;
        winapi_reg::set_hkcu_str(
            "Software\\RegisteredApplications",
            Some("PicassoRS"),
            "Software\\PicassoRS\\Capabilities",
        )?;

        let mut enabled_count = 0usize;
        for &ext in ASSOC_EXTENSIONS {
            let checked = selected.get(ext).copied().unwrap_or(false);
            let ext_key = format!("Software\\Classes\\{ext}");
            let open_with_key = format!("Software\\Classes\\{ext}\\OpenWithProgids");
            let cap_assoc_key = "Software\\PicassoRS\\Capabilities\\FileAssociations";

            winapi_reg::set_hkcu_str(cap_assoc_key, Some(ext), PROG_ID)?;
            winapi_reg::set_hkcu_str(&open_with_key, Some(PROG_ID), "")?;

            if checked {
                winapi_reg::set_hkcu_str(&ext_key, None, PROG_ID)?;
                enabled_count += 1;
            } else if winapi_reg::get_hkcu_str(&ext_key, None).as_deref() == Some(PROG_ID) {
                winapi_reg::delete_hkcu_val(&ext_key, None);
            }
        }

        winapi_reg::notify_assoc_changed();
        Ok(enabled_count)
    }
    #[cfg(not(windows))]
    {
        let _ = (selected, target_exe);
        Err("Доступно только в Windows".into())
    }
}

pub fn open_windows_default_apps() {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "ms-settings:defaultapps"])
            .spawn();
    }
}
