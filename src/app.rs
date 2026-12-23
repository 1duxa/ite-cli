//! Application state and key handling.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::PathBuf,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

use chrono::{Datelike, Days, Local, Months, NaiveDate};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    api::{Op, OpKind, Req, Resp},
    creds::Creds,
    input::{TextInput, latin},
    model::*,
};

/// Codes the service knows for "place of work".
pub const PLACES: [(&str, &str); 9] = [
    ("", "Основний офіс"),
    ("Д", "Робота вдома"),
    ("К", "Виїзд на об'єкт замовника"),
    ("П", "Офіс в КПІ"),
    ("Г", "Готель"),
    ("Б", "Хвороба"),
    ("О", "Відпочинок"),
    ("С", "Узгоджене відхилення від СКД"),
    ("Я", "Інше"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Tasks,
    Track,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Buffer,
    Log,
}

pub struct Edit {
    pub key: u64,
    /// Description, from, to.
    pub boxes: [TextInput; 3],
    pub focus: usize,
}

#[derive(Clone, Copy)]
pub enum Target {
    Entry(u64),
    Slot(usize),
}

pub struct Picker {
    pub target: Target,
    pub query: TextInput,
    pub sel: usize,
}

pub struct Login {
    /// Login, password.
    pub boxes: [TextInput; 2],
    pub focus: usize,
    pub busy: bool,
    pub error: Option<String>,
}

pub enum Mode {
    Normal,
    Edit(Edit),
    Picker(Picker),
    Filter,
    Help,
    Login(Login),
}

pub enum Sync {
    Idle,
    /// Fetching the months with changes, to notice conflicts before sending.
    Pull { left: BTreeSet<NaiveDate>, skip: HashSet<u64> },
    Push { left: usize, ok: usize, failed: usize, held: usize },
}

pub struct App {
    pub state: State,
    path: Option<PathBuf>,
    dir: PathBuf,
    profile: String,
    login: String,
    tx: Sender<Req>,
    pub mode: Mode,
    pub page: Page,
    pub pane: Pane,
    pub day: NaiveDate,
    pub sel: Option<u64>,
    pub slot: usize,
    pub task_sel: usize,
    pub filter: TextInput,
    pub sync: Sync,
    pub user: String,
    pub online: bool,
    pub waiting: usize,
    pub badges: HashMap<NaiveDate, (u16, Option<u16>)>,
    pub msg: Option<(String, bool)>,
    /// Terminal cannot report Ctrl+digit; show the fallback keys instead.
    pub basic_keys: bool,
    pub quit: bool,
    loaded: HashSet<NaiveDate>,
    undo: Vec<Vec<Entry>>,
    yanked: Option<Fields>,
    search_at: Option<Instant>,
    hits: (String, Vec<u64>),
    save: bool,
}

impl App {
    pub fn new(tx: Sender<Req>, dir: PathBuf, profile: String, creds: Option<Creds>) -> Self {
        let mut app = App {
            state: State { buffer: vec![None; SLOTS], ..Default::default() },
            path: None,
            dir,
            profile,
            login: String::new(),
            tx,
            mode: Mode::Normal,
            page: Page::Track,
            pane: Pane::Log,
            day: Local::now().date_naive(),
            sel: None,
            slot: 0,
            task_sel: 0,
            filter: TextInput::default(),
            sync: Sync::Idle,
            user: String::new(),
            online: false,
            waiting: 0,
            badges: HashMap::new(),
            msg: None,
            basic_keys: false,
            quit: false,
            loaded: HashSet::new(),
            undo: vec![],
            yanked: None,
            search_at: None,
            hits: Default::default(),
            save: false,
        };
        match creds {
            Some(creds) => {
                app.open_state(&creds.login);
                app.user = creds.login.clone();
                app.send(Req::Login { creds, save: false });
            }
            None => app.ask_login("", None),
        }
        app
    }

    fn ask_login(&mut self, login: &str, error: Option<String>) {
        let focus = usize::from(!login.is_empty());
        let boxes = [TextInput::new(login), TextInput::default()];
        self.mode = Mode::Login(Login { boxes, focus, busy: false, error });
    }

    fn open_state(&mut self, login: &str) {
        let path = state_path(&self.dir, &self.profile, login);
        if self.path.as_ref() == Some(&path) {
            return;
        }
        match State::load(&path) {
            Ok(s) => self.state = s,
            Err(e) => {
                // Keep the unreadable file: it may hold unsent entries.
                let bak = path.with_extension("broken.json");
                let _ = std::fs::rename(&path, &bak);
                self.state = State { buffer: vec![None; SLOTS], ..Default::default() };
                self.fail(format!("Local data was unreadable ({e}), kept as {}", bak.display()));
            }
        }
        self.path = Some(path);
        self.login = login.into();
        // Nothing of the previous user may leak into this one.
        self.undo.clear();
        self.badges.clear();
        self.yanked = None;
        self.select_first();
    }

    fn send(&mut self, r: Req) {
        self.waiting += 1;
        if self.tx.send(r).is_err() {
            self.fail("The network worker stopped; restart the app".into());
        }
    }

    fn say(&mut self, s: impl Into<String>) {
        self.msg = Some((s.into(), false));
    }

    fn fail(&mut self, s: String) {
        self.msg = Some((s, true));
    }

    /// Called on every turn of the main loop.
    pub fn tick(&mut self) {
        if self.search_at.is_some_and(|t| Instant::now() >= t) {
            self.search_at = None;
            let q = match &self.mode {
                Mode::Picker(p) => p.query.text(),
                _ => self.filter.text(),
            };
            let q = q.trim().to_string();
            if self.online && !q.is_empty() && self.hits.0 != q {
                self.send(Req::Search(q));
            }
        }
        if std::mem::take(&mut self.save)
            && let Some(path) = &self.path
            && let Err(e) = self.state.save(path)
        {
            self.fail(format!("Could not save local data: {e}"));
        }
    }

    // ---------------------------------------------------------------- data

    pub fn syncing(&self) -> bool {
        !matches!(self.sync, Sync::Idle)
    }

    pub fn unsynced(&self) -> usize {
        self.state.entries.iter().filter(|e| e.dirty()).count()
    }

    pub fn day_entries(&self, day: NaiveDate) -> Vec<&Entry> {
        let mut v: Vec<_> = self.state.entries.iter().filter(|e| e.cur.date == day).collect();
        v.sort_by_key(|e| (e.cur.from, e.cur.to, e.key));
        v
    }

    /// Local matches, then whatever the server found for the same text.
    pub fn find_tasks(&self, query: &str, buffer_first: bool) -> Vec<&Task> {
        let q = query.trim().to_lowercase();
        let hits: &[u64] = if self.hits.0.to_lowercase() == q { &self.hits.1 } else { &[] };
        let mut v: Vec<&Task> =
            self.state.tasks.iter().filter(|t| t.matches(&q) || hits.contains(&t.kpld)).collect();
        if buffer_first {
            v.sort_by_key(|t| !self.state.buffer.iter().flatten().any(|b| b.kpld == t.kpld));
        }
        v
    }

    fn select_first(&mut self) {
        self.sel = self.day_entries(self.day).first().map(|e| e.key);
    }

    fn fix_selection(&mut self) {
        let list = self.day_entries(self.day);
        if !list.iter().any(|e| Some(e.key) == self.sel) {
            self.sel = list.first().map(|e| e.key);
        }
    }

    fn load_month(&mut self) {
        let first = first_day(self.day);
        if self.online && self.loaded.insert(first) {
            self.send(Req::Month(first));
        }
    }

    fn go_to(&mut self, day: NaiveDate) {
        self.day = day;
        self.select_first();
        self.load_month();
    }

    fn refresh(&mut self) {
        self.loaded.clear();
        self.loaded.insert(first_day(self.day));
        self.send(Req::Tasks);
        self.send(Req::Month(first_day(self.day)));
        self.say("Refreshing…");
    }

    pub fn on_resp(&mut self, r: Resp) {
        if !matches!(r, Resp::Pushed(..)) {
            self.waiting = self.waiting.saturating_sub(1);
        }
        match r {
            Resp::Login(Ok((name, stored))) => {
                self.online = true;
                if let Mode::Login(l) = &self.mode {
                    let login = l.boxes[0].text().trim().to_string();
                    self.mode = Mode::Normal;
                    self.open_state(&login);
                    self.user = login;
                }
                if !name.is_empty() {
                    self.user = name;
                }
                self.refresh();
                match stored {
                    Some(Ok(place)) => self.say(format!("Logged in. Password kept in: {place}")),
                    Some(Err(e)) => self.fail(format!("Logged in, but the password was not stored: {e}")),
                    None => {}
                }
            }
            Resp::Login(Err(e)) => match &mut self.mode {
                Mode::Login(l) => {
                    l.busy = false;
                    l.error = Some(e.to_string());
                }
                _ => self.on_error(e),
            },
            Resp::Tasks(Ok(tasks)) => {
                self.online = true;
                self.state.tasks.clear();
                self.state.learn(&tasks);
                self.hits = Default::default();
                self.save = true;
            }
            Resp::Search(q, Ok(tasks)) => {
                self.state.learn(&tasks);
                self.save = true;
                self.hits = (q, tasks.iter().map(|t| t.kpld).collect());
            }
            Resp::Month(month, Ok((entries, badges))) => {
                self.online = true;
                for (d, from, to) in badges {
                    let b = self.badges.entry(d).or_insert((from, to));
                    *b = (b.0.min(from), b.1.max(to));
                }
                let conflicts = self.state.merge(month, entries);
                // Snapshots from before the merge would bring back old ids.
                self.undo.clear();
                self.loaded.insert(month);
                self.save = true;
                self.fix_selection();
                if let Sync::Pull { left, skip } = &mut self.sync {
                    skip.extend(&conflicts);
                    left.remove(&month);
                    if left.is_empty() {
                        self.push();
                    }
                } else if !conflicts.is_empty() {
                    self.fail(format!("{} changed here and on the server, see the red notes", entries_n(conflicts.len())));
                } else if self.msg.as_ref().is_some_and(|m| m.0 == "Refreshing…") {
                    self.msg = None;
                }
            }
            Resp::Tasks(Err(e)) | Resp::Search(_, Err(e)) => self.on_error(e),
            Resp::Month(m, Err(e)) => {
                self.loaded.remove(&m);
                if matches!(self.sync, Sync::Pull { .. }) {
                    self.sync = Sync::Idle;
                }
                self.on_error(e);
            }
            Resp::Pushed(op, result) => self.pushed(*op, result),
            Resp::PushDone => {
                if let Sync::Push { ok, failed, held, .. } = self.sync {
                    let mut s = format!("Sent {}", entries_n(ok));
                    if failed > 0 {
                        s += &format!(", {failed} failed");
                    }
                    if held > 0 {
                        s += &format!(", {held} held back, see the red notes");
                    }
                    self.msg = Some((s, failed + held > 0));
                }
                self.sync = Sync::Idle;
            }
        }
    }

    fn on_error(&mut self, e: crate::api::Error) {
        use crate::api::Error;
        match e {
            Error::Auth(m) => {
                self.online = false;
                self.commit_edit();
                let login = self.login.clone();
                if !matches!(self.mode, Mode::Login(_)) {
                    self.ask_login(&login, Some(m));
                }
            }
            Error::Net(m) => {
                self.online = false;
                self.fail(format!("Offline, entries are kept, r retries. {m}"));
            }
            Error::Server(m) => self.fail(m),
        }
    }

    // ---------------------------------------------------------------- sync

    fn start_sync(&mut self) {
        if self.syncing() || !self.commit_edit() {
            return;
        }
        self.mode = Mode::Normal;
        let left: BTreeSet<_> =
            self.state.entries.iter().filter(|e| e.dirty()).map(|e| first_day(e.cur.date)).collect();
        if left.is_empty() {
            return self.say("Everything is already SYNC-ed");
        }
        for m in &left {
            self.send(Req::Month(*m));
        }
        self.sync = Sync::Pull { left, skip: HashSet::new() };
        self.say("Syncing…");
    }

    fn push(&mut self) {
        let Sync::Pull { skip, .. } = std::mem::replace(&mut self.sync, Sync::Idle) else { return };
        let mut held = skip.len();
        let mut ops = vec![];
        for e in self.state.entries.iter_mut().filter(|e| e.dirty() && !skip.contains(&e.key)) {
            e.error = None;
            let kind = match (e.status(), &e.base) {
                (Status::Deleted, Some((id, _))) => OpKind::Delete(*id),
                _ if e.cur.kpld == 0 => {
                    e.error = Some("no task yet, press t to pick one".into());
                    held += 1;
                    continue;
                }
                _ if desc_len(&e.cur.desc) > DESC_MAX => {
                    e.error = Some(too_long(&e.cur.desc));
                    held += 1;
                    continue;
                }
                (_, Some((id, _))) => OpKind::Update(*id, e.cur.clone()),
                (_, None) => OpKind::Create(e.cur.clone()),
            };
            ops.push(Op { key: e.key, kind });
        }
        self.sync = Sync::Push { left: ops.len(), ok: 0, failed: 0, held };
        self.send(Req::Push(ops));
    }

    fn pushed(&mut self, op: Op, result: Result<(u64, Fields), crate::api::Error>) {
        let mut good = result.is_ok();
        let wanted = match &op.kind {
            OpKind::Create(f) | OpKind::Update(_, f) => f.kitt.clone(),
            OpKind::Delete(_) => None,
        };
        match result {
            Ok(_) if matches!(op.kind, OpKind::Delete(_)) => {
                self.state.entries.retain(|e| e.key != op.key);
                self.fix_selection();
            }
            Ok((id, fields)) => {
                if let Some(e) = self.state.get(op.key) {
                    e.cur = fields.clone();
                    if wanted.is_some() && wanted != fields.kitt {
                        good = false;
                        e.cur.kitt = wanted;
                        e.error = Some("saved, but the server did not store who pays".into());
                    }
                    e.base = Some((id, fields));
                }
            }
            Err(err) => {
                if let Some(e) = self.state.get(op.key) {
                    e.error = Some(err.to_string());
                }
            }
        }
        if let Sync::Push { left, ok, failed, .. } = &mut self.sync {
            *left = left.saturating_sub(1);
            *(if good { ok } else { failed }) += 1;
        }
        self.save = true;
    }

    // ------------------------------------------------------------- editing

    /// Remember the entries for `u`. False while a sync is running.
    fn change(&mut self) -> bool {
        if self.syncing() {
            self.say("Sync is running, one moment…");
            return false;
        }
        self.undo.push(self.state.entries.clone());
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
        self.save = true;
        true
    }

    /// The selected entry, if it may be edited.
    fn selected(&mut self) -> Option<u64> {
        let key = self.sel;
        match key.and_then(|k| self.state.get(k)) {
            None => self.say("No entry selected, press a to add one"),
            Some(e) if e.deleted => self.say("This entry is marked for deletion, d brings it back"),
            Some(_) => return key,
        }
        None
    }

    fn insert(&mut self, mut f: Fields) {
        if !self.change() {
            return;
        }
        let len = f.to.saturating_sub(f.from).max(1);
        let last = self.day_entries(self.day).iter().filter(|e| !e.deleted).map(|e| e.cur.to).max();
        let start = last.or(self.badges.get(&self.day).map(|b| b.0)).unwrap_or(9 * 60);
        f.date = self.day;
        f.from = start.min(1439 - 1);
        f.to = (f.from + len).min(1439);
        self.sel = Some(self.state.add(None, f));
        self.pane = Pane::Log;
    }

    fn assign(&mut self, key: u64, t: &Task) {
        if !self.change() {
            return;
        }
        let was = self.state.get(key).map_or(0, |e| e.cur.kpld);
        let text = match &self.mode {
            // An open description box holds newer text than the entry.
            Mode::Edit(ed) if ed.key == key => ed.boxes[0].text(),
            _ => self.state.get(key).map(|e| e.cur.desc.clone()).unwrap_or_default(),
        };
        let desc = self.state.describe(was, t, &text);
        if let Some(e) = self.state.get(key) {
            let old = std::mem::replace(&mut e.cur.kpld, t.kpld);
            if old != t.kpld {
                e.cur.obj.clone_from(&t.obj);
                e.cur.kzaj.clone_from(&t.kzaj);
                e.cur.kitt.clone_from(&t.kitt);
            }
            e.cur.desc.clone_from(&desc);
            e.error = None;
        }
        if let Mode::Edit(ed) = &mut self.mode
            && ed.key == key
        {
            ed.boxes[0] = TextInput::new(&desc);
        }
        self.say(format!("Task {}", t.code()));
    }

    fn assign_slot(&mut self, n: usize) {
        let Some(t) = self.state.buffer[n].clone() else {
            return self.say(format!("Buffer slot {} is empty, fill it on the Tasks page", n + 1));
        };
        if let Some(key) = self.selected() {
            self.assign(key, &t);
        }
    }

    fn open_edit(&mut self) {
        if self.syncing() {
            return self.say("Sync is running, one moment…");
        }
        let Some(key) = self.selected() else { return };
        let Some(f) = self.state.get(key).map(|e| e.cur.clone()) else { return };
        // Ready to type after the text that came with the task.
        let bare = self.state.task(f.kpld).is_some_and(|t| !t.comment.is_empty() && t.comment == f.desc);
        let desc = if bare { format!("{} ", f.desc) } else { f.desc };
        let mut boxes = [desc, hhmm(f.from), hhmm(f.to)].map(|s| TextInput::new(&s));
        boxes[1].replace = true;
        boxes[2].replace = true;
        self.mode = Mode::Edit(Edit { key, boxes, focus: 0 });
    }

    /// Store the open edit. False if it is not valid and stays open.
    fn commit_edit(&mut self) -> bool {
        let Mode::Edit(ed) = &mut self.mode else { return true };
        let (key, desc) = (ed.key, ed.boxes[0].text().trim().to_string());
        if desc_len(&desc) > DESC_MAX {
            ed.focus = 0;
            self.fail(too_long(&desc));
            return false;
        }
        let (from, to) = (parse_time(&ed.boxes[1].text()), parse_time(&ed.boxes[2].text()));
        let (from, to) = match (from, to) {
            (Some(f), Some(t)) if f < t => (f, t),
            (Some(_), Some(_)) => {
                ed.focus = 2;
                self.fail("“To” must be later than “From”".into());
                return false;
            }
            (f, _) => {
                ed.focus = if f.is_none() { 1 } else { 2 };
                self.fail("Time looks like 9, 930 or 9:30".into());
                return false;
            }
        };
        self.mode = Mode::Normal;
        self.msg = None;
        let Some(mut f) = self.state.get(key).map(|e| e.cur.clone()) else {
            self.fail("This entry was deleted on the server meanwhile".into());
            return true;
        };
        if (&f.desc, f.from, f.to) != (&desc, from, to) && self.change() {
            (f.desc, f.from, f.to) = (desc, from, to);
            if let Some(e) = self.state.get(key) {
                e.cur = f;
                e.error = None;
            }
        }
        true
    }

    // ---------------------------------------------------------------- keys

    pub fn on_paste(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let line = s.replace('\n', " ");
        match &mut self.mode {
            Mode::Edit(e) if e.focus == 0 => e.boxes[0].insert(s.trim_end_matches('\n')),
            Mode::Edit(e) => e.boxes[e.focus].insert(line.trim()),
            Mode::Login(l) => l.boxes[l.focus].insert(line.trim()),
            Mode::Picker(p) => {
                p.query.insert(line.trim());
                p.sel = 0;
                self.search_soon();
            }
            Mode::Filter => {
                self.filter.insert(line.trim());
                self.task_sel = 0;
                self.search_soon();
            }
            _ => {}
        }
    }

    fn search_soon(&mut self) {
        self.search_at = Some(Instant::now() + Duration::from_millis(300));
    }

    pub fn on_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let ch = match k.code {
            KeyCode::Char(c) => latin(c),
            _ => '\0',
        };
        if ctrl && ch == 'q' || ctrl && ch == 'c' && !matches!(self.mode, Mode::Edit(_) | Mode::Picker(_)) {
            self.quit = self.commit_edit();
            return;
        }
        if matches!(self.mode, Mode::Login(_)) {
            return self.key_login(k);
        }

        // Shortcuts that work everywhere.
        let digit = ch.to_digit(10).filter(|d| *d > 0).map(|d| d as usize - 1);
        match (k.code, digit) {
            (_, Some(n)) if ctrl && alt => return self.slot_key(n),
            (_, Some(0)) if ctrl => return self.show(Page::Tasks, self.pane),
            (_, Some(1)) if ctrl => return self.show(Page::Track, self.pane),
            (_, Some(0)) if alt => return self.show(Page::Track, Pane::Buffer),
            (_, Some(1)) if alt => return self.show(Page::Track, Pane::Log),
            (KeyCode::F(1), _) => return self.show(Page::Tasks, self.pane),
            (KeyCode::F(2), _) => return self.show(Page::Track, self.pane),
            (KeyCode::F(5), _) => return self.start_sync(),
            (KeyCode::Enter, _) if ctrl => return self.start_sync(),
            _ => {}
        }

        match &self.mode {
            Mode::Edit(_) => self.key_edit(k),
            Mode::Picker(_) => self.key_picker(k, ctrl.then_some(ch)),
            Mode::Filter => self.key_filter(k),
            Mode::Help => self.mode = Mode::Normal,
            Mode::Normal | Mode::Login(_) => {
                self.msg = None;
                match (k.code, ch) {
                    (_, 'q') if !ctrl => self.quit = true,
                    (_, '?') => self.mode = Mode::Help,
                    (_, 'S') => self.start_sync(),
                    (_, 'r') if !ctrl => self.refresh(),
                    _ if self.page == Page::Tasks => self.key_tasks(k, ch, ctrl, digit),
                    _ if self.pane == Pane::Buffer => self.key_buffer(k, ch, digit),
                    _ => self.key_log(k, ch, digit),
                }
            }
        }
    }

    fn show(&mut self, page: Page, pane: Pane) {
        if self.commit_edit() {
            self.mode = Mode::Normal;
            (self.page, self.pane) = (page, pane);
        }
    }

    /// Ctrl+Alt+N: fill a slot on the Tasks page, otherwise assign from it.
    fn slot_key(&mut self, n: usize) {
        if self.page == Page::Tasks {
            self.put_in_slot(n);
        } else if !matches!(self.mode, Mode::Picker(_)) {
            self.assign_slot(n);
        }
    }

    fn key_login(&mut self, k: KeyEvent) {
        let Mode::Login(l) = &mut self.mode else { return };
        if l.busy {
            return;
        }
        match k.code {
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => l.focus = 1 - l.focus,
            KeyCode::Enter if l.focus == 0 => l.focus = 1,
            KeyCode::Enter => {
                let creds = Creds { login: l.boxes[0].text().trim().into(), password: l.boxes[1].text() };
                if creds.login.is_empty() || creds.password.is_empty() {
                    l.error = Some("Enter both login and password".into());
                    return;
                }
                l.busy = true;
                l.error = None;
                self.send(Req::Login { creds, save: true });
            }
            KeyCode::Esc => self.quit = true,
            _ => {
                l.boxes[l.focus].key(k);
            }
        }
    }

    fn key_edit(&mut self, k: KeyEvent) {
        let Mode::Edit(e) = &mut self.mode else { return };
        let input = &mut e.boxes[e.focus];
        let plain = k.modifiers.is_empty();
        let step = match k.code {
            KeyCode::Tab | KeyCode::Down => 1,
            KeyCode::BackTab | KeyCode::Up => 2,
            KeyCode::Right if plain && input.cursor == input.len() => 1,
            KeyCode::Left if plain && input.cursor == 0 => 2,
            _ => 0,
        };
        if step > 0 {
            e.focus = (e.focus + step) % 3;
            if e.focus > 0 {
                let len = e.boxes[e.focus].len();
                e.boxes[e.focus].cursor = len;
                e.boxes[e.focus].replace = true;
            }
            return;
        }
        match k.code {
            KeyCode::Enter if e.focus == 0 && !plain => input.insert("\n"),
            KeyCode::Esc | KeyCode::Enter => {
                self.commit_edit();
            }
            KeyCode::Char('c') if !plain => {
                self.commit_edit();
            }
            KeyCode::Char(c @ ('+' | '=' | '-')) if e.focus > 0 => {
                if let Some(t) = parse_time(&input.text()) {
                    let t = if c == '-' { t.saturating_sub(15) } else { (t + 15).min(1439) };
                    *input = TextInput::new(&hhmm(t));
                    input.replace = true;
                }
            }
            _ => {
                input.key(k);
            }
        }
    }

    fn key_picker(&mut self, k: KeyEvent, ctrl: Option<char>) {
        let Mode::Picker(p) = &self.mode else { return };
        let (target, sel, query) = (p.target, p.sel, p.query.text());
        let list = self.find_tasks(&query, true);
        let count = list.len();
        let picked = list.get(sel).map(|t| (*t).clone());
        let Mode::Picker(p) = &mut self.mode else { return };
        match (k.code, ctrl) {
            (KeyCode::Esc, _) | (_, Some('c')) => self.mode = Mode::Normal,
            (KeyCode::Down | KeyCode::Tab, _) | (_, Some('n' | 'j')) => {
                p.sel = (sel + 1).min(count.saturating_sub(1));
            }
            (KeyCode::Up | KeyCode::BackTab, _) | (_, Some('p' | 'k')) => p.sel = sel.saturating_sub(1),
            (KeyCode::Enter, _) => {
                let Some(t) = picked else { return };
                self.mode = Mode::Normal;
                match target {
                    Target::Entry(key) => self.assign(key, &t),
                    Target::Slot(n) => {
                        self.state.buffer[n] = Some(t);
                        self.save = true;
                    }
                }
            }
            _ => {
                if p.query.key(k) && p.query.text() != query {
                    p.sel = 0;
                    self.search_soon();
                }
            }
        }
    }

    fn key_filter(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Esc => {
                self.filter = TextInput::default();
                self.task_sel = 0;
                self.mode = Mode::Normal;
            }
            KeyCode::Enter | KeyCode::Down => self.mode = Mode::Normal,
            _ => {
                let old = self.filter.text();
                if self.filter.key(k) && self.filter.text() != old {
                    self.task_sel = 0;
                    self.search_soon();
                }
            }
        }
    }

    fn current_task(&self) -> Option<Task> {
        self.find_tasks(&self.filter.text(), false).get(self.task_sel).map(|t| (*t).clone())
    }

    fn put_in_slot(&mut self, n: usize) {
        let Some(t) = self.current_task() else { return };
        // A task sits in one slot at most.
        for s in &mut self.state.buffer {
            if s.as_ref().is_some_and(|b| b.kpld == t.kpld) {
                *s = None;
            }
        }
        self.say(format!("{} is now buffer task {}", t.code(), n + 1));
        self.state.buffer[n] = Some(t);
        self.save = true;
    }

    fn key_tasks(&mut self, k: KeyEvent, ch: char, ctrl: bool, digit: Option<usize>) {
        let last = self.find_tasks(&self.filter.text(), false).len().saturating_sub(1);
        let at = self.task_sel.min(last);
        self.task_sel = match (k.code, ch) {
            (KeyCode::PageDown, _) | (_, 'd') if ctrl || k.code == KeyCode::PageDown => (at + 15).min(last),
            (KeyCode::PageUp, _) | (_, 'u') if ctrl || k.code == KeyCode::PageUp => at.saturating_sub(15),
            (KeyCode::Down, _) | (_, 'j') => (at + 1).min(last),
            (KeyCode::Up, _) | (_, 'k') => at.saturating_sub(1),
            (KeyCode::Home, _) | (_, 'g') => 0,
            (KeyCode::End, _) | (_, 'G') => last,
            _ => at,
        };
        match (k.code, ch) {
            (_, '/' | '.') => {
                let len = self.filter.len();
                self.filter.cursor = len;
                self.mode = Mode::Filter;
            }
            (KeyCode::Esc, _) => {
                self.filter = TextInput::default();
                self.task_sel = 0;
            }
            (KeyCode::Enter, _) | (_, ' ') => {
                let Some(t) = self.current_task() else { return };
                let slot = |x: &Option<Task>| x.as_ref().is_some_and(|b| b.kpld == t.kpld);
                if let Some(n) = self.state.buffer.iter().position(slot) {
                    self.state.buffer[n] = None;
                    self.save = true;
                    self.say(format!("Removed from buffer slot {}", n + 1));
                } else if let Some(n) = self.state.buffer.iter().position(Option::is_none) {
                    self.put_in_slot(n);
                } else {
                    self.say("The buffer is full, 1-9 replaces a slot");
                }
            }
            _ => {
                if let Some(n) = digit {
                    self.put_in_slot(n);
                }
            }
        }
    }

    fn key_buffer(&mut self, k: KeyEvent, ch: char, digit: Option<usize>) {
        let n = self.slot;
        match (k.code, ch) {
            (KeyCode::Down, _) | (_, 'j') => self.slot = (n + 1).min(SLOTS - 1),
            (KeyCode::Up, _) | (_, 'k') => self.slot = n.saturating_sub(1),
            (_, 'g') => self.slot = 0,
            (_, 'G') => self.slot = SLOTS - 1,
            (_, 'J') if n + 1 < SLOTS => {
                self.state.buffer.swap(n, n + 1);
                self.slot = n + 1;
                self.save = true;
            }
            (_, 'K') if n > 0 => {
                self.state.buffer.swap(n, n - 1);
                self.slot = n - 1;
                self.save = true;
            }
            (_, 'd' | 'x') | (KeyCode::Delete, _) => {
                self.state.buffer[n] = None;
                self.save = true;
            }
            (_, 't') => self.pick(Target::Slot(n)),
            (KeyCode::Enter, _) => self.assign_slot(n),
            (_, 'l') | (KeyCode::Right | KeyCode::Tab | KeyCode::Esc, _) => self.pane = Pane::Log,
            _ => {
                if let Some(d) = digit {
                    self.assign_slot(d);
                }
            }
        }
    }

    fn pick(&mut self, target: Target) {
        self.mode = Mode::Picker(Picker { target, query: TextInput::default(), sel: 0 });
    }

    fn key_log(&mut self, k: KeyEvent, ch: char, digit: Option<usize>) {
        let keys: Vec<u64> = self.day_entries(self.day).iter().map(|e| e.key).collect();
        let at = keys.iter().position(|k| Some(*k) == self.sel).unwrap_or(0);
        let pick = |i: usize| keys.get(i.min(keys.len().saturating_sub(1))).copied();
        let (first, last) = (first_day(self.day), last_day(self.day));
        match (k.code, ch) {
            (KeyCode::Down, _) | (_, 'j') => self.sel = pick(at + 1),
            (KeyCode::Up, _) | (_, 'k') => self.sel = pick(at.saturating_sub(1)),
            (_, 'g') => self.sel = pick(0),
            (_, 'G') => self.sel = pick(usize::MAX),
            (KeyCode::Left, _) | (_, 'h') if self.day > first => self.go_to(self.day - Days::new(1)),
            (KeyCode::Right, _) | (_, 'l') if self.day < last => self.go_to(self.day + Days::new(1)),
            (KeyCode::Home, _) | (_, '0') => self.go_to(first),
            (KeyCode::End, _) | (_, '$') => self.go_to(last),
            (KeyCode::PageUp, _) | (_, 'H') => self.go_to(self.day - Months::new(1)),
            (KeyCode::PageDown, _) | (_, 'L') => self.go_to(self.day + Months::new(1)),
            (_, 'n') => self.go_to(Local::now().date_naive()),
            (_, 'a') => {
                let place = self.state.last_place.clone();
                self.insert(Fields { to: 60, place, ..Default::default() });
            }
            (_, 'i') | (KeyCode::Enter, _) => self.open_edit(),
            (_, 't') => {
                if let Some(key) = self.selected() {
                    self.pick(Target::Entry(key));
                }
            }
            (_, 'd' | 'x') | (KeyCode::Delete, _) => self.delete(),
            (_, 'y') => {
                if let Some(key) = self.selected() {
                    self.yanked = self.state.get(key).map(|e| e.cur.clone());
                    self.say("Copied, p pastes it on any day");
                }
            }
            (_, 'p') => match self.yanked.clone() {
                Some(f) => self.insert(f),
                None => self.say("Nothing copied yet, y copies the entry"),
            },
            (_, 'w') => self.next_place(),
            (_, 'm') => self.toggle_payer(),
            (_, 'u') => match (self.syncing(), self.undo.pop()) {
                (true, _) => self.say("Sync is running, one moment…"),
                (_, Some(old)) => {
                    self.state.entries = old;
                    self.save = true;
                    self.fix_selection();
                }
                _ => self.say("Nothing to undo"),
            },
            (KeyCode::Tab, _) => self.pane = Pane::Buffer,
            _ => {
                if let Some(d) = digit {
                    self.assign_slot(d);
                }
            }
        }
    }

    fn delete(&mut self) {
        let Some(key) = self.sel else { return };
        if !self.change() {
            return;
        }
        let list: Vec<u64> = self.day_entries(self.day).iter().map(|e| e.key).collect();
        let at = list.iter().position(|k| *k == key).unwrap_or(0);
        let Some(e) = self.state.get(key) else { return };
        if e.base.is_some() {
            // Sent entries stay visible until the deletion is synced.
            e.deleted = !e.deleted;
            e.error = None;
        } else {
            self.state.entries.retain(|e| e.key != key);
            self.sel = list.get(at + 1).or(at.checked_sub(1).and_then(|i| list.get(i))).copied();
            self.say("Deleted, u brings it back");
        }
    }

    /// Switch between the customer paying and our side paying.
    fn toggle_payer(&mut self) {
        let Some(key) = self.selected() else { return };
        let in_tasks = self.state.tasks.iter().any(|t| t.kitt.is_some());
        let supported = self.state.get(key).is_some_and(|e| match &e.base {
            Some((_, b)) => b.kitt.is_some(),
            None => in_tasks,
        });
        if !supported {
            return self.fail("The server does not report the pricing type (KITT) yet".into());
        }
        if !self.change() {
            return;
        }
        let Some(e) = self.state.get(key) else { return };
        let ours = e.cur.kitt.as_deref() == Some(WE_PAY);
        e.cur.kitt = Some(if ours { "" } else { WE_PAY }.into());
        e.error = None;
        self.say(if ours { "Customer pays" } else { "We pay" });
    }

    fn next_place(&mut self) {
        let Some(key) = self.selected() else { return };
        if !self.change() {
            return;
        }
        let Some(e) = self.state.get(key) else { return };
        let i = PLACES.iter().position(|p| p.0 == e.cur.place).map_or(0, |i| (i + 1) % PLACES.len());
        e.cur.place = PLACES[i].0.into();
        self.state.last_place = PLACES[i].0.into();
        self.say(format!("Place of work: {}", PLACES[i].1));
    }
}

fn too_long(desc: &str) -> String {
    format!("description is {} over the {DESC_MAX} character limit", desc_len(desc) - DESC_MAX)
}

fn entries_n(n: usize) -> String {
    format!("{n} {}", if n == 1 { "entry" } else { "entries" })
}

/// The day of the month as an index into the strip of days.
pub fn day_index(d: NaiveDate) -> usize {
    d.day0() as usize
}
