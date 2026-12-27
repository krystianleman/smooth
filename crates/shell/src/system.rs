//! The page of the settings for what scripts change in Windows. Each of them runs as a process of its own, and nobody waits for it here.
use crate::app::App;
use crate::jobs::{Link, Msg};
use crate::views::topic;
use smooth_core::i18n::tr;
use smooth_core::system::{self, Item, Mode, Now};
use smooth_platform::{scripts, util, wins};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One entry of the list, and what is known about it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub item: Item,
    pub now: Now,
    pub busy: Option<Mode>,
    /// Why the last change did not work.
    pub said: Option<String>,
}

/// What the list beside the program has for this computer.
pub fn entries(shell: bool) -> Vec<Entry> {
    let Ok(path) = std::env::current_exe().map(|p| p.with_file_name(system::LIST)) else { return vec![] };
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let items = system::list(&text, path.parent().unwrap_or(&path), shell, smooth_core::i18n::language_code(), |p| p.is_file());
    items.into_iter().map(|item| Entry { item, ..Default::default() }).collect()
}

fn refused() -> String {
    tr("Others can change this file, so it does not run as administrator").into()
}

/// Looking takes a few seconds each, most of it waiting.
const AT_ONCE: usize = 3;
const PATIENCE: Duration = Duration::from_secs(90);

fn look(link: &Link, all: Vec<(usize, Item)>) {
    let n = all.len().min(AT_ONCE);
    let all = Arc::new(Mutex::new(all.into_iter()));
    for _ in 0..n {
        let (link, all) = (link.clone(), all.clone());
        util::thread("system", move || loop {
            let next = all.lock().unwrap_or_else(|e| e.into_inner()).next();
            let Some((i, item)) = next else { return };
            let (code, said) = if scripts::allowed(&item.script, false) { scripts::run(&item.script, Mode::State, Some(PATIENCE)) } else { (None, refused()) };
            link.send(Msg::System(i, Mode::State, code, said));
        });
    }
}

impl App {
    /// Read the list again, unless something of it is running.
    pub fn read_system(&mut self) {
        if self.st.system.iter().any(|e| e.busy.is_some()) {
            return;
        }
        let all = entries(self.st.shell);
        if !all.iter().map(|e| &e.item).eq(self.st.system.iter().map(|e| &e.item)) {
            self.st.system = all;
        }
        self.st.system_sure = None;
    }
    /// Ask all of them how things are.
    pub fn look_at_system(&mut self) {
        let mut all = vec![];
        for (i, e) in self.st.system.iter_mut().enumerate() {
            if e.busy.is_none() && e.item.modes.contains(&Mode::State) {
                e.busy = Some(Mode::State);
                all.push((i, e.item.clone()));
            }
        }
        look(&self.link, all);
    }
    /// Change something, or first ask whether that is meant.
    pub fn change_system(&mut self, i: usize, mode: Mode) {
        self.dirty |= topic::VIEW;
        let sure = self.st.system_sure.take() == Some(i);
        let Some(e) = self.st.system.get_mut(i).filter(|e| e.busy.is_none()) else { return };
        if mode == Mode::Apply && !e.item.warn.is_empty() && !sure {
            self.st.system_sure = Some(i);
            return;
        }
        (e.busy, e.said) = (Some(mode), None);
        let (item, link) = (e.item.clone(), self.link.clone());
        util::thread("system change", move || {
            let file = if item.is_script() { &item.script } else { &item.program };
            let (code, said) = if !scripts::allowed(file, item.admin) {
                (None, refused())
            } else if !item.is_script() {
                (scripts::program(&item.program, &item.args), String::new())
            } else if item.admin && !wins::elevated(std::process::id()) {
                match scripts::run_as_admin(&item.script, mode) {
                    // It has said the rest in its own window.
                    Some(c) => (Some(c), String::new()),
                    None => (None, tr("Windows did not allow it").into()),
                }
            } else {
                scripts::run(&item.script, mode, None)
            };
            link.send(Msg::System(i, mode, code, said));
        });
    }
    pub fn system_answered(&mut self, i: usize, mode: Mode, code: Option<i32>, said: &str) {
        self.dirty |= topic::VIEW;
        let Some(e) = self.st.system.get_mut(i).filter(|e| e.busy == Some(mode)) else { return };
        e.busy = None;
        if mode == Mode::State {
            e.now = system::state(code, said);
            return;
        }
        e.said = system::outcome(code, said).map(|s| if s.is_empty() { tr("That did not work").into() } else { s });
        if e.item.modes.contains(&Mode::State) {
            e.busy = Some(Mode::State);
            look(&self.link, vec![(i, e.item.clone())]);
        }
    }
}
