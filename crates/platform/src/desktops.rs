//! The virtual desktops: which there are, what is open on each of them, and how to get there.
//!
//! What is asked here is public or has been in the same place since Windows 10: `IVirtualDesktopManager` says where a window is, the
//! registry which desktops there are. Getting from one to the next has no public function, only the shortcut Ctrl+Win+Left and
//! Right. The interface inside Windows that could do it gets another id and other functions with every other version.
use crate::util::{data_dir, hwnd, local_now, reg_bytes, reg_text};
use crate::wins::{Lister, Win};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{Result, GUID};
use windows::Win32::Foundation::TYPE_E_ELEMENTNOTFOUND;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops";

#[derive(Clone, Debug, PartialEq)]
pub struct Desktop {
    /// 0 if there is only one and Windows has not given it an id.
    pub id: u128,
    /// Empty if nobody named it.
    pub name: String,
    /// The one that is seen.
    pub here: bool,
    /// Front to back.
    pub windows: Vec<Win>,
}

/// The ids in the registry, one after the other, and which of them is seen.
fn read(all: &[u8], current: &[u8]) -> (Vec<u128>, Option<usize>) {
    let id = |b: &[u8; 16]| {
        let [a, b, c, d, e, f, g, h, rest @ ..] = *b;
        GUID { data1: u32::from_le_bytes([a, b, c, d]), data2: u16::from_le_bytes([e, f]), data3: u16::from_le_bytes([g, h]), data4: rest }.to_u128()
    };
    let ids: Vec<u128> = all.as_chunks::<16>().0.iter().map(id).collect();
    let here = current.first_chunk::<16>().map(id).and_then(|c| ids.iter().position(|i| *i == c));
    (ids, here)
}
fn now() -> (Vec<u128>, Option<usize>) {
    let get = |name| reg_bytes(HKEY_CURRENT_USER, KEY, name).unwrap_or_default();
    read(&get("VirtualDesktopIDs"), &get("CurrentVirtualDesktop"))
}

/// The desktop a window belongs to. What is seen is here, wherever it says it is: some windows are on all of them. What is hidden is
/// on another desktop, or it is an app that Windows keeps ready and nobody has opened.
fn place(hidden: bool, on: Option<u128>, ids: &[u128], here: usize) -> Option<usize> {
    if !hidden {
        return Some(here);
    }
    ids.iter().position(|i| Some(*i) == on).filter(|i| *i != here)
}

/// What was found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub all: Vec<Desktop>,
    /// Windows did not say where some of the hidden windows are, so what looks empty may not be.
    pub blind: bool,
}

/// Looks at all of them, and remembers who owns which window.
#[derive(Default)]
pub struct Looker {
    lister: Lister,
    /// The last trouble that was written down.
    trouble: String,
}
impl Looker {
    /// All desktops with their windows. It asks another process, so not for the thread of the interface.
    pub fn look(&mut self) -> View {
        let (ids, here) = now();
        let manager = manager();
        let mut trouble = manager.as_ref().err().map(|e| format!("no IVirtualDesktopManager: {:?}", e.code()));
        let windows = crate::wins::everywhere(&self.lister);
        // Any window that is seen tells which desktop this is, should the registry not.
        let seen = || windows.iter().filter(|w| !w.1).find_map(|w| ids.iter().position(|i| Some(*i) == on(&manager, w.0.hwnd).ok()));
        let here = here.or_else(seen).unwrap_or(0);
        let named = |id: &u128| reg_text(HKEY_CURRENT_USER, &format!(r"{KEY}\Desktops\{{{:?}}}", GUID::from_u128(*id)), "Name").unwrap_or_default();
        let mut all: Vec<Desktop> = ids.iter().map(|id| Desktop { id: *id, name: named(id), here: false, windows: vec![] }).collect();
        if all.is_empty() {
            all.push(Desktop { id: 0, name: String::new(), here: true, windows: vec![] });
        }
        all[here].here = true;
        for (w, hidden) in windows {
            let at = if hidden && ids.len() > 1 { on(&manager, w.hwnd) } else { Ok(0) };
            if let Err(e) = &at {
                // A window that has nothing to do with desktops is no trouble.
                if e.code() != TYPE_E_ELEMENTNOTFOUND {
                    trouble.get_or_insert_with(|| format!("GetWindowDesktopId: {:?}", e.code()));
                }
            }
            if let Some(i) = place(hidden, at.ok(), &ids, here) {
                all[i].windows.push(w);
            }
        }
        let blind = trouble.is_some() && all.len() > 1;
        let trouble = trouble.unwrap_or_default();
        if trouble != self.trouble {
            if !trouble.is_empty() {
                note(&trouble);
            }
            self.trouble = trouble;
        }
        View { all, blind }
    }
}
fn manager() -> Result<IVirtualDesktopManager> {
    unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }
}
fn on(m: &Result<IVirtualDesktopManager>, window: isize) -> Result<u128> {
    unsafe { m.as_ref().map_err(|e| e.clone())?.GetWindowDesktopId(hwnd(window)) }.map(|g| g.to_u128())
}

/// Write down what went wrong, for whoever looks into it: no names and no titles. The file stays small.
fn note(text: &str) {
    use std::io::Write;
    let path = data_dir().join("desktops.txt");
    let full = std::fs::metadata(&path).is_ok_and(|m| m.len() > 16 * 1024);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).write(true).append(!full).truncate(full).open(path) {
        let t = local_now().rem_euclid(86_400);
        let _ = writeln!(f, "{:02}:{:02}:{:02} {text}", t / 3600, t / 60 % 60, t % 60);
    }
}

/// How a way to another desktop ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Went {
    There,
    /// Windows did not follow.
    Stayed,
    /// Something else was chosen since.
    Dropped,
}

/// Which way was asked for last. Whoever is still on an earlier one gives up.
static TURN: AtomicU64 = AtomicU64::new(0);
/// Two at once would pull in different directions.
static ROAD: Mutex<()> = Mutex::new(());

/// Begin a way: earlier ones are off from now on.
pub fn turn() -> u64 {
    TURN.fetch_add(1, SeqCst) + 1
}

/// Look every hundredth of a second, for so many milliseconds.
fn wait(time: u64, done: impl Fn() -> bool) -> bool {
    let since = Instant::now();
    while !done() {
        if since.elapsed() > Duration::from_millis(time) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Go to a desktop, unless it is the one that is seen, and wait until `window` is there, unless it is 0. Nobody gets the keyboard yet. It
/// takes a moment, so not for the thread of the interface.
pub fn go(turn: u64, id: u128, here: bool, window: isize) -> Went {
    let _one = ROAD.lock().unwrap_or_else(|e| e.into_inner());
    let wanted = || TURN.load(SeqCst) == turn;
    // The key that chose it is still down. The window would get it next, and with Ctrl and Win it is something else.
    let free = wait(2000, || !wanted() || !crate::keys::choosing());
    if !wanted() {
        return Went::Dropped;
    }
    if !here {
        if !free || crate::desk::quiet() {
            note("a key is held down, or this is a check: not going anywhere");
            return Went::Stayed;
        }
        let manager = manager();
        let hidden = crate::wins::everywhere(&Lister::default()).into_iter().filter(|w| w.1);
        let hidden = hidden.filter_map(|(w, _)| Some((w.hwnd, on(&manager, w.hwnd).ok()?))).collect();
        let went = travel(id, &Real { hidden, wanted: &wanted });
        if went != Went::There {
            return went;
        }
    }
    if window != 0 {
        wait(600, || !crate::wins::hidden(window));
    }
    if wanted() { Went::There } else { Went::Dropped }
}

/// What a way needs of Windows.
trait World {
    /// The desktops, and which is seen, as the registry has it.
    fn now(&self) -> (Vec<u128>, Option<usize>);
    /// Is a window seen now that was hidden on that desktop when we left?
    fn seen(&self, on: u128) -> bool;
    fn press(&self, right: bool) -> bool;
    fn wanted(&self) -> bool;
    fn pause(&self);
    fn note(&self, text: &str);
}
struct Real<'a> {
    hidden: Vec<(isize, u128)>,
    wanted: &'a dyn Fn() -> bool,
}
impl World for Real<'_> {
    fn now(&self) -> (Vec<u128>, Option<usize>) {
        now()
    }
    fn seen(&self, on: u128) -> bool {
        self.hidden.iter().any(|(w, d)| *d == on && crate::wins::exists(*w) && !crate::wins::hidden(*w))
    }
    fn press(&self, right: bool) -> bool {
        wait(2000, || !(self.wanted)() || !crate::keys::choosing()) && (self.wanted)() && crate::keys::next_desktop(right)
    }
    fn wanted(&self) -> bool {
        (self.wanted)()
    }
    fn pause(&self) {
        std::thread::sleep(Duration::from_millis(10));
    }
    fn note(&self, text: &str) {
        note(text);
    }
}

/// One desktop after the other, as with the keyboard. After each step look whether Windows followed: in the registry, or by the windows.
fn travel(id: u128, w: &impl World) -> Went {
    let (ids, mut at) = w.now();
    for _ in 0..ids.len() * 2 {
        let (ids, was) = w.now();
        let (Some(to), Some(here)) = (ids.iter().position(|i| *i == id), at) else {
            w.note(&format!("{} desktops, this one or the chosen one is not among them", ids.len()));
            return Went::Stayed;
        };
        if to == here {
            return Went::There;
        }
        let next = if to > here { here + 1 } else { here - 1 };
        let pressed = w.press(to > here);
        if !w.wanted() {
            return Went::Dropped;
        }
        if !pressed {
            w.note(&format!("from {here} to {to}: Windows did not take the keys"));
            return Went::Stayed;
        }
        at = None;
        for _ in 0..100 {
            let followed = w.now().1 == Some(next);
            if followed || w.seen(ids[next]) {
                if !followed {
                    w.note(&format!("from {here} to {to}: windows of {next} are seen, the registry still says {was:?}"));
                }
                at = Some(next);
                break;
            }
            w.pause();
        }
        // Not where we wanted, but somewhere else: somebody pressed keys of their own.
        at = at.or_else(|| w.now().1.filter(|n| Some(*n) != was));
        if at.is_none() {
            w.note(&format!("from {here} to {to}: Windows did not follow in a second, the registry says {was:?}"));
            return Went::Stayed;
        }
        if !w.wanted() {
            return Went::Dropped;
        }
    }
    Went::Stayed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn desktops_from_the_registry() {
        let one = [0x88, 0x77, 0x66, 0x55, 0xaa, 0x99, 0xcc, 0xbb, 1, 2, 3, 4, 5, 6, 7, 8];
        let two = [7u8; 16];
        let all = [one, two].concat();
        let (ids, here) = read(&all, &two);
        assert_eq!((ids[0], ids.len(), here), (0x55667788_99aa_bbcc_0102_030405060708, 2, Some(1)));
        assert_eq!(format!("{:?}", GUID::from_u128(ids[0])), "55667788-99AA-BBCC-0102-030405060708", "as its key is called");
        // Nothing there, half of it there, and one that is gone.
        assert_eq!(read(&[], &[]), (vec![], None));
        assert_eq!(read(&all[..20], &two[..9]), (vec![ids[0]], None));
        assert_eq!(read(&all, &[9; 16]).1, None);
    }
    /// Windows as it might behave: `follows` for the registry, `shows` for the windows.
    struct Fake {
        real: Cell<usize>,
        registry: Cell<usize>,
        follows: bool,
        shows: bool,
        /// Takes this many presses.
        takes: Cell<usize>,
        presses: Cell<usize>,
        /// Somebody chooses something else after so many.
        dropped: usize,
        notes: Cell<usize>,
    }
    const IDS: [u128; 4] = [10, 20, 30, 40];
    impl World for Fake {
        fn now(&self) -> (Vec<u128>, Option<usize>) {
            (IDS.to_vec(), Some(self.registry.get()))
        }
        fn seen(&self, on: u128) -> bool {
            self.shows && IDS[self.real.get()] == on
        }
        fn press(&self, right: bool) -> bool {
            if self.takes.get() == 0 {
                return false;
            }
            self.takes.set(self.takes.get() - 1);
            self.presses.set(self.presses.get() + 1);
            self.real.set(if right { self.real.get() + 1 } else { self.real.get() - 1 });
            if self.follows {
                self.registry.set(self.real.get());
            }
            true
        }
        fn wanted(&self) -> bool {
            self.presses.get() < self.dropped
        }
        fn pause(&self) {}
        fn note(&self, _: &str) {
            self.notes.set(self.notes.get() + 1);
        }
    }
    fn fake(at: usize, follows: bool, shows: bool) -> Fake {
        let n = Cell::new;
        Fake { real: n(at), registry: n(at), follows, shows, takes: n(99), presses: n(0), dropped: 99, notes: n(0) }
    }
    #[test]
    fn the_way_to_a_desktop() {
        // As it should be: as many presses as steps, and nothing to write down.
        for (from, to) in [(0, 2), (3, 0), (1, 1), (2, 3)] {
            let f = fake(from, true, false);
            assert_eq!(travel(IDS[to], &f), Went::There);
            assert_eq!((f.real.get(), f.presses.get(), f.notes.get()), (to, from.abs_diff(to), 0));
        }
        // The registry stays behind, but the windows tell.
        let f = fake(0, false, true);
        assert_eq!((travel(30, &f), f.real.get(), f.presses.get(), f.notes.get()), (Went::There, 2, 2, 2));
        // Nothing tells: after one step it is over.
        let f = fake(0, false, false);
        assert_eq!((travel(30, &f), f.presses.get(), f.notes.get()), (Went::Stayed, 1, 1));
        // Windows takes no more keys on the way, and a desktop that is gone.
        let f = Fake { takes: Cell::new(1), ..fake(0, true, true) };
        assert_eq!((travel(40, &f), f.real.get(), f.notes.get()), (Went::Stayed, 1, 1));
        assert_eq!(travel(50, &fake(0, true, true)), Went::Stayed);
    }
    #[test]
    fn something_else_was_chosen_on_the_way() {
        let f = Fake { dropped: 1, ..fake(0, true, true) };
        assert_eq!((travel(40, &f), f.presses.get(), f.notes.get()), (Went::Dropped, 1, 0));
        // An earlier way does not begin, and leaves the later one alone.
        let (first, second) = (turn(), turn());
        assert!(second > first);
        assert_eq!(go(first, 10, true, 0), Went::Dropped);
    }
    #[test]
    fn where_a_window_is() {
        let ids = [10, 20, 30];
        assert_eq!(place(false, None, &ids, 1), Some(1));
        assert_eq!(place(false, Some(30), &ids, 1), Some(1), "one that is on all of them");
        assert_eq!(place(true, Some(30), &ids, 1), Some(2));
        assert_eq!(place(true, Some(20), &ids, 1), None, "an app that waits in the background");
        assert_eq!(place(true, Some(99), &ids, 1), None);
        assert_eq!(place(true, None, &[], 0), None);
        assert_eq!(place(false, None, &[], 0), Some(0), "only one desktop, without an id");
    }
}
