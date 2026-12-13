use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn align4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

fn parse_ico(ico_bytes: &[u8]) -> Option<Vec<([u8; 12], Vec<u8>)>> {
    if ico_bytes.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]) as usize;
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let off = 6 + i.checked_mul(16)?;
        let hdr_end = off.checked_add(16)?;
        if hdr_end > ico_bytes.len() {
            return None;
        }
        let mut hdr12 = [0u8; 12];
        hdr12.copy_from_slice(&ico_bytes[off..off + 12]);
        let img_size = u32::from_le_bytes([
            ico_bytes[off + 8],
            ico_bytes[off + 9],
            ico_bytes[off + 10],
            ico_bytes[off + 11],
        ]) as usize;
        let img_off = u32::from_le_bytes([
            ico_bytes[off + 12],
            ico_bytes[off + 13],
            ico_bytes[off + 14],
            ico_bytes[off + 15],
        ]) as usize;
        let img_end = img_off.checked_add(img_size)?;
        if img_end > ico_bytes.len() {
            return None;
        }
        entries.push((hdr12, ico_bytes[img_off..img_end].to_vec()));
    }
    Some(entries)
}

fn push_res_dir(buf: &mut Vec<u8>, num_id_entries: u16) {
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    buf.extend_from_slice(&0u16.to_le_bytes()); // MajorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // MinorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // NumberOfNamedEntries
    buf.extend_from_slice(&num_id_entries.to_le_bytes()); // NumberOfIdEntries
}

fn build_rsrc_coff(ico_bytes: &[u8]) -> Option<Vec<u8>> {
    let entries = parse_ico(ico_bytes)?;
    let n = entries.len();

    let mut rsrc = Vec::new();

    // 1. Root dir: 2 entries (RT_ICON = 3, RT_GROUP_ICON = 14)
    let root_entries_off = 16;
    push_res_dir(&mut rsrc, 2);
    rsrc.resize(root_entries_off + 2 * 8, 0);

    // 2. Type 3 (RT_ICON) dir
    let type3_dir_off = rsrc.len() as u32;
    push_res_dir(&mut rsrc, n as u16);
    let type3_entries_off = rsrc.len();
    rsrc.resize(type3_entries_off + n * 8, 0);

    // 3. Type 14 (RT_GROUP_ICON) dir
    let type14_dir_off = rsrc.len() as u32;
    push_res_dir(&mut rsrc, 1);
    let type14_entries_off = rsrc.len();
    rsrc.resize(type14_entries_off + 8, 0);

    // Patch root entries
    let patch_u32 = |buf: &mut Vec<u8>, pos: usize, val: u32| {
        buf[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
    };
    patch_u32(&mut rsrc, root_entries_off, 3);
    patch_u32(&mut rsrc, root_entries_off + 4, 0x8000_0000 | type3_dir_off);
    patch_u32(&mut rsrc, root_entries_off + 8, 14);
    patch_u32(&mut rsrc, root_entries_off + 12, 0x8000_0000 | type14_dir_off);

    // 4. Language directories (n for RT_ICON + 1 for RT_GROUP_ICON)
    let mut lang_entry_offs = Vec::with_capacity(n + 1);
    for i in 0..n {
        let lang_dir_off = rsrc.len() as u32;
        push_res_dir(&mut rsrc, 1);
        let e_off = rsrc.len();
        rsrc.extend_from_slice(&0x0409u32.to_le_bytes()); // EN-US
        rsrc.extend_from_slice(&0u32.to_le_bytes());
        lang_entry_offs.push(e_off);

        patch_u32(&mut rsrc, type3_entries_off + i * 8, (i + 1) as u32);
        patch_u32(&mut rsrc, type3_entries_off + i * 8 + 4, 0x8000_0000 | lang_dir_off);
    }

    {
        let lang_dir_off = rsrc.len() as u32;
        push_res_dir(&mut rsrc, 1);
        let e_off = rsrc.len();
        rsrc.extend_from_slice(&0x0409u32.to_le_bytes());
        rsrc.extend_from_slice(&0u32.to_le_bytes());
        lang_entry_offs.push(e_off);

        patch_u32(&mut rsrc, type14_entries_off, 1);
        patch_u32(&mut rsrc, type14_entries_off + 4, 0x8000_0000 | lang_dir_off);
    }

    // 5. Data entries (n + 1)
    let mut data_entry_offs = Vec::with_capacity(n + 1);
    for i in 0..(n + 1) {
        let de_off = rsrc.len() as u32;
        patch_u32(&mut rsrc, lang_entry_offs[i] + 4, de_off);
        rsrc.resize(rsrc.len() + 16, 0);
        data_entry_offs.push(de_off as usize);
    }

    // 6. Payloads + relocations
    let mut relocs = Vec::with_capacity(n + 1);
    for (i, (_, img_data)) in entries.iter().enumerate() {
        align4(&mut rsrc);
        let data_off = rsrc.len() as u32;
        rsrc.extend_from_slice(img_data);

        let de = data_entry_offs[i];
        patch_u32(&mut rsrc, de, data_off);
        patch_u32(&mut rsrc, de + 4, img_data.len() as u32);
        relocs.push(de as u32);
    }

    // GRPICONDIR payload
    align4(&mut rsrc);
    let grp_off = rsrc.len() as u32;
    rsrc.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    rsrc.extend_from_slice(&1u16.to_le_bytes()); // idType = 1
    rsrc.extend_from_slice(&(n as u16).to_le_bytes()); // idCount
    for (i, (hdr12, _)) in entries.iter().enumerate() {
        rsrc.extend_from_slice(hdr12);
        rsrc.extend_from_slice(&((i + 1) as u16).to_le_bytes()); // nId
    }
    let grp_len = rsrc.len() as u32 - grp_off;
    let de_grp = data_entry_offs[n];
    patch_u32(&mut rsrc, de_grp, grp_off);
    patch_u32(&mut rsrc, de_grp + 4, grp_len);
    relocs.push(de_grp as u32);

    // Build x86_64 COFF object file
    let raw_data_ptr: u32 = 20 + 40;
    let relocs_ptr: u32 = raw_data_ptr + rsrc.len() as u32;
    let symtab_ptr: u32 = relocs_ptr + (relocs.len() as u32 * 10);

    let mut coff = Vec::with_capacity(symtab_ptr as usize + 18 + 4);
    // COFF File Header (20 bytes)
    coff.extend_from_slice(&0x8664u16.to_le_bytes()); // Machine: AMD64
    coff.extend_from_slice(&1u16.to_le_bytes());      // NumberOfSections
    coff.extend_from_slice(&0u32.to_le_bytes());      // TimeDateStamp
    coff.extend_from_slice(&symtab_ptr.to_le_bytes()); // PointerToSymbolTable
    coff.extend_from_slice(&1u32.to_le_bytes());      // NumberOfSymbols
    coff.extend_from_slice(&0u16.to_le_bytes());      // SizeOfOptionalHeader
    coff.extend_from_slice(&0u16.to_le_bytes());      // Characteristics

    // Section Header ".rsrc" (40 bytes)
    coff.extend_from_slice(b".rsrc\0\0\0");
    coff.extend_from_slice(&0u32.to_le_bytes());              // VirtualSize
    coff.extend_from_slice(&0u32.to_le_bytes());              // VirtualAddress
    coff.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // SizeOfRawData
    coff.extend_from_slice(&raw_data_ptr.to_le_bytes());      // PointerToRawData
    coff.extend_from_slice(&relocs_ptr.to_le_bytes());        // PointerToRelocations
    coff.extend_from_slice(&0u32.to_le_bytes());              // PointerToLinenumbers
    coff.extend_from_slice(&(relocs.len() as u16).to_le_bytes()); // NumberOfRelocations
    coff.extend_from_slice(&0u16.to_le_bytes());              // NumberOfLinenumbers
    coff.extend_from_slice(&0x4000_0040u32.to_le_bytes());    // INITIALIZED_DATA | MEM_READ

    // Section raw data
    coff.extend_from_slice(&rsrc);

    // Relocations (IMAGE_REL_AMD64_ADDR32NB = 3)
    for r_va in relocs {
        coff.extend_from_slice(&r_va.to_le_bytes());
        coff.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex = 0 (.rsrc)
        coff.extend_from_slice(&3u16.to_le_bytes()); // Type = IMAGE_REL_AMD64_ADDR32NB
    }

    // Symbol Table (1 symbol: ".rsrc")
    coff.extend_from_slice(b".rsrc\0\0\0");
    coff.extend_from_slice(&0u32.to_le_bytes()); // Value
    coff.extend_from_slice(&1u16.to_le_bytes()); // SectionNumber = 1
    coff.extend_from_slice(&0u16.to_le_bytes()); // Type
    coff.push(3);                                // StorageClass = STATIC
    coff.push(0);                                // NumberOfAuxSymbols

    // String Table (4 bytes)
    coff.extend_from_slice(&4u32.to_le_bytes());

    Some(coff)
}

fn emit_icon_obj(ico_path: &Path, out_path: &Path, bin_name: &str) {
    println!("cargo:rerun-if-changed={}", ico_path.display());
    // A missing/corrupt icon must not abort the whole build: warn and link
    // the binary without the embedded icon instead of panicking.
    let ico_bytes = match fs::read(ico_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("warning: failed to read {}: {e}", ico_path.display());
            return;
        }
    };
    let Some(obj) = build_rsrc_coff(&ico_bytes) else {
        eprintln!("warning: invalid .ico file: {}", ico_path.display());
        return;
    };
    if let Err(e) = fs::write(out_path, obj) {
        eprintln!("warning: failed to write {}: {e}", out_path.display());
        return;
    }
    println!("cargo:rustc-link-arg-bin={bin_name}={}", out_path.display());
}

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let (Ok(out_dir), Ok(manifest_dir)) = (env::var("OUT_DIR"), env::var("CARGO_MANIFEST_DIR")) else {
        eprintln!("warning: OUT_DIR/CARGO_MANIFEST_DIR not set; skipping icon embedding");
        return;
    };
    let out_dir = PathBuf::from(out_dir);
    let manifest_dir = PathBuf::from(manifest_dir);
    let assets = manifest_dir.join("assets");

    emit_icon_obj(
        &assets.join("picasso-rs.ico"),
        &out_dir.join("picasso_rs_icon.o"),
        "picasso-rs",
    );
    emit_icon_obj(
        &assets.join("picasso-viewer.ico"),
        &out_dir.join("picasso_viewer_icon.o"),
        "picasso-viewer",
    );
}
