//! Widżet SzyfroWizera: co mówi, naciśnięcie go i chowanie, gdy jego treść pokazuje pasek.
use crate::util::{hwnd, id, text, thread};
use crate::Post;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Zadania, które trwają albo czekają, jak podaje je tytuł widżetu.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Jobs {
    /// Pierwsze z nich.
    pub name: String,
    /// 0–1; `None`, gdy jeszcze nie ruszyło.
    pub done: Option<f32>,
    /// Ile jest następnych.
    pub more: usize,
    /// Wszystkie, słowami.
    pub all: String,
}
impl Jobs {
    /// `SzyfroWizer: Nazwa 43%, Inna 12%, Trzecia czeka`. W nazwie też może być przecinek, więc
    /// zadanie kończy się dopiero na procentach.
    pub fn parse(title: &str) -> Option<Jobs> {
        let all = title.strip_prefix("SzyfroWizer: ")?.trim();
        // Bez zadań widżet jest tylko przyciskiem.
        if all.is_empty() || all == "SzyfroWizer otwórz" {
            return None;
        }
        let (mut list, mut name) = (vec![], String::new());
        for part in all.split(", ") {
            if !name.is_empty() {
                name += ", ";
            }
            name += part;
            let done = name.strip_suffix('%').and_then(|s| s.rsplit_once(' ')).and_then(|(n, v)| Some((n.to_string(), v.parse::<f32>().ok()?)));
            if let Some((n, v)) = done {
                list.push((n, Some((v / 100.0).clamp(0.0, 1.0))));
                name.clear();
            }
        }
        if !name.is_empty() {
            list.push((name, None));
        }
        let more = list.len() - 1;
        let (name, done) = list.swap_remove(0);
        Some(Jobs { name, done, more, all: all.into() })
    }
}

pub enum Cmd {
    /// Czy widżet ma być niewidoczny.
    Cover(bool),
    /// Kliknij go: otwiera okno programu.
    Press,
    /// Pokaż go z powrotem i skończ.
    Stop(Sender<()>),
}

/// Widżet, który jest teraz na ekranie.
fn find() -> Option<isize> {
    let mut h = HWND::default();
    unsafe {
        while let Ok(next) = FindWindowExW(None, Some(h).filter(|h| !h.is_invalid()), w!("SzyfroWizerWidzet"), None) {
            h = next;
            if IsWindowVisible(h).as_bool() {
                return Some(id(h));
            }
        }
    }
    None
}
fn title(h: isize) -> String {
    let mut b = [0u16; 1024];
    // W cudzym oknie czyta zapamiętany tekst, więc nie czeka na jego program.
    unsafe { GetWindowTextW(hwnd(h), &mut b) };
    text(&b)
}
/// Pusty kształt okna. `ShowWindow` nic by nie dało, bo widżet co chwilę sam się pokazuje.
fn cover(h: isize, on: bool) {
    unsafe {
        let shape = on.then(|| CreateRectRgn(0, 0, 0, 0));
        // Udane wywołanie oddaje kształt systemowi.
        if SetWindowRgn(hwnd(h), shape, true) == 0 {
            if let Some(s) = shape {
                let _ = DeleteObject(s.into());
            }
        }
    }
}
fn press(h: isize) {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd(h), Some(&mut pid));
        // Kliknięto nas, a na wierzch ma wyjść okno tamtego programu.
        let _ = AllowSetForegroundWindow(pid);
        for m in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
            let _ = PostMessageW(Some(hwnd(h)), m, WPARAM(0), LPARAM(0));
        }
    }
}

/// Patrzy na widżet dwa razy na sekundę i daje znać o zmianach. W osobnym wątku, bo zmiana kształtu
/// czeka na cudze okno.
pub fn start(post: Post<Option<Jobs>>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    thread("szyfrowizer", move || {
        let (mut was, mut wanted) = (None, false);
        // Któremu oknu nadano kształt i jaki. Nowe mogło zostać schowane przez poprzednie uruchomienie.
        let mut set = None::<(isize, bool)>;
        loop {
            let h = find();
            let now = h.and_then(|h| Jobs::parse(&title(h)));
            // Widżet bez zadań nie ma wyspy, więc zostaje widoczny.
            let on = wanted && now.is_some();
            if let Some(h) = h.filter(|h| set != Some((*h, on))) {
                cover(h, on);
                set = Some((h, on));
            }
            if now != was {
                was = now.clone();
                post(now);
            }
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Cmd::Cover(on)) => wanted = on,
                Ok(Cmd::Press) => {
                    if let Some(h) = find() {
                        press(h);
                    }
                }
                Ok(Cmd::Stop(done)) => {
                    // Także wtedy, gdy akurat go nie widać.
                    if let Some((h, true)) = set {
                        cover(h, false);
                    }
                    let _ = done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    tx
}
/// Oddaj widżet, zanim program się skończy. Nie czeka dłużej niż chwilę.
pub fn stop(to: &Sender<Cmd>) {
    let (tx, rx) = channel();
    if to.send(Cmd::Stop(tx)).is_ok() {
        let _ = rx.recv_timeout(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_title_says_what_goes_on() {
        let j = |t: &str| Jobs::parse(t).map(|j| (j.name, j.done, j.more));
        assert_eq!(j("SzyfroWizer: Zdjęcia.szw 43%"), Some(("Zdjęcia.szw".into(), Some(0.43), 0)));
        assert_eq!(j("SzyfroWizer: Ala, Ola 7%, Inna 12%, Trzecia czeka"), Some(("Ala, Ola".into(), Some(0.07), 2)));
        assert_eq!(j("SzyfroWizer: rabat 50%.zip 100%"), Some(("rabat 50%.zip".into(), Some(1.0), 0)));
        assert_eq!(j("SzyfroWizer: Pierwsza czeka"), Some(("Pierwsza czeka".into(), None, 0)));
        for none in ["SzyfroWizer", "SzyfroWizer: SzyfroWizer otwórz", "SzyfroWizer: ", ""] {
            assert_eq!(j(none), None, "{none}");
        }
    }
}
