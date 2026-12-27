//! Changes of Windows itself, made and undone by scripts of whoever put Smooth on this computer. A list beside the program tells which
//! there are; `docs/SYSTEM.md` describes it. Without the list there is nothing to show.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const LIST: &str = "system.toml";

/// What a script can be asked for. The names are the switches it is started with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Mode {
    #[serde(rename = "Stan")]
    State,
    #[serde(rename = "Zastosuj")]
    Apply,
    #[serde(rename = "Cofnij")]
    Undo,
    #[serde(rename = "Aktualizuj")]
    Update,
}
impl Mode {
    pub fn switch(self) -> &'static str {
        match self {
            Mode::State => "-Stan",
            Mode::Apply => "-Zastosuj",
            Mode::Undo => "-Cofnij",
            Mode::Update => "-Aktualizuj",
        }
    }
}

/// When to show something: with Smooth beside Explorer, or in its place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum When {
    #[default]
    Always,
    Explorer,
    Shell,
}

/// Words, or the same words in several languages: `{ en = "Scans", pl = "Skany" }`.
#[derive(Deserialize)]
#[serde(untagged)]
enum Text {
    One(String),
    Many(BTreeMap<String, String>),
}
impl Text {
    fn pick(self, language: &str) -> String {
        match self {
            Text::One(s) => s,
            Text::Many(mut m) => m.remove(language).or_else(|| m.remove("en")).or_else(|| m.into_values().next()).unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Item {
    pub name: String,
    pub about: String,
    /// A PowerShell script with `modes`, or a program with `args` and the text of its `button`.
    pub script: PathBuf,
    pub modes: Vec<Mode>,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub button: String,
    /// Changes need an administrator. Looking does not.
    pub admin: bool,
    /// Said before a change; it then has to be confirmed.
    pub warn: String,
    pub when: When,
}
impl Item {
    pub fn is_script(&self) -> bool {
        !self.script.as_os_str().is_empty()
    }
}

/// Read the list. Paths in it start from its own folder. What is not there is not shown, and one bad entry costs only itself.
pub fn list(text: &str, dir: &Path, shell: bool, language: &str, there: impl Fn(&Path) -> bool) -> Vec<Item> {
    let table = text.trim_start_matches('\u{feff}').parse::<toml::Table>().unwrap_or_default();
    let all = table.get("item").and_then(|i| i.as_array()).cloned().unwrap_or_default();
    let good = |mut i: Item| {
        let script = i.is_script();
        let path = if script { &mut i.script } else { &mut i.program };
        if i.name.is_empty() || path.as_os_str().is_empty() {
            return None;
        }
        *path = dir.join(&*path);
        let useful = there(path) && if script { !i.modes.is_empty() } else { !i.button.is_empty() };
        let now = match i.when {
            When::Always => true,
            When::Explorer => !shell,
            When::Shell => shell,
        };
        (useful && now).then_some(i)
    };
    let said = |mut v: toml::Value| {
        for (k, x) in v.as_table_mut()?.iter_mut() {
            if matches!(k.as_str(), "name" | "about" | "warn" | "button") {
                *x = x.clone().try_into::<Text>().ok()?.pick(language).into();
            }
        }
        v.try_into::<Item>().ok()
    };
    all.into_iter().filter_map(said).filter_map(good).collect()
}

/// What a script said about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Now {
    #[default]
    Unknown,
    On,
    Off,
    /// So many parts of so many.
    Partly(usize, usize),
    /// Done, but Windows takes part of it over only when it starts again.
    Restart,
    /// No answer, or this one.
    Failed(String),
}

/// Scripts end with 0 for done, 1 for not (all) done, 3010 for done after a restart. Each part is a line with `[TAK]` or `[NIE]` before it,
/// or the same in English.
pub fn state(code: Option<i32>, said: &str) -> Now {
    let count = |a: &str, b: &str| said.lines().map(str::trim_start).filter(|l| l.starts_with(a) || l.starts_with(b)).count();
    match code {
        Some(0) => Now::On,
        Some(3010) => Now::Restart,
        Some(1) => match (count("[TAK]", "[YES]"), count("[NIE]", "[NO]")) {
            (0, _) => Now::Off,
            (on, off) => Now::Partly(on, on + off),
        },
        _ => Now::Failed(trouble(said)),
    }
}
/// How a change went: nothing when it did, otherwise what the script says about it.
pub fn outcome(code: Option<i32>, said: &str) -> Option<String> {
    (!matches!(code, Some(0 | 3010))).then(|| trouble(said))
}
/// The line that tells most: a refusal or a failure, otherwise the last one.
fn trouble(said: &str) -> String {
    let lines = || said.lines().map(str::trim).filter(|l| !l.is_empty());
    let bad = lines().find(|l| ["[ODMOWA]", "[REFUSED]", "[FAIL"].iter().any(|m| l.starts_with(m)));
    let line = bad.or_else(|| lines().last()).unwrap_or_default();
    let line = if bad.is_some() { line.split_once(']').map_or(line, |l| l.1.trim()) } else { line };
    line.chars().take(400).collect()
}

/// Tells scripts and programs in which language to answer.
pub const LANGUAGE: &str = "W11L_LANG";

/// What PowerShell runs. A script that breaks off must not look like one that is done.
pub fn command(script: &Path, mode: Mode, language: &str) -> String {
    let path = script.to_string_lossy().replace('\'', "''");
    let run = format!("& '{path}' {}; $c = $LASTEXITCODE; if ($null -eq $c) {{ $c = 2 }}", mode.switch());
    format!("$env:{LANGUAGE} = '{language}'; $c = 2; try {{ {run} }} catch {{ Write-Host \"[FAIL] $_\" }}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"
[[item]]
name = "Skany"
about = "Bez cyklicznych skanów"
script = 'moduly\skany.ps1'
modes = ["Stan", "Zastosuj", "Cofnij"]
admin = true
warn = "Na pewno?"

[[item]]
name = "Brak pliku"
script = 'moduly\nie_ma.ps1'
modes = ["Stan"]

[[item]]
name = "Zły tryb"
script = 'moduly\skany.ps1'
modes = ["Usun"]

[[item]]
name = "Powłoka"
program = 'E:\inny\w11l.exe'
args = ["start"]
button = "Uruchom"
when = "explorer"

[[item]]
name = "Powrót"
program = 'w11l.exe'
args = ["przywroc"]
button = "Wróć"
when = "shell"
"#;

    #[test]
    fn the_list_and_what_is_left_out() {
        let there = |p: &Path| !p.ends_with("nie_ma.ps1");
        let names = |shell| list(TEXT, Path::new(r"C:\x"), shell, "en", there).into_iter().map(|i| i.name).collect::<Vec<_>>();
        assert_eq!(names(false), ["Skany", "Powłoka"]);
        assert_eq!(names(true), ["Skany", "Powrót"]);
        let all = list(&format!("\u{feff}{TEXT}"), Path::new(r"C:\x"), false, "en", there);
        assert_eq!((all[0].script.as_path(), all[0].modes.as_slice()), (Path::new(r"C:\x\moduly\skany.ps1"), &[Mode::State, Mode::Apply, Mode::Undo][..]));
        assert!(all[0].admin && all[0].warn == "Na pewno?" && !all[1].admin);
        assert_eq!((all[1].program.as_path(), all[1].args.as_slice()), (Path::new(r"E:\inny\w11l.exe"), &["start".to_string()][..]));
        // Nothing useful: nothing shown.
        for bad in ["", "item = 3", "[[item]]\nname = 'x'", "[[item]]\nscript = 'a.ps1'\nmodes = ['Stan']", "[[item]]\nname = 'x'\nscript = 'a.ps1'", "[[item]"] {
            assert!(list(bad, Path::new("."), false, "en", |_| true).is_empty(), "{bad}");
        }
    }
    #[test]
    fn in_the_language_of_the_user() {
        let text = "[[item]]\nname = { pl = 'Skany', en = 'Scans' }\nabout = { pl = 'Tylko po polsku' }\nwarn = 'Wszędzie'\nscript = 'a.ps1'\nmodes = ['Stan']";
        let one = |l| list(text, Path::new("."), false, l, |_| true).remove(0);
        assert_eq!((one("pl").name, one("en").name, one("de").name), ("Skany".into(), "Scans".into(), "Scans".into()));
        assert_eq!((one("de").about, one("en").warn), ("Tylko po polsku".into(), "Wszędzie".into()));
        assert_eq!(state(Some(1), "[YES] a\n[NO] b"), Now::Partly(1, 2));
        assert_eq!(outcome(Some(3), "[REFUSED] No.\nx").as_deref(), Some("No."));
    }
    #[test]
    fn what_a_script_says() {
        let some = "Ochrona: działa\n[TAK] Skan zaplanowany: nigdy (dzien): jest 8, cel 8\n[NIE] Zadanie (z): jest wlaczone, cel wylaczone\n[NIE] Inne\n[POMINIĘTE] x\n";
        assert_eq!(state(Some(1), some), Now::Partly(1, 3));
        assert_eq!(state(Some(1), "[NIE] a\r\n[NIE] b\r\n"), Now::Off);
        assert_eq!((state(Some(0), some), state(Some(3010), "")), (Now::On, Now::Restart));
        assert_eq!(state(Some(3), "coś\n[ODMOWA] Obcy właściciel.\nkoniec"), Now::Failed("Obcy właściciel.".into()));
        assert_eq!(state(None, ""), Now::Failed(String::new()));
        assert_eq!((outcome(Some(0), "x"), outcome(Some(3010), "x")), (None, None));
        assert_eq!(outcome(Some(3), "a\n\nPotrzebne uprawnienia administratora.\n").as_deref(), Some("Potrzebne uprawnienia administratora."));
        assert_eq!(outcome(Some(2), "[PASS] a\n[FAIL 4] b\n[PASS] c").as_deref(), Some("b"));
    }
    #[test]
    fn the_command_keeps_the_path_whole() {
        let c = command(Path::new(r"C:\Ala's $x\a.ps1"), Mode::Undo, "pl");
        assert!(c.starts_with("$env:W11L_LANG = 'pl'; "), "{c}");
        assert!(c.contains(r"& 'C:\Ala''s $x\a.ps1' -Cofnij;"), "{c}");
    }
}
