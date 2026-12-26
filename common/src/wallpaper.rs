//! The wallpaper as the BMP the rust-explorer desktop paints (%LOCALAPPDATA%\rs-shell\wallpaper.bmp).
//! Uses WIC (with GDI+ fallback) so JPG/PNG/BMP/WEBP/HEIC/AVIF/GIF/TIFF + EXIF orientation all work,
//! compares registry `WallPaper`, `TranscodedWallpaper`, and `CachedFiles`, and tracks a sidecar
//! fingerprint (`wallpaper.src`) so switching even to an older image file always rebuilds the BMP.
use std::{
    path::{Path, PathBuf},
    ptr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// EXIF orientation (1..8) -> WIC transform option bits.
#[cfg(feature = "wic")]
fn exif_wic_transform(orientation: u16) -> i32 {
    match orientation {
        2 => 8,     // FlipHorizontal
        3 => 2,     // Rotate180
        4 => 16,    // FlipVertical
        5 => 1 | 8, // Rotate90 | FlipHorizontal
        6 => 1,     // Rotate90
        7 => 3 | 8, // Rotate270 | FlipHorizontal
        8 => 3,     // Rotate270
        _ => 0,
    }
}

/// Writes top-down 32-bit BGRA pixels to `dst` as a bottom-up 32-bit `BI_RGB` BMP atomically.
fn write_bmp_32_atomic(dst: &Path, w: u32, h: u32, bgra_top_down: &[u8]) -> bool {
    let row_bytes = (w as usize).saturating_mul(4);
    let img_bytes = row_bytes.saturating_mul(h as usize);
    if w == 0 || h == 0 || bgra_top_down.len() < img_bytes {
        return false;
    }
    let file_size = 54u64.saturating_add(img_bytes as u64);
    if file_size > u32::MAX as u64 {
        return false;
    }
    let mut out = Vec::with_capacity(file_size as usize);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved
    out.extend_from_slice(&54u32.to_le_bytes()); // pixel data offset
    // BITMAPINFOHEADER (40 bytes) — positive height = bottom-up for universal LoadImageW compat
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bit count
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(img_bytes as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for y in (0..h as usize).rev() {
        let start = y * row_bytes;
        out.extend_from_slice(&bgra_top_down[start..start + row_bytes]);
    }
    crate::style::write_atomic_bytes(dst, &out).is_ok()
}

/// Decodes any image format Windows has a WIC codec for (JPG/PNG/BMP/WEBP/HEIC/AVIF/GIF/TIFF)
/// with EXIF orientation correction and saves atomically as a 32-bit `BI_RGB` BMP.
#[cfg(feature = "wic")]
fn to_bmp_wic(src: &str, dst: &Path) -> bool {
    use windows::{
        Win32::{Foundation::GENERIC_READ, Graphics::Imaging::*, System::Com::*},
        core::{HSTRING, Interface, w},
    };
    const MAX_PIXELS: u64 = 128_000_000;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(f): Result<IWICImagingFactory, _> = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) else {
            return false;
        };
        let Ok(dec) = f.CreateDecoderFromFilename(&HSTRING::from(src), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand) else {
            return false;
        };
        let Ok(frame) = dec.GetFrame(0) else {
            return false;
        };
        let orientation = frame
            .GetMetadataQueryReader()
            .and_then(|q| {
                let mut v = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
                q.GetMetadataByName(w!("/app1/ifd/{ushort=274}"), &mut v)?;
                u16::try_from(&v)
            })
            .unwrap_or(1);
        let Ok(conv) = f.CreateFormatConverter() else {
            return false;
        };
        if conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).is_err() {
            return false;
        }
        let Ok(mut img_src) = conv.cast::<IWICBitmapSource>() else {
            return false;
        };
        let t = exif_wic_transform(orientation);
        if t != 0 {
            if let Ok(rot) = f.CreateBitmapFlipRotator() {
                if rot.Initialize(&img_src, WICBitmapTransformOptions(t)).is_ok() {
                    if let Ok(rsrc) = rot.cast::<IWICBitmapSource>() {
                        img_src = rsrc;
                    }
                }
            }
        }
        let (mut bw, mut bh) = (0u32, 0u32);
        if img_src.GetSize(&mut bw, &mut bh).is_err() || bw == 0 || bh == 0 || (bw as u64) * (bh as u64) > MAX_PIXELS {
            return false;
        }
        let stride = bw.saturating_mul(4);
        let mut px = vec![0u8; (stride as usize).saturating_mul(bh as usize)];
        if img_src.CopyPixels(ptr::null(), stride, &mut px).is_err() {
            return false;
        }
        // Force opaque alpha so GDI compositing never treats wallpaper pixels as transparent.
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        write_bmp_32_atomic(dst, bw, bh, &px)
    }
}

/// GDI+ fallback decoder when WIC is unavailable or fails on an unusual file.
fn to_bmp(src: &str, dst: &Path) {
    use windows_sys::{Win32::Graphics::GdiPlus::*, core::GUID};
    const BMP: GUID = GUID { data1: 0x557C_F400, data2: 0x1A04, data3: 0x11D3, data4: [0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E] };
    unsafe {
        let (mut token, mut input): (usize, GdiplusStartupInput) = (0, std::mem::zeroed());
        input.GdiplusVersion = 1;
        if GdiplusStartup(&mut token, &input, ptr::null_mut()) != 0 {
            return;
        }
        let mut img = ptr::null_mut();
        if GdipLoadImageFromFile(wide(src).as_ptr(), &mut img) == 0 {
            let tmp = dst.with_extension("bmp.tmp");
            let _ = std::fs::remove_file(&tmp);
            if GdipSaveImageToFile(img, wide(&tmp.to_string_lossy()).as_ptr(), &BMP, ptr::null()) == 0 {
                if std::fs::rename(&tmp, dst).is_err() {
                    let _ = std::fs::copy(&tmp, dst);
                    let _ = std::fs::remove_file(&tmp);
                }
            }
            GdipDisposeImage(img);
        }
        GdiplusShutdown(token);
    }
}

fn value() -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(r"Control Panel\Desktop").as_ptr(),
            wide("WallPaper").as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if r != 0 {
        return None;
    }
    buf.truncate((len as usize / 2).saturating_sub(1));
    Some(String::from_utf16_lossy(&buf)).filter(|s| !s.trim().is_empty())
}

fn file_entry(path: PathBuf) -> Option<(PathBuf, SystemTime)> {
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
    Some((path, mtime))
}

fn newest_cached_file(dir: &Path) -> Option<(PathBuf, SystemTime)> {
    let mut best: Option<(PathBuf, SystemTime)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with("cachedimage_") {
            continue;
        }
        if let Some(cand) = file_entry(entry.path()) {
            if best.as_ref().is_none_or(|(_, bt)| cand.1 > *bt) {
                best = Some(cand);
            }
        }
    }
    best
}

fn is_meaningfully_newer(a: SystemTime, b: SystemTime) -> bool {
    a.duration_since(b).is_ok_and(|d| d > Duration::from_secs(2))
}

/// Pure source selector: always trusts an explicit valid `Control Panel\Desktop\WallPaper` file when present!
/// Under `rs-shell` (Explorer stopped), Windows leaves `TranscodedWallpaper` frozen with an old image while
/// user-chosen photos often carry older file timestamps — comparing mtimes against `TranscodedWallpaper`
/// caused the wallpaper to silently flip back 1 second after changing it. Only fall back to `TranscodedWallpaper`
/// or `CachedFiles` when `reg_path` is missing/empty (or already points at `TranscodedWallpaper`).
pub fn pick_newest_source(
    reg_path: Option<(PathBuf, SystemTime)>,
    transcoded: Option<(PathBuf, SystemTime)>,
    cached: Option<(PathBuf, SystemTime)>,
) -> Option<PathBuf> {
    if let Some((ref p, _)) = reg_path {
        let is_transcoded = transcoded
            .as_ref()
            .is_some_and(|(tp, _)| tp.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy()));
        if !is_transcoded {
            return Some(p.clone());
        }
    }
    let mut best = reg_path;
    for cand in [transcoded, cached].into_iter().flatten() {
        best = match best {
            None => Some(cand),
            Some((_, bt)) if is_meaningfully_newer(cand.1, bt) => Some(cand),
            Some(cur) => Some(cur),
        };
    }
    best.map(|(p, _)| p)
}

/// The picture to show: newest between `Control Panel\Desktop\WallPaper`, `TranscodedWallpaper`, and `CachedFiles`.
fn source() -> Option<PathBuf> {
    let reg = value().map(PathBuf::from).and_then(file_entry);
    let themes = std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(r"Microsoft\Windows\Themes"));
    let transcoded = themes.as_ref().and_then(|t| file_entry(t.join("TranscodedWallpaper")));
    let cached = themes.as_ref().and_then(|t| newest_cached_file(&t.join("CachedFiles")));
    pick_newest_source(reg, transcoded, cached)
}

fn copy_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|b| PathBuf::from(b).join("rs-shell").join("wallpaper.bmp"))
}

fn fingerprint_path(dst: &Path) -> PathBuf {
    dst.with_file_name("wallpaper.src")
}

fn make_fingerprint(path: &Path, mtime: Option<SystemTime>, len: u64) -> String {
    let d = mtime.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
    format!("{}|{len}|{}.{}", path.to_string_lossy().to_ascii_lowercase(), d.as_secs(), d.subsec_nanos())
}

fn needs_rebuild(changed: bool, dst_exists: bool, saved_fp: Option<&str>, cur_fp: &str) -> bool {
    changed || !dst_exists || saved_fp != Some(cur_fp)
}

fn meta_pair(p: &Path) -> (Option<SystemTime>, u64) {
    match std::fs::metadata(p) {
        Ok(m) => (m.modified().ok(), m.len()),
        Err(_) => (None, 0),
    }
}

/// Strips Windows verbatim/extended path prefixes (`\\?\C:\...`, `\\?\UNC\server\share\...`)
/// because Shell COM `IDesktopWallpaper` and `SPI_SETDESKWALLPAPER` reject them.
pub fn strip_extended_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Returns true for image extensions natively supported by `IDesktopWallpaper` / `SPI_SETDESKWALLPAPER`
/// on both Windows 10 and Windows 11. Other formats (webp, heic, avif, gif, tiff) should pass the
/// freshly decoded BMP path to the OS.
fn os_native_wallpaper_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "bmp" | "jpg" | "jpeg" | "png"))
}

/// Pure selector choosing which path to pass to COM / `SystemParametersInfoW`.
fn target_path_for_os<'a>(src: &'a Path, converted_bmp: Option<&'a Path>) -> &'a Path {
    if os_native_wallpaper_ext(src) {
        src
    } else {
        converted_bmp.unwrap_or(src)
    }
}

#[cfg(feature = "wic")]
struct ComGuard {
    initialized: bool,
}

#[cfg(feature = "wic")]
impl ComGuard {
    fn init() -> Self {
        use windows::Win32::{
            Foundation::{S_FALSE, S_OK},
            System::Com::{COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx},
        };
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            return Self { initialized: true };
        }
        let hr_mta = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self { initialized: hr_mta == S_OK || hr_mta == S_FALSE }
    }
}

#[cfg(feature = "wic")]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(feature = "wic")]
struct CoTaskMemStr(windows::core::PWSTR);

#[cfg(feature = "wic")]
impl CoTaskMemStr {
    fn to_string_lossy(&self) -> String {
        if self.0.is_null() {
            return String::new();
        }
        unsafe { self.0.to_string().unwrap_or_default() }
    }
}

#[cfg(feature = "wic")]
impl Drop for CoTaskMemStr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(self.0.0.cast())) };
        }
    }
}

#[cfg(feature = "wic")]
fn set_via_com(clean_path: &Path, monitor_rect: Option<(i32, i32, i32, i32)>) -> bool {
    use windows::{
        Win32::{
            System::Com::{CLSCTX_ALL, CoCreateInstance},
            UI::Shell::{DWPOS_FILL, DWPOS_SPAN, DesktopWallpaper, IDesktopWallpaper},
        },
        core::PCWSTR,
    };
    let _com = ComGuard::init();
    let Ok(dw): Result<IDesktopWallpaper, _> = (unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) }) else {
        return false;
    };
    let wp_wide = wide(&clean_path.to_string_lossy());
    if let Some((l, t, r, b)) = monitor_rect {
        if let Ok(count) = unsafe { dw.GetMonitorDevicePathCount() } {
            for idx in 0..count {
                let Ok(raw_id) = (unsafe { dw.GetMonitorDevicePathAt(idx) }) else {
                    continue;
                };
                let mon_id = CoTaskMemStr(raw_id).to_string_lossy();
                if mon_id.is_empty() {
                    continue;
                }
                let id_wide = wide(&mon_id);
                if let Ok(rect) = unsafe { dw.GetMonitorRECT(PCWSTR(id_wide.as_ptr())) } {
                    if rect.left == l && rect.top == t && rect.right == r && rect.bottom == b {
                        if let Ok(cur_pos) = unsafe { dw.GetPosition() } {
                            if cur_pos == DWPOS_SPAN {
                                let _ = unsafe { dw.SetPosition(DWPOS_FILL) };
                            }
                        }
                        if unsafe { dw.SetWallpaper(PCWSTR(id_wide.as_ptr()), PCWSTR(wp_wide.as_ptr())) }.is_ok() {
                            return true;
                        }
                        break;
                    }
                }
            }
        }
    }
    let _ = unsafe { dw.SetPosition(DWPOS_FILL) };
    unsafe { dw.SetWallpaper(PCWSTR::null(), PCWSTR(wp_wide.as_ptr())) }.is_ok()
}

/// Sets the Windows desktop wallpaper to `path` (any format WIC/GDI+ decodes), updates `wallpaper.bmp`
/// immediately, disables live video wallpaper mode, and broadcasts `WM_SETTINGCHANGE`.
pub fn set(path: &str) -> bool {
    set_for_monitor(None, path)
}

/// Sets the desktop wallpaper globally (`monitor_rect = None`) or for a specific monitor rectangle via
/// `IDesktopWallpaper` COM with `SystemParametersInfoW` fallback/synchronization.
pub fn set_for_monitor(monitor_rect: Option<(i32, i32, i32, i32)>, path: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
        SendNotifyMessageW, SystemParametersInfoW, WM_SETTINGCHANGE,
    };
    let clean = strip_extended_prefix(Path::new(path));
    if !clean.is_file() {
        return false;
    }
    let mut converted_bmp: Option<PathBuf> = None;
    if let Some(dst) = copy_path() {
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if clean.to_string_lossy().eq_ignore_ascii_case(&dst.to_string_lossy()) {
            converted_bmp = Some(dst);
        } else if convert_to_bmp(&clean, &dst) && dst.is_file() {
            let (mtime, len) = meta_pair(&clean);
            let _ = std::fs::write(fingerprint_path(&dst), make_fingerprint(&clean, mtime, len));
            converted_bmp = Some(dst);
        }
    }
    let os_target = target_path_for_os(&clean, converted_bmp.as_deref());
    let w = wide(&os_target.to_string_lossy());
    #[cfg(feature = "wic")]
    let com_ok = set_via_com(os_target, monitor_rect);
    #[cfg(not(feature = "wic"))]
    let com_ok = {
        let _ = monitor_rect;
        false
    };
    let spi_ok = if monitor_rect.is_none() {
        unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, w.as_ptr() as *mut _, SPIF_UPDATEINIFILE | SPIF_SENDCHANGE) != 0 }
    } else {
        false
    };
    let ok = com_ok || spi_ok;
    if ok {
        crate::live_wallpaper::off();
        unsafe {
            let _ = SendNotifyMessageW(HWND_BROADCAST, WM_SETTINGCHANGE, SPI_SETDESKWALLPAPER as usize, 0);
        }
    }
    ok
}

fn convert_to_bmp(src: &Path, dst: &Path) -> bool {
    let s = src.to_string_lossy();
    if src.extension().is_some_and(|e| e.eq_ignore_ascii_case("bmp")) {
        // Write bytes atomically (instead of std::fs::copy) so dst always gets a fresh mtime and never fails on locks.
        return std::fs::read(src).ok().is_some_and(|bytes| crate::style::write_atomic_bytes(dst, &bytes).is_ok());
    }
    #[cfg(feature = "wic")]
    if to_bmp_wic(&s, dst) {
        return true;
    }
    to_bmp(&s, dst);
    dst.is_file()
}

/// Source path and modification time (kept for `rust-settings` and callers expecting the 2-tuple).
pub fn stamp() -> (Option<PathBuf>, Option<SystemTime>) {
    let (src, mtime, _) = stamp_with_len();
    (src, mtime)
}

/// Source path, modification time, and byte length so same-second overwrites are always detected.
pub fn stamp_with_len() -> (Option<PathBuf>, Option<SystemTime>, u64) {
    let src = source();
    let (time, len) = src.as_deref().map_or((None, 0), meta_pair);
    (src, time, len)
}

/// Makes the BMP and returns the file to show. Tracks a sidecar fingerprint (`wallpaper.src`) so
/// switching even to an older image file or restarting `rust-explorer --desktop` always refreshes cleanly.
pub fn bmp(changed: bool) -> Option<PathBuf> {
    let src = source()?;
    let dst = copy_path()?;
    // The system wallpaper may be our own copy (rs-shell sets it): removing it here would delete the source.
    if src.to_string_lossy().eq_ignore_ascii_case(&dst.to_string_lossy()) {
        return Some(src);
    }
    std::fs::create_dir_all(dst.parent()?).ok()?;
    let (mtime, len) = meta_pair(&src);
    let fp_file = fingerprint_path(&dst);
    let cur_fp = make_fingerprint(&src, mtime, len);
    let saved_fp = std::fs::read_to_string(&fp_file).ok();
    if needs_rebuild(changed, dst.is_file(), saved_fp.as_deref().map(str::trim), &cur_fp) {
        if convert_to_bmp(&src, &dst) && dst.is_file() {
            let _ = std::fs::write(&fp_file, &cur_fp);
        }
    }
    dst.is_file().then_some(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_2x1_png() -> Vec<u8> {
        fn crc(d: &[u8]) -> u32 {
            let mut c = !0u32;
            for &b in d {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, ty: &[u8], data: &[u8]) {
            out.extend((data.len() as u32).to_be_bytes());
            let mut body = ty.to_vec();
            body.extend(data);
            out.extend(&body);
            out.extend(crc(&body).to_be_bytes());
        }
        let raw = [0u8, 255, 0, 0, 255, 0, 128, 255, 255];
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        let mut z = vec![0x78, 0x01, 0x01, raw.len() as u8, 0, !(raw.len() as u8), 0xFF];
        z.extend(raw);
        z.extend(((b << 16) | a).to_be_bytes());
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        chunk(&mut png, b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
        chunk(&mut png, b"IDAT", &z);
        chunk(&mut png, b"IEND", &[]);
        png
    }

    #[test]
    fn pick_newest_source_trusts_explicit_registry_wallpaper_and_falls_back_when_absent() {
        let t0 = UNIX_EPOCH + Duration::from_secs(1000);
        let t1 = t0 + Duration::from_secs(10);
        let t2 = t0 + Duration::from_secs(20);
        let reg = PathBuf::from(r"C:\Users\u\Downloads\my_2023_photo.png");
        let tr = PathBuf::from(r"C:\Users\u\TranscodedWallpaper");
        let ca = PathBuf::from(r"C:\Users\u\CachedImage_1920_1080.jpg");

        // Explicit registry wallpaper ALWAYS wins even when TranscodedWallpaper/CachedImage has a newer mtime.
        assert_eq!(pick_newest_source(Some((reg.clone(), t0)), Some((tr.clone(), t1)), Some((ca.clone(), t2))), Some(reg));
        // When registry points to TranscodedWallpaper itself, newer CachedImage wins.
        assert_eq!(pick_newest_source(Some((tr.clone(), t1)), Some((tr.clone(), t1)), Some((ca.clone(), t2))), Some(ca.clone()));
        // When registry is absent/missing on disk, fall back to newest transcoded/cached file.
        assert_eq!(pick_newest_source(None, Some((tr.clone(), t1)), None), Some(tr));
        assert_eq!(pick_newest_source(None, None, Some((ca.clone(), t2))), Some(ca));
        assert_eq!(pick_newest_source(None, None, None), None);
    }

    #[test]
    fn fingerprint_change_triggers_rebuild_even_for_older_source_mtime() {
        let old_fp = make_fingerprint(Path::new(r"C:\a.jpg"), Some(UNIX_EPOCH + Duration::from_secs(500)), 1000);
        let older_new_fp = make_fingerprint(Path::new(r"C:\b.png"), Some(UNIX_EPOCH + Duration::from_secs(100)), 2000);
        assert!(!needs_rebuild(false, true, Some(&old_fp), &old_fp));
        assert!(needs_rebuild(false, true, Some(&old_fp), &older_new_fp));
        assert!(needs_rebuild(false, true, None, &older_new_fp));
        assert!(needs_rebuild(false, false, Some(&old_fp), &old_fp));
        assert!(needs_rebuild(true, true, Some(&old_fp), &old_fp));
    }

    #[cfg(feature = "wic")]
    #[test]
    fn wic_decodes_png_to_valid_bmp() {
        let png = std::env::temp_dir().join(format!("rustdows-wp-wic-{}.png", std::process::id()));
        let bmp = std::env::temp_dir().join(format!("rustdows-wp-wic-{}.bmp", std::process::id()));
        let _ = std::fs::remove_file(&png);
        let _ = std::fs::remove_file(&bmp);
        std::fs::write(&png, make_2x1_png()).unwrap();
        assert!(to_bmp_wic(&png.to_string_lossy(), &bmp));
        let data = std::fs::read(&bmp).unwrap();
        assert_eq!(&data[..2], b"BM");
        assert_eq!(data.len(), 54 + 2 * 4);
        // Bottom-up 32-bit BGRA: pixel 0 red, pixel 1 teal-ish (alpha forced 255).
        assert_eq!(&data[54..58], &[0, 0, 255, 255]);
        assert_eq!(&data[58..62], &[255, 128, 0, 255]);
        let _ = std::fs::remove_file(&png);
        let _ = std::fs::remove_file(&bmp);
    }

    #[test]
    fn strip_extended_prefix_handles_verbatim_and_unc_paths() {
        assert_eq!(strip_extended_prefix(Path::new(r"\\?\C:\Wallpapers\a.png")), PathBuf::from(r"C:\Wallpapers\a.png"));
        assert_eq!(strip_extended_prefix(Path::new(r"\\?\UNC\srv\share\a.jpg")), PathBuf::from(r"\\srv\share\a.jpg"));
        assert_eq!(strip_extended_prefix(Path::new(r"C:\Wallpapers\a.bmp")), PathBuf::from(r"C:\Wallpapers\a.bmp"));
    }

    #[test]
    fn target_path_for_os_uses_bmp_fallback_for_non_native_extensions() {
        let bmp = Path::new(r"C:\cache\wallpaper.bmp");
        let jpg = Path::new(r"C:\pics\bg.jpg");
        let webp = Path::new(r"C:\pics\bg.webp");
        let heic = Path::new(r"C:\pics\bg.HEIC");
        assert_eq!(target_path_for_os(jpg, Some(bmp)), jpg);
        assert_eq!(target_path_for_os(webp, Some(bmp)), bmp);
        assert_eq!(target_path_for_os(heic, Some(bmp)), bmp);
        assert_eq!(target_path_for_os(webp, None), webp);
    }

    #[test]
    fn converts_a_jpeg_to_bmp() {
        let src = r"C:\Windows\Web\Wallpaper\Windows\img0.jpg";
        if !std::path::Path::new(src).is_file() {
            return;
        }
        let dst = std::env::temp_dir().join("rustdows-wallpaper-test.bmp");
        let _ = std::fs::remove_file(&dst);
        to_bmp(src, &dst);
        assert_eq!(&std::fs::read(&dst).unwrap()[..2], b"BM");
        let _ = std::fs::remove_file(dst);
    }
}
