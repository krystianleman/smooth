//! The virtual desktops: which there are, what is open on each of them, and how to get there.
//!
//! What is asked here is public or has been in the same place since Windows 10: `IVirtualDesktopManager` says where a window is, the
//! registry which desktops there are. Getting from one to the next has no public function, only the shortcut Ctrl+Win+Left and
//! Right. The interface inside Windows that could do it gets another id and other functions with every other version.
use crate::util::{hwnd, reg_bytes, reg_text};
use crate::wins::Win;
use std::time::{Duration, Instant};
use windows::core::GUID;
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

/// All of them with their windows. It asks another process, so not for the thread of the interface.
pub fn list() -> Vec<Desktop> {
    let (ids, here) = now();
    let manager: Option<IVirtualDesktopManager> = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }.ok();
    let on = |w: &Win| manager.as_ref().and_then(|m| unsafe { m.GetWindowDesktopId(hwnd(w.hwnd)) }.ok()).map(|g| g.to_u128());
    let windows = crate::wins::everywhere();
    // Any window that is seen tells which desktop this is, should the registry not.
    let here = here.or_else(|| windows.iter().filter(|w| !w.1).find_map(|w| on(&w.0).and_then(|d| ids.iter().position(|i| *i == d)))).unwrap_or(0);
    let named = |id: &u128| reg_text(HKEY_CURRENT_USER, &format!(r"{KEY}\Desktops\{{{:?}}}", GUID::from_u128(*id)), "Name").unwrap_or_default();
    let mut all: Vec<Desktop> = ids.iter().map(|id| Desktop { id: *id, name: named(id), here: false, windows: vec![] }).collect();
    if all.is_empty() {
        all.push(Desktop { id: 0, name: String::new(), here: true, windows: vec![] });
    }
    all[here].here = true;
    for (w, hidden) in windows {
        let on = if hidden { on(&w) } else { None };
        if let Some(i) = place(hidden, on, &ids, here) {
            all[i].windows.push(w);
        }
    }
    all
}

/// Go there, one desktop after the other, as with the keyboard. `false` if Windows does not follow. It takes a moment.
pub fn go(id: u128) -> bool {
    let wait = |time: u64, done: &dyn Fn() -> bool| {
        let since = Instant::now();
        while !done() {
            if since.elapsed() > Duration::from_millis(time) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    };
    let (n, _) = now();
    for _ in 0..n.len() * 2 {
        let (ids, here) = now();
        let (Some(to), Some(here)) = (ids.iter().position(|i| *i == id), here) else { return false };
        if to == here {
            return true;
        }
        // The Enter that chose it is still down, and with Ctrl and Win that is something else.
        let asked = !crate::desk::quiet() && wait(2000, &|| !crate::keys::busy()) && crate::keys::next_desktop(to > here);
        if !asked || !wait(1000, &|| now().1 != Some(here)) {
            return false;
        }
    }
    let (ids, here) = now();
    here.is_some_and(|h| ids[h] == id)
}

/// Go to a window on another desktop.
pub fn go_to(id: u128, window: isize) -> bool {
    if !go(id) {
        return false;
    }
    let since = Instant::now();
    while crate::wins::hidden(window) && since.elapsed() < Duration::from_millis(600) {
        std::thread::sleep(Duration::from_millis(10));
    }
    crate::wins::activate(window);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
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
