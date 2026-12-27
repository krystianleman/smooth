//! Who keeps a strip of a screen for itself, and what that leaves for maximised windows. Explorer looks after this;
//! as the shell without Explorer we do.
//!
//! The registry of other programs' bars is taken from WinRust (<https://github.com/HuhDept/WinRust>, `topbar/src/tray/appbar.rs`),
//! Copyright (c) 2026 Lemxy, used under the MIT licence: see `LICENSE-MIT-WinRust` next to this crate.

/// `left, top, right, bottom` in pixels of the desktop.
pub type Area = [i32; 4];

pub const LEFT: u32 = 0;
pub const TOP: u32 = 1;
pub const RIGHT: u32 = 2;
pub const BOTTOM: u32 = 3;

/// What `SHAppBarMessage` sends to the taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub hwnd: isize,
    pub callback: u32,
    pub edge: u32,
    pub rect: Area,
    pub param: i64,
    pub message: u32,
    /// The memory where the answer goes, and the process it was made for.
    pub shared: usize,
    pub pid: u32,
}
impl Request {
    /// Programs of 64 bits send 64 bytes, those of 32 bits a little less, with the last two fields closer together.
    pub fn parse(d: &[u8]) -> Option<Request> {
        if d.len() < 0x34 {
            return None;
        }
        let u = |at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap());
        let long = |at: usize| i64::from_le_bytes(d[at..at + 8].try_into().unwrap());
        let (shared, pid) = if d.len() >= 0x40 { (long(0x30) as usize, u(0x38)) } else { (u(0x2C) as usize, u(0x30)) };
        Some(Request {
            hwnd: u(0x04) as isize,
            callback: u(0x08),
            edge: u(0x0C),
            rect: [0x10, 0x14, 0x18, 0x1C].map(|at| u(at) as i32),
            param: long(0x20),
            message: u(0x28),
            shared,
            pid,
        })
    }
}

/// `free` without a strip along one of its edges. A strip that would leave nothing does not count.
pub fn without(free: Area, edge: u32, strip: Area) -> Area {
    let mut next = free;
    match edge {
        LEFT if strip[2] > strip[0] => next[0] = next[0].max(strip[2]).min(next[2]),
        RIGHT if strip[2] > strip[0] => next[2] = next[2].min(strip[0]).max(next[0]),
        TOP if strip[3] > strip[1] => next[1] = next[1].max(strip[3]).min(next[3]),
        BOTTOM if strip[3] > strip[1] => next[3] = next[3].min(strip[1]).max(next[1]),
        _ => {}
    }
    if next[0] < next[2] && next[1] < next[3] {
        next
    } else {
        free
    }
}

/// The place of a bar that asked for `wish`: as thick as it asked, at the edge of what is free.
pub fn at_edge(free: Area, edge: u32, wish: Area) -> Option<Area> {
    let ([al, at, ar, ab], [wl, wt, wr, wb]) = (free, wish);
    match edge {
        LEFT | RIGHT => {
            let w = (wr - wl).max(0).min((ar - al).max(0));
            let (top, bottom) = if wb > wt {
                let t = wt.max(at).min(ab);
                (t, wb.min(ab).max(t))
            } else {
                (at, ab)
            };
            Some(if edge == LEFT { [al, top, al + w, bottom] } else { [ar - w, top, ar, bottom] })
        }
        TOP | BOTTOM => {
            let h = (wb - wt).max(0).min((ab - at).max(0));
            let (left, right) = if wr > wl {
                let l = wl.max(al).min(ar);
                (l, wr.min(ar).max(l))
            } else {
                (al, ar)
            };
            Some(if edge == TOP { [left, at, right, at + h] } else { [left, ab - h, right, ab] })
        }
        _ => None,
    }
}

/// Where a maximised window goes when the area it was fitted to changes. Its frame hangs a little over the edges, and keeps
/// doing so. `None` if it did not fill the old area, or fills the new one already.
pub fn refit(window: Area, old: Area, new: Area) -> Option<Area> {
    /// More than the frame of a window at any scale.
    const FRAME: i32 = 40;
    if (0..4).any(|i| (window[i] - old[i]).abs() > FRAME) {
        return None;
    }
    let to: Area = std::array::from_fn(|i| window[i] + new[i] - old[i]);
    (to != window && to[0] < to[2] && to[1] < to[3]).then_some(to)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    screen: Area,
    edge: u32,
    rect: Area,
}
#[derive(Clone, Debug)]
struct Bar {
    hwnd: isize,
    callback: u32,
    place: Option<Place>,
}
/// Whom to tell that places have changed: window and message.
pub type Tell = Vec<(isize, u32)>;

/// All that is kept free on the screens: our own strips, which come first, and the bars of other programs in the order they came.
#[derive(Default)]
pub struct Bars {
    own: Vec<(isize, Place)>,
    bars: Vec<Bar>,
    /// Bars that hide by themselves. There is one for each edge of a screen.
    hiding: Vec<(Area, u32, isize)>,
}
impl Bars {
    /// Our own strip on a screen. Returns whom to tell.
    pub fn keep(&mut self, owner: isize, screen: Area, edge: u32, rect: Area) -> Tell {
        let place = Place { screen, edge, rect };
        match self.own.iter_mut().find(|o| o.0 == owner) {
            Some(o) if o.1 == place => return vec![],
            Some(o) => o.1 = place,
            None => self.own.push((owner, place)),
        }
        self.on(screen, 0, 0)
    }
    pub fn give_up(&mut self, owner: isize) -> Tell {
        let Some(i) = self.own.iter().position(|o| o.0 == owner) else { return vec![] };
        let screen = self.own.remove(i).1.screen;
        self.on(screen, 0, 0)
    }
    /// What is free on a screen for bar `hwnd`: all that ours and the bars before it leave. 0: what all of them leave.
    pub fn free(&self, hwnd: isize, screen: Area) -> Area {
        let own = self.own.iter().map(|o| &o.1);
        let before = self.bars.iter().take_while(|b| hwnd == 0 || b.hwnd != hwnd).filter_map(|b| b.place.as_ref());
        own.chain(before).filter(|p| p.screen == screen).fold(screen, |free, p| without(free, p.edge, p.rect))
    }
    /// `callback`: the message it wants to hear with. Only those programs make up for themselves, since we send it in our name
    /// and any other could make a window do something.
    pub fn add(&mut self, hwnd: isize, callback: u32) -> bool {
        const OF_PROGRAMS: std::ops::RangeInclusive<u32> = 0x400..=0xFFFF;
        if hwnd == 0 || callback != 0 && !OF_PROGRAMS.contains(&callback) || self.bars.iter().any(|b| b.hwnd == hwnd) {
            return false;
        }
        self.bars.push(Bar { hwnd, callback, place: None });
        true
    }
    pub fn remove(&mut self, hwnd: isize) -> Tell {
        self.hiding.retain(|h| h.2 != hwnd);
        let Some(i) = self.bars.iter().position(|b| b.hwnd == hwnd) else { return vec![] };
        self.bars.remove(i).place.map_or(vec![], |p| self.on(p.screen, 0, hwnd))
    }
    pub fn ask(&self, hwnd: isize, screen: Area, edge: u32, wish: Area) -> Option<Area> {
        at_edge(self.free(hwnd, screen), edge, wish)
    }
    /// Give a bar its place. `None` if it was never added.
    pub fn set(&mut self, hwnd: isize, screen: Area, edge: u32, wish: Area) -> Option<(Area, Tell)> {
        let i = self.bars.iter().position(|b| b.hwnd == hwnd)?;
        let rect = self.ask(hwnd, screen, edge, wish)?;
        let place = Place { screen, edge, rect };
        let old = self.bars[i].place.replace(place);
        if old == Some(place) {
            return Some((rect, vec![]));
        }
        let mut tell = self.on(screen, i + 1, hwnd);
        if let Some(p) = old.filter(|p| p.screen != screen) {
            tell.extend(self.on(p.screen, 0, hwnd));
        }
        Some((rect, tell))
    }
    /// The bar that hides at this edge, or 0.
    pub fn hiding(&self, screen: Area, edge: u32, alive: impl Fn(isize) -> bool) -> isize {
        self.hiding.iter().find(|h| h.0 == screen && h.1 == edge && alive(h.2)).map_or(0, |h| h.2)
    }
    pub fn hide(&mut self, screen: Area, edge: u32, hwnd: isize, on: bool, alive: impl Fn(isize) -> bool) -> bool {
        if edge > BOTTOM || on && (hwnd == 0 || ![0, hwnd].contains(&self.hiding(screen, edge, &alive))) {
            return false;
        }
        self.hiding.retain(|h| !(h.0 == screen && h.1 == edge && (h.2 == hwnd || !alive(h.2))));
        if on {
            self.hiding.push((screen, edge, hwnd));
        }
        true
    }
    /// Forget the bars whose windows are gone. `None` if there are none.
    pub fn bury(&mut self, alive: impl Fn(isize) -> bool) -> Option<Tell> {
        self.hiding.retain(|h| alive(h.2));
        let n = self.bars.len();
        let mut screens = vec![];
        self.bars.retain(|b| {
            let lives = alive(b.hwnd);
            screens.extend(b.place.filter(|_| !lives).map(|p| p.screen));
            lives
        });
        (n != self.bars.len()).then(|| screens.into_iter().flat_map(|s| self.on(s, 0, 0)).collect())
    }
    fn on(&self, screen: Area, from: usize, except: isize) -> Tell {
        self.bars.iter().skip(from).filter(|b| b.hwnd != except && b.callback != 0 && b.place.is_some_and(|p| p.screen == screen)).map(|b| (b.hwnd, b.callback)).collect()
    }
}

/// Win+D without Explorer.
#[derive(Default)]
pub struct Desktop {
    /// What the last press put away, front first.
    hidden: Vec<isize>,
    /// What was still open right after it, such as windows that do not answer.
    stayed: Vec<isize>,
}
#[derive(Debug, PartialEq)]
pub enum Press {
    /// Bring these back, in this order, so that the one that was in front is in front again.
    Back(Vec<isize>),
    /// Put these away, then say with `done` what is still open.
    Away(Vec<isize>),
}
impl Desktop {
    /// `open`: windows that can be seen, front first. `away`: is this one minimised, or gone?
    pub fn press(&mut self, open: &[isize], away: impl Fn(isize) -> bool) -> Press {
        let untouched = !self.hidden.is_empty() && self.hidden.iter().all(|h| away(*h)) && open.iter().all(|h| self.stayed.contains(h));
        if untouched || open.is_empty() {
            let back = std::mem::take(self).hidden;
            return Press::Back(back.into_iter().rev().collect());
        }
        Press::Away(open.to_vec())
    }
    pub fn done(&mut self, tried: Vec<isize>, open: Vec<isize>) {
        self.hidden = tried.into_iter().filter(|h| !open.contains(h)).collect();
        self.stayed = open;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The main screen, and one to the left of it with other measures.
    const MAIN: Area = [0, 0, 3840, 2160];
    const SIDE: Area = [-1920, 120, 0, 1200];

    fn wire(short: bool, hwnd: u32, edge: u32, rect: Area, message: u32, shared: u64, pid: u32) -> Vec<u8> {
        let mut d = vec![0u8; if short { 0x38 } else { 0x40 }];
        let mut put = |at: usize, v: &[u8]| d[at..at + v.len()].copy_from_slice(v);
        put(0, &0x28u32.to_le_bytes());
        put(4, &hwnd.to_le_bytes());
        put(8, &0x8001u32.to_le_bytes());
        put(0xC, &edge.to_le_bytes());
        for (i, v) in rect.iter().enumerate() {
            put(0x10 + i * 4, &v.to_le_bytes());
        }
        put(0x20, &(-7i64).to_le_bytes());
        put(0x28, &message.to_le_bytes());
        if short {
            put(0x2C, &(shared as u32).to_le_bytes());
            put(0x30, &pid.to_le_bytes());
        } else {
            put(0x30, &shared.to_le_bytes());
            put(0x38, &pid.to_le_bytes());
        }
        d
    }

    #[test]
    fn requests_of_both_kinds_of_programs_are_read() {
        let long = Request::parse(&wire(false, 0x8001_0020, TOP, SIDE, 3, 0x1234_5678_9ABC, 42)).unwrap();
        let want = Request { hwnd: 0x8001_0020, callback: 0x8001, edge: TOP, rect: SIDE, param: -7, message: 3, shared: 0x1234_5678_9ABC, pid: 42 };
        assert_eq!(long, want);
        let short = wire(true, 0x8001_0020, TOP, SIDE, 3, 0x1234, 42);
        assert_eq!(Request::parse(&short).unwrap(), Request { shared: 0x1234, ..want });
        assert_eq!(Request::parse(&short[..0x33]), None);
        assert_eq!(Request::parse(&[]), None);
    }
    #[test]
    fn our_strip_is_kept_on_both_screens() {
        let mut b = Bars::default();
        assert_eq!((b.free(0, MAIN), b.free(0, SIDE)), (MAIN, SIDE));
        b.keep(1, MAIN, BOTTOM, [0, 2073, 3840, 2160]);
        b.keep(2, SIDE, BOTTOM, [-1920, 1142, 0, 1200]);
        assert_eq!((b.free(0, MAIN), b.free(0, SIDE)), ([0, 0, 3840, 2073], [-1920, 120, 0, 1142]));
        // The bar moves to the other edge of one of them.
        b.keep(2, SIDE, TOP, [-1920, 120, 0, 178]);
        assert_eq!(b.free(0, SIDE), [-1920, 178, 0, 1200]);
        b.give_up(1);
        assert_eq!((b.free(0, MAIN), b.free(0, SIDE)), (MAIN, [-1920, 178, 0, 1200]));
        b.give_up(2);
        assert_eq!(b.free(0, SIDE), SIDE);
    }
    /// As Stock Bar does it: the whole screen cut to its thickness, and all over again whenever a taskbar is there anew.
    #[test]
    fn a_bar_of_another_program_gets_its_place_beside_ours() {
        let mut b = Bars::default();
        b.keep(1, MAIN, BOTTOM, [0, 2073, 3840, 2160]);
        for _ in 0..2 {
            assert!(b.add(7, 0x804A));
            assert!(!b.add(7, 0x804A), "it is there already");
            assert_eq!(b.ask(7, MAIN, TOP, [0, 0, 3840, 32]), Some([0, 0, 3840, 32]));
            assert_eq!(b.set(7, MAIN, TOP, [0, 0, 3840, 32]), Some(([0, 0, 3840, 32], vec![])));
            assert_eq!(b.free(0, MAIN), [0, 32, 3840, 2073]);
            // At our edge it stands above us.
            assert_eq!(b.set(7, MAIN, BOTTOM, [0, 2128, 3840, 2160]).unwrap().0, [0, 2041, 3840, 2073]);
            assert_eq!(b.free(0, MAIN), [0, 0, 3840, 2041]);
            // It is told when we move, but not when nothing changes.
            assert_eq!(b.keep(1, MAIN, BOTTOM, [0, 2100, 3840, 2160]), [(7, 0x804A)]);
            assert!(b.keep(1, MAIN, BOTTOM, [0, 2100, 3840, 2160]).is_empty());
            b.keep(1, MAIN, BOTTOM, [0, 2073, 3840, 2160]);
            assert!(b.remove(7).is_empty());
            assert_eq!(b.free(0, MAIN), [0, 0, 3840, 2073]);
        }
        assert_eq!(b.set(8, MAIN, TOP, [0, 0, 3840, 32]), None, "never added");
        assert!(!b.add(0, 0x804A));
        // WM_CLOSE, WM_COMMAND, and one that is none at all.
        for message in [0x10, 0x111, 0x3FF, 0x1_0000] {
            assert!(!b.add(8, message), "{message:x}");
        }
        assert!(b.add(8, 0), "one that does not want to hear anything");
    }
    #[test]
    fn bars_stack_in_the_order_they_came_and_never_push_each_other_in_circles() {
        let mut b = Bars::default();
        b.keep(9, MAIN, TOP, [0, 0, 3840, 48]);
        for i in 1..=3 {
            assert!(b.add(i, 0x9000 + i as u32));
        }
        assert_eq!(b.set(1, MAIN, TOP, [0, 0, 3840, 50]).unwrap(), ([0, 48, 3840, 98], vec![]));
        assert_eq!(b.set(2, MAIN, TOP, [0, 0, 3840, 30]).unwrap().0, [0, 98, 3840, 128]);
        assert_eq!(b.set(3, MAIN, LEFT, [0, 0, 60, 2160]).unwrap().0, [0, 128, 60, 2160]);
        assert_eq!(b.free(0, MAIN), [60, 128, 3840, 2160]);
        // The first one grows: those after it are told, and one after the other they settle.
        assert_eq!(b.set(1, MAIN, TOP, [0, 0, 3840, 60]).unwrap(), ([0, 48, 3840, 108], vec![(2, 0x9002), (3, 0x9003)]));
        assert_eq!(b.set(2, MAIN, TOP, [0, 0, 3840, 30]).unwrap(), ([0, 108, 3840, 138], vec![(3, 0x9003)]));
        assert_eq!(b.set(2, MAIN, TOP, [0, 108, 3840, 138]).unwrap(), ([0, 108, 3840, 138], vec![]));
    }
    #[test]
    fn a_bar_that_moves_or_dies_leaves_its_screen_free() {
        let mut b = Bars::default();
        b.add(10, 0x410);
        b.add(20, 0x420);
        b.set(10, SIDE, TOP, [-1920, 120, 0, 160]);
        assert_eq!(b.set(20, SIDE, TOP, [-1920, 120, 0, 150]).unwrap().0, [-1920, 160, 0, 190]);
        let (to, tell) = b.set(10, MAIN, RIGHT, [3780, 0, 3840, 2160]).unwrap();
        assert_eq!((to, tell), ([3780, 0, 3840, 2160], vec![(20, 0x420)]));
        assert_eq!(b.free(0, MAIN), [0, 0, 3780, 2160]);
        assert_eq!(b.bury(|_| true), None);
        assert_eq!(b.bury(|h| h == 20), Some(vec![]));
        // The one that stood behind it moves up when it hears of it.
        assert_eq!((b.free(0, MAIN), b.free(0, SIDE)), (MAIN, [-1920, 190, 0, 1200]));
        assert_eq!(b.set(20, SIDE, TOP, [-1920, 120, 0, 150]).unwrap().0, [-1920, 120, 0, 150]);
        assert_eq!(b.free(0, SIDE), [-1920, 150, 0, 1200]);
    }
    #[test]
    fn a_bar_as_large_as_the_screen_takes_nothing() {
        for edge in [LEFT, TOP, RIGHT, BOTTOM] {
            let mut b = Bars::default();
            b.add(1, 0x401);
            b.set(1, MAIN, edge, MAIN);
            assert_eq!(b.free(0, MAIN), MAIN);
        }
        assert_eq!(at_edge(MAIN, 9, MAIN), None);
    }
    #[test]
    fn one_bar_hides_at_each_edge() {
        let mut b = Bars::default();
        assert!(!b.hide(MAIN, 9, 1, true, |_| true) && !b.hide(MAIN, TOP, 0, true, |_| true));
        assert!(b.hide(MAIN, TOP, 1, true, |_| true));
        assert_eq!((b.hiding(MAIN, TOP, |_| true), b.hiding(SIDE, TOP, |_| true)), (1, 0));
        assert!(!b.hide(MAIN, TOP, 2, true, |_| true), "the first one is still there");
        assert!(b.hide(MAIN, TOP, 2, true, |h| h == 2));
        assert!(b.hide(MAIN, TOP, 2, false, |_| true));
        assert_eq!(b.hiding(MAIN, TOP, |_| true), 0);
    }
    #[test]
    fn maximised_windows_follow_what_is_free() {
        let (old, new) = ([0, 0, 3840, 2112], [0, 32, 3840, 2073]);
        assert_eq!(refit([-12, -12, 3852, 2124], old, new), Some([-12, 20, 3852, 2085]));
        assert_eq!(refit([0, 0, 3840, 2112], old, new), Some(new), "one that draws its own frame");
        assert_eq!(refit([-12, -12, 3852, 2124], old, old), None);
        assert_eq!(refit([0, 0, 3840, 2160], old, new), None, "full screen");
        assert_eq!(refit(SIDE, old, new), None, "on another screen");
    }
    #[test]
    fn the_desktop_comes_and_goes() {
        let mut d = Desktop::default();
        assert_eq!(d.press(&[], |_| true), Press::Back(vec![]));
        assert_eq!(d.press(&[1, 2, 3], |_| false), Press::Away(vec![1, 2, 3]));
        d.done(vec![1, 2, 3], vec![2]);
        // 2 does not let itself be put away, which must not keep the others from coming back.
        assert_eq!(d.press(&[2], |_| true), Press::Back(vec![3, 1]));
        assert_eq!(d.press(&[1, 2, 3], |_| false), Press::Away(vec![1, 2, 3]));
        d.done(vec![1, 2, 3], vec![]);
        // Somebody opened a window meanwhile, or brought one back.
        assert_eq!(d.press(&[4], |_| true), Press::Away(vec![4]));
        d.done(vec![4], vec![]);
        assert_eq!(d.press(&[1], |h| h != 1), Press::Away(vec![1]));
    }
}
