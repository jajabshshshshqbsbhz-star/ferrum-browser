//! wv2patch — small Rust helper that patches a *copy* of the WebView2 runtime
//! so its processes are branded "Ferrum" in Task Manager (optional; Ferrum
//! runs fine with the stock system runtime).
//!
//! Rust port of the old `wv2patch.cs` helper — the whole Ferrum repository is
//! Rust (plus the embedded HTML/CSS/JS pages that WebView2 renders).
//!
//! Usage:
//!   wv2patch replace <file> <find> <replacement>
//!       Replace UTF-16LE strings inside a binary (e.g. `msedgewebview2.exe`
//!       FileDescription "Microsoft Edge WebView2" -> "Ferrum").
//!   wv2patch icon <exe> <file.ico>
//!       Swap the icon resource of a PE file with the first image in an .ico.

use std::process::ExitCode;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::fs;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{FreeLibrary, GetLastError, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        BeginUpdateResourceW, EndUpdateResourceW, EnumResourceNamesW, LoadLibraryExW,
        UpdateResourceW,
    };

    /// `RT_ICON` / `RT_GROUP_ICON` resource types as `MAKEINTRESOURCEW` pointers.
    const RT_ICON: usize = 3;
    const RT_GROUP_ICON: usize = 14;
    const LOAD_LIBRARY_AS_DATAFILE: u32 = 0x2;
    const LANG_EN_US: u16 = 0x0409;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn utf16le(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    /// Replace every UTF-16LE occurrence of `find` in `bytes` with `repl`
    /// (works for shorter, equal or longer replacements). Returns the new
    /// buffer and the number of replacements made.
    pub fn replace_utf16_bytes(data: &[u8], find: &str, repl: &str) -> (Vec<u8>, usize) {
        let f = utf16le(find);
        let r = utf16le(repl);
        if f.is_empty() {
            return (data.to_vec(), 0);
        }
        let mut out = Vec::with_capacity(data.len());
        let mut i = 0;
        let mut count = 0;
        while i < data.len() {
            if i + f.len() <= data.len() && data[i..i + f.len()] == f[..] {
                out.extend_from_slice(&r);
                i += f.len();
                count += 1;
            } else {
                out.push(data[i]);
                i += 1;
            }
        }
        (out, count)
    }

    /// Replace UTF-16LE strings in a file in place (atomic-ish: rewrite only
    /// when something matched). Returns the replacement count.
    pub fn replace_utf16(path: &Path, find: &str, repl: &str) -> std::io::Result<usize> {
        let data = fs::read(path)?;
        let (out, count) = replace_utf16_bytes(&data, find, repl);
        if count > 0 {
            fs::write(path, out)?;
        }
        Ok(count)
    }

    /// First image + dimensions from an .ico file: `(image, width, height, planes, bpp)`.
    pub fn first_ico_image(ico: &[u8]) -> Result<(Vec<u8>, u8, u8, u16, u16), String> {
        if ico.len() < 6 {
            return Err("ico too small".into());
        }
        let count = u16::from_le_bytes([ico[4], 0]);
        if count < 1 || ico.len() < 22 {
            return Err("ico has no images".into());
        }
        let bytes_in_res = i32::from_le_bytes([ico[14], ico[15], ico[16], ico[17]]);
        let image_offset = i32::from_le_bytes([ico[18], ico[19], ico[20], ico[21]]);
        if bytes_in_res < 0 || image_offset < 0 {
            return Err("ico entry is malformed".into());
        }
        let start = image_offset as usize;
        let end = start
            .checked_add(bytes_in_res as usize)
            .ok_or_else(|| "ico entry is malformed".to_string())?;
        if end > ico.len() {
            return Err("ico image is truncated".into());
        }
        let mut planes = u16::from_le_bytes([ico[10], ico[11]]);
        let mut bpp = u16::from_le_bytes([ico[12], ico[13]]);
        if planes == 0 {
            planes = 1;
        }
        if bpp == 0 {
            bpp = 32;
        }
        Ok((ico[start..end].to_vec(), ico[6], ico[7], planes, bpp))
    }

    /// A GRPICONDIR (20 bytes) describing the single icon `id`.
    pub fn group_icon_dir(
        w: u8,
        h: u8,
        planes: u16,
        bpp: u16,
        image_len: u32,
        id: u16,
    ) -> [u8; 20] {
        let mut grp = [0u8; 20];
        grp[2..4].copy_from_slice(&1u16.to_le_bytes()); // type = icon
        grp[4..6].copy_from_slice(&1u16.to_le_bytes()); // count = 1
        grp[6] = w;
        grp[7] = h;
        grp[10..12].copy_from_slice(&planes.to_le_bytes());
        grp[12..14].copy_from_slice(&bpp.to_le_bytes());
        grp[14..18].copy_from_slice(&image_len.to_le_bytes());
        grp[18..20].copy_from_slice(&id.to_le_bytes());
        grp
    }

    unsafe extern "system" fn collect_group_icon(
        _module: HMODULE,
        _kind: *const u16,
        name: *const u16,
        lparam: isize,
    ) -> i32 {
        // SAFETY: lparam is the &mut Option<GroupName> passed to EnumResourceNamesW,
        // and `name` is either a small integer id or a NUL-terminated UTF-16 string.
        unsafe {
            let slot = &mut *(lparam as *mut Option<GroupName>);
            *slot = Some(if (name as usize) <= 0xffff {
                GroupName::Id(name as usize as u16)
            } else {
                let mut buf = Vec::new();
                let mut p = name;
                while !p.is_null() && *p != 0 {
                    buf.push(*p);
                    p = p.add(1);
                }
                GroupName::Text(buf)
            });
        }
        0 // stop after the first RT_GROUP_ICON
    }

    enum GroupName {
        Id(u16),
        Text(Vec<u16>),
    }

    /// Replace the icon of `exe` with the first icon image in `ico`.
    pub fn patch_icon(exe: &Path, ico: &[u8]) -> Result<String, String> {
        let (image, bw, bh, planes, bpp) = first_ico_image(ico)?;

        // Find the existing RT_GROUP_ICON name/id without loading the PE as a module.
        let exe_w = wide(&exe.to_string_lossy());
        let h_mod = unsafe {
            LoadLibraryExW(
                exe_w.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_AS_DATAFILE,
            )
        };
        if h_mod.is_null() {
            return Err(format!("LoadLibraryEx failed (error {})", unsafe {
                GetLastError()
            }));
        }
        let mut found: Option<GroupName> = None;
        // The callback returns FALSE to stop after the first group icon, so
        // EnumResourceNamesW's own return value is FALSE even on success.
        unsafe {
            EnumResourceNamesW(
                h_mod,
                RT_GROUP_ICON as *const u16,
                Some(collect_group_icon),
                &mut found as *mut Option<GroupName> as isize,
            );
            FreeLibrary(h_mod);
        }
        let Some(found) = found else {
            return Err("no RT_GROUP_ICON in exe".into());
        };

        const NEW_ID: u16 = 1;
        let grp = group_icon_dir(bw, bh, planes, bpp, image.len() as u32, NEW_ID);
        let name_ptr: *const u16 = match &found {
            GroupName::Id(id) => *id as usize as *const u16,
            GroupName::Text(text) => text.as_ptr(),
        };

        let h_upd = unsafe { BeginUpdateResourceW(exe_w.as_ptr(), 0) };
        if h_upd.is_null() {
            return Err(format!("BeginUpdateResource failed: {}", unsafe {
                GetLastError()
            }));
        }
        let ok_icon = unsafe {
            UpdateResourceW(
                h_upd,
                RT_ICON as *const u16,
                NEW_ID as usize as *const u16,
                LANG_EN_US,
                image.as_ptr() as *const c_void,
                image.len() as u32,
            )
        };
        let e1 = unsafe { GetLastError() };
        let ok_grp = unsafe {
            UpdateResourceW(
                h_upd,
                RT_GROUP_ICON as *const u16,
                name_ptr,
                LANG_EN_US,
                grp.as_ptr() as *const c_void,
                grp.len() as u32,
            )
        };
        let e2 = unsafe { GetLastError() };
        let end = unsafe { EndUpdateResourceW(h_upd, 0) };
        Ok(format!(
            "icon={}(e{e1}) group={}(e{e2}) end={end}",
            ok_icon != 0,
            ok_grp != 0
        ))
    }
}

#[cfg(windows)]
fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match refs.as_slice() {
        ["replace", file, find, repl] => {
            match win::replace_utf16(std::path::Path::new(file), find, repl) {
                Ok(n) => {
                    println!("replaced {n}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("wv2patch: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        ["icon", exe, ico] => {
            let bytes = match std::fs::read(ico) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("wv2patch: cannot read {ico}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match win::patch_icon(std::path::Path::new(exe), &bytes) {
                Ok(msg) => {
                    println!("{msg}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("wv2patch: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("usage: wv2patch replace <file> <find> <replacement>");
            eprintln!("       wv2patch icon <exe> <file.ico>");
            ExitCode::from(2)
        }
    }
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!("wv2patch: Windows only");
    ExitCode::FAILURE
}

#[cfg(all(test, windows))]
mod tests {
    use super::win;

    #[test]
    fn utf16_replacement_handles_shorter_equal_and_longer_strings() {
        let mut data = Vec::new();
        data.extend_from_slice(b"PRE");
        data.extend_from_slice(
            &"Microsoft Edge"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        data.extend_from_slice(b"MID");
        data.extend_from_slice(
            &"Ferrum"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        data.extend_from_slice(b"POST");

        // longer -> shorter
        let (out, n) = win::replace_utf16_bytes(&data, "Microsoft Edge", "Ferrum");
        assert_eq!(n, 1);
        let mut expect = Vec::new();
        expect.extend_from_slice(b"PRE");
        expect.extend_from_slice(
            &"Ferrum"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        expect.extend_from_slice(b"MID");
        expect.extend_from_slice(
            &"Ferrum"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        expect.extend_from_slice(b"POST");
        assert_eq!(out, expect);

        // equal length
        let (out2, n2) = win::replace_utf16_bytes(&out, "Ferrum", "Ferrum");
        assert_eq!(n2, 2);
        assert_eq!(out2, out);

        // shorter -> longer (replaces both occurrences, no data loss)
        let (out3, n3) = win::replace_utf16_bytes(&out, "Ferrum", "Ferrum Browser");
        assert_eq!(n3, 2);
        let mut expect3 = Vec::new();
        expect3.extend_from_slice(b"PRE");
        expect3.extend_from_slice(
            &"Ferrum Browser"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        expect3.extend_from_slice(b"MID");
        expect3.extend_from_slice(
            &"Ferrum Browser"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        expect3.extend_from_slice(b"POST");
        assert_eq!(out3, expect3);
    }

    #[test]
    fn ico_parsing_and_group_dir_match_the_csharp_helper() {
        // 6-byte header, one 16-byte entry, 4-byte payload at offset 22
        let mut ico = vec![0u8; 22 + 4];
        ico[2] = 1; // type icon
        ico[4] = 1; // one image
        ico[6] = 32; // width
        ico[7] = 32; // height
        ico[10..12].copy_from_slice(&1u16.to_le_bytes()); // planes
        ico[12..14].copy_from_slice(&32u16.to_le_bytes()); // bpp
        ico[14..18].copy_from_slice(&4u32.to_le_bytes()); // bytes in res
        ico[18..22].copy_from_slice(&22u32.to_le_bytes()); // image offset
        ico[22..26].copy_from_slice(&[9, 8, 7, 6]);
        let (img, w, h, planes, bpp) = win::first_ico_image(&ico).unwrap();
        assert_eq!((w, h, planes, bpp), (32, 32, 1, 32));
        assert_eq!(img, vec![9, 8, 7, 6]);
        let grp = win::group_icon_dir(w, h, planes, bpp, img.len() as u32, 1);
        assert_eq!(&grp[2..6], &[1, 0, 1, 0]);
        assert_eq!((grp[6], grp[7]), (32, 32));
        assert_eq!(u16::from_le_bytes([grp[10], grp[11]]), 1);
        assert_eq!(u16::from_le_bytes([grp[12], grp[13]]), 32);
        assert_eq!(u32::from_le_bytes([grp[14], grp[15], grp[16], grp[17]]), 4);
        assert_eq!(u16::from_le_bytes([grp[18], grp[19]]), 1);
    }
}
