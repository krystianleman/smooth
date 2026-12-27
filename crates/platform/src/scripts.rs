//! Runs the scripts of `smooth_core::system`. All of it waits, so not for the thread of the interface.
use crate::util::data_dir;
use smooth_core::system::{command, Mode};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, DETACHED_PROCESS, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// The PowerShell of Windows itself, wherever the environment says others are.
fn powershell() -> PathBuf {
    let mut b = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut b)) } as usize;
    Path::new(&String::from_utf16_lossy(&b[..n.min(260)])).join(r"WindowsPowerShell\v1.0\powershell.exe")
}

/// Run a script unseen. Its exit code, or `None` if it did not start or took longer than `limit`, and what it said.
pub fn run(script: &Path, mode: Mode, limit: Option<Duration>) -> (Option<i32>, String) {
    // Into a file and not a pipe: should Smooth be gone by the end, the script must not break off in the middle of a change.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let out = data_dir().join(format!("system-{}-{}.txt", std::process::id(), NEXT.fetch_add(1, SeqCst)));
    let Ok(file) = std::fs::File::create(&out) else { return (None, String::new()) };
    let text = format!("[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false; {}; exit $c", command(script, mode));
    let mut c = Command::new(powershell());
    c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &text]);
    // Modules of another PowerShell do not load in this one.
    c.env_remove("PSModulePath").stdin(Stdio::null()).stdout(file).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW.0);
    let code = c.spawn().ok().and_then(|mut child| {
        let since = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(s)) => return s.code(),
                Ok(None) if limit.is_none_or(|l| since.elapsed() < l) => std::thread::sleep(Duration::from_millis(50)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    });
    let said = std::fs::read(&out).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let _ = std::fs::remove_file(&out);
    (code, said)
}

/// Run a script as administrator, after Windows has asked. What it says is in its own window, which stays when something went wrong.
/// `None`: the user or Windows said no.
pub fn run_as_admin(script: &Path, mode: Mode) -> Option<i32> {
    let text = format!("{}; if ($c -ne 0 -and $c -ne 3010) {{ Read-Host 'Enter' | Out-Null }}; exit $c", command(script, mode));
    // The only quotes in it are ours.
    let args = HSTRING::from(format!("-NoProfile -ExecutionPolicy Bypass -Command \"{}\"", text.replace('"', "\\\"")));
    let program = HSTRING::from(powershell().as_os_str());
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut i).ok()?;
        let mut code = 0;
        WaitForSingleObject(i.hProcess, INFINITE);
        let got = GetExitCodeProcess(i.hProcess, &mut code);
        let _ = CloseHandle(i.hProcess);
        got.ok().map(|_| code as i32)
    }
}

/// Run a program that may well end Smooth, so nothing ties it to us.
pub fn program(path: &Path, args: &[String]) -> Option<i32> {
    let mut c = Command::new(path);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(d) = path.parent() {
        c.current_dir(d);
    }
    c.creation_flags(CREATE_NEW_PROCESS_GROUP.0 | DETACHED_PROCESS.0).status().ok()?.code()
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_core::system::{outcome, state, Now};

    #[test]
    fn a_script_runs_and_tells() {
        let dir = std::env::temp_dir().join(format!("smooth system's {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, text: &str| {
            let p = dir.join(name);
            std::fs::write(&p, format!("\u{feff}param([switch]$Stan, [switch]$Zastosuj, [switch]$Cofnij)\n{text}")).unwrap();
            p
        };
        let part = write("part.ps1", "if ($Stan) { Write-Host '[TAK] Część: żółć'; Write-Host '[NIE] b'; exit 1 }\nWrite-Host '[ODMOWA] Najpierw włącz ochronę.'; exit 3");
        let (code, said) = run(&part, Mode::State, Some(Duration::from_secs(60)));
        assert!(said.contains("Część: żółć"), "{said}");
        assert_eq!(state(code, &said), Now::Partly(1, 2));
        let (code, said) = run(&part, Mode::Apply, None);
        assert_eq!(outcome(code, &said).as_deref(), Some("Najpierw włącz ochronę."));
        // One that breaks off, one that says nothing about how it went, and one that never ends.
        let broken = write("broken.ps1", "throw 'zepsute'");
        let (code, said) = run(&broken, Mode::State, None);
        assert_eq!(state(code, &said), Now::Failed("zepsute".into()));
        assert_eq!(run(&write("mute.ps1", ""), Mode::State, None).0, Some(2));
        let since = Instant::now();
        assert_eq!(run(&write("slow.ps1", "Start-Sleep 60"), Mode::State, Some(Duration::from_secs(2))).0, None);
        assert!(since.elapsed() < Duration::from_secs(20));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
