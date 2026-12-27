//! Runs the scripts of `smooth_core::system`. All of it waits, so not for the thread of the interface.
use crate::util::data_dir;
use smooth_core::i18n::language_code;
use smooth_core::system::{command, Mode, LANGUAGE};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::{GetAce, ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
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

/// Windows itself, administrators, and what installs Windows.
const TRUSTED: [&str; 3] = ["S-1-5-18", "S-1-5-32-544", "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"];
/// Writing, deleting, and changing who may do that.
const CHANGE: u32 = 0x5000_0000 | 0x000D_0000 | 0x0156;
/// The same without adding something new beside it, which everybody may do in the root of a drive.
const REPLACE: u32 = 0x5000_0000 | 0x000D_0000 | 0x0040;

fn trusted(sid: PSID) -> bool {
    let mut s = PWSTR::null();
    unsafe {
        if ConvertSidToStringSidW(sid, &mut s).is_err() {
            return false;
        }
        let known = s.to_string().is_ok_and(|t| TRUSTED.contains(&t.as_str()));
        let _ = LocalFree(Some(HLOCAL(s.0 as _)));
        known
    }
}
/// Is there nobody but the trusted ones who may do any of this to a file or folder?
fn only_trusted(path: &Path, rights: u32) -> bool {
    let (mut owner, mut acl, mut all) = (PSID::default(), std::ptr::null_mut::<ACL>(), PSECURITY_DESCRIPTOR::default());
    unsafe {
        let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        if GetNamedSecurityInfoW(&HSTRING::from(path.as_os_str()), SE_FILE_OBJECT, what, Some(&mut owner), None, Some(&mut acl), None, &mut all).is_err() {
            return false;
        }
        // Without a list everybody may do everything.
        let good = !acl.is_null()
            && trusted(owner)
            && (0..(*acl).AceCount as u32).all(|i| {
                let mut p = std::ptr::null_mut();
                if GetAce(acl, i, &mut p).is_err() {
                    return false;
                }
                let ace = &*(p as *const ACCESS_ALLOWED_ACE);
                let harmless = ace.Header.AceFlags as u32 & INHERIT_ONLY_ACE.0 != 0 || ace.Mask & rights == 0;
                match ace.Header.AceType {
                    // Allowed, with or without a condition; then denied; the rest is for who knows what.
                    0 | 9 => harmless || trusted(PSID(&ace.SidStart as *const _ as _)),
                    1 | 10 => true,
                    _ => harmless,
                }
            });
        let _ = LocalFree(Some(HLOCAL(all.0)));
        good
    }
}
/// Can only administrators change this file, what lies beside it, and the way to it?
fn protected(path: &Path) -> bool {
    let Ok(path) = path.canonicalize() else { return false };
    let Some(dir) = path.parent() else { return false };
    let Ok(beside) = std::fs::read_dir(dir) else { return false };
    only_trusted(dir, CHANGE) && beside.flatten().all(|f| only_trusted(&f.path(), CHANGE)) && dir.ancestors().skip(1).all(|d| only_trusted(d, REPLACE))
}
/// May this run as administrator? Not if a program without such rights could have put something else there. Where that holds for Smooth
/// itself, and it is running as administrator, there is nothing left to protect.
pub fn allowed(path: &Path, admin: bool) -> bool {
    let elevated = crate::wins::elevated(std::process::id());
    (!admin && !elevated) || protected(path) || (elevated && !std::env::current_exe().is_ok_and(|e| protected(&e)))
}

/// Run a script unseen. Its exit code, or `None` if it did not start or took longer than `limit`, and what it said.
pub fn run(script: &Path, mode: Mode, limit: Option<Duration>) -> (Option<i32>, String) {
    // Into a file and not a pipe: should Smooth be gone by the end, the script must not break off in the middle of a change.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let out = data_dir().join(format!("system-{}-{}.txt", std::process::id(), NEXT.fetch_add(1, SeqCst)));
    let Ok(file) = std::fs::File::create(&out) else { return (None, String::new()) };
    let text = format!("[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false; {}; exit $c", command(script, mode, language_code()));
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
    let text = format!("{}; if ($c -ne 0 -and $c -ne 3010) {{ Read-Host 'Enter' | Out-Null }}; exit $c", command(script, mode, language_code()));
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
    c.args(args).env(LANGUAGE, language_code()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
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
    fn only_what_administrators_alone_can_change_is_protected() {
        assert!(protected(&powershell()));
        let own = std::env::temp_dir().join(format!("smooth-open-{}.ps1", std::process::id()));
        std::fs::write(&own, "exit 0").unwrap();
        // Everybody may change this one.
        let open = Command::new("icacls").arg(&own).args(["/grant", "*S-1-1-0:(M)"]).stdout(Stdio::null()).status().unwrap();
        assert!(open.success() && !protected(&own));
        assert!(!protected(Path::new(r"C:\there is no such file.ps1")));
        let _ = std::fs::remove_file(&own);
    }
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
