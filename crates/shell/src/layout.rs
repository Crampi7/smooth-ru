//! Where the islands of one screen go.
use crate::state::State;
use crate::ui::Ctx;
use crate::views::bar;
use smooth_compose::painter::Shared;
use smooth_core::config::{Edge, Island};
use smooth_core::layout::{fit_apps, grow, row, Item, Placed};
use smooth_core::{rect, Rect};
use std::cmp::Ordering;

pub const MARGIN: f32 = 8.0;

/// Try real widget widths in order of importance. Saved widths are upper bounds.
/// Use the same painter for measuring and drawing, including localized labels.
fn make_room(st: &State, sh: &Shared, ctx: &mut Ctx, items: &mut [Item<Island>], mut need: f32, reserve: f32) {
    use Island::*;
    if need <= 0.0 { return; }
    const LESS_DETAIL: &[Island] = &[Github, ScreenTime, Wallpaper, Network, Ai, Disk, Cpu, Memory];
    const MINIMAL: &[Island] = &[Github, ScreenTime, Wallpaper, Ai, Cpu, Disk, Memory, Network];
    let mut shrink = |kind, stage, remaining: &mut f32| {
        let Some(item) = items.iter_mut().find(|i| i.kind == kind) else { return };
        if ctx.fit.stage(st, kind) >= stage { return; }
        let mut trial = *ctx;
        trial.fit.set(kind, stage);
        let width = bar::size(st, sh, trial, kind).0;
        if width < item.w {
            *remaining -= item.w - width;
            item.w = width;
            ctx.fit = trial.fit;
        }
    };
    for stage in [1, 2] {
        // Prefer widgets the user has not explicitly sized.
        for manual in [false, true] {
            for &kind in if stage == 1 { LESS_DETAIL } else { MINIMAL } {
                if st.cfg.bar.widths.contains_key(&kind) != manual { continue; }
                shrink(kind, stage, &mut need);
                if need <= 0.0 { return; }
            }
        }
        if stage == 1 {
            for (kind, next) in [(Status, 1), (Pill, 1), (Status, 2)] {
                shrink(kind, next, &mut need);
                if need <= 0.0 { return; }
            }
        }
    }
    // Keep the track title when the remaining icons can go in More.
    if need > reserve { shrink(Pill, 2, &mut need); }
}

/// Places in units of the interface, on a screen of `w`×`h` such units. Fills in `ctx.apps`.
/// `grown`: an island that has turned into a panel of that size; the others make room for it.
pub fn islands(st: &State, sh: &Shared, ctx: &mut Ctx, grown: Option<(Island, (f32, f32))>) -> Vec<(Island, Rect)> {
    let m = bar::metrics(st);
    // Always start at the user's preferred sizes, including after a display
    // change or after closing an app. Never store a computed width in Config.
    ctx.fit = Default::default();
    let mut order = st.cfg.bar.order.clone();
    if st.shot.is_some() && !order.contains(&Island::Capture) {
        let at = order.iter().position(|i| *i == Island::Pill).unwrap_or(0);
        order.insert((at + 1).min(order.len()), Island::Capture);
    }
    if !st.cfg.look.greeting && matches!(st.pill(), crate::state::Pill::Idle) && !matches!(grown, Some((Island::Pill, _))) {
        order.retain(|i| *i != Island::Pill);
    }
    order.sort_by_key(|i| st.cfg.bar.anchor(*i));
    let mid = order.iter().position(|i| *i == Island::Pill).unwrap_or(0);
    let mut items: Vec<_> = order.iter().map(|i| Item { kind: *i, w: if *i == Island::Apps { 0.0 } else { bar::size(st, sh, *ctx, *i).0 } }).collect();
    // Keep the user's position in the order even when all favourite apps are closed.
    items.retain(|i| !matches!(i.kind, Island::Tray | Island::Capture) || i.w > 0.0);
    // The apps take what the others leave.
    let n = st.tasks_on(ctx.monitor).len();
    let start = 2.0 * bar::APP_PAD + m.slot;
    let available = ctx.w - MARGIN * 2.0;
    let others = |items: &[Item<Island>]| items.iter().filter(|i| i.kind != Island::Apps).map(|i| i.w + m.gap).sum::<f32>();
    if st.cfg.bar.auto_fit {
        let need = others(&items) + start + n as f32 * m.slot - available;
        // Room for at least four real icons, and More when needed.
        let reserve = n.saturating_sub(5) as f32 * m.slot;
        make_room(st, sh, ctx, &mut items, need, reserve);
    }
    let minimum = start + if n == 0 { 0.0 } else { m.slot };
    loop {
        let room = available - others(&items);
        ctx.apps = fit_apps(n, m.slot, start, room);
        if ctx.apps >= n.min(4) && room >= minimum {
            break;
        }
        // Too tight: apps matter more than the widgets, and those furthest from the pill go first.
        let far = |i: &Item<Island>| order.iter().position(|o| *o == i.kind).unwrap_or(mid).abs_diff(mid);
        let out = items.iter()
            .filter(|i| !i.kind.fixed() && i.kind != Island::Capture && !grown.is_some_and(|(owner, _)| i.kind == owner))
            .max_by_key(|i| {
                let expendable = match i.kind {
                    Island::Tray | Island::Gear => 0,
                    Island::Cpu | Island::Memory => 1,
                    Island::Network if ctx.fit.stage(st, i.kind) == 2 => 3,
                    _ => 2,
                };
                (expendable, far(i))
            }).map(|i| i.kind);
        if let Some(out) = out {
            items.retain(|i| i.kind != out);
            continue;
        }
        // Never clip the clock or lose the Start/More buttons, even on a
        // narrow portrait display. The screenshot is a temporary drag target.
        if room < minimum {
            let mut changed = false;
            for kind in [Island::Status, Island::Pill] {
                if ctx.fit.stage(st, kind) == 3 { continue; }
                let Some(item) = items.iter_mut().find(|i| i.kind == kind) else { continue };
                ctx.fit.set(kind, 3);
                item.w = bar::size(st, sh, *ctx, kind).0;
                changed = true;
                break;
            }
            if changed { continue; }
            if let Some(at) = items.iter().position(|i| i.kind == Island::Capture) {
                items.remove(at);
                continue;
            }
        }
        break;
    }
    for i in items.iter_mut().filter(|i| i.kind == Island::Apps) {
        let more = usize::from(ctx.apps < n);
        i.w = start + (ctx.apps + more) as f32 * m.slot;
    }
    let mut placed = row(&items, ctx.w, m.gap);
    if let Some((i, s)) = grown {
        // A panel stays over its island, and one from the side opens away from the pill.
        let at = order.iter().position(|o| *o == i).unwrap_or(mid);
        let hold = match at.cmp(&mid) {
            Ordering::Less => 1.0,
            Ordering::Equal => 0.5,
            Ordering::Greater => 0.0,
        };
        placed = grow(&placed, i, s.0, hold, ctx.w, m.gap, MARGIN);
    }
    // Place equal anchors as a group. Keep enough room for all remaining groups.
    let mut left = MARGIN;
    let mut remaining: f32 = placed.iter().map(|p| p.w + m.gap).sum();
    let mut a = 0;
    while a < placed.len() {
        let pos = st.cfg.bar.anchor(placed[a].kind);
        let b = a + placed[a..].iter().take_while(|p| st.cfg.bar.anchor(p.kind) == pos).count();
        let width = placed[a..b].iter().map(|p| p.w + m.gap).sum::<f32>() - m.gap;
        let wanted = match pos {
            0 => MARGIN,
            100 => ctx.w - MARGIN - width,
            _ => (ctx.w * pos as f32 / 100.0 - width / 2.0).round(),
        };
        left = wanted.clamp(left, (ctx.w - MARGIN - remaining + m.gap).max(left));
        for p in &mut placed[a..b] {
            p.x = left;
            left += p.w + m.gap;
            remaining -= p.w + m.gap;
        }
        a = b;
    }
    let bottom = st.cfg.bar.edge == Edge::Bottom;
    let line = if bottom { ctx.h - m.inset - m.pill / 2.0 } else { m.inset + m.pill / 2.0 };
    let place = |p: Placed<Island>| {
        let rest = if p.kind == Island::Pill { m.pill } else { m.height };
        let h = match grown {
            Some((i, s)) if i == p.kind => s.1,
            _ if p.kind == Island::Pill => bar::pill_height(st),
            _ => m.height,
        };
        // Panels grow away from the edge.
        (p.kind, rect(p.x, if bottom { line + rest / 2.0 - h } else { line - rest / 2.0 }, p.w, h))
    };
    placed.into_iter().map(place).collect()
}

/// Keep the whole row clear, even when a notification makes the pill taller.
pub fn popover(st: &State, ctx: Ctx, from: Rect, size: (f32, f32)) -> Rect {
    let gap = if st.cfg.bar.magnify { 16.0 } else { 10.0 };
    let inset = MARGIN + bar::pill_height(st) + gap;
    let w = size.0.min((ctx.w - 2.0 * MARGIN).max(1.0));
    let h = size.1.min((ctx.h - inset - MARGIN).max(1.0));
    let x = (from.cx() - w / 2.0).clamp(MARGIN, (ctx.w - w - MARGIN).max(MARGIN));
    let y = if st.cfg.bar.edge == Edge::Bottom { ctx.h - inset - h } else { inset };
    rect(x, y, w, h)
}

/// A panel of size `s` that floats next to `from`, away from the edge.
pub fn above(st: &State, ctx: Ctx, from: Rect, s: (f32, f32), gap: f32) -> Rect {
    let x = (from.cx() - s.0 / 2.0).clamp(MARGIN, (ctx.w - s.0 - MARGIN).max(MARGIN));
    let m = bar::metrics(st);
    let extent = m.inset + (m.pill + m.height) / 2.0;
    let y = if st.cfg.bar.edge == Edge::Bottom { from.y.min(ctx.h - extent) - gap - s.1 } else { from.bottom().max(extent) + gap };
    rect(x, y.clamp(MARGIN, (ctx.h - s.1 - MARGIN).max(MARGIN)), s.0, s.1)
}
/// Keep Start attached to the first button even when the music title changes.
pub fn start_rect(st: &State, ctx: Ctx, apps: Rect, size: (f32, f32)) -> Rect {
    let a = bar::start_button(st, apps);
    let extent = bar::metrics(st).extent();
    let w = size.0.min((ctx.w - 2.0 * MARGIN).max(1.0));
    let h = size.1.min((ctx.h - extent - 2.0 * MARGIN).max(1.0));
    let x = a.x.clamp(MARGIN, (ctx.w - w - MARGIN).max(MARGIN));
    let y = if st.cfg.bar.edge == Edge::Bottom { ctx.h - extent - MARGIN - h } else { extent + MARGIN };
    rect(x, y, w, h)
}
/// A menu at a point: beside the pointer, or next to the bar, never off the screen.
pub fn at(st: &State, ctx: Ctx, x: f32, y: f32, s: (f32, f32)) -> Rect {
    let bottom = st.cfg.bar.edge == Edge::Bottom;
    let strip = bar::metrics(st).strip();
    if if bottom { y > ctx.h - strip } else { y < strip } {
        return above(st, ctx, rect(x, if bottom { ctx.h - strip } else { strip }, 0.0, 0.0), s, 4.0);
    }
    let top = if y + s.1 > ctx.h - MARGIN { y - s.1 } else { y };
    rect(x.clamp(MARGIN, (ctx.w - s.0 - MARGIN).max(MARGIN)), top.clamp(MARGIN, (ctx.h - s.1 - MARGIN).max(MARGIN)), s.0, s.1)
}
pub fn middle(ctx: Ctx, s: (f32, f32)) -> Rect {
    rect(((ctx.w - s.0) / 2.0).round(), ((ctx.h - s.1) / 2.0 - 12.0).max(MARGIN).round(), s.0, s.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_compose::Gfx;
    fn screen(w: f32, h: f32) -> (Ctx, State) {
        let look = smooth_platform::util::SystemLook { dark: true, transparency: true, animations: true, h24: true, accent: None, language: smooth_core::config::Lang::En };
        (Ctx { fit: Default::default(), apps: 0, monitor: 0, w, h }, State::new(Default::default(), look))
    }
    fn shared() -> Shared {
        Gfx::fonts().unwrap()
    }
    #[test]
    #[ignore = "local timing benchmark"]
    fn measure_bar_layout() {
        let sh = shared();
        let mut st = crowd();
        for w in [1280., 1920.] {
            let (mut ctx, _) = screen(w, 1080.);
            let mut runs = Vec::new();
            for _ in 0..7 {
                let start = std::time::Instant::now();
                for n in 0..5000 {
                    st.stats.cpu = (n % 101) as f32 / 100.;
                    std::hint::black_box(islands(&st, &sh, &mut ctx, None));
                }
                runs.push(start.elapsed() / 5000);
            }
            runs.sort();
            println!("{w}: {:?} per layout", runs[3]);
        }
    }

    fn crowd() -> State {
        use Island::*;
        use smooth_core::stash::{Picture, StashKind};
        let mut st = crate::render::demo(true, None, None);
        st.cfg.bar.order = vec![Memory, Cpu, Disk, Network, Apps, Pill, Gear, Status];
        st.code = None;
        let p = Picture { w: 1920, h: 1080, bytes: 42, shot: true };
        st.stash.push(StashKind::Image("demo.png".into()), 1, Some(p));
        st.shot = Some(crate::state::Shot {
            id: st.stash.items[0].id,
            until: std::time::Instant::now() + std::time::Duration::from_secs(60),
            away: false,
        });
        st
    }

    #[test]
    fn fitting_keeps_apps_music_and_screenshot_on_a_laptop() {
        let sh = shared();
        let mut st = crowd();
        let (mut ctx, _) = screen(1280.0, 720.0);
        let row = islands(&st, &sh, &mut ctx, None);
        assert_eq!(ctx.apps, st.tasks.len());
        assert_eq!(row.len(), st.cfg.bar.order.len() + 1);
        assert!(row.iter().any(|(i, r)| *i == Island::Capture && r.w > 40.0));
        assert!(ctx.fit.stage(&st, Island::Pill) < 2);
        st.cfg.bar.auto_fit = false;
        let old = islands(&st, &sh, &mut ctx, None);
        assert!(ctx.apps < st.tasks.len() || old.len() < row.len());
        assert_eq!(ctx.fit, Default::default());
    }

    #[test]
    fn each_screen_recovers_its_own_layout_after_apps_close() {
        let sh = shared();
        let mut st = crowd();
        st.cfg.bar.widths.insert(Island::Cpu, 2);
        let cfg = st.cfg.clone();
        let (mut main, _) = screen(1920.0, 1080.0);
        let full = islands(&st, &sh, &mut main, None);
        let m = bar::metrics(&st);
        let exact = full.iter().map(|(_, r)| r.w + m.gap).sum::<f32>() - m.gap + 2.0 * MARGIN;
        let mut side = Ctx { w: exact - 20.0, monitor: 1, ..main };
        islands(&st, &sh, &mut side, None);
        assert_ne!(side.fit, main.fit);
        assert_eq!(side.apps, st.tasks.len());
        assert_eq!(islands(&st, &sh, &mut main, None), full);
        st.tasks.pop();
        islands(&st, &sh, &mut side, None);
        assert_eq!(side.fit, main.fit);
        assert_eq!(side.fit.stage(&st, Island::Cpu), 2);
        assert_eq!(st.cfg, cfg);
    }

    #[test]
    fn automatic_sizes_match_drawn_widths_and_keep_start_and_clock_in_bounds() {
        let sh = shared();
        let mut st = crowd();
        let task = st.tasks[0].clone();
        let (mut ctx, _) = screen(1920.0, 1080.0);
        for n in [0, 1, 4, 5, 8, 40] {
            st.tasks.resize(n, task.clone());
            for edge in [Edge::Top, Edge::Bottom] {
                st.cfg.bar.edge = edge;
                for w in [320., 375., 400., 480., 540., 640., 800., 960., 1024., 1280., 1366., 1536., 1920., 2560.] {
                    ctx.w = w;
                    let row = islands(&st, &sh, &mut ctx, None);
                    assert!(ctx.apps <= n);
                    for i in [Island::Apps, Island::Pill, Island::Status] {
                        assert!(row.iter().any(|(k, _)| *k == i));
                    }
                    let mut left = MARGIN;
                    for (i, r) in row {
                        assert!(r.x >= left && r.right() <= w - MARGIN, "{i:?} {r:?} on {w}, {n} tasks");
                        assert_eq!(r.w, bar::size(&st, &sh, ctx, i).0, "{i:?} on {w}");
                        left = r.right() + bar::metrics(&st).gap;
                    }
                }
            }
        }
    }

    #[test]
    fn changing_load_does_not_push_an_app_into_more() {
        let sh = shared();
        let (mut ctx, _) = screen(1920.0, 1080.0);
        let mut st = crowd();
        st.cfg.bar.disk = smooth_core::config::DiskShows::Activity;
        for v in [0.0, 0.09, 0.99, 1.0] {
            let before = islands(&st, &sh, &mut ctx, None);
            st.stats.cpu = v;
            st.stats.mem_used = (v * st.stats.mem_total as f32) as u64;
            st.stats.disks[0].busy = v;
            if let Some(b) = st.battery.as_mut() { b.percent = (v * 100.0) as _; }
            assert_eq!(before, islands(&st, &sh, &mut ctx, None));
        }
    }

    #[test]
    fn sizes_decrease_for_each_widget() {
        let sh = shared();
        let (ctx, mut st) = screen(1920.0, 1080.0);
        for i in [Island::Memory, Island::Cpu, Island::Disk, Island::Network, Island::Wallpaper, Island::Github] {
            let sizes = [0,1,2].map(|stage| {
                st.cfg.bar.widths.insert(i, stage);
                bar::size(&st, &sh, ctx, i).0
            });
            assert!(sizes[0] > sizes[1] && sizes[1] > sizes[2], "{i:?}: {sizes:?}");
        }
    }
    #[test]
    fn light_flyouts_keep_a_legible_dark_bar() {
        use smooth_core::config::BarBackground;
        use crate::state::What;
        let (_, mut st) = screen(1920.0, 1080.0);
        st.pal = smooth_core::color::Palette::new(false, st.accent, st.cfg.look.tint);
        for &bg in BarBackground::ALL {
            st.cfg.bar.background = bg;
            assert_eq!(bar::palette(&st, &What::Island(Island::Apps)).dark, bg.color().is_some());
            assert!(!bar::palette(&st, &What::Start).dark);
        }
    }
    #[test]
    fn capsule_tints_follow_background_but_flyouts_keep_their_theme() {
        use smooth_core::config::BarBackground;
        use crate::state::What;
        let (_, mut st) = screen(1920.0, 1080.0);
        for &bg in BarBackground::ALL {
            st.cfg.bar.background = bg;
            let p = bar::palette(&st, &What::Island(Island::Pill));
            if let Some(base) = bg.color() {
                assert_eq!(p.solid, base);
                assert_eq!((p.tint.0.a, p.tint.1.a), (1.0, 1.0));
                assert!(p.rim.b > p.tint.0.b && p.tint.0.b > p.tint.1.b && p.tint.1.b > base.b);
            } else {
                assert_eq!(p.tint, st.pal.tint);
            }
            assert_eq!(bar::palette(&st, &What::Home).tint, st.pal.tint);
        }
    }
    #[test]
    fn work_area_tracks_the_edge_on_each_display() {
        let sh = shared();
        for (w, h, scale) in [(1920.0, 1080.0, 1.0), (1366.0, 768.0, 1.0), (1920.0, 1080.0, 1.25), (2560.0, 1440.0, 1.5), (3840.0, 2160.0, 2.0)] {
            let (mut ctx, mut st) = screen(w / scale, h / scale);
            for compact in [true, false] {
                st.cfg.bar.compact = compact;
                let m = bar::metrics(&st);
                assert_eq!(m.background_px(scale), (m.strip() * scale).round() + 1.0);
                assert_eq!(m.strip(), if compact { 48.0 } else { 58.0 });
                for edge in [Edge::Top, Edge::Bottom] {
                    st.cfg.bar.edge = edge;
                    let row = islands(&st, &sh, &mut ctx, None);
                    for (kind, r) in row {
                        let margin = if edge == Edge::Top { r.y } else { ctx.h - r.bottom() };
                        let distance = margin + r.h;
                        assert!(margin >= m.inset - 0.001 && distance <= m.extent() + 0.001);
                        assert!((distance * scale).ceil() <= (m.strip() * scale).round());
                        if kind == Island::Pill {
                            assert!((margin - m.inset).abs() < 0.001);
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn start_tracks_its_button_not_music() {
        let (ctx, mut st) = screen(1920.0, 1080.0);
        let full = bar::metrics(&st);
        st.cfg.bar.compact = false;
        let old = bar::metrics(&st);
        assert_eq!((full.height, full.pill, full.slot, full.gap), (old.height, old.pill, old.slot, old.gap));
        st.cfg.bar.compact = true;
        assert_eq!(crate::overlay::grows_from(&st, &crate::state::What::Start), None);
        for edge in [Edge::Top, Edge::Bottom] {
            st.cfg.bar.edge = edge;
            for x in [8.0, 550.0, 920.0, 1820.0] {
                let apps = rect(x, 0.0, 90.0, full.height);
                for size in [(640.0, 650.0), (800.0, 500.0), (800.0, 1070.0)] {
                    let r = start_rect(&st, ctx, apps, size);
                    assert!(r.x >= MARGIN && r.right() <= ctx.w - MARGIN);
                    assert!(r.y >= MARGIN && r.bottom() <= ctx.h - MARGIN);
                    if (500.0..=1000.0).contains(&x) { assert_eq!(r.x, bar::start_button(&st, apps).x); }
                    if edge == Edge::Bottom { assert!(r.bottom() < ctx.h - full.strip()); }
                    else { assert!(r.y > full.strip()); }
                }
            }
        }
    }
    #[test]
    fn tray_only_takes_space_for_visible_pins() {
        let sh = shared();
        let (mut ctx, mut st) = screen(1920.0, 1080.0);
        let original = islands(&st, &sh, &mut ctx, None);
        st.cfg.bar.toggle_tray_pin("app:chat:1");
        assert_eq!(islands(&st, &sh, &mut ctx, None), original);
        let mut icon = smooth_platform::tray::Icon::default();
        icon.pin_key = "app:chat:1".into();
        icon.image = Some(smooth_platform::image::Pixels { w: 1, h: 1, bgra: vec![255; 4] }.into());
        st.tray.push(icon);
        let shown = islands(&st, &sh, &mut ctx, None);
        assert!(shown.iter().any(|(i, r)| *i == Island::Tray && r.w > 0.0));
        st.tray[0].hidden = true;
        assert_eq!(islands(&st, &sh, &mut ctx, None), original);
        st.tray[0].hidden = false;
        assert_eq!(islands(&st, &sh, &mut ctx, None), shown);
        for i in 2..=30 {
            let mut other = st.tray[0].clone();
            other.pin_key = format!("app:chat:{i}");
            st.cfg.bar.toggle_tray_pin(&other.pin_key);
            st.tray.push(other);
        }
        let width = bar::size(&st, &sh, ctx, Island::Tray).0;
        assert!(width > 42.0 && width <= ctx.w * 0.2);
    }

    #[test]
    fn idle_greeting_disappears_and_music_returns() {
        let sh = shared();
        let (mut ctx, mut st) = screen(1920.0, 1080.0);
        assert!(st.cfg.look.greeting);
        assert!(islands(&st, &sh, &mut ctx, None).iter().any(|i| i.0 == Island::Pill));
        st.cfg.look.greeting = false;
        for playing in [false, true, false] {
            st.sound.yandex_browser = playing;
            let v = islands(&st, &sh, &mut ctx, None);
            assert_eq!(v.iter().any(|i| i.0 == Island::Pill), playing);
        }
    }

    #[test]
    fn neighbours_make_room_for_an_open_panel() {
        let sh = shared();
        for (w, h) in [(1920.0, 1080.0), (2560.0, 1440.0), (1366.0, 768.0), (1080.0, 1920.0)] {
            for grown in [None, Some((Island::Pill, (456.0, 700.0))), Some((Island::Status, (384.0, 500.0)))] {
                let (mut ctx, mut st) = screen(w, h);
                st.sound.yandex_browser = true;
                let v = islands(&st, &sh, &mut ctx, grown);
                assert!(v.iter().any(|i| i.0 == Island::Pill));
                if let Some((i, s)) = grown {
                    let r = v.iter().find(|x| x.0 == i).unwrap().1;
                    assert_eq!((r.w, r.h), s);
                }
                for (i, r) in &v {
                    assert!(r.x >= 0.0 && r.right() <= w && r.y >= 0.0 && r.bottom() <= h, "{i:?} {r:?} on {w}x{h}");
                }
            }
        }
    }
    #[test]
    fn anchors_survive_resizing_and_save() {
        let sh = shared();
        let mut st = screen(0.0, 0.0).1;
        st.cfg = smooth_core::config::Config::parse("[bar]\norder=['cpu','apps','pill','status']");
        assert!(st.cfg.bar.order.contains(&Island::Gear));
        st.cfg.bar.anchors.insert(Island::Cpu, 0);
        assert_eq!(st.cfg.bar.anchor(Island::Status), 100);
        for width in [1080.0, 1366.0, 1920.0, 2560.0] {
            let mut ctx = screen(width, 900.0).0;
            let v = islands(&st, &sh, &mut ctx, None);
            assert_eq!(v[0].1.x, MARGIN);
            assert_eq!(v.last().unwrap().1.right(), width - MARGIN);
            assert!(v.windows(2).all(|p| p[0].1.right() < p[1].1.x));
        }
    }
    #[test]
    fn popovers_clear_the_bar_on_both_edges() {
        let sh = shared();
        for (w, h) in [(1920.0, 1080.0), (1366.0, 768.0), (800.0, 600.0), (540.0, 960.0)] {
            let (mut ctx, mut st) = screen(w, h);
            for edge in [Edge::Bottom, Edge::Top] {
                st.cfg.bar.edge = edge;
                let row = islands(&st, &sh, &mut ctx, None);
                for (_, from) in &row {
                    for size in [(640.0, 740.0), (800.0, 478.0), (384.0, 500.0)] {
                        let r = popover(&st, ctx, *from, size);
                        assert!(r.x >= MARGIN && r.right() <= w - MARGIN && r.y >= MARGIN && r.bottom() <= h - MARGIN, "{r:?} on {w}x{h}");
                        for (_, island) in &row {
                            match edge {
                                Edge::Bottom => assert!(r.bottom() + 10.0 <= island.y),
                                Edge::Top => assert!(r.y >= island.bottom() + 10.0),
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn start_and_search_share_an_anchor() {
        let (ctx, mut st) = screen(1920.0, 1080.0);
        st.cfg.bar.magnify = false;
        let button = rect(902.0, 1033.0, 36.0, 32.0);
        for size in [(640.0, 615.0), (800.0, 478.0)] {
            let r = popover(&st, ctx, button, size);
            assert_eq!((r.w, r.h), size);
            assert_eq!(r.cx(), button.cx());
            assert_eq!(r.bottom(), ctx.h - MARGIN - bar::metrics(&st).pill - 10.0);
        }
    }
    #[test]
    fn a_full_bar_gives_up_widgets_before_apps() {
        let sh = shared();
        let mut st = screen(0.0, 0.0).1;
        st.sound.yandex_browser = true;
        st.cfg.bar.order = Island::ALL.to_vec();
        st.cfg.bar.anchors.clear();
        for w in [1920.0, 1366.0, 1080.0, 800.0] {
            let mut ctx = screen(w, 900.0).0;
            let v = islands(&st, &sh, &mut ctx, None);
            for must in [Island::Pill, Island::Status, Island::Apps] {
                assert!(v.iter().any(|i| i.0 == must), "{must:?} on {w}");
            }
            let (first, last) = (v[0].1, v[v.len() - 1].1);
            assert!(first.x >= MARGIN && (first.x - (w - last.right())).abs() <= 1.0, "{first:?} {last:?} on {w}");
        }
    }
    #[test]
    fn panels_and_menus_stay_on_the_screen() {
        let (ctx, st) = screen(1366.0, 768.0);
        for x in [0.0, 700.0, 1366.0] {
            let r = above(&st, ctx, rect(x, 720.0, 40.0, 40.0), (400.0, 600.0), 10.0);
            assert!(r.x >= MARGIN && r.right() <= ctx.w - MARGIN && r.y >= MARGIN && r.bottom() < 720.0);
            let r = at(&st, ctx, x, 767.0, (200.0, 300.0));
            assert!(r.x >= MARGIN && r.right() <= ctx.w - MARGIN && r.bottom() <= ctx.h);
        }
    }
}
