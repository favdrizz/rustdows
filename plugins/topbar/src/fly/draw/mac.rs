//! topbar flyouts: macOS-style flyout painting (Control Center, Spotlight Start, menu rows).
//! (split out of fly.rs; shares its items through `super::*`).

use super::*;

/// Start in the macOS style, laid out like Spotlight: a big search line over a hairline, the apps as plain rows on the
/// glass with their icons scaled smoothly, the chosen row filled in the system blue, quiet power buttons at the foot.
/// The rows sit where rects() puts them, so clicks, keys and scrolling work as in the other styles.
/// The Control Center on glass (the layout is described at QW).
pub(super) unsafe fn mac_quick(dc: HDC, w: i32, h: i32, hot: &dyn Fn(Act) -> bool, [f_txt, f_small, f_glyph, f_gs, f_semi]: [HFONT; 5]) {
    use crate::mac::{fill_round, wash};
    let rs = rects(Kind::Quick);
    let at = |a: Act| rs.iter().find(|x| x.1 == a).map(|x| x.0);
    let (q, states, tiles) = { let _t = crate::liquid::Span::new("    q-state"); tile_faces() };
    let light = style().light();
    let white = rgb(255, 255, 255);
    let soft = mix(pal().text, pal().dim, 0.45); // names under the round buttons, icons that do nothing
    let f_tiny = CreateFontW(-sc(11), 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, wide(ui_face()).as_ptr());
    // a round icon button: lit in the accent when on, a patch of lighter glass when off
    let badge = |rc: RECT, on: bool, over: bool| {
        if on {
            fill(dc, rc, if over { mix(pal().accent, white, 0.1) } else { pal().accent }, rc.right - rc.left);
        } else {
            wash(dc, rc, if over { 0.2 } else { 0.12 }, (rc.right - rc.left) / 2);
        }
    };

    let drawn = tiles_drawn();
    let vis = visible_tiles();
    let grab = TILE_GRAB.get().filter(|&g| dragging(g) && vis.contains(&g.0));
    let lifted = grab.map(|g| g.0 as usize);
    // the place each tile is in, or is making for while one is dragged over the others; the dragged one keeps the
    // shape of the place it was taken from until it is dropped
    let to = visible_order(
        match grab {
            Some((t, _, (x, y))) => tile_under(x, y).map_or(order(), |u| moved(order(), t, u)),
            None => order(),
        },
        tile_caps(),
    );
    let mut ids: Vec<usize> = vis.into_iter().map(|i| i as usize).filter(|&i| Some(i) != lifted).collect();
    ids.extend(lifted); // last, so it passes over the others
    for i in ids {
        let (glyph, label, sub) = &tiles[i];
        let up = lifted == Some(i);
        let p = if up { place_of(i as u8) } else { to.iter().position(|&x| x as usize == i).unwrap_or(0) };
        let ((tl, tt), (tw, th)) = (drawn[i], slot_size(p));
        let (on, over) = (states[i], hot(Act::Tile(i as u8)) && lifted.is_none());
        let ink = if on { on_accent() } else { pal().text };
        let icon = |rc: RECT| {
            if i == 0 {
                // the same arcs as the dock: lit by the signal, a cross when not connected
                let faint = mix(ink, if on { pal().accent } else if light { rgb(225, 227, 232) } else { rgb(70, 72, 80) }, 0.55);
                wifi_glyph(dc, (rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2 - sc(1), sc(15), if q >= 0 { arcs_lit(q) } else { 0 }, ink, faint, if q < 0 { 1 } else { 0 });
            } else {
                SelectObject(dc, f_glyph);
                text(dc, glyph, rc, ink, DT_CENTER);
            }
        };
        if p < 4 {
            let full = r(tl, tt, tl + tw, tt + th);
            wash(dc, full, if up { 0.22 } else if over { 0.14 } else { 0.09 }, sc(20));
            let b = r(tl + 10, tt + 12, tl + 46, tt + 48);
            badge(b, on, false);
            icon(b);
            let arrow = if up { None } else { more_rect(i as u8) };
            let right = tl + tw - if arrow.is_some() { 36 } else { 10 };
            SelectObject(dc, f_semi);
            if sub.is_empty() {
                text(dc, label.as_str(), r(tl + 54, tt, right, tt + th), pal().text, DT_LEFT);
            } else {
                text(dc, label.as_str(), r(tl + 54, tt + 12, right, tt + 30), pal().text, DT_LEFT);
                SelectObject(dc, f_small);
                text(dc, sub, r(tl + 54, tt + 30, right, tt + 47), pal().dim, DT_LEFT);
            }
            if let Some((mr, ma)) = arrow {
                wash(dc, mr, if hot(ma) { 0.14 } else { 0.0 }, sc(15));
                SelectObject(dc, f_gs);
                text(dc, "\u{E76C}", mr, if hot(ma) { pal().text } else { pal().dim }, DT_CENTER);
            }
        } else {
            let cx = tl + tw / 2;
            let b = r(cx - 22, tt + 2, cx + 22, tt + 46);
            if up {
                wash(dc, RECT { left: b.left - sc(3), top: b.top - sc(3), right: b.right + sc(3), bottom: b.bottom + sc(3) }, 0.14, sc(25));
            }
            badge(b, on, over);
            icon(b);
            // the name in up to two lines, centred under the button
            SelectObject(dc, f_tiny);
            SetTextColor(dc, if on || over { pal().text } else { soft });
            let mut lr = r(tl + 1, tt + 50, tl + tw - 1, tt + 80);
            DrawTextW(dc, wide(label).as_ptr(), -1, &mut lr, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX | DT_END_ELLIPSIS | 0x2000 /* DT_EDITCONTROL: no half line */);
        }
    }

    // the sliders: a capsule that fills up to a white knob, the icon in a round button at its left
    let (vol, muted) = VOL.get();
    let slider = |y: i32, frac: f32, glyph: &str, ink: u32, press: Option<Act>| {
        let b = r(QM, y + 4, QM + 32, y + 36);
        if let Some(a) = press {
            wash(dc, b, if hot(a) { 0.18 } else { 0.09 }, sc(16));
        }
        SelectObject(dc, f_glyph);
        text(dc, glyph, b, ink, DT_CENTER);
        let c = RECT { left: sc(QM + 38), top: sc(y + 5), right: sc(w - QM), bottom: sc(y + 5) + sc(30) };
        let (cw, kd) = ((c.right - c.left) as f32, (c.bottom - c.top) as f32);
        wash(dc, c, 0.12, (kd / 2.0) as i32);
        let end = kd + (cw - kd) * frac.clamp(0.0, 1.0);
        let (x, yy) = (c.left as f32, c.top as f32);
        fill_round(dc, x, yy, end, kd, kd / 2.0, if light { pal().accent } else { rgb(236, 237, 240) }, 1.0);
        // the knob: white, with a faint dark ring that sets it off from the fill
        fill_round(dc, x + end - kd - 1.0, yy - 1.0, kd + 2.0, kd + 2.0, kd / 2.0 + 1.0, rgb(0, 0, 0), 0.16);
        fill_round(dc, x + end - kd, yy, kd, kd, kd / 2.0, white, 1.0);
    };
    let mut y = sl_top();
    let b = BRIGHT.get();
    if b >= 0 {
        slider(y, b as f32 / 100.0, "\u{E706}", soft, None);
        y += 44;
    }
    slider(y, if muted { 0.0 } else { vol.max(0) as f32 / 100.0 }, if muted || vol == 0 { "\u{E74F}" } else { "\u{E767}" }, if muted { BAD } else { pal().text }, Some(Act::Mute));
    // where the sound goes: the device's name in a capsule, a click lists the others to switch to
    if let Some(row) = at(Act::Outputs) {
        wash(dc, row, if hot(Act::Outputs) { 0.17 } else { 0.08 }, (row.bottom - row.top) / 2);
        SelectObject(dc, f_gs);
        text(dc, "\u{E7F5}", RECT { right: row.left + sc(38), ..row }, soft, DT_CENTER);
        SelectObject(dc, f_small);
        crate::OUTPUT_NAME.with_borrow(|name| {
            let label = if name.is_empty() { output_title() } else { name.as_str() };
            text(dc, label, RECT { left: row.left + sc(38), right: row.right - sc(32), ..row }, pal().text, DT_LEFT);
        });
        SelectObject(dc, f_gs);
        text(dc, "\u{E76C}", RECT { left: row.right - sc(32), ..row }, soft, DT_CENTER);
    }

    // the player: what plays now, previous / play or pause / next
    let mc = media_card(w);
    wash(dc, mc, 0.09, sc(20));
    let m = crate::quick::MEDIA.lock().unwrap().clone();
    let tr = RECT { left: mc.left + sc(16), top: mc.top + sc(11), right: mc.right - sc(12 + 40 * 3 + 6), bottom: mc.top + sc(31) };
    match &m {
        Some(m) => {
            SelectObject(dc, f_semi);
            let named = !m.artist.is_empty();
            let title = if m.title.is_empty() { t!("Без названия", "Untitled", ja: "タイトルなし", pt: "Sem título", zh: "无标题", tw: "未命名", uk: "Без назви") } else { m.title.as_str() };
            text(dc, title, if named { tr } else { RECT { top: mc.top, bottom: mc.bottom, ..tr } }, pal().text, DT_LEFT);
            SelectObject(dc, f_small);
            text(dc, &m.artist, RECT { top: tr.bottom, bottom: tr.bottom + sc(18), ..tr }, pal().dim, DT_LEFT);
        }
        None => {
            SelectObject(dc, f_txt);
            text(dc, t!("Ничего не воспроизводится", "Nothing playing", ja: "再生中のメディアはありません", pt: "Nada em reprodução", zh: "没有正在播放的内容", tw: "目前沒有播放任何內容", uk: "Нічого не відтворюється"), RECT { top: mc.top, bottom: mc.bottom, ..tr }, pal().dim, DT_LEFT);
        }
    }
    SelectObject(dc, f_glyph);
    for (rc, a) in rs.iter().filter(|(_, a)| matches!(a, Act::Media(_))) {
        let Act::Media(j) = *a else { continue };
        if m.is_some() && hot(*a) {
            wash(dc, *rc, 0.16, (rc.right - rc.left) / 2);
        }
        let glyph = match j { 0 => "\u{E892}", 2 => "\u{E893}", _ if m.as_ref().is_some_and(|m| m.playing) => "\u{E769}", _ => "\u{E768}" };
        text(dc, glyph, *rc, if m.is_some() { pal().text } else { mix(pal().dim, pal().bg, 0.35) }, DT_CENTER);
    }

    // the foot: the battery in a capsule (only on laptops / PCs with a battery), the gear in a circle
    let (pct, ac) = BAT.get();
    if pct >= 0 {
        let saver = SAVER.load(Relaxed);
        let secs = crate::BAT_SECS.load(Relaxed);
        let (pill_r, lbl) = if !ac && secs >= 60 {
            (QM + 144, format!("{pct}% · {}:{:02}", secs / 3600, (secs % 3600) / 60))
        } else {
            (QM + 94, format!("{pct}%"))
        };
        let pill = r(QM, h - QM - 36, pill_r, h - QM);
        wash(dc, pill, 0.09, sc(18));
        SelectObject(dc, f_glyph);
        text(dc, crate::battery_glyph(pct, ac, saver), r(QM + 10, h - QM - 36, QM + 38, h - QM), battery_color(pct, ac, saver, pal().text), DT_CENTER);
        SelectObject(dc, f_semi);
        text(dc, &lbl, r(QM + 42, h - QM - 36, pill_r - 8, h - QM), pal().text, DT_LEFT);
    }
    if let Some(rec) = at(Act::Recorder) {
        let on = crate::rec::running();
        if on {
            fill(dc, rec, BAD, sc(18));
        } else {
            wash(dc, rec, if hot(Act::Recorder) { 0.18 } else { 0.09 }, sc(18));
        }
        SelectObject(dc, f_glyph);
        text(dc, "\u{E7C8}", rec, if on { white } else { pal().text }, DT_CENTER);
    }
    if let Some(gear) = at(Act::Settings("ms-settings:")) {
        wash(dc, gear, if hot(Act::Settings("ms-settings:")) { 0.18 } else { 0.09 }, sc(18));
        SelectObject(dc, f_glyph);
        text(dc, "\u{E713}", gear, pal().text, DT_CENTER);
    }
    SelectObject(dc, f_txt);
    DeleteObject(f_tiny);
}

pub(super) unsafe fn mac_start(
    dc: HDC,
    cr: RECT,
    w: i32,
    h: i32,
    hot: &dyn Fn(Act) -> bool,
    [f_txt, f_small, f_glyph, f_gs, f_semi, f_search, f_search_glyph, f_link_glyph]: [HFONT; 8],
) {
    let k = Kind::Start;
    let rs = rects(k);
    let f = filtered();
    let white = rgb(255, 255, 255);
    let line = crate::mac::hair();
    let q = QUERY.with_borrow(|q| q.clone());
    let show_search = show_start_search();
    let show_fav = fav_on();
    let sel = SEL.get();
    let lead = favs_lead();
    let seg = SEG.get();
    let top = SCROLL.get();
    let update = update_at_power();
    let open_group = OPEN_GROUP.lock().unwrap().clone();
    let icon_target_px = sc(48).max(icon_px());
    let fav_sz = sc(42);
    let fav_load_px = fav_sz.max(icon_target_px);
    let motion_on = rustdows_common::motion::enabled();

    // Precompute smooth hover weights once per frame so Pass 1 (washes/lifts) and Pass 2 (glyph/text brightness)
    // share identical eased 0..1 values without double-stepping HV.
    let kb_hit = rs.iter().copied().find(|(_, a)| *a == Act::Keyboard);
    let kb_hv = kb_hit.map_or(0.0, |(_, ka)| crate::anim::hv(1_000_001, hot(ka)));
    let store_hit = rs.iter().copied().find(|(_, a)| *a == Act::Store);
    let store_hv = store_hit.map_or(0.0, |(_, sa)| crate::anim::hv(1_000_002, hot(sa)));
    let me = rs.iter().copied().find(|(_, a)| matches!(a, Act::Settings(_)));
    let me_hv = me.map_or(0.0, |(_, a)| crate::anim::hv(1_000_003, hot(a)));

    // Snapshot favorite and visible app metadata in a single lock so paint never re-locks APPS.
    let (fav_items, row_items) = {
        let apps = APPS.lock().unwrap();
        let favs: Vec<(RECT, Act, String, Vec<u16>)> = if show_fav {
            rs.iter()
                .filter_map(|&(rc, a)| match a {
                    Act::Fav(i) => apps.get(i).map(|e| (rc, a, e.name.clone(), e.path.clone())),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        let rows: Vec<(RECT, Act, usize, String, String, Vec<u16>)> = rs
            .iter()
            .filter_map(|&(rc, a)| match a {
                Act::App(i) => f.get(i).and_then(|&ai| apps.get(ai)).map(|e| (rc, a, i, e.name.clone(), e.path_str.clone(), e.path.clone())),
                _ => None,
            })
            .collect();
        (favs, rows)
    };

    // Precompute smooth hover curves for links and power buttons so Pass 1 and Pass 2 stay in lockstep.
    let link_hvs: Vec<(RECT, u8, f32)> = if links_on() {
        rs.iter()
            .filter_map(|&(rc, a)| match a {
                Act::Link(i) => Some((rc, i, crate::anim::hv(1_000_200 + i as i32, hot(a)))),
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    let power_hvs: Vec<(RECT, u8, f32)> = rs
        .iter()
        .filter_map(|&(rc, a)| match a {
            Act::Power(p) => Some((rc, p, crate::anim::hv(1_000_400 + p as i32, hot(a)))),
            _ => None,
        })
        .collect();

    // ── Pass 1: Pure DIB fills, washes, hairlines, avatar & non-blocking cached icons (0 D2D syncs) ──
    if show_search {
        if let Some((kr, _)) = kb_hit {
            crate::mac::wash(dc, kr, 0.11 * kb_hv, sc(8));
        }
        fill(dc, r(0, 66 - 4, w, 66 - 4 + 1), line, 0);
    }
    if let Some((sr, _)) = store_hit {
        let sr = RECT { top: sr.top + sc(4), bottom: sr.bottom - sc(4), ..sr };
        crate::mac::wash(dc, sr, 0.09 * store_hv, sc(10));
        let tile = RECT { left: sr.left + sc(10), top: (sr.top + sr.bottom) / 2 - sc(14), right: sr.left + sc(38), bottom: (sr.top + sr.bottom) / 2 + sc(14) };
        fill(dc, tile, pal().accent, sc(14));
    }
    if show_fav {
        for (idx, (rc, a, _, path)) in fav_items.iter().enumerate() {
            let t = crate::anim::hv(1_000_100 + idx as i32, hot(*a));
            crate::mac::wash(dc, *rc, 0.10 * t, sc(14));
            let ic = super::cached_icon(path, fav_load_px);
            if !ic.is_null() {
                let lift = if motion_on { sc(2) as f32 * t } else { 0.0 };
                let cx = (rc.left + rc.right) as f32 * 0.5;
                let cy = (rc.top + sc(8)) as f32 + fav_sz as f32 * 0.5 - lift;
                if !crate::icon_hq::draw_scaled(dc, ic, cx, cy, fav_sz as f32, 0.0, None, true) {
                    crate::mac::draw_icon(dc, ic, cx - fav_sz as f32 * 0.5, cy - fav_sz as f32 * 0.5, fav_sz as f32, 0.0);
                }
            }
        }
        let y = fav_y() + fav_h() - 3;
        fill(dc, r(20, y, w - 20, y + 1), line, 0);
    }
    if links_on() {
        let side = w - SIDE_W;
        fill(dc, r(side - 5, fav_y() + fav_h() + 12, side - 4, h - 64 - 12), line, 0);
        for &(rc, _, t) in &link_hvs {
            let rc = RECT { top: rc.top + sc(1), bottom: rc.bottom - sc(1), ..rc };
            crate::mac::wash(dc, rc, 0.09 * t, sc(8));
        }
    }
    // Gliding spring selection pill behind the active app row (snaps on open/query/scroll, glides on arrow keys).
    thread_local! {
        static SEL_PILL: Cell<(rustdows_common::spring::Spring, u64, u64, bool)> = const { Cell::new((rustdows_common::spring::Spring::new(0.0), 0, 0, false)) };
    }
    let chosen_row = row_items.iter().find(|(_, _, i, _, _, _)| *i == sel && !lead);
    if let Some((raw_rc, _, _, _, _, path)) = chosen_row {
        let rc = RECT { top: raw_rc.top + sc(2), bottom: raw_rc.bottom - sc(2), ..*raw_rc };
        let snap_gen = T0.get() ^ (QUERY_GEN.get().wrapping_mul(0x9E37_79B9)) ^ ((top as u64) << 12) ^ ((FH.get() as u64) << 3);
        let now = now_us();
        let (mut sp, last, prev_gen, active) = SEL_PILL.get();
        let target_y = rc.top as f32;
        if !motion_on || !active || prev_gen != snap_gen {
            sp.snap(target_y);
        } else {
            sp.set_target(target_y);
            let dt = if last == 0 { 0.005 } else { now.saturating_sub(last).min(50_000) as f32 / 1_000_000.0 };
            if sp.step(dt, rustdows_common::spring::SpringParams::SNAPPY) {
                BUSY.set(true);
            }
        }
        SEL_PILL.set((sp, now, snap_gen, true));
        let pulse = JUST.with_borrow(|j| {
            if !motion_on {
                return 0.0;
            }
            let age = now_ms().saturating_sub(j.1) as f32 / 1200.0;
            if age < 1.0 && !j.0.is_empty() && *path == wide(&j.0) { (1.0 - age) * (1.0 - age) } else { 0.0 }
        });
        if pulse > 0.0 {
            BUSY.set(true);
        }
        let pill_top = sp.value.round() as i32;
        let pill_h = rc.bottom - rc.top;
        fill(dc, RECT { left: rc.left, top: pill_top, right: rc.right, bottom: pill_top + pill_h }, mix(pal().accent, white, 0.25 * pulse), sc(12));
    } else {
        let (sp, last, prev_gen, _) = SEL_PILL.get();
        SEL_PILL.set((sp, last, prev_gen, false));
    }
    for (vis_idx, (raw_rc, a, i, _, path_str, path)) in row_items.iter().enumerate() {
        if q.is_empty() && *i > top && (*i == seg.at || *i == seg.at + seg.n) {
            fill(dc, RECT { left: raw_rc.left + sc(10), top: raw_rc.top, right: raw_rc.right - sc(10), bottom: raw_rc.top + sc(1).max(1) }, line, 0);
        }
        let rc = RECT { top: raw_rc.top + sc(2), bottom: raw_rc.bottom - sc(2), ..*raw_rc };
        let chosen = *i == sel && !lead;
        let pulse = JUST.with_borrow(|j| {
            if !motion_on {
                return 0.0;
            }
            let age = now_ms().saturating_sub(j.1) as f32 / 1200.0;
            if age < 1.0 && !j.0.is_empty() && *path == wide(&j.0) { (1.0 - age) * (1.0 - age) } else { 0.0 }
        });
        if pulse > 0.0 {
            BUSY.set(true);
        }
        if !chosen {
            let t = crate::anim::hv(1_000_300 + vis_idx as i32, hot(*a));
            crate::mac::wash(dc, rc, 0.08 * t + 0.2 * pulse, sc(12));
        }
        if !path_str.starts_with(GROUP) {
            let icon = RECT { left: rc.left + sc(10), top: (rc.top + rc.bottom) / 2 - sc(12), right: rc.left + sc(34), bottom: (rc.top + rc.bottom) / 2 + sc(12) };
            let ic = super::cached_icon(path, icon_target_px);
            if !ic.is_null() {
                let cx = (icon.left + icon.right) as f32 * 0.5;
                let cy = (icon.top + icon.bottom) as f32 * 0.5;
                if !crate::icon_hq::draw_scaled(dc, ic, cx, cy, sc(24) as f32, 0.0, None, true) {
                    crate::mac::draw_icon(dc, ic, icon.left as f32, icon.top as f32, sc(24) as f32, 0.0);
                }
            }
        }
    }
    if let Some((_, thumb)) = mac_scrollbar_rect(w) {
        let alpha = if SCROLL_DRAG.get() { 0.48 } else { 0.24 };
        crate::mac::fill_round(dc, thumb.left as f32, thumb.top as f32, (thumb.right - thumb.left) as f32, (thumb.bottom - thumb.top) as f32, (thumb.right - thumb.left) as f32 * 0.5, pal().text, alpha);
    }
    fill(dc, r(0, h - 64, w, h - 63), line, 0);
    for &(rc, p, t) in &power_hvs {
        let armed = CONFIRM.get() == p as i32;
        if armed {
            fill(dc, rc, BAD, sc(10));
        } else {
            crate::mac::wash(dc, rc, 0.12 * t, sc(10));
        }
        if update && matches!(p, 2 | 3) && !armed {
            let d = sc(6) as f32;
            crate::mac::fill_round(dc, rc.right as f32 - sc(9) as f32 - d, rc.top as f32 + sc(7) as f32, d, d, d / 2.0, pal().accent, 1.0);
        }
    }
    let note = NOTE.with_borrow(|n| n.clone());
    let hint = match CONFIRM.get() {
        2 if update => t!("Нажмите ещё раз: обновить и перезагрузить", "Click again to update and restart", tr: "Güncelleştir ve yeniden başlat için tekrar tıkla", tw: "再按一下即可更新並重新啟動", zh: "再次点击以更新并重启", uk: "Натисніть ще раз: оновити та перезавантажити").to_string(),
        3 if update => t!("Нажмите ещё раз: обновить и выключить", "Click again to update and shut down", tr: "Güncelleştir ve kapat için tekrar tıkla", tw: "再按一下即可更新並關機", zh: "再次点击以更新并关机", uk: "Натисніть ще раз: оновити та вимкнути").to_string(),
        2 => t!("Нажмите ещё раз для перезагрузки", "Click again to restart", ja: "もう一度クリックで再起動", pt: "Clique de novo para reiniciar", zh: "再次点击以重启", tr: "Yeniden başlatmak için tekrar tıkla", tw: "再按一下即可重新啟動", uk: "Натисніть ще раз для перезавантаження").to_string(),
        3 => t!("Нажмите ещё раз для выключения", "Click again to shut down", ja: "もう一度クリックでシャットダウン", pt: "Clique de novo para desligar", zh: "再次点击以关机", tr: "Kapatmak için tekrar tıkla", tw: "再按一下即可關機", uk: "Натисніть ще раз для вимкнення").to_string(),
        _ if !note.is_empty() => note,
        _ => match rs.iter().find_map(|(_, a)| if let Act::Power(p) = *a { hot(*a).then_some(p) } else { None }) {
            Some(2) if update => t!("Обновить и перезагрузить", "Update and restart", tr: "Güncelleştir ve yeniden başlat", tw: "更新並重新啟動", zh: "更新并重启", uk: "Оновити та перезавантажити").to_string(),
            Some(3) if update => t!("Обновить и выключить", "Update and shut down", tr: "Güncelleştir ve kapat", tw: "更新並關機", zh: "更新并关机", uk: "Оновити та завершити роботу").to_string(),
            Some(p) => power_face(p).1.to_string(),
            None => String::new(),
        },
    };
    if let Some((rc, _)) = me {
        crate::mac::wash(dc, rc, if hint.is_empty() { 0.09 * me_hv } else { 0.0 }, sc(12));
    }
    let (ax, ay, d) = (sc(20), sc(h - 32) - sc(14), sc(28));
    let has_avatar = crate::mac::draw_avatar(dc, ax as f32, ay as f32, d as f32);
    if !has_avatar {
        crate::mac::fill_round(dc, ax as f32, ay as f32, d as f32, d as f32, d as f32 / 2.0, pal().text, 0.12);
    }

    // ── Pass 2: Single batched DirectWrite pass for ALL text & glyphs (1 BindDC + 1 EndDraw!) ──
    {
        let _batch = rustdows_common::dwrite::batch_scope(dc, cr);
        if show_search {
            SelectObject(dc, f_search_glyph);
            text(dc, "\u{E721}", r(18, 18, 50, 58), pal().dim, DT_CENTER);
            if let Some((kr, _)) = kb_hit {
                SelectObject(dc, f_gs);
                text(dc, "\u{E765}", kr, mix(mix(pal().dim, pal().bg, 0.3), pal().text, kb_hv), DT_CENTER);
            }
        }
        if let Some((sr, _)) = store_hit {
            let sr = RECT { top: sr.top + sc(4), bottom: sr.bottom - sc(4), ..sr };
            let tile = RECT { left: sr.left + sc(10), top: (sr.top + sr.bottom) / 2 - sc(14), right: sr.left + sc(38), bottom: (sr.top + sr.bottom) / 2 + sc(14) };
            SelectObject(dc, f_glyph);
            text(dc, "\u{E719}", tile, white, DT_CENTER);
            SelectObject(dc, f_semi);
            text(dc, t!("Магазин модов", "Mod store", ja: "MOD ストア", pt: "Loja de mods", zh: "模组商店", tr: "Mod mağazası", tw: "模組商店", uk: "Магазин модів"), RECT { left: sr.left + sc(50), top: sr.top, right: sr.right - sc(30), bottom: (sr.top + sr.bottom) / 2 + sc(1) }, pal().text, DT_LEFT);
            SelectObject(dc, f_small);
            text(dc, t!("Фишки от сообщества", "Features from the community", ja: "コミュニティ製の機能", pt: "Recursos da comunidade", zh: "社区制作的功能", tr: "Çubuk için araçlar ve betikler", tw: "社群製作的功能", uk: "Фішки від спільноти"), RECT { left: sr.left + sc(50), top: (sr.top + sr.bottom) / 2 - sc(1), right: sr.right - sc(30), bottom: sr.bottom }, pal().dim, DT_LEFT);
            SelectObject(dc, f_gs);
            text(dc, "\u{E76C}", RECT { left: sr.right - sc(30), right: sr.right - sc(8), ..sr }, pal().dim, DT_CENTER);
        }
        if f.is_empty() {
            SelectObject(dc, f_txt);
            let msg = if q.is_empty() { t!("Здесь пока пусто", "Nothing here yet", ja: "まだ何もありません", pt: "Nada aqui ainda", zh: "这里还什么都没有", tr: "Henüz burada bir şey yok", tw: "這裡目前沒有任何項目", uk: "Тут поки порожньо") } else { t!("Приложения не найдены", "No apps found", ja: "アプリが見つかりません", pt: "Nenhum app encontrado", zh: "未找到应用", tr: "Uygulama bulunamadı", tw: "找不到應用程式", uk: "Програми не знайдено") };
            text(dc, msg, r(24, list_y() + 4, w - 24, list_y() + 40), pal().dim, DT_LEFT);
        }
        if !fav_items.is_empty() {
            SelectObject(dc, f_small);
            for (rc, _, name, _) in &fav_items {
                let lr = RECT { left: rc.left + sc(2), top: rc.top + sc(54), right: rc.right - sc(2), bottom: rc.bottom - sc(2) };
                let flags = if name.contains(' ') {
                    DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX
                } else {
                    DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX
                };
                rustdows_common::dwrite::draw_text(dc, name, lr, pal().text, flags);
            }
        }
        if cap_h() > 0 && !f.is_empty() {
            let cap = if top < seg.at {
                t!("Закреплённые", "Pinned", tr: "Sabitlenenler", tw: "已釘選", zh: "已固定", uk: "Закріплені")
            } else if top < seg.at + seg.n {
                t!("Недавние", "Recent", tr: "Son kullanılanlar", tw: "最近使用", zh: "最近使用", uk: "Нещодавні")
            } else {
                t!("Все приложения", "All apps", tr: "Tüm uygulamalar", tw: "所有應用程式", zh: "所有应用", uk: "Усі програми")
            };
            SelectObject(dc, f_small);
            text(dc, cap, r(24, list_y() - cap_h() + 4, w - 24, list_y() - 2), pal().dim, DT_LEFT);
        }
        if links_on() {
            for &(rc, i, t) in &link_hvs {
                let Some(&(glyph, ru, en, ja, pt, zh, _)) = i18n::style::START_LINKS.get(i as usize) else { continue };
                let rc = RECT { top: rc.top + sc(1), bottom: rc.bottom - sc(1), ..rc };
                SelectObject(dc, f_link_glyph);
                text(dc, glyph, RECT { left: rc.left + sc(6), right: rc.left + sc(28), ..rc }, mix(mix(pal().text, pal().dim, 0.6), pal().text, t), DT_CENTER);
                SelectObject(dc, f_small);
                text(dc, rustdows_common::tables::extra(en, t!(ru, en, ja: ja, pt: pt, zh: zh)), RECT { left: rc.left + sc(34), right: rc.right - sc(4), ..rc }, mix(mix(pal().text, pal().dim, 0.25), pal().text, t), DT_LEFT | DT_END_ELLIPSIS);
            }
        }
        for (raw_rc, _, i, name, path_str, _) in &row_items {
            let fresh = q.is_empty() && *i >= seg.at && *i < seg.at + seg.new;
            let rc = RECT { top: raw_rc.top + sc(2), bottom: raw_rc.bottom - sc(2), ..*raw_rc };
            let chosen = *i == sel && !lead;
            let ink = |c: u32| if chosen { white } else { c };
            if let Some(folder) = path_str.strip_prefix(GROUP) {
                let icon = RECT { left: rc.left + sc(10), top: (rc.top + rc.bottom) / 2 - sc(12), right: rc.left + sc(34), bottom: (rc.top + rc.bottom) / 2 + sc(12) };
                SelectObject(dc, f_glyph);
                text(dc, if folder == open_group { "\u{E838}" } else { "\u{E8B7}" }, icon, ink(mix(pal().accent, white, 0.15)), DT_CENTER);
            }
            let kind = if chosen { "↵" } else if fresh { t!("Новое", "New", tr: "Yeni", tw: "新增", zh: "新增", uk: "Нове") } else { "" };
            let tag = if kind.is_empty() { sc(14) } else { sc(58) };
            SelectObject(dc, f_txt);
            text(dc, name, RECT { left: rc.left + sc(46), top: rc.top, right: rc.right - tag, bottom: rc.bottom }, ink(pal().text), DT_LEFT | DT_END_ELLIPSIS);
            if !kind.is_empty() {
                SelectObject(dc, f_small);
                text(dc, kind, RECT { left: rc.right - tag, top: rc.top, right: rc.right - sc(14), bottom: rc.bottom }, if chosen { mix(white, pal().accent, 0.25) } else if fresh { pal().accent } else { pal().dim }, DT_RIGHT);
            }
        }
        for &(rc, p, t) in &power_hvs {
            let armed = CONFIRM.get() == p as i32;
            SelectObject(dc, f_glyph);
            text(dc, power_face(p).0, rc, if armed { white } else { mix(pal().dim, pal().text, t) }, DT_CENTER);
        }
        if !has_avatar {
            SelectObject(dc, f_gs);
            text(dc, "\u{E77B}", RECT { left: ax, top: ay, right: ax + d, bottom: ay + d }, pal().dim, DT_CENTER);
        }
        let named = hint.is_empty();
        SelectObject(dc, if named { f_txt } else { f_small });
        let who = if named { crate::mac::user_name() } else { hint };
        text(dc, &who, r(58, h - 52, w - 16 - 44 * power_order().len() as i32 - 8, h - 12), if named { pal().text } else { pal().dim }, DT_LEFT | DT_END_ELLIPSIS);
    }

    // ── Pass 3: Search query + breathing caret (clean +7 px clearance before placeholder) ──
    if show_search {
        SelectObject(dc, f_search);
        let field = r(58, 18, w - 64, 58);
        if !ime::paint(dc, &q, field) {
            text(dc, t!("Поиск приложений", "Search apps", ja: "アプリを検索", pt: "Pesquisar apps", zh: "搜索应用", tr: "Uygulamalarda ara", tw: "搜尋應用程式", uk: "Пошук програм"), RECT { left: field.left + sc(7), ..field }, mix(pal().dim, pal().bg, 0.2), DT_LEFT);
        }
        SelectObject(dc, f_txt);
    }
}

/// The menu rows of the macOS style: plain text on the glass; the row under the pointer filled in the system blue with
/// white text (at once, as on a Mac), a check mark in front of the current choice, shortcuts in grey at the right.
pub(super) unsafe fn mac_menu_rows(dc: HDC, rs: &[(RECT, Act)], hot: &dyn Fn(Act) -> bool, [f_txt, f_small, f_gs]: [HFONT; 3]) {
    menu_heads(dc, f_small, crate::mac::hair());
    MITEMS.with_borrow(|items| {
        let checks = items.iter().any(|it| it.on);
        for (rc, a) in rs.iter() {
            let Act::Menu(i) = *a else { continue };
            let it = &items[i as usize];
            let rc = RECT { left: rc.left, right: rc.right, top: rc.top + sc(1), bottom: rc.bottom - sc(1) };
            if it.sep {
                fill(dc, RECT { left: rc.left + sc(8), top: rc.top - sc(5), right: rc.right - sc(8), bottom: rc.top - sc(5) + sc(1).max(1) }, crate::mac::hair(), 0);
            }
            let lit = hot(*a) || hot(Act::MenuClose(i));
            if lit {
                fill(dc, rc, if it.danger { BAD } else { pal().accent }, sc(10));
            }
            let ink = |c: u32| if lit { rgb(255, 255, 255) } else { c };
            let mut lx = rc.left + if checks { sc(26) } else { sc(12) };
            if it.on {
                SelectObject(dc, f_gs);
                text(dc, "\u{E73E}", RECT { left: rc.left + sc(6), right: rc.left + sc(24), ..rc }, ink(pal().text), DT_CENTER);
            }
            if !it.icon.is_null() {
                crate::mac::draw_icon(dc, it.icon, lx as f32, ((rc.top + rc.bottom) / 2 - sc(8)) as f32, sc(16) as f32, 0.0);
                lx += sc(24);
            }
            let mut rx = rc.right - sc(12);
            if let Some(&(xr, xa)) = rs.iter().find(|(_, b)| *b == Act::MenuClose(i)) {
                if lit {
                    SelectObject(dc, f_gs);
                    text(dc, "\u{E711}", xr, if hot(xa) { rgb(255, 255, 255) } else { mix(rgb(255, 255, 255), pal().accent, 0.35) }, DT_CENTER);
                }
                rx = xr.left - sc(6);
            }
            SelectObject(dc, f_small);
            if !it.hint.is_empty() {
                text(dc, &it.hint, RECT { left: lx, right: rx, ..rc }, if lit { mix(rgb(255, 255, 255), pal().accent, 0.25) } else { pal().dim }, DT_RIGHT);
            }
            SelectObject(dc, f_txt);
            let col = if it.danger { BAD } else { pal().text };
            text(dc, &it.label, RECT { left: lx, right: rx - match it.hint.chars().count() { 0 => 0, 1..=2 => sc(20), _ => sc(96) }, ..rc }, ink(col), DT_LEFT);
        }
    });
}
