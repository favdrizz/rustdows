//! topbar: themed Win+Tab Task View & virtual desktops manager.
//!
//! Works in two seamless modes:
//! - **Explorer mode** (`EXPLORER_UP`): reads Windows' real virtual desktops from the registry,
//!   classifies/moves windows via documented public `IVirtualDesktopManager`, and switches/creates/closes
//!   desktops through Windows' own shortcuts (`Ctrl+Win+Left/Right/D/F4`).
//! - **Native Rust mode** (`!EXPLORER_UP`, e.g. `rs-shell`): manages virtual workspaces entirely in Rust
//!   inside `topbar` (up to 9 desktops), capturing crisp cached thumbnails before hiding off-desktop
//!   windows (`SW_HIDE`), persisting hidden HWNDs+PIDs to `%LOCALAPPDATA%\Rustdows\hidden-workspaces.txt`
//!   so a crash or clean exit restores every window, and supporting drag-to-desktop & instant switching.
//!
//! Renders as a single full-monitor non-layered popup (`topbar_taskview`) over a fast blurred snapshot
//! of the desktop so live DWM window thumbnails composite at uncapped native refresh rate right on top
//! of the cards, styled natively for Oxid (Liquid Glass), Windows 11 (Fluent+), and Windows 10 (flat).

use super::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::core::GUID;
use windows_sys::Win32::Foundation::SIZE;
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromScan0, GdipDisposeImage, GdipDrawImageRectI, GdipSetInterpolationMode,
    GpBitmap, InterpolationModeHighQualityBicubic,
};

const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x26_200A;

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, hdcblt: HDC, nflags: u32) -> i32;
}

const MAX_DESKTOPS: usize = 9;
const DWM_CLOAKED_SHELL: u32 = 2; // on another Windows virtual desktop
const PW_RENDERFULLCONTENT: u32 = 2;
const TASKVIEW_POLL_TIMER: usize = 71;
const TASKVIEW_WIN_CMD: u32 = WM_APP + 91; // wp: 0=switch, 1=step, 2=add, 3=close, 4=toggle, 5=key

pub(super) static TASKVIEW_OPEN: AtomicBool = AtomicBool::new(false);
pub(super) static TASKVIEW_HWND: AtomicIsize = AtomicIsize::new(0);
static CURRENT_DESKTOP: AtomicUsize = AtomicUsize::new(0);

// ---------- Pure, host-testable workspace model ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DesktopInfo {
    pub(crate) guid: Option<[u8; 16]>,
    pub(crate) name: String,
    pub(crate) windows: Vec<isize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceModel {
    pub(crate) desktops: Vec<DesktopInfo>,
    pub(crate) current: usize,
    pub(crate) prev: usize,
}

impl Default for WorkspaceModel {
    fn default() -> Self {
        Self {
            desktops: vec![DesktopInfo { guid: None, name: String::new(), windows: Vec::new() }],
            current: 0,
            prev: 0,
        }
    }
}

impl WorkspaceModel {
    pub(crate) fn with_count(count: usize) -> Self {
        let n = count.clamp(1, MAX_DESKTOPS);
        let desktops = (0..n).map(|_| DesktopInfo { guid: None, name: String::new(), windows: Vec::new() }).collect();
        Self { desktops, current: 0, prev: 0 }
    }

    pub(crate) fn ensure_non_empty(&mut self) {
        if self.desktops.is_empty() {
            self.desktops.push(DesktopInfo { guid: None, name: String::new(), windows: Vec::new() });
            self.current = 0;
            self.prev = 0;
        } else {
            self.current = self.current.min(self.desktops.len() - 1);
            self.prev = self.prev.min(self.desktops.len() - 1);
        }
    }

    pub(crate) fn add_desktop(&mut self, custom_name: Option<String>) -> Option<usize> {
        self.ensure_non_empty();
        if self.desktops.len() >= MAX_DESKTOPS {
            return None;
        }
        let idx = self.desktops.len();
        self.desktops.push(DesktopInfo {
            guid: None,
            name: custom_name.unwrap_or_default().trim().to_string(),
            windows: Vec::new(),
        });
        Some(idx)
    }

    /// Removes desktop `idx` when more than one exists, migrating all of its windows into a neighbor.
    /// Returns `(new_current, migrated_windows)`.
    pub(crate) fn close_desktop(&mut self, idx: usize) -> Option<(usize, Vec<isize>)> {
        if self.desktops.len() <= 1 || idx >= self.desktops.len() {
            return None;
        }
        let removed = self.desktops.remove(idx);
        let target = idx.saturating_sub(1).min(self.desktops.len() - 1);
        let mut migrated = Vec::new();
        for w in removed.windows {
            if !self.desktops[target].windows.contains(&w) {
                self.desktops[target].windows.push(w);
                migrated.push(w);
            }
        }
        if self.current == idx {
            self.current = target;
        } else if self.current > idx {
            self.current -= 1;
        }
        if self.prev == idx {
            self.prev = self.current;
        } else if self.prev > idx {
            self.prev -= 1;
        }
        Some((self.current, migrated))
    }

    /// Moves `hwnd` to desktop `target`. Returns `true` if its desktop changed.
    pub(crate) fn move_window(&mut self, hwnd: isize, target: usize) -> bool {
        if target >= self.desktops.len() {
            return false;
        }
        let mut moved = false;
        for (i, d) in self.desktops.iter_mut().enumerate() {
            if i != target {
                if let Some(pos) = d.windows.iter().position(|&w| w == hwnd) {
                    d.windows.remove(pos);
                    moved = true;
                }
            }
        }
        if !self.desktops[target].windows.contains(&hwnd) {
            self.desktops[target].windows.push(hwnd);
            moved = true;
        }
        moved
    }

    /// Removes dead HWNDs (not passing `alive`) and assigns any newly visible window on the active
    /// desktop that is not yet tracked on an inactive desktop to `current`.
    pub(crate) fn sync_native(&mut self, visible_now: &[isize], alive: impl Fn(isize) -> bool) {
        self.ensure_non_empty();
        for d in &mut self.desktops {
            d.windows.retain(|&w| alive(w));
        }
        // Keep windows in Z-order on current desktop while preserving inactive desktops' windows.
        let cur = self.current;
        let inactive: HashSet<isize> = self
            .desktops
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != cur)
            .flat_map(|(_, d)| d.windows.iter().copied())
            .collect();
        let mut ordered = Vec::with_capacity(visible_now.len());
        for &w in visible_now {
            if !inactive.contains(&w) && !ordered.contains(&w) {
                ordered.push(w);
            }
        }
        // Preserve previously tracked current-desktop windows that are still alive (e.g. minimized or momentarily hidden).
        for &w in &self.desktops[cur].windows {
            if !inactive.contains(&w) && !ordered.contains(&w) && alive(w) {
                ordered.push(w);
            }
        }
        self.desktops[cur].windows = ordered;
    }

    #[cfg(test)]
    pub(crate) fn desktop_of(&self, hwnd: isize) -> Option<usize> {
        self.desktops.iter().position(|d| d.windows.contains(&hwnd))
    }

    pub(crate) fn switch_to(&mut self, target: usize) -> Option<(usize, usize)> {
        if target >= self.desktops.len() || target == self.current {
            return None;
        }
        let from = self.current;
        self.prev = from;
        self.current = target;
        Some((from, target))
    }

    pub(crate) fn step(&mut self, delta: isize) -> usize {
        self.ensure_non_empty();
        let n = self.desktops.len() as isize;
        (self.current as isize + delta).rem_euclid(n) as usize
    }

    pub(crate) fn display_name(&self, idx: usize) -> String {
        let raw = self.desktops.get(idx).map(|d| d.name.trim()).unwrap_or("");
        if raw.is_empty() {
            desktop_label(idx)
        } else {
            raw.to_string()
        }
    }
}

pub(crate) fn desktop_label(idx: usize) -> String {
    tf!(
        "Рабочий стол {}",
        "Desktop {}",
        ja: "デスクトップ {}",
        pt: "Área de trabalho {}",
        zh: "桌面 {}",
        es: "Escritorio {}",
        de: "Desktop {}",
        fr: "Bureau {}",
        tr: "Masaüstü {}",
        tw: "桌面 {}",
        ko: "데스크톱 {}",
        uk: "Робочий стіл {}",
        idx + 1
    )
}

// ---------- Pure, host-testable geometry layout ----------

#[derive(Clone)]
struct Layout {
    strip_bg: RECT,
    desktop_rects: Vec<RECT>,
    desktop_close_rects: Vec<Option<RECT>>,
    add_rect: Option<RECT>,
    win_rects: Vec<RECT>,
    win_close_rects: Vec<RECT>,
    hint_rect: RECT,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FocusZone {
    Windows,
    Desktops,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    None,
    Desktop(usize),
    DesktopClose(usize),
    AddDesktop,
    Window(usize),
    WindowClose(usize),
}

fn rect_contains(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn compute_layout(scr_w: i32, scr_h: i32, desktop_count: usize, win_count: usize, s: f32) -> Layout {
    let sc_i = |v: i32| ((v as f32 * s).round() as i32).max(1);
    let pad_x = sc_i(36);
    let top_margin = sc_i(26);
    let strip_pad = sc_i(12);
    let d_gap = sc_i(14);
    let add_w = if desktop_count < MAX_DESKTOPS { sc_i(96) } else { 0 };
    let d_h = sc_i(96);
    let max_strip_w = (scr_w - pad_x * 2).max(sc_i(280));
    let avail_for_cards = (max_strip_w - strip_pad * 2 - if add_w > 0 { add_w + d_gap } else { 0 }).max(sc_i(120));
    let n_d = desktop_count.max(1) as i32;
    let d_w = (((avail_for_cards - d_gap * (n_d - 1)) / n_d).clamp(sc_i(110), sc_i(178))).min(avail_for_cards);
    let strip_inner_w = n_d * d_w + (n_d - 1) * d_gap + if add_w > 0 { d_gap + add_w } else { 0 };
    let strip_w = strip_inner_w + strip_pad * 2;
    let strip_h = d_h + strip_pad * 2;
    let strip_x = (scr_w - strip_w) / 2;
    let strip_bg = RECT { left: strip_x, top: top_margin, right: strip_x + strip_w, bottom: top_margin + strip_h };

    let mut desktop_rects = Vec::with_capacity(desktop_count);
    let mut desktop_close_rects = Vec::with_capacity(desktop_count);
    let mut dx = strip_x + strip_pad;
    let dy = top_margin + strip_pad;
    for _ in 0..desktop_count {
        let r = RECT { left: dx, top: dy, right: dx + d_w, bottom: dy + d_h };
        let cs = sc_i(20);
        let cr = if desktop_count > 1 {
            Some(RECT { left: r.right - cs - sc_i(4), top: r.top + sc_i(4), right: r.right - sc_i(4), bottom: r.top + sc_i(4) + cs })
        } else {
            None
        };
        desktop_rects.push(r);
        desktop_close_rects.push(cr);
        dx += d_w + d_gap;
    }
    let add_rect = (desktop_count < MAX_DESKTOPS).then_some(RECT {
        left: dx,
        top: dy,
        right: dx + add_w,
        bottom: dy + d_h,
    });

    // Bottom keyboard hint pill
    let hint_h = sc_i(32);
    let hint_bottom = scr_h - sc_i(22);
    let hint_w = sc_i(560).min(scr_w - pad_x * 2);
    let hint_rect = RECT {
        left: (scr_w - hint_w) / 2,
        top: hint_bottom - hint_h,
        right: (scr_w + hint_w) / 2,
        bottom: hint_bottom,
    };

    // Main window cards grid
    let grid_top = strip_bg.bottom + sc_i(28);
    let grid_bot = (hint_rect.top - sc_i(22)).max(grid_top + sc_i(120));
    let avail_w = (scr_w - pad_x * 2).max(sc_i(240));
    let avail_h = (grid_bot - grid_top).max(sc_i(120));
    let gap = sc_i(18);
    let (mut win_rects, tw, th) = thumbs::grid(win_count, avail_w, avail_h, sc_i(300), sc_i(206), gap);
    let ox = (scr_w - tw) / 2;
    let oy = grid_top + (avail_h - th) / 2;
    let mut win_close_rects = Vec::with_capacity(win_count);
    for r in &mut win_rects {
        r.left += ox;
        r.right += ox;
        r.top += oy;
        r.bottom += oy;
        win_close_rects.push(thumbs::close_rect(r));
    }

    Layout { strip_bg, desktop_rects, desktop_close_rects, add_rect, win_rects, win_close_rects, hint_rect }
}

fn hit_test(layout: &Layout, x: i32, y: i32) -> Hit {
    for (i, cr) in layout.desktop_close_rects.iter().enumerate() {
        if cr.is_some_and(|c| rect_contains(c, x, y)) {
            return Hit::DesktopClose(i);
        }
    }
    for (i, &r) in layout.desktop_rects.iter().enumerate() {
        if rect_contains(r, x, y) {
            return Hit::Desktop(i);
        }
    }
    if layout.add_rect.is_some_and(|r| rect_contains(r, x, y)) {
        return Hit::AddDesktop;
    }
    for (i, &cr) in layout.win_close_rects.iter().enumerate() {
        if rect_contains(cr, x, y) && rect_contains(layout.win_rects[i], x, y) {
            return Hit::WindowClose(i);
        }
    }
    for (i, &r) in layout.win_rects.iter().enumerate() {
        if rect_contains(r, x, y) {
            return Hit::Window(i);
        }
    }
    Hit::None
}

/// Fast 3-pass separable box blur over premultiplied BGRA (4 bytes per pixel).
fn box_blur_bgra(buf: &mut [u8], w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 || radius == 0 || buf.len() < w * h * 4 {
        return;
    }
    let mut tmp = vec![0u8; w * h * 4];
    let win = (radius * 2 + 1) as u32;
    for _ in 0..3 {
        // Horizontal pass
        for y in 0..h {
            let row = y * w;
            let mut sum = [0u32; 3];
            for k in 0..=radius {
                let x = k.min(w - 1);
                let p = (row + x) * 4;
                sum[0] += buf[p] as u32;
                sum[1] += buf[p + 1] as u32;
                sum[2] += buf[p + 2] as u32;
            }
            for k in 0..radius {
                let p = row * 4;
                sum[0] += buf[p] as u32;
                sum[1] += buf[p + 1] as u32;
                sum[2] += buf[p + 2] as u32;
                let _ = k;
            }
            for x in 0..w {
                let dst = (row + x) * 4;
                tmp[dst] = (sum[0] / win) as u8;
                tmp[dst + 1] = (sum[1] / win) as u8;
                tmp[dst + 2] = (sum[2] / win) as u8;
                tmp[dst + 3] = 255;
                let x_rem = x.saturating_sub(radius);
                let x_add = (x + radius + 1).min(w - 1);
                let pr = (row + x_rem) * 4;
                let pa = (row + x_add) * 4;
                sum[0] = sum[0] + buf[pa] as u32 - buf[pr] as u32;
                sum[1] = sum[1] + buf[pa + 1] as u32 - buf[pr + 1] as u32;
                sum[2] = sum[2] + buf[pa + 2] as u32 - buf[pr + 2] as u32;
            }
        }
        // Vertical pass
        for x in 0..w {
            let mut sum = [0u32; 3];
            for k in 0..=radius {
                let y = k.min(h - 1);
                let p = (y * w + x) * 4;
                sum[0] += tmp[p] as u32;
                sum[1] += tmp[p + 1] as u32;
                sum[2] += tmp[p + 2] as u32;
            }
            for _ in 0..radius {
                let p = x * 4;
                sum[0] += tmp[p] as u32;
                sum[1] += tmp[p + 1] as u32;
                sum[2] += tmp[p + 2] as u32;
            }
            for y in 0..h {
                let dst = (y * w + x) * 4;
                buf[dst] = (sum[0] / win) as u8;
                buf[dst + 1] = (sum[1] / win) as u8;
                buf[dst + 2] = (sum[2] / win) as u8;
                buf[dst + 3] = 255;
                let y_rem = y.saturating_sub(radius);
                let y_add = (y + radius + 1).min(h - 1);
                let pr = (y_rem * w + x) * 4;
                let pa = (y_add * w + x) * 4;
                sum[0] = sum[0] + tmp[pa] as u32 - tmp[pr] as u32;
                sum[1] = sum[1] + tmp[pa + 1] as u32 - tmp[pr + 1] as u32;
                sum[2] = sum[2] + tmp[pa + 2] as u32 - tmp[pr + 2] as u32;
            }
        }
    }
}

// ---------- Cached image snapshots (for backdrop & inactive desktops) ----------

struct BgraImg {
    w: i32,
    h: i32,
    px: Vec<u8>,
}

struct LiveThumb {
    id: isize,
}

#[derive(Clone)]
struct ContextMenu {
    rect: RECT,
    items: Vec<(String, MenuAction)>,
    hover: Option<usize>,
}

#[derive(Clone, Copy)]
enum MenuAction {
    SwitchDesktop(usize),
    MoveWinToDesktop(isize, usize),
    CloseWin(isize),
    NewDesktop,
    CloseDesktop(usize),
}

#[derive(Default)]
struct DragState {
    hwnd: isize,
    start_x: i32,
    start_y: i32,
    cur_x: i32,
    cur_y: i32,
    active: bool,
    target_desktop: Option<usize>,
}

struct TvState {
    model: WorkspaceModel,
    initialized: bool,
    explorer_mode: bool,
    mon: RECT,
    layout: Option<Layout>,
    backdrop: Option<BgraImg>,
    snapshots: HashMap<isize, BgraImg>,
    hidden_pids: HashMap<isize, u32>,
    icons: HashMap<isize, HICON>,
    thumbs: Vec<(usize, LiveThumb)>, // (win index in active desktop, thumbnail)
    sel_zone: FocusZone,
    sel_win: usize,
    sel_desk: usize,
    hover: Option<Hit>,
    drag: Option<DragState>,
    menu: Option<ContextMenu>,
    spring: rustdows_common::spring::Spring,
    anim_last_us: u64,
    closing: bool,
    origin_fg: isize,
    opened_us: u64,
    preview_mode: bool,
}

thread_local! {
    static TV: RefCell<TvState> = RefCell::new(TvState {
        model: WorkspaceModel::default(),
        initialized: false,
        explorer_mode: false,
        mon: RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
        layout: None,
        backdrop: None,
        snapshots: HashMap::new(),
        hidden_pids: HashMap::new(),
        icons: HashMap::new(),
        thumbs: Vec::new(),
        sel_zone: FocusZone::Windows,
        sel_win: 0,
        sel_desk: 0,
        hover: None,
        drag: None,
        menu: None,
        spring: rustdows_common::spring::Spring::new(0.0),
        anim_last_us: 0,
        closing: false,
        origin_fg: 0,
        opened_us: 0,
        preview_mode: false,
    });
}

// ---------- Persistence of hidden HWNDs so no window is ever lost ----------

fn hidden_state_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    let dir = PathBuf::from(base).join("Rustdows");
    let _ = fs::create_dir_all(&dir);
    Some(dir.join("hidden-workspaces.txt"))
}

fn save_hidden_state(map: &HashMap<isize, u32>) {
    let Some(path) = hidden_state_path() else { return };
    if map.is_empty() {
        let _ = fs::remove_file(&path);
        return;
    }
    let mut out = String::with_capacity(map.len() * 24);
    for (&h, &pid) in map {
        out.push_str(&format!("{h} {pid}\n"));
    }
    let _ = fs::write(&path, out);
}

/// Restores any windows that were hidden by an earlier `topbar` instance that exited abruptly.
pub(crate) unsafe fn recover_hidden_on_startup() {
    let Some(path) = hidden_state_path() else { return };
    let Ok(text) = fs::read_to_string(&path) else { return };
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hs), Some(ps)) = (parts.next(), parts.next()) else { continue };
        let (Ok(hv), Ok(saved_pid)) = (hs.parse::<isize>(), ps.parse::<u32>()) else { continue };
        let w = hv as HWND;
        if IsWindow(w) == 0 { continue; }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        if pid == saved_pid && saved_pid != 0 {
            ShowWindowAsync(w, SW_SHOWNOACTIVATE);
        }
    }
    let _ = fs::remove_file(&path);
}

/// Restores every window hidden by native Rust workspaces (called from `WM_DESTROY`).
pub(crate) unsafe fn restore_all_hidden() {
    let hidden: HashMap<isize, u32> = TV.with_borrow_mut(|st| std::mem::take(&mut st.hidden_pids));
    for (hv, saved_pid) in hidden {
        let w = hv as HWND;
        if IsWindow(w) == 0 { continue; }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        if pid == saved_pid && saved_pid != 0 {
            ShowWindowAsync(w, SW_SHOWNOACTIVATE);
        }
    }
    save_hidden_state(&HashMap::new());
}

// ---------- Explorer registry & COM IVirtualDesktopManager helpers ----------

fn read_registry_desktops() -> Option<(Vec<([u8; 16], String)>, usize)> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops");
    let get_bin = |name: &str| -> Option<Vec<u8>> {
        let n = wide(name);
        let mut buf = vec![0u8; 1024];
        let mut len = buf.len() as u32;
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), n.as_ptr(), RRF_RT_REG_BINARY, null_mut(), buf.as_mut_ptr().cast(), &mut len) };
        (r == 0).then(|| { buf.truncate(len as usize); buf })
    };
    let ids_raw = get_bin("VirtualDesktopIDs")?;
    let cur_raw = get_bin("CurrentVirtualDesktop")?;
    let chunks: Vec<[u8; 16]> = ids_raw.as_chunks::<16>().0.to_vec();
    if chunks.is_empty() {
        return None;
    }
    let cur = chunks.iter().position(|c| c.as_slice() == cur_raw.as_slice()).unwrap_or(0);
    let list = chunks
        .into_iter()
        .map(|g| {
            let sub = format!(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops\Desktops\{{{}}}",
                guid_to_string(&g)
            );
            let sub_w = wide(&sub);
            let n_w = wide("Name");
            let mut buf = [0u16; 128];
            let mut len = (buf.len() * 2) as u32;
            let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, sub_w.as_ptr(), n_w.as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr().cast(), &mut len) };
            let name = if r == 0 && len >= 2 {
                let chars = (len as usize / 2).saturating_sub(1);
                String::from_utf16_lossy(&buf[..chars]).trim().to_string()
            } else {
                String::new()
            };
            (g, name)
        })
        .collect();
    Some((list, cur))
}

fn guid_to_string(b: &[u8; 16]) -> String {
    let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let d2 = u16::from_le_bytes([b[4], b[5]]);
    let d3 = u16::from_le_bytes([b[6], b[7]]);
    format!(
        "{d1:08X}-{d2:04X}-{d3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn guid_to_bytes(g: &GUID) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&g.data1.to_le_bytes());
    b[4..6].copy_from_slice(&g.data2.to_le_bytes());
    b[6..8].copy_from_slice(&g.data3.to_le_bytes());
    b[8..16].copy_from_slice(&g.data4);
    b
}

fn bytes_to_guid(b: &[u8; 16]) -> GUID {
    GUID::from_values(
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    )
}

unsafe fn vdm_instance() -> Option<IVirtualDesktopManager> {
    CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok()
}

// ---------- Window enumeration & icon/snapshot helpers ----------

unsafe extern "system" fn collect_for_taskview(h: HWND, lp: LPARAM) -> i32 {
    let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
    let mut cloaked = 0u32;
    DwmGetWindowAttribute(h, 14, &mut cloaked as *mut _ as *mut _, 4);
    let mut cls = [0u16; 48];
    let n = GetClassNameW(h, cls.as_mut_ptr(), 48).max(0) as usize;
    let class = String::from_utf16_lossy(&cls[..n]);
    let ours = matches!(
        class.as_str(),
        "topbar" | "topbar_taskview" | "topbar_alttab" | "topbar_preview" | "topbar_trayfly" | "topbar_tip" | "Shell_TrayWnd" | "Progman" | "WorkerW"
    );
    let skipped = SKIP.with_borrow(|s| s.contains(&h));
    // In Explorer mode, windows on other virtual desktops report DWM_CLOAKED_SHELL (2).
    let cloak_ok = cloaked == 0 || (EXPLORER_UP.load(Relaxed) && cloaked == DWM_CLOAKED_SHELL);
    if IsWindowVisible(h) != 0
        && rustdows_common::window_list::owner_allows(!GetWindow(h, GW_OWNER).is_null(), ex)
        && cloak_ok
        && !ours
        && rustdows_common::window_list::listed(GetWindowTextLengthW(h) > 0, ex, GetWindowLongW(h, GWL_STYLE) as u32)
        && app_style(ex)
        && !skipped
    {
        (*(lp as *mut Vec<HWND>)).push(h);
    }
    1
}

unsafe fn alive_for_workspace(hv: isize) -> bool {
    let w = hv as HWND;
    if IsWindow(w) == 0 {
        return false;
    }
    let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
    app_style(ex) && GetWindow(w, GW_OWNER).is_null()
}

unsafe fn load_icon_copy(w: HWND) -> HICON {
    let mut pid = 0u32;
    GetWindowThreadProcessId(w, &mut pid);
    let bar = META.with_borrow(|m| m.get(&(w as usize)).filter(|e| e.0 == pid).map_or(null_mut(), |e| e.4));
    let ic = if bar.is_null() { icon_of(w) } else { bar };
    if ic.is_null() { null_mut() } else { CopyIcon(ic) }
}

unsafe fn capture_backdrop(mon: RECT) -> Option<BgraImg> {
    let (sw, sh) = ((mon.right - mon.left).max(1), (mon.bottom - mon.top).max(1));
    // Downsample to ~1/4 resolution for super fast 3-pass blur (~2-4 ms at 1080p/4K).
    let dw = (sw / 4).clamp(160, 640);
    let dh = (sh / 4).clamp(90, 360);
    let scr_dc = GetDC(null_mut());
    if scr_dc.is_null() {
        return None;
    }
    let mem_dc = CreateCompatibleDC(scr_dc);
    let mut bits = null_mut();
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: dw,
            biHeight: -dh,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let bmp = CreateDIBSection(scr_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let mut out = None;
    if !mem_dc.is_null() && !bmp.is_null() && !bits.is_null() {
        let old = SelectObject(mem_dc, bmp);
        SetStretchBltMode(mem_dc, HALFTONE);
        StretchBlt(mem_dc, 0, 0, dw, dh, scr_dc, mon.left, mon.top, sw, sh, SRCCOPY);
        GdiFlush();
        let len = dw as usize * dh as usize * 4;
        let mut px = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        box_blur_bgra(&mut px, dw as usize, dh as usize, if mac_dock() { 7 } else { 6 });
        // Blend theme-matched frosted scrim directly into the cached backdrop so per-frame paint is one StretchBlt.
        let light = style().light();
        let (tr, tg, tb, alpha) = if mac_dock() {
            if light { (236u32, 240u32, 248u32, 118u32) } else { (12u32, 16u32, 24u32, 150u32) }
        } else if style().fluent_acrylic() {
            if light { (240, 242, 246, 134) } else { (16, 18, 24, 156) }
        } else {
            if light { (235, 237, 240, 148) } else { (18, 20, 24, 174) }
        };
        let inv = 255 - alpha;
        for chunk in px.as_chunks_mut::<4>().0 {
            chunk[0] = ((chunk[0] as u32 * inv + tb * alpha + 127) / 255) as u8;
            chunk[1] = ((chunk[1] as u32 * inv + tg * alpha + 127) / 255) as u8;
            chunk[2] = ((chunk[2] as u32 * inv + tr * alpha + 127) / 255) as u8;
            chunk[3] = 255;
        }
        SelectObject(mem_dc, old);
        out = Some(BgraImg { w: dw, h: dh, px });
    }
    if !bmp.is_null() { DeleteObject(bmp); }
    if !mem_dc.is_null() { DeleteDC(mem_dc); }
    ReleaseDC(null_mut(), scr_dc);
    out
}

unsafe fn capture_window_snapshot(w: HWND, max_w: i32, max_h: i32) -> Option<BgraImg> {
    if IsWindow(w) == 0 || IsIconic(w) != 0 {
        return None;
    }
    let mut r: RECT = zeroed();
    if GetWindowRect(w, &mut r) == 0 {
        return None;
    }
    let (ww, wh) = (r.right - r.left, r.bottom - r.top);
    if ww < 16 || wh < 16 {
        return None;
    }
    let scale = (max_w as f32 / ww as f32).min(max_h as f32 / wh as f32).min(1.0);
    let dw = ((ww as f32 * scale).round() as i32).clamp(32, max_w);
    let dh = ((wh as f32 * scale).round() as i32).clamp(24, max_h);
    let scr_dc = GetDC(null_mut());
    if scr_dc.is_null() {
        return None;
    }
    let src_dc = CreateCompatibleDC(scr_dc);
    let src_bmp = CreateCompatibleBitmap(scr_dc, ww, wh);
    let dst_dc = CreateCompatibleDC(scr_dc);
    let mut bits = null_mut();
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: dw,
            biHeight: -dh,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let dst_bmp = CreateDIBSection(scr_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let mut out = None;
    if !src_dc.is_null() && !src_bmp.is_null() && !dst_dc.is_null() && !dst_bmp.is_null() && !bits.is_null() {
        let old_src = SelectObject(src_dc, src_bmp);
        let ok = PrintWindow(w, src_dc, PW_RENDERFULLCONTENT) != 0;
        if !ok {
            BitBlt(src_dc, 0, 0, ww, wh, scr_dc, r.left, r.top, SRCCOPY);
        }
        let old_dst = SelectObject(dst_dc, dst_bmp);
        SetStretchBltMode(dst_dc, HALFTONE);
        StretchBlt(dst_dc, 0, 0, dw, dh, src_dc, 0, 0, ww, wh, SRCCOPY);
        GdiFlush();
        let len = dw as usize * dh as usize * 4;
        let mut px = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        // Ensure solid alpha so GDI+ bicubic draw renders cleanly.
        for a in px.iter_mut().skip(3).step_by(4) { *a = 255; }
        SelectObject(dst_dc, old_dst);
        SelectObject(src_dc, old_src);
        out = Some(BgraImg { w: dw, h: dh, px });
    }
    if !dst_bmp.is_null() { DeleteObject(dst_bmp); }
    if !dst_dc.is_null() { DeleteDC(dst_dc); }
    if !src_bmp.is_null() { DeleteObject(src_bmp); }
    if !src_dc.is_null() { DeleteDC(src_dc); }
    ReleaseDC(null_mut(), scr_dc);
    out
}

unsafe fn draw_bgra_fit(dc: HDC, img: &BgraImg, dst: RECT) {
    let (aw, ah) = (dst.right - dst.left, dst.bottom - dst.top);
    if aw <= 0 || ah <= 0 || img.w <= 0 || img.h <= 0 {
        return;
    }
    let k = (aw as f32 / img.w as f32).min(ah as f32 / img.h as f32).min(1.5);
    let dw = ((img.w as f32 * k).round() as i32).max(1);
    let dh = ((img.h as f32 * k).round() as i32).max(1);
    let dx = dst.left + (aw - dw) / 2;
    let dy = dst.top + (ah - dh) / 2;
    let mut gp_bmp: *mut GpBitmap = null_mut();
    let stride = img.w * 4;
    if GdipCreateBitmapFromScan0(img.w, img.h, stride, PIXEL_FORMAT_32BPP_ARGB, img.px.as_ptr(), &mut gp_bmp) == 0 && !gp_bmp.is_null() {
        let mut g: *mut GpGraphics = null_mut();
        if GdipCreateFromHDC(dc, &mut g) == 0 && !g.is_null() {
            GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
            let _ = GdipDrawImageRectI(g, gp_bmp as *mut _, dx, dy, dw, dh);
            GdipDeleteGraphics(g);
        }
        GdipDisposeImage(gp_bmp as *mut _);
    }
}

unsafe fn draw_bgra_cover(dc: HDC, img: &BgraImg, dst: RECT) {
    let (aw, ah) = (dst.right - dst.left, dst.bottom - dst.top);
    if aw <= 0 || ah <= 0 || img.w <= 0 || img.h <= 0 {
        return;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: img.w,
            biHeight: -img.h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    SetStretchBltMode(dc, HALFTONE);
    StretchDIBits(dc, dst.left, dst.top, aw, ah, 0, 0, img.w, img.h, img.px.as_ptr().cast(), &bmi, DIB_RGB_COLORS, SRCCOPY);
}

// ---------- State initialization & syncing ----------

unsafe fn ensure_initialized() {
    let need = TV.with_borrow(|st| !st.initialized);
    if !need {
        return;
    }
    let initial_count = read_registry_desktops().map_or(2, |(list, _)| list.len().clamp(2, 4));
    TV.with_borrow_mut(|st| {
        st.model = WorkspaceModel::with_count(initial_count);
        st.initialized = true;
    });
}

unsafe fn sync_state() {
    ensure_initialized();
    let explorer = EXPLORER_UP.load(Relaxed);
    let mut visible: Vec<HWND> = Vec::new();
    EnumWindows(Some(collect_for_taskview), &mut visible as *mut _ as LPARAM);

    TV.with_borrow_mut(|st| {
        st.explorer_mode = explorer;
        if explorer {
            if let Some((list, cur)) = read_registry_desktops() {
                st.model.desktops = list
                    .into_iter()
                    .map(|(g, name)| DesktopInfo { guid: Some(g), name, windows: Vec::new() })
                    .collect();
                st.model.current = cur.min(st.model.desktops.len().saturating_sub(1));
                let vdm = vdm_instance();
                for &w in &visible {
                    let assigned = vdm
                        .as_ref()
                        .and_then(|m| m.GetWindowDesktopId(windows::Win32::Foundation::HWND(w)).ok())
                        .map(|g| guid_to_bytes(&g))
                        .and_then(|gb| st.model.desktops.iter().position(|d| d.guid == Some(gb)))
                        .unwrap_or(st.model.current);
                    st.model.desktops[assigned].windows.push(w as isize);
                }
            } else {
                let ids: Vec<isize> = visible.iter().map(|&w| w as isize).collect();
                st.model.sync_native(&ids, |h| alive_for_workspace(h));
            }
        } else {
            let ids: Vec<isize> = visible.iter().map(|&w| w as isize).collect();
            st.model.sync_native(&ids, |h| alive_for_workspace(h));
        }
        // Snapshot alive icons, drop dead icons & snapshots.
        let all_alive: HashSet<isize> = st.model.desktops.iter().flat_map(|d| d.windows.iter().copied()).collect();
        st.icons.retain(|h, &mut ic| {
            if all_alive.contains(h) {
                true
            } else {
                if !ic.is_null() { DestroyIcon(ic); }
                false
            }
        });
        st.snapshots.retain(|h, _| all_alive.contains(h));
        for &h in &all_alive {
            st.icons.entry(h).or_insert_with(|| load_icon_copy(h as HWND));
        }
        st.sel_desk = st.model.current;
        CURRENT_DESKTOP.store(st.model.current, Relaxed);
        let wc = st.model.desktops[st.model.current].windows.len();
        st.sel_win = if wc == 0 { 0 } else { st.sel_win.min(wc - 1) };
    });
}

// ---------- Native & Explorer desktop operations ----------

pub(crate) fn current_index() -> usize {
    CURRENT_DESKTOP.load(Relaxed)
}

pub(crate) unsafe fn desktop_summary() -> (usize, usize, Vec<String>) {
    ensure_initialized();
    if EXPLORER_UP.load(Relaxed) {
        if let Some((list, cur)) = read_registry_desktops() {
            let names: Vec<String> = list
                .iter()
                .enumerate()
                .map(|(i, (_, n))| if n.is_empty() { desktop_label(i) } else { n.clone() })
                .collect();
            return (cur, names.len(), names);
        }
    }
    TV.with_borrow(|st| {
        let names = (0..st.model.desktops.len()).map(|i| st.model.display_name(i)).collect();
        (st.model.current, st.model.desktops.len(), names)
    })
}

pub(crate) unsafe fn switch_desktop(target: usize, with_win: bool) {
    if EXPLORER_UP.load(Relaxed) {
        let Some((list, cur)) = read_registry_desktops() else { return };
        if target == cur || target >= list.len() { return; }
        crate::run::PREV_DESKTOP.store(cur, Relaxed);
        let key = if target > cur { VK_RIGHT } else { VK_LEFT };
        let tap = |vk: u16, up: bool| key_input(vk, if up { KEYEVENTF_KEYUP } else { 0 }, 0);
        for _ in 0..cur.abs_diff(target) {
            if with_win {
                let seq = [tap(VK_LWIN, false), tap(VK_CONTROL, false), tap(key, false), tap(key, true), tap(VK_CONTROL, true), tap(0xE8, false), tap(0xE8, true), tap(VK_LWIN, true)];
                SendInput(seq.len() as u32, seq.as_ptr(), size_of::<INPUT>() as i32);
            } else {
                let seq = [tap(VK_CONTROL, false), tap(key, false), tap(key, true), tap(VK_CONTROL, true)];
                SendInput(seq.len() as u32, seq.as_ptr(), size_of::<INPUT>() as i32);
            }
        }
        return;
    }
    ensure_initialized();
    let (to_hide, to_show) = TV.with_borrow_mut(|st| {
        // Refresh current desktop list so newly opened windows are captured before switching.
        let mut visible: Vec<HWND> = Vec::new();
        EnumWindows(Some(collect_for_taskview), &mut visible as *mut _ as LPARAM);
        let ids: Vec<isize> = visible.iter().map(|&w| w as isize).collect();
        st.model.sync_native(&ids, |h| alive_for_workspace(h));
        let Some((from, to)) = st.model.switch_to(target) else { return (Vec::new(), Vec::new()); };
        crate::run::PREV_DESKTOP.store(from, Relaxed);
        CURRENT_DESKTOP.store(to, Relaxed);
        (st.model.desktops[from].windows.clone(), st.model.desktops[to].windows.clone())
    });
    if to_hide.is_empty() && to_show.is_empty() {
        return;
    }
    // Capture crisp snapshots of outgoing windows before hiding them so Task View still previews them.
    for &hv in &to_hide {
        let w = hv as HWND;
        if let Some(img) = capture_window_snapshot(w, 360, 224) {
            TV.with_borrow_mut(|st| { st.snapshots.insert(hv, img); });
        }
    }
    TV.with_borrow_mut(|st| {
        for &hv in &to_hide {
            let w = hv as HWND;
            if IsWindow(w) != 0 {
                let mut pid = 0u32;
                GetWindowThreadProcessId(w, &mut pid);
                if pid != 0 {
                    st.hidden_pids.insert(hv, pid);
                }
                ShowWindowAsync(w, SW_HIDE);
            }
        }
        for &hv in &to_show {
            st.hidden_pids.remove(&hv);
            let w = hv as HWND;
            if IsWindow(w) != 0 {
                ShowWindowAsync(w, SW_SHOWNOACTIVATE);
            }
        }
        save_hidden_state(&st.hidden_pids);
    });
    if let Some(&front) = to_show.first() {
        if !is_open() {
            let w = front as HWND;
            if IsWindow(w) != 0 && IsIconic(w) == 0 {
                SetForegroundWindow(w);
            }
        }
    }
    refresh_windows();
    let bar = BAR.load(Relaxed) as HWND;
    if !bar.is_null() {
        repaint_if_changed(bar, false);
    }
}

pub(crate) unsafe fn step_desktop(by: isize) {
    if EXPLORER_UP.load(Relaxed) {
        for _ in 0..by.unsigned_abs() {
            keys(&[VK_CONTROL, VK_LWIN, if by > 0 { VK_RIGHT } else { VK_LEFT }]);
        }
        return;
    }
    ensure_initialized();
    let target = TV.with_borrow_mut(|st| st.model.step(by));
    switch_desktop(target, false);
    if is_open() {
        relayout_and_repaint();
    }
}

pub(crate) unsafe fn add_desktop(switch_after: bool) {
    if EXPLORER_UP.load(Relaxed) {
        keys(&[VK_CONTROL, VK_LWIN, b'D' as u16]);
        return;
    }
    ensure_initialized();
    let created = TV.with_borrow_mut(|st| st.model.add_desktop(None));
    if let Some(idx) = created {
        if switch_after {
            switch_desktop(idx, false);
        }
        if is_open() {
            sync_state();
            relayout_and_repaint();
        }
    }
}

pub(crate) unsafe fn close_desktop(idx: usize) {
    if EXPLORER_UP.load(Relaxed) {
        let Some((list, cur)) = read_registry_desktops() else { return };
        if list.len() <= 1 || idx >= list.len() { return; }
        if idx != cur {
            switch_desktop(idx, false);
        }
        keys(&[VK_CONTROL, VK_LWIN, VK_F4]);
        return;
    }
    ensure_initialized();
    let res = TV.with_borrow_mut(|st| {
        let was_cur = st.model.current == idx;
        let (new_cur, migrated) = st.model.close_desktop(idx)?;
        CURRENT_DESKTOP.store(new_cur, Relaxed);
        Some((was_cur, new_cur, migrated))
    });
    if let Some((was_cur, _new_cur, migrated)) = res {
        if was_cur {
            TV.with_borrow_mut(|st| {
                for hv in migrated {
                    st.hidden_pids.remove(&hv);
                    let w = hv as HWND;
                    if IsWindow(w) != 0 {
                        ShowWindowAsync(w, SW_SHOWNOACTIVATE);
                    }
                }
                save_hidden_state(&st.hidden_pids);
            });
            refresh_windows();
        }
        if is_open() {
            relayout_and_repaint();
        }
    }
}

unsafe fn move_window_to_desktop(hv: isize, target: usize) {
    if EXPLORER_UP.load(Relaxed) {
        let Some((list, _)) = read_registry_desktops() else { return };
        let Some((guid, _)) = list.get(target) else { return };
        if let Some(vdm) = vdm_instance() {
            let g = bytes_to_guid(guid);
            let _ = vdm.MoveWindowToDesktop(windows::Win32::Foundation::HWND(hv as HWND), &g);
        }
        sync_state();
        relayout_and_repaint();
        return;
    }
    let cur = TV.with_borrow(|st| st.model.current);
    if target == cur {
        return;
    }
    let w = hv as HWND;
    if let Some(img) = capture_window_snapshot(w, 360, 224) {
        TV.with_borrow_mut(|st| { st.snapshots.insert(hv, img); });
    }
    let moved = TV.with_borrow_mut(|st| st.model.move_window(hv, target));
    if moved {
        TV.with_borrow_mut(|st| {
            if IsWindow(w) != 0 {
                let mut pid = 0u32;
                GetWindowThreadProcessId(w, &mut pid);
                if pid != 0 {
                    st.hidden_pids.insert(hv, pid);
                }
                ShowWindowAsync(w, SW_HIDE);
            }
            save_hidden_state(&st.hidden_pids);
        });
        refresh_windows();
        relayout_and_repaint();
    }
}

pub(crate) fn post_cmd(wp: usize, lp: isize) {
    let hw = TASKVIEW_HWND.load(Relaxed) as HWND;
    if !hw.is_null() {
        unsafe { PostMessageW(hw, TASKVIEW_WIN_CMD, wp, lp) };
    }
}

// ---------- Overlay lifecycle ----------

pub(super) fn is_open() -> bool {
    TASKVIEW_OPEN.load(Relaxed)
}

pub(super) unsafe fn hwnd() -> HWND {
    TASKVIEW_HWND.load(Relaxed) as HWND
}

pub(super) unsafe fn create_window(hi: HINSTANCE) {
    let cls = wide("topbar_taskview");
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(tv_proc),
        hInstance: hi,
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        lpszClassName: cls.as_ptr(),
        ..zeroed()
    });
    let w = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        cls.as_ptr(),
        wide("Rustdows Task View").as_ptr(),
        WS_POPUP,
        0,
        0,
        1,
        1,
        null_mut(),
        null_mut(),
        hi,
        null(),
    );
    TASKVIEW_HWND.store(w as isize, Relaxed);
}

pub(super) unsafe fn toggle() {
    if is_open() {
        close(true, None);
    } else {
        open(false);
    }
}

pub(super) unsafe fn open_preview() {
    open(true);
}

unsafe fn open(preview: bool) {
    let hw = hwnd();
    if hw.is_null() {
        return;
    }
    // Dismiss other overlays so Task View owns the stage cleanly.
    fly::close_now();
    if IsWindowVisible(SWWND.get()) != 0 {
        SWITCHING.store(false, Relaxed);
        alt_done(true);
    }
    let [ml, mt, mr, mb] = barmon::rect();
    let mut mon = RECT { left: ml, top: mt, right: mr, bottom: mb };
    let mut p: POINT = zeroed();
    if GetCursorPos(&mut p) != 0 {
        let m = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        if !m.is_null() {
            let mut mi: MONITORINFO = zeroed();
            mi.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(m, &mut mi) != 0 {
                mon = mi.rcMonitor;
            }
        }
    }
    let origin = GetForegroundWindow() as isize;
    let backdrop = capture_backdrop(mon);
    sync_state();
    TV.with_borrow_mut(|st| {
        st.mon = mon;
        st.backdrop = backdrop;
        st.origin_fg = origin;
        st.opened_us = vsync::now_us();
        st.closing = false;
        st.hover = None;
        st.drag = None;
        st.menu = None;
        st.sel_zone = FocusZone::Windows;
        st.preview_mode = preview;
        st.spring = rustdows_common::spring::Spring::new(if preview { 1.0 } else { 0.0 });
        st.spring.set_target(1.0);
        st.anim_last_us = vsync::now_us();
    });
    TASKVIEW_OPEN.store(true, Relaxed);
    let (mw, mh) = (mon.right - mon.left, mon.bottom - mon.top);
    SetWindowPos(hw, HWND_TOPMOST, mon.left, mon.top, mw, mh, SWP_SHOWWINDOW);
    force_fg(hw);
    SetFocus(hw);
    relayout_and_repaint();
    SetTimer(hw, TASKVIEW_POLL_TIMER, 150, None);
    if !preview && rustdows_common::motion::enabled() {
        vsync::request(BAR.load(Relaxed) as HWND, vsync::Slot::TaskView);
    }
    let bar = BAR.load(Relaxed) as HWND;
    if !bar.is_null() {
        InvalidateRect(bar, null(), 0);
    }
}

unsafe fn close(cancel: bool, activate_win: Option<HWND>) {
    let hw = hwnd();
    if hw.is_null() || !is_open() {
        return;
    }
    TASKVIEW_OPEN.store(false, Relaxed);
    KillTimer(hw, TASKVIEW_POLL_TIMER);
    vsync::cancel(vsync::Slot::TaskView);
    unregister_thumbs(hw);
    let target = activate_win.or_else(|| {
        if cancel {
            let orig = TV.with_borrow(|st| st.origin_fg) as HWND;
            (IsWindow(orig) != 0 && IsWindowVisible(orig) != 0).then_some(orig)
        } else {
            None
        }
    });
    // Hand off focus before hiding so Windows never bounces focus to an arbitrary window.
    if let Some(w) = target {
        if IsIconic(w) != 0 {
            restore_card(w);
        }
        SetForegroundWindow(w);
    }
    ShowWindow(hw, SW_HIDE);
    TV.with_borrow_mut(|st| {
        st.backdrop = None;
        st.drag = None;
        st.menu = None;
        st.hover = None;
        st.closing = false;
    });
    let bar = BAR.load(Relaxed) as HWND;
    if !bar.is_null() {
        InvalidateRect(bar, null(), 0);
    }
}

unsafe fn unregister_thumbs(hw: HWND) {
    TV.with_borrow_mut(|st| {
        for (_, th) in st.thumbs.drain(..) {
            DwmUnregisterThumbnail(th.id);
        }
    });
    let _ = hw;
}

fn preview_rect(card: RECT) -> RECT {
    let t = sc(28);
    let pad = sc(8);
    RECT { left: card.left + pad, top: card.top + t, right: card.right - pad, bottom: card.bottom - pad }
}

unsafe fn relayout_and_repaint() {
    let hw = hwnd();
    if hw.is_null() || !is_open() {
        return;
    }
    unregister_thumbs(hw);
    let (mon, d_count, wins, explorer) = TV.with_borrow(|st| {
        (
            st.mon,
            st.model.desktops.len(),
            st.model.desktops[st.model.current].windows.clone(),
            st.explorer_mode,
        )
    });
    let (mw, mh) = (mon.right - mon.left, mon.bottom - mon.top);
    let layout = compute_layout(mw, mh, d_count, wins.len(), sc(100) as f32 / 100.0);
    let mut new_thumbs = Vec::new();
    for (i, &hv) in wins.iter().enumerate() {
        let w = hv as HWND;
        if IsWindow(w) == 0 || IsWindowVisible(w) == 0 {
            continue;
        }
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(w, 14, &mut cloaked as *mut _ as *mut _, 4);
        if explorer && cloaked != 0 {
            continue;
        }
        let mut affinity = WDA_NONE;
        if GetWindowDisplayAffinity(w, &mut affinity) != 0 && affinity != WDA_NONE {
            continue;
        }
        let mut id = 0isize;
        if DwmRegisterThumbnail(hw, w, &mut id) == 0 {
            let mut src = SIZE { cx: 0, cy: 0 };
            let area = preview_rect(layout.win_rects[i]);
            let (aw, ah) = (area.right - area.left, area.bottom - area.top);
            if DwmQueryThumbnailSourceSize(id, &mut src) >= 0 && src.cx > 0 && src.cy > 0 && aw > 0 && ah > 0 {
                let k = (aw as f32 / src.cx as f32).min(ah as f32 / src.cy as f32).min(1.0);
                let dw = ((src.cx as f32 * k).round() as i32).max(1);
                let dh = ((src.cy as f32 * k).round() as i32).max(1);
                let dst = RECT {
                    left: area.left + (aw - dw) / 2,
                    top: area.top + (ah - dh) / 2,
                    right: area.left + (aw + dw) / 2,
                    bottom: area.top + (ah + dh) / 2,
                };
                let props = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY,
                    rcDestination: dst,
                    rcSource: zeroed(),
                    opacity: 255,
                    fVisible: 1,
                    fSourceClientAreaOnly: 0,
                };
                if DwmUpdateThumbnailProperties(id, &props) >= 0 {
                    new_thumbs.push((i, LiveThumb { id }));
                } else {
                    DwmUnregisterThumbnail(id);
                }
            } else {
                DwmUnregisterThumbnail(id);
            }
        }
    }
    TV.with_borrow_mut(|st| {
        st.layout = Some(layout);
        st.thumbs = new_thumbs;
    });
    InvalidateRect(hw, null(), 0);
}

pub(super) unsafe fn on_vsync() {
    let hw = hwnd();
    if hw.is_null() || !is_open() {
        vsync::cancel(vsync::Slot::TaskView);
        return;
    }
    let now = vsync::now_us();
    let moving = TV.with_borrow_mut(|st| {
        let dt = now.saturating_sub(st.anim_last_us).min(50_000) as f32 / 1_000_000.0;
        st.anim_last_us = now;
        st.spring.step(dt, rustdows_common::spring::SpringParams::SNAPPY)
    });
    InvalidateRect(hw, null(), 0);
    if !moving {
        vsync::cancel(vsync::Slot::TaskView);
    }
}

// ---------- Painting (Oxid Liquid Glass / Fluent+ / Win10) ----------

unsafe fn paint(hw: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(hw, &mut ps);
    let mut r: RECT = zeroed();
    GetClientRect(hw, &mut r);
    let (w, h) = (r.right, r.bottom);
    if w <= 0 || h <= 0 {
        EndPaint(hw, &ps);
        return;
    }
    let mem = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, w, h);
    let old = SelectObject(mem, bmp);

    let oxid = mac_dock();
    let light = style().light();
    let rad_strip = if style().square() { 0 } else if oxid { sc(22) } else { sc(14) };
    let rad_dcard = if style().square() { 0 } else if oxid { sc(14) } else { sc(8) };
    let rad_wcard = if style().square() { 0 } else if oxid { sc(16) } else { sc(10) };
    let rad_hint = if style().square() { 0 } else { sc(16) };

    let ink = pal().text;
    let dim = pal().dim;
    let accent = pal().accent;
    let glass_bg = if light { rgb(246, 248, 252) } else { rgb(22, 26, 34) };
    let rim_white = if light { rgb(0, 0, 0) } else { rgb(255, 255, 255) };

    TV.with_borrow(|st| {
        // 1. Cached blurred desktop backdrop with theme scrim
        if let Some(bg) = &st.backdrop {
            draw_bgra_cover(mem, bg, r);
        } else {
            fill(mem, r, mix(pal().bg, 0, 0.45), 0);
        }
        let Some(layout) = &st.layout else { return };
        let anim_t = st.spring.value.clamp(0.0, 1.0);
        let y_off = ((1.0 - anim_t) * sc(16) as f32).round() as i32;

        // 2. Top desktop strip container
        let sb = RECT { left: layout.strip_bg.left, top: layout.strip_bg.top - y_off, right: layout.strip_bg.right, bottom: layout.strip_bg.bottom - y_off };
        if oxid {
            paint::fill_argb(mem, sb, paint::argb_of(glass_bg, if light { 176 } else { 156 }), rad_strip);
            paint::stroke_argb(mem, sb, paint::argb_of(rim_white, if light { 28 } else { 44 }), rad_strip, 1.0);
        } else {
            paint::fill_argb(mem, sb, paint::argb_of(pal().bg, 212), rad_strip);
            paint::stroke_argb(mem, sb, paint::argb_of(pal().line, 200), rad_strip, 1.0);
        }

        let f_label = CreateFontW(-sc(12), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, wide(ui_face()).as_ptr());
        let f_title = CreateFontW(-sc(12), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide(ui_face()).as_ptr());
        let f_icon = CreateFontW(-sc(20), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide(rustdows_common::style::icon_face()).as_ptr());
        let f_small_icon = CreateFontW(-sc(11), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide(rustdows_common::style::icon_face()).as_ptr());
        let of = SelectObject(mem, f_label);
        SetBkMode(mem, TRANSPARENT as i32);

        let drop_desk = st.drag.as_ref().filter(|d| d.active).and_then(|d| d.target_desktop);

        // 3. Individual desktop cards in strip
        for (i, &dr) in layout.desktop_rects.iter().enumerate() {
            let dr = RECT { left: dr.left, top: dr.top - y_off, right: dr.right, bottom: dr.bottom - y_off };
            let is_cur = i == st.model.current;
            let is_sel = st.sel_zone == FocusZone::Desktops && st.sel_desk == i;
            let is_hot = matches!(st.hover, Some(Hit::Desktop(k) | Hit::DesktopClose(k)) if k == i);
            let is_drop = drop_desk == Some(i);

            let card_fill = if is_drop {
                paint::argb_of(accent, 96)
            } else if is_cur {
                paint::argb_of(mix(glass_bg, accent, 0.24), if oxid { 210 } else { 235 })
            } else if is_hot || is_sel {
                paint::argb_of(mix(glass_bg, rim_white, 0.14), 192)
            } else {
                paint::argb_of(glass_bg, 148)
            };
            paint::fill_argb(mem, dr, card_fill, rad_dcard);

            // Mini preview tiles inside the desktop card
            let inner = RECT { left: dr.left + sc(8), top: dr.top + sc(8), right: dr.right - sc(8), bottom: dr.bottom - sc(26) };
            let wins_here = &st.model.desktops[i].windows;
            if wins_here.is_empty() {
                paint::fill_argb(mem, inner, paint::argb_of(rim_white, if light { 18 } else { 14 }), if style().square() { 0 } else { sc(6) });
            } else {
                let show_n = wins_here.len().min(4);
                let (mini_rects, mw, mh) = thumbs::grid(show_n, inner.right - inner.left, inner.bottom - inner.top, sc(60), sc(40), sc(4));
                let ox = inner.left + ((inner.right - inner.left) - mw) / 2;
                let oy = inner.top + ((inner.bottom - inner.top) - mh) / 2;
                for (k, mr) in mini_rects.into_iter().enumerate() {
                    let mr = RECT { left: mr.left + ox, top: mr.top + oy, right: mr.right + ox, bottom: mr.bottom + oy };
                    let hw_m = wins_here[k];
                    if let Some(snap) = st.snapshots.get(&hw_m) {
                        draw_bgra_fit(mem, snap, mr);
                    } else {
                        paint::fill_argb(mem, mr, paint::argb_of(mix(pal().hover, accent, 0.16), 210), if style().square() { 0 } else { sc(4) });
                        if let Some(&ic) = st.icons.get(&hw_m) {
                            if !ic.is_null() {
                                let isz = sc(14).min(mr.bottom - mr.top - sc(2)).max(sc(10));
                                let _ = icon_hq::draw(mem, ic, (mr.left + mr.right - isz) / 2, (mr.top + mr.bottom - isz) / 2, isz, 0.0, None);
                            }
                        }
                    }
                }
            }

            // Desktop card border / active glow
            if is_drop || is_sel || is_cur {
                let bw = if is_drop { 2.5 } else { 2.0 };
                paint::stroke_argb(mem, dr, paint::argb_of(accent, if is_drop || is_cur { 245 } else { 210 }), rad_dcard, bw);
            } else {
                paint::stroke_argb(mem, dr, paint::argb_of(rim_white, if light { 30 } else { 36 }), rad_dcard, 1.0);
            }

            // Desktop name label
            let lbl_r = RECT { left: dr.left + sc(6), top: dr.bottom - sc(24), right: dr.right - sc(6), bottom: dr.bottom - sc(3) };
            SelectObject(mem, f_label);
            text(mem, &st.model.display_name(i), lbl_r, if is_cur || is_drop { ink } else { dim }, DT_CENTER);

            // Close × button (visible on hover when count > 1)
            if is_hot {
                if let Some(cr) = layout.desktop_close_rects[i] {
                    let cr = RECT { left: cr.left, top: cr.top - y_off, right: cr.right, bottom: cr.bottom - y_off };
                    let over_x = matches!(st.hover, Some(Hit::DesktopClose(k)) if k == i);
                    paint::fill_argb(mem, cr, paint::argb_of(if over_x { 0x001C_2BC4 } else { glass_bg }, 235), if style().square() { 0 } else { sc(10) });
                    SelectObject(mem, f_small_icon);
                    text(mem, "\u{E711}", cr, if over_x { 0x00FF_FFFF } else { ink }, DT_CENTER);
                }
            }
        }

        // 4. "+ New desktop" button
        if let Some(ar) = layout.add_rect {
            let ar = RECT { left: ar.left, top: ar.top - y_off, right: ar.right, bottom: ar.bottom - y_off };
            let is_hot = matches!(st.hover, Some(Hit::AddDesktop));
            paint::fill_argb(
                mem,
                ar,
                paint::argb_of(if is_hot { mix(glass_bg, accent, 0.22) } else { glass_bg }, if is_hot { 215 } else { 132 }),
                rad_dcard,
            );
            paint::stroke_argb(
                mem,
                ar,
                paint::argb_of(if is_hot { accent } else { rim_white }, if is_hot { 220 } else { 40 }),
                rad_dcard,
                1.0,
            );
            SelectObject(mem, f_icon);
            text(mem, "\u{E710}", RECT { left: ar.left, top: ar.top + sc(16), right: ar.right, bottom: ar.bottom - sc(32) }, ink, DT_CENTER);
            SelectObject(mem, f_label);
            let add_lbl = t!("Новый", "New", ja: "新規", pt: "Novo", zh: "新建", es: "Nuevo", de: "Neu", fr: "Nouveau", tr: "Yeni", tw: "新增", ko: "새로 만들기", uk: "Новий");
            text(mem, add_lbl, RECT { left: ar.left + sc(4), top: ar.bottom - sc(30), right: ar.right - sc(4), bottom: ar.bottom - sc(8) }, dim, DT_CENTER);
        }

        // 5. Window cards in the active desktop
        let wins = &st.model.desktops[st.model.current].windows;
        if wins.is_empty() {
            SelectObject(mem, f_label);
            let empty_lbl = t!(
                "На этом рабочем столе нет окон — перетащите окно сверху или откройте приложение",
                "No open windows on this desktop — drag a card here or launch an app",
                tr: "Bu masaüstünde açık pencere yok — bir pencere sürükleyin veya uygulama açın",
                tw: "此桌面沒有開啟的視窗 — 請拖曳視窗至此或開啟應用程式"
            );
            text(mem, empty_lbl, RECT { left: sc(40), top: r.bottom / 2 - sc(20), right: r.right - sc(40), bottom: r.bottom / 2 + sc(20) }, dim, DT_CENTER);
        } else {
            let live_set: HashSet<usize> = st.thumbs.iter().map(|(idx, _)| *idx).collect();
            for (i, &wr_raw) in layout.win_rects.iter().enumerate() {
                let wr = RECT { left: wr_raw.left, top: wr_raw.top + y_off / 2, right: wr_raw.right, bottom: wr_raw.bottom + y_off / 2 };
                let hw_w = wins[i];
                let is_sel = st.sel_zone == FocusZone::Windows && st.sel_win == i;
                let is_hot = matches!(st.hover, Some(Hit::Window(k) | Hit::WindowClose(k)) if k == i);
                let is_dragging_this = st.drag.as_ref().is_some_and(|d| d.active && d.hwnd == hw_w);

                let card_bg = if is_dragging_this {
                    paint::argb_of(glass_bg, 96)
                } else if oxid {
                    paint::argb_of(glass_bg, if is_sel || is_hot { 222 } else { 186 })
                } else {
                    paint::argb_of(if is_sel { pal().active } else { pal().bg }, 236)
                };
                paint::fill_argb(mem, wr, card_bg, rad_wcard);

                // Title bar + icon
                let title_h = sc(28);
                let ic = st.icons.get(&hw_w).copied().unwrap_or(null_mut());
                let ic_draw = if ic.is_null() { LoadIconW(null_mut(), IDI_APPLICATION) } else { ic };
                let isz = sc(16);
                if !icon_hq::draw(mem, ic_draw, wr.left + sc(10), wr.top + (title_h - isz) / 2, isz, 0.0, None) {
                    DrawIconEx(mem, wr.left + sc(10), wr.top + (title_h - isz) / 2, ic_draw, isz, isz, 0, null_mut(), DI_NORMAL);
                }
                let cr = RECT {
                    left: layout.win_close_rects[i].left,
                    top: layout.win_close_rects[i].top + y_off / 2,
                    right: layout.win_close_rects[i].right,
                    bottom: layout.win_close_rects[i].bottom + y_off / 2,
                };
                SelectObject(mem, f_title);
                text(
                    mem,
                    &win_title(hw_w as HWND),
                    RECT { left: wr.left + sc(32), top: wr.top, right: cr.left - sc(4), bottom: wr.top + title_h },
                    ink,
                    0,
                );
                if is_sel || is_hot {
                    let over_x = matches!(st.hover, Some(Hit::WindowClose(k)) if k == i);
                    paint::fill_argb(mem, cr, paint::argb_of(if over_x { 0x001C_2BC4 } else { glass_bg }, if over_x { 245 } else { 150 }), if style().square() { 0 } else { sc(6) });
                    SelectObject(mem, f_small_icon);
                    text(mem, "\u{E711}", cr, if over_x { 0x00FF_FFFF } else { ink }, DT_CENTER);
                }

                // Preview area (live DWM thumbnail composites right over this box; draw cached snapshot / icon underneath).
                let p_area = preview_rect(wr);
                if !live_set.contains(&i) {
                    if let Some(snap) = st.snapshots.get(&hw_w) {
                        draw_bgra_fit(mem, snap, p_area);
                    } else {
                        paint::fill_argb(mem, p_area, paint::argb_of(rim_white, 14), if style().square() { 0 } else { sc(8) });
                        let s_big = sc(48).min(p_area.right - p_area.left).min(p_area.bottom - p_area.top);
                        if s_big > 0 && !icon_hq::draw(mem, ic_draw, (p_area.left + p_area.right - s_big) / 2, (p_area.top + p_area.bottom - s_big) / 2, s_big, 0.0, None) {
                            DrawIconEx(mem, (p_area.left + p_area.right - s_big) / 2, (p_area.top + p_area.bottom - s_big) / 2, ic_draw, s_big, s_big, 0, null_mut(), DI_NORMAL);
                        }
                    }
                } else {
                    // Subtle placeholder behind live thumbnail
                    paint::fill_argb(mem, p_area, paint::argb_of(rim_white, 8), if style().square() { 0 } else { sc(6) });
                }

                // Card border / selection ring
                if is_sel {
                    paint::stroke_argb(mem, wr, paint::argb_of(accent, 245), rad_wcard, 2.2);
                } else if is_hot {
                    paint::stroke_argb(mem, wr, paint::argb_of(mix(rim_white, accent, 0.4), 190), rad_wcard, 1.5);
                } else {
                    paint::stroke_argb(mem, wr, paint::argb_of(rim_white, if light { 26 } else { 32 }), rad_wcard, 1.0);
                }
            }
        }

        // 6. Drag ghost pill following cursor
        if let Some(d) = &st.drag {
            if d.active {
                let gw = sc(210);
                let gh = sc(34);
                let gr = RECT { left: d.cur_x - gw / 2, top: d.cur_y - gh / 2, right: d.cur_x + gw / 2, bottom: d.cur_y + gh / 2 };
                paint::fill_argb(mem, gr, paint::argb_of(mix(glass_bg, accent, 0.35), 232), if style().square() { 0 } else { sc(10) });
                paint::stroke_argb(mem, gr, paint::argb_of(accent, 250), if style().square() { 0 } else { sc(10) }, 1.5);
                if let Some(&ic) = st.icons.get(&d.hwnd) {
                    if !ic.is_null() {
                        let _ = icon_hq::draw(mem, ic, gr.left + sc(10), gr.top + sc(9), sc(16), 0.0, None);
                    }
                }
                SelectObject(mem, f_title);
                text(mem, &win_title(d.hwnd as HWND), RECT { left: gr.left + sc(32), top: gr.top, right: gr.right - sc(10), bottom: gr.bottom }, ink, 0);
            }
        }

        // 7. Bottom hint pill
        let hr = layout.hint_rect;
        paint::fill_argb(mem, hr, paint::argb_of(glass_bg, if oxid { 164 } else { 208 }), rad_hint);
        paint::stroke_argb(mem, hr, paint::argb_of(rim_white, if light { 22 } else { 32 }), rad_hint, 1.0);
        SelectObject(mem, f_title);
        let hint = t!(
            "←↑↓→ Выбор · Enter Открыть · Перетащите на стол · Ctrl+Win+D Новый · Esc Закрыть",
            "←↑↓→ Select · Enter Open · Drag to desktop · Ctrl+Win+D New · Esc Close",
            tr: "←↑↓→ Seç · Enter Aç · Masaüstüne sürükle · Ctrl+Win+D Yeni · Esc Kapat",
            tw: "←↑↓→ 選擇 · Enter 開啟 · 拖曳至桌面 · Ctrl+Win+D 新增 · Esc 關閉"
        );
        text(mem, hint, hr, dim, DT_CENTER);

        // 8. Inline themed context menu (zero jarring stock white popup)
        if let Some(m) = &st.menu {
            let mr = m.rect;
            let mrad = if style().square() { 0 } else { sc(10) };
            paint::fill_argb(mem, mr, paint::argb_of(glass_bg, 244), mrad);
            paint::stroke_argb(mem, mr, paint::argb_of(rim_white, 48), mrad, 1.0);
            let row_h = sc(30);
            let mut ry = mr.top + sc(6);
            SelectObject(mem, f_title);
            for (idx, (lbl, _)) in m.items.iter().enumerate() {
                let rr = RECT { left: mr.left + sc(6), top: ry, right: mr.right - sc(6), bottom: ry + row_h };
                if m.hover == Some(idx) {
                    paint::fill_argb(mem, rr, paint::argb_of(accent, 210), if style().square() { 0 } else { sc(6) });
                    text(mem, lbl, RECT { left: rr.left + sc(10), top: rr.top, right: rr.right - sc(10), bottom: rr.bottom }, on_accent(), 0);
                } else {
                    text(mem, lbl, RECT { left: rr.left + sc(10), top: rr.top, right: rr.right - sc(10), bottom: rr.bottom }, ink, 0);
                }
                ry += row_h;
            }
        }

        SelectObject(mem, of);
        DeleteObject(f_label);
        DeleteObject(f_title);
        DeleteObject(f_icon);
        DeleteObject(f_small_icon);
    });

    BitBlt(dc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(hw, &ps);
}

// ---------- Keyboard navigation & context menu ----------

pub(super) unsafe fn handle_key(vk: u16, shift: bool) {
    if !is_open() {
        return;
    }
    if vk == VK_ESCAPE {
        let had_menu_or_drag = TV.with_borrow_mut(|st| st.menu.take().is_some() || st.drag.take().is_some());
        if had_menu_or_drag {
            InvalidateRect(hwnd(), null(), 0);
        } else {
            close(true, None);
        }
        return;
    }
    let hw = hwnd();
    let mut activate: Option<HWND> = None;
    let mut switch_to: Option<usize> = None;
    let mut close_win_target: Option<HWND> = None;
    let mut close_desk_target: Option<usize> = None;
    let mut repaint = false;

    TV.with_borrow_mut(|st| {
        let wc = st.model.desktops[st.model.current].windows.len();
        let dc = st.model.desktops.len();
        match vk {
            VK_LEFT => {
                match st.sel_zone {
                    FocusZone::Desktops => st.sel_desk = (st.sel_desk + dc - 1) % dc,
                    FocusZone::Windows if wc > 0 => st.sel_win = (st.sel_win + wc - 1) % wc,
                    _ => {}
                }
                repaint = true;
            }
            VK_RIGHT => {
                match st.sel_zone {
                    FocusZone::Desktops => st.sel_desk = (st.sel_desk + 1) % dc,
                    FocusZone::Windows if wc > 0 => st.sel_win = (st.sel_win + 1) % wc,
                    _ => {}
                }
                repaint = true;
            }
            VK_UP => {
                st.sel_zone = FocusZone::Desktops;
                st.sel_desk = st.sel_desk.min(dc - 1);
                repaint = true;
            }
            VK_DOWN => {
                if wc > 0 {
                    st.sel_zone = FocusZone::Windows;
                    st.sel_win = st.sel_win.min(wc - 1);
                    repaint = true;
                }
            }
            VK_TAB => {
                if wc > 0 {
                    st.sel_zone = FocusZone::Windows;
                    st.sel_win = if shift { (st.sel_win + wc - 1) % wc } else { (st.sel_win + 1) % wc };
                    repaint = true;
                } else {
                    st.sel_zone = FocusZone::Desktops;
                    st.sel_desk = if shift { (st.sel_desk + dc - 1) % dc } else { (st.sel_desk + 1) % dc };
                    repaint = true;
                }
            }
            VK_RETURN | VK_SPACE => match st.sel_zone {
                FocusZone::Desktops => {
                    if st.sel_desk != st.model.current {
                        switch_to = Some(st.sel_desk);
                    } else {
                        activate = Some(null_mut());
                    }
                }
                FocusZone::Windows => {
                    if let Some(&w) = st.model.desktops[st.model.current].windows.get(st.sel_win) {
                        activate = Some(w as HWND);
                    }
                }
            },
            VK_DELETE => match st.sel_zone {
                FocusZone::Desktops if dc > 1 => close_desk_target = Some(st.sel_desk),
                FocusZone::Windows => {
                    if let Some(&w) = st.model.desktops[st.model.current].windows.get(st.sel_win) {
                        close_win_target = Some(w as HWND);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    });

    if let Some(d) = close_desk_target {
        close_desktop(d);
    } else if let Some(w) = close_win_target {
        PostMessageW(w, WM_CLOSE, 0, 0);
        SetTimer(hw, TASKVIEW_POLL_TIMER, 150, None);
    } else if let Some(target) = switch_to {
        switch_desktop(target, false);
        close(false, None);
    } else if let Some(w) = activate {
        close(w.is_null(), (!w.is_null()).then_some(w));
    } else if repaint {
        InvalidateRect(hw, null(), 0);
    }
}

unsafe fn open_context_menu(x: i32, y: i32, hit: Hit) {
    let items: Vec<(String, MenuAction)> = TV.with_borrow(|st| match hit {
        Hit::Window(i) => {
            let Some(&hw_w) = st.model.desktops[st.model.current].windows.get(i) else { return Vec::new() };
            let mut v = Vec::new();
            for d in 0..st.model.desktops.len() {
                if d != st.model.current {
                    let lbl = tf!(
                        "Перенести на: {}",
                        "Move to {}",
                        tr: "Taşı: {}",
                        tw: "移動至 {}",
                        st.model.display_name(d)
                    );
                    v.push((lbl, MenuAction::MoveWinToDesktop(hw_w, d)));
                }
            }
            v.push((
                t!("Закрыть окно", "Close window", tr: "Pencereyi kapat", tw: "關閉視窗").to_string(),
                MenuAction::CloseWin(hw_w),
            ));
            v
        }
        Hit::Desktop(d) => {
            let mut v = Vec::new();
            if d != st.model.current {
                v.push((
                    t!("Переключиться", "Switch to desktop", tr: "Masaüstüne geç", tw: "切換至此桌面").to_string(),
                    MenuAction::SwitchDesktop(d),
                ));
            }
            if st.model.desktops.len() < MAX_DESKTOPS {
                v.push((
                    t!("Новый рабочий стол", "New desktop", tr: "Yeni masaüstü", tw: "新增桌面").to_string(),
                    MenuAction::NewDesktop,
                ));
            }
            if st.model.desktops.len() > 1 {
                v.push((
                    t!("Закрыть этот рабочий стол", "Close desktop", tr: "Bu masaüstünü kapat", tw: "關閉此桌面").to_string(),
                    MenuAction::CloseDesktop(d),
                ));
            }
            v
        }
        _ => Vec::new(),
    });
    if items.is_empty() {
        return;
    }
    let mw = sc(210);
    let mh = items.len() as i32 * sc(30) + sc(12);
    let (cw, ch) = TV.with_borrow(|st| (st.mon.right - st.mon.left, st.mon.bottom - st.mon.top));
    let mx = x.min((cw - mw - sc(8)).max(sc(8)));
    let my = y.min((ch - mh - sc(8)).max(sc(8)));
    TV.with_borrow_mut(|st| {
        st.menu = Some(ContextMenu {
            rect: RECT { left: mx, top: my, right: mx + mw, bottom: my + mh },
            items,
            hover: None,
        });
    });
    InvalidateRect(hwnd(), null(), 0);
}

unsafe fn run_menu_action(act: MenuAction) {
    match act {
        MenuAction::SwitchDesktop(d) => {
            switch_desktop(d, false);
            close(false, None);
        }
        MenuAction::MoveWinToDesktop(w, d) => move_window_to_desktop(w, d),
        MenuAction::CloseWin(w) => { PostMessageW(w as HWND, WM_CLOSE, 0, 0); }
        MenuAction::NewDesktop => add_desktop(false),
        MenuAction::CloseDesktop(d) => close_desktop(d),
    }
}

// ---------- Window Procedure ----------

pub(super) unsafe extern "system" fn tv_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let x = (lp & 0xffff) as i16 as i32;
    let y = (lp >> 16) as i16 as i32;
    match msg {
        WM_PAINT => paint(hw),
        WM_ERASEBKGND => return 1,
        TASKVIEW_WIN_CMD => match wp {
            0 => {
                switch_desktop(lp as usize, false);
                if is_open() { relayout_and_repaint(); }
            }
            1 => step_desktop(lp),
            2 => add_desktop(lp == 1),
            3 => close_desktop(if lp < 0 { current_index() } else { lp as usize }),
            4 => toggle(),
            5 => handle_key(lp as u16, GetAsyncKeyState(VK_SHIFT as i32) < 0),
            _ => {}
        },
        WM_TIMER if wp == TASKVIEW_POLL_TIMER => {
            if is_open() {
                let before = TV.with_borrow(|st| (st.model.current, st.model.desktops.len(), st.model.desktops[st.model.current].windows.len()));
                sync_state();
                let after = TV.with_borrow(|st| (st.model.current, st.model.desktops.len(), st.model.desktops[st.model.current].windows.len()));
                if before != after {
                    relayout_and_repaint();
                }
            }
        }
        WM_MOUSEMOVE => {
            let mut repaint = false;
            TV.with_borrow_mut(|st| {
                if let Some(m) = &mut st.menu {
                    let row_h = sc(30);
                    let nh = if rect_contains(m.rect, x, y) && y >= m.rect.top + sc(6) {
                        let idx = ((y - (m.rect.top + sc(6))) / row_h) as usize;
                        (idx < m.items.len()).then_some(idx)
                    } else {
                        None
                    };
                    if m.hover != nh {
                        m.hover = nh;
                        repaint = true;
                    }
                    return;
                }
                let Some(layout) = &st.layout else { return };
                if let Some(d) = &mut st.drag {
                    d.cur_x = x;
                    d.cur_y = y;
                    if !d.active && ((x - d.start_x).abs() > sc(8) || (y - d.start_y).abs() > sc(8)) {
                        d.active = true;
                    }
                    d.target_desktop = layout.desktop_rects.iter().position(|&dr| rect_contains(dr, x, y));
                    repaint = true;
                    return;
                }
                let hit = hit_test(layout, x, y);
                let nh = (hit != Hit::None).then_some(hit);
                if st.hover != nh {
                    st.hover = nh;
                    match hit {
                        Hit::Window(i) => { st.sel_zone = FocusZone::Windows; st.sel_win = i; }
                        Hit::Desktop(i) => { st.sel_zone = FocusZone::Desktops; st.sel_desk = i; }
                        _ => {}
                    }
                    repaint = true;
                }
            });
            if repaint {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONDOWN => {
            SetCapture(hw);
            let menu_action = TV.with_borrow_mut(|st| {
                if let Some(m) = st.menu.take() {
                    let row_h = sc(30);
                    if rect_contains(m.rect, x, y) && y >= m.rect.top + sc(6) {
                        let idx = ((y - (m.rect.top + sc(6))) / row_h) as usize;
                        return Some(m.items.get(idx).map(|(_, a)| *a));
                    }
                    return Some(None);
                }
                None
            });
            if let Some(maybe_act) = menu_action {
                ReleaseCapture();
                if let Some(act) = maybe_act {
                    run_menu_action(act);
                } else {
                    InvalidateRect(hw, null(), 0);
                }
                return 0;
            }
            let hit = TV.with_borrow(|st| st.layout.as_ref().map_or(Hit::None, |l| hit_test(l, x, y)));
            if let Hit::Window(i) = hit {
                TV.with_borrow_mut(|st| {
                    if let Some(&hv) = st.model.desktops[st.model.current].windows.get(i) {
                        st.drag = Some(DragState {
                            hwnd: hv,
                            start_x: x,
                            start_y: y,
                            cur_x: x,
                            cur_y: y,
                            active: false,
                            target_desktop: None,
                        });
                    }
                });
            }
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            let drag = TV.with_borrow_mut(|st| st.drag.take());
            if let Some(d) = drag {
                if d.active {
                    if let Some(target) = d.target_desktop {
                        move_window_to_desktop(d.hwnd, target);
                    } else {
                        InvalidateRect(hw, null(), 0);
                    }
                    return 0;
                }
                // Short click on window card -> activate & close overlay
                close(false, Some(d.hwnd as HWND));
                return 0;
            }
            let hit = TV.with_borrow(|st| st.layout.as_ref().map_or(Hit::None, |l| hit_test(l, x, y)));
            match hit {
                Hit::Desktop(d) => {
                    let cur = TV.with_borrow(|st| st.model.current);
                    if d != cur {
                        switch_desktop(d, false);
                    }
                    close(d == cur, None);
                }
                Hit::DesktopClose(d) => close_desktop(d),
                Hit::AddDesktop => add_desktop(false),
                Hit::WindowClose(i) => {
                    let target = TV.with_borrow(|st| st.model.desktops[st.model.current].windows.get(i).copied());
                    if let Some(w) = target {
                        PostMessageW(w as HWND, WM_CLOSE, 0, 0);
                    }
                }
                Hit::None => close(true, None),
                Hit::Window(_) => {}
            }
        }
        WM_RBUTTONUP => {
            let hit = TV.with_borrow(|st| st.layout.as_ref().map_or(Hit::None, |l| hit_test(l, x, y)));
            match hit {
                Hit::Window(_) | Hit::Desktop(_) => open_context_menu(x, y, hit),
                _ => {
                    if TV.with_borrow_mut(|st| st.menu.take().is_some()) {
                        InvalidateRect(hw, null(), 0);
                    }
                }
            }
        }
        WM_MBUTTONUP => {
            let hit = TV.with_borrow(|st| st.layout.as_ref().map_or(Hit::None, |l| hit_test(l, x, y)));
            match hit {
                Hit::Window(i) => {
                    if let Some(w) = TV.with_borrow(|st| st.model.desktops[st.model.current].windows.get(i).copied()) {
                        PostMessageW(w as HWND, WM_CLOSE, 0, 0);
                    }
                }
                Hit::Desktop(d) => close_desktop(d),
                _ => {}
            }
        }
        WM_MOUSEWHEEL => {
            let up = (wp >> 16) as i16 > 0;
            step_desktop(if up { -1 } else { 1 });
        }
        WM_KEYDOWN => {
            handle_key(wp as u16, GetAsyncKeyState(VK_SHIFT as i32) < 0);
        }
        WM_KILLFOCUS => {
            let (preview, opened_us) = TV.with_borrow(|st| (st.preview_mode, st.opened_us));
            if !preview && is_open() && vsync::now_us().saturating_sub(opened_us) >= 220_000 {
                // Keep open during initial focus settle or when the taskbar button itself was clicked.
                let fg = GetForegroundWindow();
                let bar = BAR.load(Relaxed) as HWND;
                if fg != hw && fg != bar && !fg.is_null() {
                    close(true, None);
                }
            }
        }
        _ => return DefWindowProcW(hw, msg, wp, lp),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_add_move_switch_and_close_preserve_all_windows() {
        let mut m = WorkspaceModel::with_count(2);
        m.sync_native(&[10, 20], |_| true);
        assert_eq!(m.desktops[0].windows, vec![10, 20]);
        assert!(m.desktops[1].windows.is_empty());

        let idx = m.add_desktop(Some("Work".into())).unwrap();
        assert_eq!(idx, 2);
        assert!(m.move_window(20, 2));
        assert_eq!(m.desktops[0].windows, vec![10]);
        assert_eq!(m.desktops[2].windows, vec![20]);
        assert_eq!(m.desktop_of(20), Some(2));

        let (from, to) = m.switch_to(2).unwrap();
        assert_eq!((from, to), (0, 2));
        assert_eq!(m.prev, 0);

        // Close desktop 2 -> window 20 migrates safely to desktop 1, current becomes 1.
        let (new_cur, migrated) = m.close_desktop(2).unwrap();
        assert_eq!(new_cur, 1);
        assert_eq!(migrated, vec![20]);
        assert_eq!(m.desktops[1].windows, vec![20]);

        // Closing the final remaining desktop is refused.
        assert!(m.close_desktop(0).is_some());
        assert_eq!(m.desktops.len(), 1);
        assert!(m.close_desktop(0).is_none());
        assert_eq!(m.desktops[0].windows.len(), 2);
    }

    #[test]
    fn sync_native_keeps_inactive_windows_hidden_from_current() {
        let mut m = WorkspaceModel::with_count(2);
        m.sync_native(&[1, 2], |_| true);
        m.move_window(2, 1);
        // Window 2 is hidden (not in visible_now), window 3 just opened on desktop 0.
        m.sync_native(&[1, 3], |h| h == 1 || h == 2 || h == 3);
        assert_eq!(m.desktops[0].windows, vec![1, 3]);
        assert_eq!(m.desktops[1].windows, vec![2]);
        // Window 2 closes externally.
        m.sync_native(&[1, 3], |h| h == 1 || h == 3);
        assert!(m.desktops[1].windows.is_empty());
    }

    #[test]
    fn layout_hit_testing_distinguishes_close_desktop_add_and_windows() {
        let l = compute_layout(1920, 1080, 2, 3, 1.0);
        assert_eq!(l.desktop_rects.len(), 2);
        assert_eq!(l.win_rects.len(), 3);
        assert!(l.add_rect.is_some());

        let d0 = l.desktop_rects[0];
        assert_eq!(hit_test(&l, d0.left + 12, d0.top + 12), Hit::Desktop(0));
        let dc0 = l.desktop_close_rects[0].unwrap();
        assert_eq!(hit_test(&l, (dc0.left + dc0.right) / 2, (dc0.top + dc0.bottom) / 2), Hit::DesktopClose(0));
        let add = l.add_rect.unwrap();
        assert_eq!(hit_test(&l, (add.left + add.right) / 2, (add.top + add.bottom) / 2), Hit::AddDesktop);
        let w1 = l.win_rects[1];
        assert_eq!(hit_test(&l, w1.left + 20, w1.top + 20), Hit::Window(1));
        assert_eq!(hit_test(&l, 10, 10), Hit::None);
    }

    #[test]
    fn blur_preserves_opaque_alpha_and_smooths_impulse() {
        let (w, h) = (16, 16);
        let mut px = vec![0u8; w * h * 4];
        px[(8 * w + 8) * 4] = 255;
        px[(8 * w + 8) * 4 + 1] = 255;
        px[(8 * w + 8) * 4 + 2] = 255;
        for a in px.iter_mut().skip(3).step_by(4) { *a = 255; }
        box_blur_bgra(&mut px, w, h, 2);
        assert!(px[(8 * w + 8) * 4] < 255);
        assert!(px[(8 * w + 9) * 4] > 0);
        assert_eq!(px[3], 255);
    }
}
