//! Programy obok paska: Arke (pliki), Argus (menedżer zadań), UniGetUI i liczba aktualizacji z winget.
//!
//! Żaden z nich nie jest częścią Smooth: pasek tylko je znajduje i uruchamia, więc pasuje każda ich wersja.
use crate::util::thread;
use crate::Post;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};

/// Gdzie są; `None`, gdy programu nie ma.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub arke: Option<String>,
    pub argus: Option<String>,
    pub unigetui: Option<String>,
}

pub enum News {
    Found(Found),
    /// Ile programów ma nowszą wersję.
    Updates(usize),
}

pub enum Cmd {
    /// Ścieżki z ustawień (puste: szukaj sam) i czy liczyć aktualizacje.
    Watch { arke: String, argus: String, unigetui: String, count: bool },
    /// Ktoś właśnie otworzył UniGetUI, więc liczba zaraz może być inna.
    Soon,
}

/// Pierwsza pod ręką po starcie nie może spowalniać logowania.
const FIRST: Duration = Duration::from_secs(90);
const EVERY: Duration = Duration::from_secs(4 * 3600);
const RETRY: Duration = Duration::from_secs(30 * 60);
const AFTER_OPEN: Duration = Duration::from_secs(10 * 60);

/// Podana ścieżka albo pierwsza z typowych, pod którą coś jest.
fn pick(set: &str, usual: impl IntoIterator<Item = PathBuf>) -> Option<String> {
    let set = set.trim();
    if !set.is_empty() {
        return std::path::Path::new(set).is_file().then(|| set.to_string());
    }
    usual.into_iter().find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
}

fn under(var: &str, rest: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(|v| PathBuf::from(v).join(rest))
}

pub fn find(arke: &str, argus: &str, unigetui: &str) -> Found {
    // Obok folderu Smooth, jak `E:\Programy\smooth` i `E:\Programy\Argus`.
    let beside = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.parent()?.to_path_buf()));
    let near = |rest: &str| beside.as_ref().map(|p| p.join(rest));
    Found {
        // `test`: tam na razie stoi nasza przenośna Arke.
        arke: pick(arke, [near(r"Arke\app\arke.exe"), near(r"Arke\test\arke.exe"), under("LOCALAPPDATA", r"Programs\Arke\arke.exe"), under("ProgramFiles", r"Arke\arke.exe")].into_iter().flatten()),
        argus: pick(argus, [near(r"Argus\app\argus.exe"), under("ProgramFiles", r"Argus\argus.exe"), under("LOCALAPPDATA", r"Argus\argus.exe")].into_iter().flatten()),
        unigetui: pick(unigetui, [near(r"UniGetUI\app\UniGetUI.exe"), under("LOCALAPPDATA", r"Programs\UniGetUI\UniGetUI.exe"), under("ProgramFiles", r"UniGetUI\UniGetUI.exe")].into_iter().flatten()),
    }
}

/// Argus, a gdy go (już) nie ma, Menedżer zadań Windows.
pub fn task_manager(argus: Option<&str>) -> String {
    argus.filter(|p| std::path::Path::new(p).is_file()).unwrap_or("taskmgr.exe").into()
}

/// Arke, a gdy jej (już) nie ma, Eksplorator.
pub fn files(arke: Option<&str>) -> String {
    arke.filter(|p| std::path::Path::new(p).is_file()).unwrap_or("explorer.exe").into()
}

/// `None`, gdy winget nie odpowiedział.
fn upgrades() -> Option<usize> {
    let mut child = Command::new("winget")
        .args(["upgrade", "--disable-interactivity"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0)
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut out = vec![];
        let _ = pipe.read_to_end(&mut out);
        let _ = tx.send(out);
    });
    let Ok(out) = rx.recv_timeout(Duration::from_secs(180)) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    child.wait().ok()?.success().then(|| smooth_core::updates::count(&String::from_utf8_lossy(&out)))
}

pub fn start(post: Post<News>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    thread("tools", move || {
        let (mut arke, mut argus, mut unigetui, mut count) = (String::new(), String::new(), String::new(), false);
        let mut was = None;
        let mut next = Instant::now() + FIRST;
        loop {
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(Cmd::Watch { arke: f, argus: a, unigetui: u, count: c }) => (arke, argus, unigetui, count) = (f, a, u, c),
                Ok(Cmd::Soon) => next = Instant::now() + AFTER_OPEN,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let now = find(&arke, &argus, &unigetui);
            if was.as_ref() != Some(&now) {
                was = Some(now.clone());
                post(News::Found(now));
            }
            // Na próbach (ukryty pulpit) nie ma po co pytać sieci.
            if count && !crate::desk::quiet() && Instant::now() >= next {
                next = Instant::now()
                    + match upgrades() {
                        Some(n) => {
                            post(News::Updates(n));
                            EVERY
                        }
                        None => RETRY,
                    };
            }
        }
    });
    tx
}

/// Jest okno programu o tej nazwie pliku?
fn running(exe: &str) -> bool {
    crate::wins::Lister::default().list().iter().any(|w| w.exe.to_ascii_lowercase().ends_with(exe))
}

/// Otwiera UniGetUI na stronie aktualizacji. Może trwać, więc nie dla interfejsu.
pub fn open_updates(exe: &str) {
    const PAGE: &str = "unigetui://openUniGetUIOnUpdatesTab";
    // Świeżo uruchomiony pomija ten odnośnik; rozumie go dopiero działający.
    if !running(r"\unigetui.exe") {
        if !crate::util::run(exe, "", false) {
            return;
        }
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(500));
            if running(r"\unigetui.exe") {
                break;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    crate::util::run(exe, PAGE, false);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_file_leaves_the_task_manager_of_windows() {
        let here = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        assert_eq!(task_manager(Some(&here)), here);
        for none in [None, Some(r"Z:\nie\ma\argus.exe")] {
            assert_eq!(task_manager(none), "taskmgr.exe");
        }
        assert_eq!(files(Some(&here)), here);
        assert_eq!(files(None), "explorer.exe");
        // Zła ścieżka z ustawień nie jest zastępowana zgadywaniem.
        assert_eq!(pick(r"Z:\nie\ma.exe", [PathBuf::from(&here)]), None);
        assert_eq!(pick("  ", [PathBuf::from(&here)]), Some(here));
    }
}
