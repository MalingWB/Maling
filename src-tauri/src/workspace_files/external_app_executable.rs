//! What an executable says about itself: its icon as the shell shows it and the name in its
//! version information, so every installed product (and every custom command) is shown the way
//! its publisher calls it.

#[cfg(windows)]
mod platform {
    use std::io::Cursor;
    use std::path::Path;

    use base64::Engine;
    use image::{ExtendedColorType, ImageBuffer, ImageEncoder, Rgba, imageops::FilterType};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, HBITMAP,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAGS_AND_ATTRIBUTES, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
    use windows::core::PCWSTR;

    /// Largest edge kept for the webview: icons render at 16–20 px, 32 px covers HiDPI at a small payload.
    const MAX_EDGE: u32 = 32;

    /// The shell serializes its first icon lookup per process; concurrent first reads from the
    /// blocking pool fail (only one wins), so every read takes a turn on an apartment-initialized
    /// thread.
    static ICON_READS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub fn executable_icon_base64(path: &Path) -> Option<String> {
        with_shell_read(|| icon_png(path))
            .flatten()
            .map(|png| base64::engine::general_purpose::STANDARD.encode(png))
    }

    #[cfg(test)]
    pub fn executable_icon_png(path: &Path) -> Option<Vec<u8>> {
        with_shell_read(|| icon_png(path)).flatten()
    }

    fn with_shell_read<T>(read: impl FnOnce() -> T) -> Option<T> {
        let _turns = ICON_READS.lock().ok()?;
        let apartment = ComApartment::enter();
        let value = read();
        drop(apartment);
        Some(value)
    }

    struct ComApartment(bool);

    impl ComApartment {
        fn enter() -> Self {
            // `SHGetFileInfoW` wants an STA; a thread already initialized differently keeps its mode.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            Self(hr.is_ok())
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn icon_png(path: &Path) -> Option<Vec<u8>> {
        // SAFETY: the icon handle comes from the shell, is used on this thread and is released here.
        let icon = unsafe { shell_icon(path)? };
        let rgba = unsafe { icon_rgba(icon) };
        let _ = unsafe { DestroyIcon(icon) };
        let (width, height, pixels) = rgba?;
        let image = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, pixels)?;
        let image = if width > MAX_EDGE || height > MAX_EDGE {
            image::imageops::resize(&image, MAX_EDGE, MAX_EDGE, FilterType::Lanczos3)
        } else {
            image
        };
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut Cursor::new(&mut png))
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                ExtendedColorType::Rgba8,
            )
            .ok()?;
        Some(png)
    }

    /// The name an executable carries in its version information ("Visual Studio Code", "记事本"),
    /// so a custom command picked from a file picker is named the way its publisher calls it.
    pub fn executable_description(path: &Path) -> Option<String> {
        let wide = wide_path(path);
        // SAFETY: every buffer outlives the calls that read it; `version.dll` only reads the file.
        unsafe {
            let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
            if size == 0 {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, data.as_mut_ptr().cast())
                .ok()?;
            let mut translation = std::ptr::null_mut::<std::ffi::c_void>();
            let mut translation_bytes = 0u32;
            let translation_ok = VerQueryValueW(
                data.as_ptr().cast(),
                windows::core::w!("VarFileInfo\\Translation"),
                &mut translation,
                &mut translation_bytes,
            )
            .as_bool();
            if !translation_ok || translation.is_null() || translation_bytes < 4 {
                return None;
            }
            // LANGANDCODEPAGE { language: u16, code_page: u16 }; the first entry names the strings.
            let (language, code_page) = *(translation as *const (u16, u16));
            for field in ["FileDescription", "ProductName"] {
                let sub_block = wide_text(&format!(
                    "StringFileInfo\\{language:04x}{code_page:04x}\\{field}"
                ));
                if let Some(value) = version_string(&data, &sub_block) {
                    return Some(value);
                }
            }
        }
        None
    }

    unsafe fn version_string(data: &[u8], sub_block: &[u16]) -> Option<String> {
        let mut pointer = std::ptr::null_mut::<std::ffi::c_void>();
        let mut bytes = 0u32;
        let found = unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                PCWSTR(sub_block.as_ptr()),
                &mut pointer,
                &mut bytes,
            )
        }
        .as_bool();
        if !found || pointer.is_null() || bytes < 2 {
            return None;
        }
        let words =
            unsafe { std::slice::from_raw_parts(pointer as *const u16, bytes as usize / 2) };
        let end = words
            .iter()
            .position(|&word| word == 0)
            .unwrap_or(words.len());
        let text = String::from_utf16_lossy(&words[..end]).trim().to_string();
        (!text.is_empty()).then_some(text)
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    }

    fn wide_text(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn shell_icon(path: &Path) -> Option<HICON> {
        let wide = wide_path(path);
        let mut info = SHFILEINFOW::default();
        let found = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        (found != 0 && !info.hIcon.is_invalid()).then_some(info.hIcon)
    }

    /// BGRA rows top-down; an icon without an alpha channel gets it from its AND mask.
    unsafe fn icon_rgba(icon: HICON) -> Option<(u32, u32, Vec<u8>)> {
        let mut info = ICONINFO::default();
        unsafe { GetIconInfo(icon, &mut info) }.ok()?;
        let color = unsafe { bitmap_bgra(info.hbmColor) };
        let mask = unsafe { bitmap_bgra(info.hbmMask) };
        if !info.hbmColor.is_invalid() {
            let _ = unsafe { DeleteObject(info.hbmColor.into()) };
        }
        if !info.hbmMask.is_invalid() {
            let _ = unsafe { DeleteObject(info.hbmMask.into()) };
        }
        let (width, height, mut pixels) = color?;
        let has_alpha = pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
        let mask_pixels = mask
            .filter(|(_, _, mask)| mask.len() == pixels.len())
            .map(|(_, _, mask)| mask);
        if !has_alpha {
            for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                pixel[3] = match &mask_pixels {
                    Some(mask) => {
                        if mask[index * 4] == 0 {
                            255
                        } else {
                            0
                        }
                    }
                    None => 255,
                };
            }
        }
        Some((width, height, pixels))
    }

    unsafe fn bitmap_bgra(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
        if bitmap.is_invalid() {
            return None;
        }
        let mut header = BITMAP::default();
        let read = unsafe {
            GetObjectW(
                bitmap.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut header as *mut _ as *mut _),
            )
        };
        if read == 0 {
            return None;
        }
        let (width, height) = (header.bmWidth as u32, header.bmHeight as u32);
        if width == 0 || height == 0 || width > 256 || height > 256 {
            return None;
        }
        let dc = unsafe { CreateCompatibleDC(None) };
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let lines = unsafe {
            GetDIBits(
                dc,
                bitmap,
                0,
                height,
                Some(pixels.as_mut_ptr() as *mut _),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        let _ = unsafe { DeleteDC(dc) };
        (lines == height as i32).then_some((width, height, pixels))
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;

    /// Other platforms keep the shipped brand marks until their icon sources are wired in.
    pub fn executable_icon_base64(_path: &Path) -> Option<String> {
        None
    }

    /// Platforms without version resources name a picked command by its file name.
    pub fn executable_description(_path: &Path) -> Option<String> {
        None
    }
}

pub use platform::executable_description;
pub use platform::executable_icon_base64;

#[cfg(all(test, windows))]
mod tests {
    use std::path::Path;

    #[test]
    fn reads_an_executables_icon_as_a_small_png() {
        let png =
            super::platform::executable_icon_png(Path::new(r"C:\Windows\System32\notepad.exe"))
                .expect("Notepad carries an icon");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
        let decoded = image::load_from_memory(&png).expect("the payload decodes");
        assert!(decoded.width() <= 32 && decoded.height() > 0);
        assert!(decoded.as_rgba8().is_some(), "icons carry transparency");
    }

    #[test]
    fn has_no_icon_for_a_missing_executable() {
        assert!(
            super::platform::executable_icon_png(Path::new(
                r"C:\Windows\System32\gold-band-missing.exe"
            ))
            .is_none()
        );
    }

    #[test]
    fn names_an_executable_by_its_version_information() {
        let description =
            super::executable_description(Path::new(r"C:\Windows\System32\notepad.exe"))
                .expect("Notepad carries version information");
        assert!(!description.trim().is_empty());
        assert!(
            super::executable_description(Path::new(r"C:\Windows\System32\gold-band-missing.exe"))
                .is_none()
        );
    }

    /// The first "打开方式" menu asks for every app's icon at once; the menu must not end up with
    /// one real icon and three fallbacks because the reads raced the shell's first lookup.
    #[test]
    fn reads_icons_for_several_executables_at_once() {
        let paths = [
            r"C:\Windows\System32\notepad.exe",
            r"C:\Windows\System32\cmd.exe",
            r"C:\Windows\System32\taskmgr.exe",
            r"C:\Windows\explorer.exe",
        ];
        let reads: Vec<_> = paths
            .iter()
            .map(|path| {
                let path = path.to_string();
                std::thread::spawn(move || {
                    super::executable_icon_base64(Path::new(&path))
                        .filter(|icon| icon.starts_with("iVBOR"))
                })
            })
            .collect();
        let results: Vec<_> = reads
            .into_iter()
            .map(|read| read.join().unwrap_or(None))
            .collect();
        assert!(
            results.iter().all(Option::is_some),
            "every executable yields a PNG: {results:?}"
        );
    }
}
