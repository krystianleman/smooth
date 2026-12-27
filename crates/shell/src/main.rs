#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod acts;
mod app;
mod clips;
mod drop;
mod guard;
mod icons;
mod input;
mod install;
mod jobs;
mod layout;
mod overlay;
mod pick;
mod render;
mod search;
mod state;
mod surface;
mod system;
mod take;
mod ui;
mod uia;
mod update;
mod views;
mod win;

use smooth_platform::{desk, taskbar, util};
use std::time::{Duration, Instant};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::UI::HiDpi::*;

const HELP: &str = "smooth [option]
  (nothing)     start, or open the settings of the running copy
  --try         start beside the Windows taskbar: nothing is hidden, no keys are taken
  --shell       start as the shell, without Explorer: for the program that watches over it
  --quit        end the running copy
  --restore     bring the Windows taskbar back
  --install     copy to your programs, with a shortcut
  --uninstall   remove that copy
  --version";

/// The ways to run it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Normal,
    /// Beside the Windows taskbar.
    Trial,
    /// Instead of Explorer.
    Shell,
}
impl Mode {
    fn of(arg: &str) -> Option<Mode> {
        match arg {
            "" => Some(Mode::Normal),
            "--try" => Some(Mode::Trial),
            "--shell" => Some(Mode::Shell),
            _ => None,
        }
    }
}

/// How long to wait for Explorer where there is nothing else to do.
const PATIENCE: Duration = Duration::from_secs(2);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map_or("", |s| s.as_str());
    let first = arg(0);
    if matches!(first, "--render" | "--help" | "-h" | "/?" | "--version") {
        // A program without a console can still write to the one it was started from.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    let end = |r: windows::core::Result<()>| {
        if let Err(e) = r {
            install::failed(&e);
            std::process::exit(1);
        }
    };
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    smooth_core::i18n::set_language(util::system_look().language);
    if let Some(mode) = Mode::of(first) {
        return run(mode);
    }
    match first {
        "--render" => {
            if let Err(e) = render::run(&args[1..]) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        "--guard" => guard::detach(arg(1).parse().unwrap_or(0)),
        "--watch" => guard::watch(arg(1).parse().unwrap_or(0)),
        "--handover" => update::hand_over(arg(1).parse().unwrap_or(0), arg(2), &args[3.min(args.len())..]),
        "--restore" => taskbar::restore(),
        "--quit" => {
            // Come back only when it is gone, so that whatever follows can start a new one.
            if let Some(pid) = win::call(win::Call::Quit) {
                guard::ended(pid, Duration::from_secs(10));
            }
        }
        "--install" => end(install::install()),
        "--uninstall" => end(install::uninstall()),
        "--claude-statusline" => install::claude_line(),
        "--version" => println!("{} {}", smooth_core::APP, env!("CARGO_PKG_VERSION")),
        "--help" | "-h" | "/?" => println!("{HELP}"),
        other => {
            eprintln!("unknown option: {other}\n{HELP}");
            std::process::exit(2);
        }
    }
}

fn run(mode: Mode) {
    let (trial, shell) = (mode == Mode::Trial, mode == Mode::Shell);
    let since = Instant::now();
    while !guard::alone() {
        if shell {
            // Whoever starts the shell has ended the other copy, or finds out here that it is still there.
            if since.elapsed() > Duration::from_secs(5) {
                eprintln!("another copy is running");
                std::process::exit(1);
            }
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        // The other copy may be about to end. Then this one takes its place.
        match win::call(win::Call::Show) {
            Some(pid) if !guard::ended(pid, Duration::from_millis(1500)) => return,
            _ if since.elapsed() > Duration::from_secs(5) => return,
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let var = |k: &str| std::env::var(k).ok();
    let screens = var("SMOOTH_SCREEN").map_or(0, |s| s.split(',').filter_map(|n| n.trim().parse::<u32>().ok()).filter(|n| *n < 32).fold(0, |bits, n| bits | 1 << n));
    let how = app::Run { trial, shell, hands_off: var("SMOOTH_TEST").is_some(), screens };
    if shell {
        // No taskbar to give back and no guard: whoever started us watches over us, and brings Explorer back.
        desk::begin(how.hands_off);
    } else if !trial {
        // A copy that did not end properly may have left the taskbar hidden.
        taskbar::give_back(PATIENCE);
        guard::start();
    }
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        let text = format!("{} {}\n{p}\n{}\n", smooth_core::APP, env!("CARGO_PKG_VERSION"), std::backtrace::Backtrace::force_capture());
        let _ = std::fs::write(util::data_dir().join("crash.txt"), text);
        before(p);
    }));
    match std::panic::catch_unwind(|| app::start(how)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            taskbar::give_back(PATIENCE);
            if shell {
                // Nobody is there to close a message, and the desktop would wait for it.
                let _ = std::fs::write(util::data_dir().join("crash.txt"), format!("{} {}\n{e}\n", smooth_core::APP, env!("CARGO_PKG_VERSION")));
            } else {
                install::failed(&e);
            }
            std::process::exit(1);
        }
        Err(_) => {
            taskbar::give_back(PATIENCE);
            std::process::exit(guard::PANIC as i32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_word_of_its_own_makes_it_the_shell() {
        assert_eq!(["", "--try", "--shell"].map(Mode::of), [Some(Mode::Normal), Some(Mode::Trial), Some(Mode::Shell)]);
        for other in ["--quit", "--watch", "--guard", "--restore", "shell", "--Shell", "--shell=1", "-shell", " "] {
            assert_eq!(Mode::of(other), None, "{other}");
        }
        assert!(HELP.contains("--shell"));
    }
}
