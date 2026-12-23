//! Tasks, time entries, the local draft store and merging with the server.

use std::{
    collections::HashSet,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

pub const SLOTS: usize = 9;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub kpld: u64,
    pub name: String,
    pub obj: String,
    pub kzaj: String,
}

impl Task {
    pub fn code(&self) -> String {
        [self.kpld.to_string().as_str(), &self.obj, &self.kzaj]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Every word of `query` (already lowercase) must occur somewhere.
    pub fn matches(&self, query: &str) -> bool {
        let hay = format!("{} {}", self.code(), self.name).to_lowercase();
        query.split_whitespace().all(|w| hay.contains(w))
    }
}

/// What the server stores for one time entry. Times are minutes from midnight.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fields {
    pub date: NaiveDate,
    pub from: u16,
    pub to: u16,
    pub kpld: u64,
    pub obj: String,
    pub kzaj: String,
    pub desc: String,
    pub place: String,
}

impl Fields {
    pub fn minutes(&self) -> u32 {
        self.to.saturating_sub(self.from).into()
    }

    /// Equality on what the user edits; `obj` and `kzaj` follow from `kpld`.
    pub fn same(&self, o: &Fields) -> bool {
        (self.date, self.from, self.to, self.kpld) == (o.date, o.from, o.to, o.kpld)
            && self.desc.trim() == o.desc.trim()
            && self.place == o.place
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Synced,
    New,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    /// Local identity, stable across syncs.
    pub key: u64,
    /// Server id and the last known server value; `None` for unsent entries.
    pub base: Option<(u64, Fields)>,
    pub cur: Fields,
    pub deleted: bool,
    pub error: Option<String>,
}

impl Entry {
    pub fn status(&self) -> Status {
        match &self.base {
            None => Status::New,
            Some(_) if self.deleted => Status::Deleted,
            Some((_, b)) if b.same(&self.cur) => Status::Synced,
            Some(_) => Status::Modified,
        }
    }

    pub fn dirty(&self) -> bool {
        self.status() != Status::Synced
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub entries: Vec<Entry>,
    pub tasks: Vec<Task>,
    pub buffer: Vec<Option<Task>>,
    pub last_place: String,
    pub next_key: u64,
}

impl State {
    pub fn add(&mut self, base: Option<(u64, Fields)>, cur: Fields) -> u64 {
        self.next_key += 1;
        self.entries.push(Entry { key: self.next_key, base, cur, deleted: false, error: None });
        self.next_key
    }

    pub fn get(&mut self, key: u64) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.key == key)
    }

    /// Add tasks we have not seen, refresh the ones we have.
    pub fn learn(&mut self, tasks: &[Task]) {
        for t in tasks {
            match self.tasks.iter_mut().find(|x| x.kpld == t.kpld) {
                Some(x) => x.clone_from(t),
                None => self.tasks.push(t.clone()),
            }
        }
    }

    /// Bring one month in line with the server without losing local edits.
    /// Returns keys of entries changed on both sides, which need a look.
    pub fn merge(&mut self, month: NaiveDate, server: Vec<(u64, Fields)>) -> HashSet<u64> {
        let mut conflicts = HashSet::new();
        let ids: HashSet<u64> = server.iter().map(|(id, _)| *id).collect();

        for (id, f) in server {
            let known =
                self.entries.iter().position(|e| e.base.as_ref().is_some_and(|b| b.0 == id));
            if let Some(i) = known {
                let e = &mut self.entries[i];
                let changed = e.base.as_ref().is_some_and(|b| !b.1.same(&f));
                if !e.dirty() {
                    e.cur = f.clone();
                } else if changed && (e.deleted || !e.cur.same(&f)) {
                    e.error = Some("also changed on the server; sync again to overwrite it".into());
                    conflicts.insert(e.key);
                }
                e.base = Some((id, f));
            } else if let Some(e) =
                self.entries.iter_mut().find(|e| e.base.is_none() && e.cur.same(&f))
            {
                // Sent earlier, but the reply got lost: do not create it twice.
                e.cur = f.clone();
                e.base = Some((id, f));
                e.error = None;
            } else {
                self.add(Some((id, f.clone())), f);
            }
        }

        self.entries.retain_mut(|e| {
            let gone = same_month(e.cur.date, month)
                && e.base.as_ref().is_some_and(|b| !ids.contains(&b.0));
            if !gone {
                return true;
            }
            if e.status() != Status::Modified {
                return false;
            }
            e.base = None;
            e.error = Some("deleted on the server; sync again to recreate it".into());
            conflicts.insert(e.key);
            true
        });
        conflicts
    }

    pub fn load(path: &Path) -> io::Result<State> {
        let mut state: State = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e),
        };
        state.buffer.resize(SLOTS, None);
        Ok(state)
    }

    /// Write to a temporary file and rename, so a crash cannot lose drafts.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("tmp");
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut file = opts.open(&tmp)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, path)
    }
}

pub fn state_path(dir: &Path, profile: &str, login: &str) -> PathBuf {
    let safe = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_alphanumeric() || "-_".contains(c) { c.to_string() } else { format!("%{:x}", c as u32) })
            .collect()
    };
    dir.join(format!("{}@{}.json", safe(&login.to_lowercase()), safe(profile)))
}

pub fn same_month(a: NaiveDate, b: NaiveDate) -> bool {
    (a.year(), a.month()) == (b.year(), b.month())
}

pub fn first_day(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap_or(d)
}

pub fn last_day(d: NaiveDate) -> NaiveDate {
    first_day(d) + chrono::Months::new(1) - chrono::Days::new(1)
}

pub fn hhmm(m: u16) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// Accepts `9`, `930`, `0930`, `9:30`, `9.30`.
pub fn parse_time(s: &str) -> Option<u16> {
    let s = s.trim();
    let (h, m) = match s.split_once([':', '.', ',', ' ']) {
        Some((h, m)) => (h, m),
        None if !s.is_ascii() => return None,
        None if s.len() > 2 => s.split_at(s.len() - 2),
        None => (s, "0"),
    };
    let num = |x: &str| {
        (matches!(x.len(), 1 | 2) && x.bytes().all(|b| b.is_ascii_digit()))
            .then(|| x.parse::<u16>().ok())
            .flatten()
    };
    let (h, m) = (num(h)?, num(m)?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }
    fn f(d: u32, desc: &str) -> Fields {
        Fields { date: day(d), from: 540, to: 600, kpld: 7, desc: desc.into(), ..Default::default() }
    }

    #[test]
    fn times() {
        for (s, want) in [("9", 540), ("930", 570), ("0930", 570), ("9:30", 570), ("17.05", 1025)] {
            assert_eq!(parse_time(s), Some(want), "{s}");
        }
        for s in ["", "24", "9:60", "abc", "9:", "+9", "12345", "дві"] {
            assert_eq!(parse_time(s), None, "{s}");
        }
    }

    #[test]
    fn merge_keeps_local_edits_and_updates_clean_entries() {
        let mut s = State::default();
        let edited = s.add(Some((1, f(1, "a"))), f(1, "mine"));
        let clean = s.add(Some((2, f(2, "b"))), f(2, "b"));
        let draft = s.add(None, f(3, "draft"));
        let c = s.merge(day(1), vec![(1, f(1, "a")), (2, f(2, "new"))]);
        assert!(c.is_empty());
        assert_eq!(s.get(edited).unwrap().cur.desc, "mine");
        assert_eq!(s.get(clean).unwrap().cur.desc, "new");
        assert!(!s.get(clean).unwrap().dirty());
        assert_eq!(s.get(draft).unwrap().status(), Status::New);
    }

    #[test]
    fn merge_flags_conflicts_once() {
        let mut s = State::default();
        let k = s.add(Some((1, f(1, "a"))), f(1, "mine"));
        assert!(s.merge(day(1), vec![(1, f(1, "theirs"))]).contains(&k));
        assert!(s.merge(day(1), vec![(1, f(1, "theirs"))]).is_empty());
        assert_eq!(s.get(k).unwrap().status(), Status::Modified);
    }

    #[test]
    fn merge_handles_server_deletes() {
        let mut s = State::default();
        let edited = s.add(Some((1, f(1, "a"))), f(1, "mine"));
        s.add(Some((2, f(2, "b"))), f(2, "b"));
        let gone = s.add(Some((3, f(3, "c"))), f(3, "c"));
        s.get(gone).unwrap().deleted = true;
        let november = s.add(Some((4, Fields { date: NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(), ..f(1, "n") })), Fields { date: NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(), ..f(1, "n") });
        let c = s.merge(day(1), vec![]);
        assert_eq!(c, HashSet::from([edited]));
        assert_eq!(s.entries.iter().map(|e| e.key).collect::<Vec<_>>(), [edited, november]);
        assert_eq!(s.get(edited).unwrap().status(), Status::New);
    }

    #[test]
    fn merge_adopts_entry_whose_create_reply_was_lost() {
        let mut s = State::default();
        let k = s.add(None, f(1, "x"));
        s.merge(day(1), vec![(9, f(1, "x"))]);
        assert_eq!(s.entries.len(), 1);
        assert_eq!(s.get(k).unwrap().status(), Status::Synced);
    }
}
