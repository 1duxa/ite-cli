//! Tasks, time entries, the local draft store and merging with the server.

use std::{
    collections::HashSet,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use chrono::{Datelike, NaiveDate};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::vault::{self, Vault};

/// Buffer slots always shown; the buffer grows past them as needed.
pub const SLOTS: usize = 9;

/// Longest description the server stores.
pub const DESC_MAX: usize = 254;

/// Length as the server counts it, in UTF-16 units.
pub fn desc_len(s: &str) -> usize {
    s.trim().encode_utf16().count()
}

/// The line that marks an answer to a support ticket, up to its semicolon:
/// "Відповідь на Online-звернення https://… ;"
static REPLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)Відповідь\s+на\s+(?:online|онлайн)[\s-]*звернення\s*[^\s;]+\s*;").expect("valid pattern")
});

/// Put a task's comment at the beginning of a description: all of it if that
/// fits, else only its reply line, else that line instead of the one already
/// there. Text that is there but further on moves to the beginning.
/// `None` if the description begins with it already.
pub fn prepend_comment(comment: &str, desc: &str) -> Result<Option<String>, &'static str> {
    let (comment, desc) = (comment.trim(), desc.trim());
    if comment.is_empty() {
        return Err("the task has no comment");
    }
    // `text`, then the description without what stood at `cut`.
    let begin = |text: &str, cut: std::ops::Range<usize>| {
        let (before, after) = (desc[..cut.start].trim_end(), desc[cut.end..].trim_start());
        let parts = [text, before, after];
        let s = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        (desc_len(&s) <= DESC_MAX).then_some(s)
    };
    let place = |text: &str| desc.find(text).map_or(0..0, |i| i..i + text.len());

    if desc.starts_with(comment) {
        return Ok(None);
    }
    if let Some(s) = begin(comment, place(comment)) {
        return Ok(Some(s));
    }
    let line = REPLY.find(comment).ok_or("the comment does not fit and has no reply line")?.as_str();
    if desc.starts_with(line) {
        return Ok(None);
    }
    if let Some(s) = begin(line, place(line)) {
        return Ok(Some(s));
    }
    let old = REPLY.find(desc).ok_or("no room for the reply line")?;
    begin(line, old.range()).map(Some).ok_or("no room for the reply line")
}

/// `KITT` when our side pays (Cyrillic А). Empty means the customer pays.
pub const WE_PAY: &str = "\u{410}";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub kpld: u64,
    pub name: String,
    pub obj: String,
    pub kzaj: String,
    /// `PLDSQL.COMMENT1`, the text a description on this task starts with.
    pub comment: String,
    /// Pricing type; `None` if the server does not report it.
    pub kitt: Option<String>,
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
        let hay = format!("{} {} {}", self.code(), self.name, self.comment).to_lowercase();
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
    /// Pricing type; `None` leaves the choice to the server.
    pub kitt: Option<String>,
}

impl Fields {
    pub fn minutes(&self) -> u32 {
        self.to.saturating_sub(self.from).into()
    }

    /// Equality on what the user edits, except the pricing type; `obj` and
    /// `kzaj` follow from `kpld`.
    pub fn same(&self, o: &Fields) -> bool {
        (self.date, self.from, self.to, self.kpld) == (o.date, o.from, o.to, o.kpld)
            && self.desc.trim() == o.desc.trim()
            && self.place == o.place
    }

    /// `same`, and no disagreement about a pricing type both sides know.
    fn agrees(&self, o: &Fields) -> bool {
        self.same(o) && (self.kitt.is_none() || o.kitt.is_none() || self.kitt == o.kitt)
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
            Some((_, b)) if b.same(&self.cur) && (self.cur.kitt.is_none() || self.cur.kitt == b.kitt) => {
                Status::Synced
            }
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
    /// The entry being recorded, and the second of its first minute.
    pub running: Option<(u64, u32)>,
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

    /// An entry other than `key` that shares time with this range.
    pub fn overlap(&self, key: u64, date: NaiveDate, from: u16, to: u16) -> Option<&Entry> {
        self.entries.iter().find(|e| {
            !e.deleted && e.key != key && e.cur.date == date && e.cur.from < to && from < e.cur.to
        })
    }

    /// Parts of `from..to` without an entry.
    pub fn gaps(&self, date: NaiveDate, from: u16, to: u16) -> Vec<(u16, u16)> {
        let mut busy: Vec<_> = self
            .entries
            .iter()
            .filter(|e| !e.deleted && e.cur.date == date)
            .map(|e| (e.cur.from, e.cur.to))
            .collect();
        busy.sort_unstable();
        let (mut at, mut gaps) = (from, vec![]);
        for (a, b) in busy.into_iter().chain([(to, to)]) {
            if a.min(to) > at {
                gaps.push((at, a.min(to)));
            }
            at = at.max(b);
        }
        gaps
    }

    /// Add tasks we have not seen, refresh the ones we have.
    pub fn learn(&mut self, tasks: &[Task]) {
        for t in tasks {
            match self.tasks.iter_mut().find(|x| x.kpld == t.kpld) {
                Some(x) => x.clone_from(t),
                None => self.tasks.push(t.clone()),
            }
            for slot in self.buffer.iter_mut().flatten().filter(|b| b.kpld == t.kpld) {
                slot.clone_from(t);
            }
        }
    }

    /// Keep one empty slot at the end, and no more than that past the first nine.
    pub fn fit_buffer(&mut self) {
        let used = self.buffer.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
        self.buffer.resize((used + 1).max(SLOTS), None);
    }

    /// Filled slots whose number starts with `digits`, the exact one first.
    pub fn numbered(&self, digits: &str) -> Vec<(usize, &Task)> {
        let all = self.buffer.iter().enumerate();
        all.filter_map(|(i, t)| Some((i, t.as_ref()?)))
            .filter(|(i, _)| (i + 1).to_string().starts_with(digits))
            .collect()
    }

    pub fn task(&self, kpld: u64) -> Option<&Task> {
        self.buffer.iter().flatten().chain(&self.tasks).find(|t| t.kpld == kpld)
    }

    /// The description after moving an entry from task `old` to `new`.
    /// Only the task's comment is filled in, never its name. Text the user wrote
    /// stays; the comment of `old` goes, as does its name, which 0.1 filled in.
    pub fn describe(&self, old: u64, new: &Task, desc: &str) -> String {
        let mut own = desc.trim();
        if let Some(old) = self.task(old) {
            if !old.comment.is_empty() {
                own = own.strip_prefix(&old.comment).unwrap_or(own).trim();
            }
            if own == old.name.chars().take(DESC_MAX).collect::<String>().trim() {
                own = "";
            }
        }
        if own.starts_with(&new.comment) {
            own.into()
        } else {
            format!("{} {own}", new.comment).trim_end().into()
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
                let changed = e.base.as_ref().is_some_and(|b| !b.1.agrees(&f));
                if !e.dirty() {
                    e.cur = f.clone();
                } else if changed && (e.deleted || !e.cur.agrees(&f)) {
                    e.error = Some("also changed on the server; sync again to overwrite it".into());
                    conflicts.insert(e.key);
                }
                e.base = Some((id, f));
            } else if let Some(e) =
                self.entries.iter_mut().find(|e| e.base.is_none() && e.cur.same(&f))
            {
                // Sent earlier, but the reply got lost: do not create it twice.
                let kitt = e.cur.kitt.take();
                e.cur = Fields { kitt: kitt.or(f.kitt.clone()), ..f.clone() };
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

    pub fn load(path: &Path, vault: Option<&Vault>) -> io::Result<State> {
        let mut state: State = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&vault::open(vault, bytes)?)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e),
        };
        state.fit_buffer();
        Ok(state)
    }

    /// Write to a temporary file and rename, so a crash cannot lose drafts.
    pub fn save(&self, path: &Path, vault: Option<&Vault>) -> io::Result<()> {
        let plain = serde_json::to_vec(self)?;
        let bytes = vault.map_or(Ok(plain.clone()), |v| v.seal(&plain))?;
        let tmp = path.with_extension("tmp");
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut file = opts.open(&tmp)?;
        file.write_all(&bytes)?;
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
    fn buffer_grows_and_finds_slots_by_number() {
        let mut s = State::default();
        s.fit_buffer();
        assert_eq!(s.buffer.len(), 9);
        for n in [1, 2, 9, 11] {
            s.buffer.resize(s.buffer.len().max(n), None);
            s.buffer[n - 1] = Some(Task { kpld: n as u64, ..Default::default() });
            s.fit_buffer();
        }
        assert_eq!(s.buffer.len(), 12);
        let found = |q| s.numbered(q).iter().map(|(i, _)| i + 1).collect::<Vec<_>>();
        assert_eq!(found("1"), [1, 11]);
        assert_eq!(found("11"), [11]);
        assert_eq!(found("2"), [2]);
        assert!(found("3").is_empty());
        s.buffer[10] = None;
        s.fit_buffer();
        assert_eq!(s.buffer.len(), 10);
    }

    #[test]
    fn comment_goes_in_front_as_far_as_it_fits() {
        let line = |n: u32| {
            format!("Відповідь на Online-звернення https://support.it-enterprise.com/TaskDetails.aspx?TaskCode={n} ;")
        };
        let (one, two) = (line(1779966), line(1779967));
        let comment = format!("{one} {}", "к".repeat(60));
        let put = |desc: &str| prepend_comment(&comment, desc);

        // Everything fits, up to the last character.
        assert_eq!(put(""), Ok(Some(comment.clone())));
        let own = "я".repeat(DESC_MAX - desc_len(&comment) - 1);
        assert_eq!(put(&own), Ok(Some(format!("{comment} {own}"))));
        assert_eq!(put(&format!("{comment} {own}")), Ok(None));
        // One more: only the reply line.
        let own = own + "я";
        assert_eq!(put(&own), Ok(Some(format!("{one} {own}"))));
        assert_eq!(put(&format!("{one} {own}")), Ok(None));
        // No room for that either: swap the reply line in the description.
        let own = "я".repeat(DESC_MAX - desc_len(&two) - 1);
        assert_eq!(put(&format!("{two} {own}")), Ok(Some(format!("{one} {own}"))));
        // Wherever the old line stood, the new one goes to the beginning.
        assert_eq!(put(&format!("{own} {two}")), Ok(Some(format!("{one} {own}"))));
        assert_eq!(put(&format!("{own} {one}")), Ok(Some(format!("{one} {own}"))));
        assert_eq!(put(&format!("a {comment} b")), Ok(Some(format!("{comment} a b"))));
        let own = "я".repeat(DESC_MAX);
        assert!(put(&own).is_err());

        assert!(prepend_comment(" ", "x").is_err());
        assert!(prepend_comment(&"к".repeat(200), &"я".repeat(100)).is_err());
        for s in ["відповідь  на онлайн звернення https://link.com;", "Відповідь на online звернення\nhttps://a.b/?c=1  ;"] {
            assert_eq!(REPLY.find(&format!("{s} далі ; ще")).map(|m| m.as_str()), Some(s));
        }
    }

    #[test]
    fn gaps_and_overlaps() {
        let mut s = State::default();
        let date = NaiveDate::default();
        for (from, to) in [(600, 660), (540, 570), (640, 700), (900, 960)] {
            s.add(None, Fields { date, from, to, ..Default::default() });
        }
        assert_eq!(s.gaps(date, 527, 930), [(527, 540), (570, 600), (700, 900)]);
        assert_eq!(s.gaps(date, 610, 690), []);
        assert_eq!(s.gaps(date, 950, 1000), [(960, 1000)]);
        assert!(s.overlap(0, date, 570, 600).is_none());
        assert_eq!(s.overlap(0, date, 560, 600).map(|e| e.key), Some(2));
        assert!(s.overlap(2, date, 560, 600).is_none());
        s.entries[1].deleted = true;
        assert!(s.overlap(0, date, 540, 570).is_none());
    }

    #[test]
    fn descriptions_start_with_the_task_comment() {
        let task = |kpld, name: &str, comment: &str| Task {
            kpld,
            name: name.into(),
            comment: comment.into(),
            ..Default::default()
        };
        let (one, two, plain) = (task(7, "a", "link/7 ;"), task(8, "b", "link/8 ;"), task(9, "Нарада", ""));
        let s = State { tasks: vec![one.clone(), two.clone(), plain.clone()], ..Default::default() };
        assert_eq!(s.describe(0, &one, ""), "link/7 ;");
        assert_eq!(s.describe(0, &one, "зробив"), "link/7 ; зробив");
        assert_eq!(s.describe(0, &one, "link/7 ; зробив"), "link/7 ; зробив");
        assert_eq!(s.describe(7, &one, "link/7 ; зробив"), "link/7 ; зробив");
        assert_eq!(s.describe(7, &two, "link/7 ; зробив"), "link/8 ; зробив");
        assert_eq!(s.describe(9, &one, "Нарада"), "link/7 ;");
        assert_eq!(s.describe(7, &plain, "link/7 ;"), "");
        assert_eq!(s.describe(0, &plain, ""), "");
        assert_eq!(s.describe(0, &plain, "своє"), "своє");
    }

    #[test]
    fn pricing_type() {
        let k = |kitt: Option<&str>| Fields { kitt: kitt.map(Into::into), ..f(1, "x") };
        let mut s = State::default();
        // Appearing on the server for the first time is not a change.
        let key = s.add(Some((1, k(None))), Fields { desc: "mine".into(), ..k(None) });
        assert!(s.merge(day(1), vec![(1, k(Some("")))]).is_empty());
        s.get(key).unwrap().cur = k(Some(WE_PAY));
        assert_eq!(s.get(key).unwrap().status(), Status::Modified);
        s.get(key).unwrap().cur = k(None);
        assert_eq!(s.get(key).unwrap().status(), Status::Synced);
        // Changed on the server while we edited something else.
        s.get(key).unwrap().cur = Fields { desc: "mine".into(), ..k(Some("")) };
        assert_eq!(s.merge(day(1), vec![(1, k(Some(WE_PAY)))]).len(), 1);
        // Adopting a lost create keeps the choice made here.
        let mut s = State::default();
        let key = s.add(None, k(Some(WE_PAY)));
        s.merge(day(1), vec![(1, k(Some("")))]);
        assert_eq!((s.entries.len(), s.get(key).unwrap().status()), (1, Status::Modified));
    }

    #[test]
    fn reads_tasks_saved_by_older_versions() {
        let t: Task = serde_json::from_str(r#"{"kpld":1,"name":"a","obj":"","kzaj":""}"#).unwrap();
        assert_eq!((t.kpld, t.kitt), (1, None));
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
