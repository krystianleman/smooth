//! Win+Tab without Explorer: every desktop with its windows, one below the other.
use crate::state::*;
use crate::ui::*;
use smooth_core::i18n::tr;
use smooth_core::rect;

const PAD: f32 = 16.0;
const HEAD: f32 = 30.0;
/// The names of the desktops, on the left.
const NAMES: f32 = 132.0;
/// Around the windows of a desktop, and between two of them.
const EDGE: f32 = 6.0;
const GAP: f32 = 8.0;
const EMPTY: f32 = 34.0;

/// How the windows are laid out: so many next to each other, each this big. Pictures that would be too small are left out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Grid {
    cols: usize,
    w: f32,
    h: f32,
    pictures: bool,
}
impl Grid {
    fn rows(&self, n: usize) -> usize {
        n.div_ceil(self.cols)
    }
    /// Height of a desktop with `n` windows.
    fn lane(&self, n: usize) -> f32 {
        2.0 * EDGE + if n == 0 { EMPTY } else { self.rows(n) as f32 * self.h }
    }
}

fn grid(lanes: &[usize], ctx: Ctx) -> Grid {
    let most = lanes.iter().copied().max().unwrap_or(0).max(1);
    let empty = lanes.iter().filter(|n| **n == 0).count() as f32;
    let wide = ctx.w * 0.88 - 2.0 * PAD - NAMES - 2.0 * EDGE;
    let high = ctx.h * 0.8 - 2.0 * PAD - lanes.len() as f32 * (2.0 * EDGE + GAP) - empty * EMPTY;
    let tall = |cols: usize| high / lanes.iter().map(|n| n.div_ceil(cols)).sum::<usize>().max(1) as f32;
    let width = |cols: usize| (wide / cols as f32).min(280.0).min((tall(cols) - HEAD) * 1.6);
    let best = (1..=most.min(9)).map(width).fold(0.0, f32::max);
    if best >= 110.0 {
        // Rather next to each other than below, for a little less size.
        let cols = (1..=most.min(9)).rfind(|c| width(*c) >= best * 0.9).unwrap_or(1);
        let w = width(cols);
        return Grid { cols, w, h: w / 1.6 + HEAD, pictures: true };
    }
    let cols = ((wide / 200.0) as usize).clamp(1, most);
    Grid { cols, w: (wide / cols as f32).min(280.0), h: tall(cols).min(HEAD), pictures: false }
}

fn counts(st: &State) -> Vec<usize> {
    st.desktops.iter().map(|d| d.windows.len()).collect()
}

pub fn size(st: &State, ctx: Ctx) -> (f32, f32) {
    let lanes = counts(st);
    let g = grid(&lanes, ctx);
    let across = lanes.iter().copied().max().unwrap_or(0).clamp(1, g.cols);
    let high: f32 = lanes.iter().map(|n| g.lane(*n) + GAP).sum();
    (2.0 * PAD + NAMES + 2.0 * EDGE + (across as f32 * g.w).max(300.0), 2.0 * PAD + (high - GAP).max(EMPTY))
}

/// Everything that can be chosen, in the order in which it is drawn: a desktop itself, then its windows.
pub fn choices(st: &State) -> Vec<(u128, isize)> {
    st.desktops.iter().flat_map(|d| std::iter::once((d.id, 0)).chain(d.windows.iter().map(|w| (d.id, w.0.hwnd)))).collect()
}

pub fn draw(ui: &mut Ui) {
    let (st, c) = (ui.st, ui.c);
    let mut a = ui.p.area().inset(PAD, PAD);
    let g = grid(&counts(st), ui.ctx);
    let mut at = 0;
    for d in &st.desktops {
        let lane = a.cut_top(g.lane(d.windows.len()));
        a.cut_top(GAP);
        ui.p.fill(lane, 16.0, if d.here { c.accent.alpha(0.1) } else { c.card });
        let mut inside = lane.inset(EDGE, EDGE);
        let name = inside.cut_left(NAMES);
        let head = rect(name.x, name.y, name.w - 8.0, HEAD.min(name.h));
        choice(ui, head, at, &d.name, Act::Desktop(d.id, 0), 10.0);
        ui.text(&d.name, head.inset(10.0, 0.0), 13.0, 600, if d.here { c.accent } else { c.text });
        at += 1;
        if d.windows.is_empty() {
            let unknown = st.desktops_blind && !d.here;
            ui.text(if unknown { tr("Windows does not say what is open here") } else { tr("No windows") }, inside.inset(8.0, 0.0), 12.0, 400, c.faint);
        }
        for (i, (win, app)) in d.windows.iter().enumerate() {
            let r = rect(inside.x + (i % g.cols) as f32 * g.w, inside.y + (i / g.cols) as f32 * g.h, g.w, g.h);
            let r = if g.pictures { r.inset(3.0, 3.0) } else { r.inset(3.0, 1.0) };
            let on = choice(ui, r, at, &win.title, Act::Desktop(d.id, win.hwnd), 12.0);
            at += 1;
            let mut t = if g.pictures { rect(r.x + 9.0, r.y + 3.0, r.w - 16.0, 22.0) } else { r.inset(9.0, 0.0) };
            ui.picture(&IconRef::App(app.clone()), t.cut_left(17.0).center(16.0, 16.0));
            t.cut_left(7.0);
            ui.text(&win.title, t, 12.0, if on { 600 } else { 400 }, if on { c.text } else { c.dim });
            if g.pictures {
                let shot = rect(r.x + 6.0, r.y + 27.0, r.w - 12.0, r.h - 33.0);
                ui.p.fill(shot, 9.0, c.card);
                // Whatever Windows has no picture of shows this.
                ui.picture(&IconRef::App(app.clone()), shot.center(40.0, 40.0));
                ui.out.thumbs.push((win.hwnd, shot));
            }
        }
    }
}
/// One of the things to choose from; is it the chosen one?
fn choice(ui: &mut Ui, r: smooth_core::Rect, at: usize, label: &str, act: Act, radius: f32) -> bool {
    let on = at == ui.st.selected;
    if on {
        ui.out.ring = Some((r, radius));
    }
    let s = ui.spot(r, label, radius, act);
    s.role = Role::Radio(on);
    s.glow = None;
    on
}

#[cfg(test)]
mod tests {
    use super::*;
    fn high(lanes: &[usize], g: &Grid) -> f32 {
        2.0 * PAD + lanes.iter().map(|n| g.lane(*n) + GAP).sum::<f32>()
    }
    #[test]
    fn any_number_of_windows_and_desktops_fits_the_screen() {
        for (w, h) in [(1920.0, 1080.0), (1366.0, 768.0), (1080.0, 1920.0), (2560.0, 1440.0)] {
            let ctx = Ctx { apps: 0, monitor: 0, w, h };
            for desktops in 1..=8 {
                for windows in 0..50 {
                    // As many as possible on the first one, and spread evenly.
                    let mut first = vec![1; desktops];
                    first[0] = windows;
                    let even: Vec<usize> = (0..desktops).map(|i| (windows + i) / desktops).collect();
                    for lanes in [first, even] {
                        let g = grid(&lanes, ctx);
                        let across = lanes.iter().copied().max().unwrap().clamp(1, g.cols) as f32 * g.w;
                        assert!(across + 2.0 * (PAD + EDGE) + NAMES <= w * 0.9, "{lanes:?} on {w}x{h}: {g:?}");
                        assert!(high(&lanes, &g) <= h * 0.8 + GAP + 0.5, "{lanes:?} on {w}x{h}: {g:?}");
                        assert!(g.h >= 18.0, "{lanes:?} on {w}x{h}: {g:?}");
                    }
                }
            }
        }
    }
    #[test]
    fn a_few_windows_have_pictures_and_stand_next_to_each_other() {
        let ctx = Ctx { apps: 0, monitor: 0, w: 1920.0, h: 1080.0 };
        let g = grid(&[4, 2], ctx);
        assert!(g.pictures && g.cols == 4 && g.w > 240.0, "{g:?}");
        assert!(!grid(&[20, 20, 20, 20, 20], Ctx { h: 768.0, w: 1366.0, ..ctx }).pictures);
    }
    #[test]
    fn what_is_drawn_is_what_can_be_chosen() {
        use windows::Win32::System::WinRT::*;
        // The compositor wants one on its thread.
        let bytes = size_of::<DispatcherQueueOptions>() as u32;
        let queue = DispatcherQueueOptions { dwSize: bytes, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_STA };
        let _queue = unsafe { CreateDispatcherQueueController(queue) }.unwrap();
        let look = smooth_platform::util::SystemLook { dark: true, transparency: true, animations: true, h24: true, language: "en", accent: None };
        let mut st = State::new(Default::default(), look);
        let win = |hwnd| {
            let none = String::new;
            (smooth_platform::wins::Win { hwnd, title: "Files".into(), aumid: none(), exe: none(), pid: 1, minimized: false, monitor: 0 }, none())
        };
        st.desktops = vec![
            Lane { id: 7, name: "One".into(), here: true, windows: vec![win(1), win(2)] },
            Lane { id: 8, name: "Two".into(), here: false, windows: vec![] },
            Lane { id: 9, name: "Three".into(), here: false, windows: vec![win(3)] },
        ];
        assert_eq!(choices(&st), [(7, 0), (7, 1), (7, 2), (8, 0), (9, 0), (9, 3)]);
        let ctx = Ctx { apps: 0, monitor: 0, w: 1920.0, h: 1080.0 };
        let (w, h) = size(&st, ctx);
        let (mut shown, mut places) = (vec![], vec![]);
        let gfx = smooth_compose::Gfx::new().unwrap();
        gfx.offscreen(w.ceil() as u32, h.ceil() as u32, 1.0, |p| {
            p.inner(rect(0.0, 0.0, w, h), |p| {
                let mut ui = Ui::new(p, &st, ctx);
                draw(&mut ui);
                shown = ui.out.spots.iter().filter_map(|s| if let Act::Desktop(d, w) = s.act { Some((d, w)) } else { None }).collect();
                places = ui.out.spots.iter().map(|s| s.r).collect();
            })
        })
        .unwrap();
        assert_eq!(shown, choices(&st));
        let inside = |r: &smooth_core::Rect| r.x >= PAD && r.y >= PAD && r.right() <= w - PAD + 0.5 && r.bottom() <= h - PAD + 0.5;
        assert!(places.iter().all(inside), "{places:?} in {w}x{h}");
    }
}
