//! What Explorer does for the whole desktop, for when Smooth is the shell and Explorer is not there: the area of maximised
//! windows, the bars of other programs, Win+D and the window that runs a command.
//!
//! A folder window is a process called `explorer.exe` too, so nothing here asks whether that process exists.
//!
//! The answers to other programs' bars follow WinRust (<https://github.com/HuhDept/WinRust>), Copyright (c) 2026 Lemxy, MIT licence:
//! see `crates/core/LICENSE-MIT-WinRust`.
use crate::taskbar::{ask, work_area};
use crate::util::{hwnd, id, Monitor};
use smooth_core::appbars::{self, refit, Area, Bars, Desktop, Press, Request, Tell};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::SeqCst};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static SHELL: AtomicBool = AtomicBool::new(false);
/// Automatic checks: do everything, except what would change the desktop of whoever is working on this computer.
static QUIET: AtomicBool = AtomicBool::new(false);

/// From here on Smooth is the shell.
pub fn begin(quiet: bool) {
    QUIET.store(quiet, SeqCst);
    SHELL.store(true, SeqCst);
    if !quiet {
        put_minimised_away();
    }
}
/// Is Smooth the shell, with no taskbar of Explorer to hide, ask or give back?
pub fn shell() -> bool {
    SHELL.load(SeqCst)
}

pub(crate) fn quiet() -> bool {
    QUIET.load(SeqCst)
}

/// Without a shell Windows leaves a small title bar for each minimised window at the bottom of the screen. Only for this
/// session; Explorer asks for the same when it starts.
fn put_minimised_away() {
    let mut m = MINIMIZEDMETRICS { cbSize: size_of::<MINIMIZEDMETRICS>() as u32, ..Default::default() };
    let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    unsafe {
        if SystemParametersInfoW(SPI_GETMINIMIZEDMETRICS, m.cbSize, Some(&mut m as *mut _ as _), none).is_ok() && m.iArrange.0 & ARW_HIDE == 0 {
            m.iArrange.0 |= ARW_HIDE;
            let _ = SystemParametersInfoW(SPI_SETMINIMIZEDMETRICS, m.cbSize, Some(&mut m as *mut _ as _), none);
        }
    }
}

#[derive(Default)]
struct Desk {
    bars: Bars,
    /// Where our bar is, for those who ask for the taskbar: edge and place on the main screen.
    bar: Option<(u32, Area)>,
    /// It hides by itself.
    hides: bool,
    /// Something is full screen, so nobody wants to be told anything.
    busy: bool,
}
static DESK: LazyLock<Mutex<Desk>> = LazyLock::new(Default::default);
fn desk<T>(f: impl FnOnce(&mut Desk) -> T) -> T {
    f(&mut DESK.lock().unwrap_or_else(|e| e.into_inner()))
}

fn area(r: RECT) -> Area {
    [r.left, r.top, r.right, r.bottom]
}
fn screen_of(m: &Monitor) -> Area {
    [m.x, m.y, m.x + m.w, m.y + m.h]
}
fn alive(h: isize) -> bool {
    h != 0 && unsafe { IsWindow(Some(hwnd(h))) }.as_bool()
}
/// The whole screen a place is on.
fn screen_at([left, top, right, bottom]: Area) -> Area {
    let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromRect(&RECT { left, top, right, bottom }, MONITOR_DEFAULTTONEAREST), &mut i);
    }
    area(i.rcMonitor)
}
fn main_screen() -> Area {
    // The main screen begins at 0, 0.
    screen_at([0, 0, 1, 1])
}

/// What our bar tells about itself.
pub fn place(bar: Option<(bool, (i32, i32, i32, i32))>, hides: bool) {
    desk(|d| {
        d.bar = bar.map(|(top, (l, t, r, b))| (if top { appbars::TOP } else { appbars::BOTTOM }, [l, t, r, b]));
        d.hides = hides;
    });
    crate::tray::stand_there();
}
pub fn busy(on: bool) {
    desk(|d| d.busy = on);
}
pub fn is_busy() -> bool {
    desk(|d| d.busy)
}
/// Where programs expect the taskbar to be.
pub fn bar() -> Option<Area> {
    desk(|d| d.bar.map(|b| b.1))
}

pub fn keep(owner: isize, m: &Monitor, top: bool, strip: RECT) {
    let edge = if top { appbars::TOP } else { appbars::BOTTOM };
    tell(desk(|d| d.bars.keep(owner, screen_of(m), edge, area(strip))));
    soon();
}
pub fn give_up(owner: isize) {
    tell(desk(|d| d.bars.give_up(owner)));
    soon();
}
/// Leave the screens whole, whatever anybody reserved. Whoever is the shell next asks the bars again.
pub fn leave(time: Duration) {
    desk(|d| *d = Desk::default());
    ROUND.fetch_add(1, SeqCst);
    ask(apply);
    if !time.is_zero() {
        crate::taskbar::finish(time);
    }
}

fn tell(whom: Tell) {
    for (h, message) in whom {
        unsafe {
            let _ = PostMessageW(Some(hwnd(h)), message, WPARAM(ABN_POSCHANGED as usize), LPARAM(0));
        }
    }
}

/// The answer to `SHAppBarMessage`.
pub fn answer(bytes: &[u8]) -> isize {
    let Some(r) = Request::parse(bytes) else { return 0 };
    let write = |edge: Option<u32>, rect: Area| crate::tray::write_shared(&r, edge, rect);
    let yes = |b: bool| b as isize;
    match r.message {
        ABM_NEW => yes(alive(r.hwnd) && desk(|d| d.bars.add(r.hwnd, r.callback))),
        ABM_REMOVE => {
            tell(desk(|d| d.bars.remove(r.hwnd)));
            soon();
            1
        }
        ABM_QUERYPOS => {
            let screen = screen_at(r.rect);
            desk(|d| d.bars.ask(r.hwnd, screen, r.edge, r.rect)).map_or(0, |to| yes(write(None, to)))
        }
        ABM_SETPOS => {
            let screen = screen_at(r.rect);
            let Some((to, whom)) = desk(|d| d.bars.set(r.hwnd, screen, r.edge, r.rect)) else { return 0 };
            let done = write(None, to);
            tell(whom);
            soon();
            yes(done)
        }
        ABM_GETSTATE => desk(|d| if d.hides { ABS_AUTOHIDE } else { ABS_ALWAYSONTOP }) as isize,
        ABM_GETTASKBARPOS => desk(|d| d.bar).map_or(0, |(edge, rect)| yes(write(Some(edge), rect))),
        ABM_ACTIVATE | ABM_WINDOWPOSCHANGED | ABM_SETSTATE => 1,
        ABM_GETAUTOHIDEBAR => desk(|d| d.bars.hiding(main_screen(), r.edge, alive)),
        ABM_GETAUTOHIDEBAREX => desk(|d| d.bars.hiding(screen_at(r.rect), r.edge, alive)),
        ABM_SETAUTOHIDEBAR => yes(desk(|d| d.bars.hide(main_screen(), r.edge, r.hwnd, r.param != 0, alive))),
        ABM_SETAUTOHIDEBAREX => yes(desk(|d| d.bars.hide(screen_at(r.rect), r.edge, r.hwnd, r.param != 0, alive))),
        _ => 0,
    }
}

/// Every now and then: forget bars that are gone, and see whether the screens still are as they should be.
pub fn look_after() {
    if let Some(whom) = desk(|d| d.bars.bury(alive)) {
        tell(whom);
    }
    if !QUIET.load(SeqCst) && crate::util::monitors().iter().any(|m| wrong(m).is_some()) {
        soon();
    }
}
/// What the area of maximised windows on this screen is, and what it should be; `None` if that is the same.
fn wrong(m: &Monitor) -> Option<(Area, Area)> {
    let (l, t, r, b) = work_area(m.id)?;
    let want = desk(|d| d.bars.free(0, screen_of(m)));
    ([l, t, r, b] != want).then_some(([l, t, r, b], want))
}

static ROUND: AtomicU32 = AtomicU32::new(0);
/// A bar that settles asks several times in a row. Every change moves all maximised windows, so do it once, after the last.
fn soon() {
    let n = ROUND.fetch_add(1, SeqCst) + 1;
    let last = move || ROUND.load(SeqCst) == n;
    ask(move || {
        if last() {
            std::thread::sleep(Duration::from_millis(100));
        }
        if last() {
            apply();
        }
    });
}
fn apply() {
    if QUIET.load(SeqCst) {
        return;
    }
    let mut changed = false;
    for m in crate::util::monitors() {
        let Some((old, new)) = wrong(&m) else { continue };
        let [left, top, right, bottom] = new;
        // Without telling everybody: that would wait for each of them.
        if unsafe { SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut RECT { left, top, right, bottom } as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok() {
            changed = true;
            fit_windows(old, new);
        }
    }
    if changed {
        unsafe {
            let _ = SendNotifyMessageW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(SPI_SETWORKAREA.0 as usize), LPARAM(0));
        }
    }
}
/// Windows that are maximised already do not follow by themselves.
fn fit_windows(old: Area, new: Area) {
    for h in windows() {
        let mut r = RECT::default();
        unsafe {
            if !IsWindowVisible(h).as_bool() || !IsZoomed(h).as_bool() || IsIconic(h).as_bool() || IsHungAppWindow(h).as_bool() || GetWindowRect(h, &mut r).is_err() {
                continue;
            }
            if let Some([l, t, r, b]) = refit(area(r), old, new) {
                let _ = SetWindowPos(h, None, l, t, r - l, b - t, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS);
            }
        }
    }
}
/// All windows, front first.
pub(crate) fn windows() -> Vec<HWND> {
    unsafe extern "system" fn add(h: HWND, l: LPARAM) -> BOOL {
        unsafe { &mut *(l.0 as *mut Vec<HWND>) }.push(h);
        true.into()
    }
    let mut v: Vec<HWND> = vec![];
    unsafe {
        let _ = EnumWindows(Some(add), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Win+D: put all windows away, or bring back those that were.
pub fn toggle_desktop() {
    static DESKTOP: LazyLock<Mutex<Desktop>> = LazyLock::new(Default::default);
    let gone = |h: isize| !alive(h) || unsafe { IsIconic(hwnd(h)) }.as_bool();
    let open = move || -> Vec<isize> { windows().into_iter().filter(|h| crate::wins::on_taskbar(*h)).map(id).filter(|h| !gone(*h)).collect() };
    crate::util::thread("desktop", move || {
        // Pressed again before the first press is done: once is enough.
        let Ok(mut d) = DESKTOP.try_lock() else { return };
        match d.press(&open(), gone) {
            Press::Away(all) => {
                for h in &all {
                    unsafe {
                        let _ = ShowWindowAsync(hwnd(*h), SW_SHOWMINNOACTIVE);
                    }
                }
                // They do it when they get to it.
                std::thread::sleep(Duration::from_millis(150));
                d.done(all, open());
            }
            Press::Back(all) => {
                for h in all.iter().filter(|h| alive(**h)) {
                    unsafe {
                        let _ = ShowWindowAsync(hwnd(*h), SW_RESTORE);
                    }
                }
                if let Some(front) = all.last().filter(|h| alive(**h)) {
                    std::thread::sleep(Duration::from_millis(100));
                    crate::util::foreground(hwnd(*front));
                }
            }
        }
    });
}

/// Open the window that runs a command, or bring it forward if it is open. It belongs to us, and stays until it is closed.
pub fn run_dialog() -> bool {
    /// The thread it is on.
    static OPEN: AtomicU32 = AtomicU32::new(0);
    // `RunFileDlg`, which has only a number.
    type RunFileDlg = unsafe extern "system" fn(HWND, HICON, PCWSTR, PCWSTR, PCWSTR, u32);
    type Any = unsafe extern "system" fn() -> isize;
    if OPEN.load(SeqCst) == 0 {
        let dialog = unsafe {
            let Ok(lib) = LoadLibraryExW(w!("shell32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return false };
            let Some(f) = GetProcAddress(lib, PCSTR(61 as _)) else { return false };
            std::mem::transmute::<Any, RunFileDlg>(f)
        };
        // Suggestions while typing need an apartment of its own kind, so this is not a thread like the others.
        let started = std::thread::Builder::new().name("run".into()).spawn(move || unsafe {
            if OPEN.compare_exchange(0, GetCurrentThreadId(), SeqCst, SeqCst).is_err() {
                return;
            }
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            dialog(HWND::default(), HICON::default(), PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), 0);
            if com {
                CoUninitialize();
            }
            OPEN.store(0, SeqCst);
        });
        if started.is_err() {
            return false;
        }
    }
    unsafe extern "system" fn find(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            let mut name = [0; 20];
            let n = GetClassNameW(h, &mut name) as usize;
            if IsWindowVisible(h).as_bool() && String::from_utf16_lossy(&name[..n]) == "#32770" {
                *(l.0 as *mut HWND) = h;
                return false.into();
            }
        }
        true.into()
    }
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(20));
        let mut h = HWND::default();
        let thread = OPEN.load(SeqCst);
        if thread != 0 {
            let _ = unsafe { EnumThreadWindows(thread, Some(find), LPARAM(&mut h as *mut _ as isize)) };
        }
        if !h.is_invalid() {
            crate::util::foreground(h);
            return true;
        }
    }
    false
}

/// Settings, apps of the Store, links and folders are opened by way of the window of the shell. That window is not ours but that of
/// a part of Windows which is started next to us. As long as it is missing, whoever opens something is stuck for 45 seconds,
/// and `explorer.exe` would take itself for the shell. So wait for it a while, and rather open nothing. An ordinary program,
/// such as the Task Manager, needs none of this.
pub fn can_open(target: &str) -> bool {
    const PATIENCE: Duration = Duration::from_secs(15);
    if !shell() || !needs_shell(target) {
        return true;
    }
    let since = Instant::now();
    while unsafe { GetShellWindow() }.is_invalid() {
        if since.elapsed() > PATIENCE {
            unsafe { SetLastError(ERROR_NOT_READY) };
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}
fn needs_shell(target: &str) -> bool {
    let name = target.trim_matches('"').rsplit(['\\', '/']).next().unwrap_or_default().to_lowercase();
    // `shell:AppsFolder\...` may end like a program, and is none.
    !name.ends_with(".exe") || name == "explorer.exe" || target.starts_with("shell:") || target.contains("://")
}

/// The window of the interface, which has to answer too when somebody asks whether the shell is alive.
static FACE: AtomicIsize = AtomicIsize::new(0);
pub fn face(h: isize) {
    FACE.store(h, SeqCst);
}
/// The taskbar window has a thread to itself and would answer even if the interface stood still for good. So whoever watches
/// over the shell gets no answer in time once the interface has been silent for longer than any ordinary work takes.
pub fn check_face() {
    /// Longer than Windows itself gives a window before it calls it hung.
    const SILENT: Duration = Duration::from_secs(8);
    /// Longer than anybody waits for the answer.
    const LATE: Duration = Duration::from_millis(2500);
    static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
    let h = FACE.load(SeqCst);
    let answers = h == 0 || unsafe { SendMessageTimeoutW(hwnd(h), WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, 500, None) }.0 != 0;
    let late = {
        let mut since = SINCE.lock().unwrap_or_else(|e| e.into_inner());
        if answers {
            *since = None;
        }
        !answers && since.get_or_insert_with(Instant::now).elapsed() > SILENT
    };
    if late {
        std::thread::sleep(LATE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_programs_open_without_the_window_of_the_shell() {
        for alone in ["taskmgr.exe", "DisplaySwitch.exe", r"C:\Program Files\App\App.EXE", r#""C:\Program Files\App\app.exe""#] {
            assert!(!needs_shell(alone), "{alone}");
        }
        for other in [
            "explorer.exe",
            r"C:\Windows\Explorer.exe",
            "ms-settings:",
            "https://example.org/a.exe",
            r"C:\Users",
            r"C:\a.txt",
            "steam://uninstall/1",
            r"shell:AppsFolder\{6D80}\app.exe",
            "",
        ] {
            assert!(needs_shell(other), "{other}");
        }
        assert!(can_open("ms-settings:"), "not the shell, so nothing to wait for");
    }

    /// It puts away every window it finds, so only where there are none but its own.
    #[test]
    #[ignore = "opens windows and puts all others away, run it on a desktop of its own"]
    fn the_desktop_and_the_run_window_without_explorer() {
        assert!(unsafe { FindWindowW(w!("Progman"), None) }.is_err(), "somebody is working on this desktop");
        begin(true);
        let settle = || {
            let until = Instant::now() + Duration::from_millis(800);
            while Instant::now() < until {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&m) };
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        unsafe {
            let h = CreateWindowExW(WS_EX_APPWINDOW, w!("STATIC"), w!("Smooth test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 80, 80, 240, 100, None, None, None, None).unwrap();
            settle();
            for minimised in [true, false, true, false] {
                assert!(crate::taskbar::toggle_desktop());
                settle();
                assert_eq!(IsIconic(h).as_bool(), minimised);
            }
            DestroyWindow(h).unwrap();
            assert!(crate::taskbar::run_dialog(), "it opens");
            let dialog = |h: &HWND| {
                let mut name = [0; 20];
                let n = GetClassNameW(*h, &mut name) as usize;
                crate::wins::pid(*h) == std::process::id() && IsWindowVisible(*h).as_bool() && String::from_utf16_lossy(&name[..n]) == "#32770"
            };
            let all = || windows().into_iter().filter(dialog).collect::<Vec<_>>();
            let open = all();
            assert!(crate::taskbar::run_dialog(), "it is brought forward");
            assert_eq!((open.len(), all()), (1, open.clone()), "and not opened twice");
            for h in open {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            settle();
            assert!(all().is_empty());
        }
    }
}
