//! Every distinct desktop the saves went through, kept cheaply.
//!
//! One file per day, `history/2026-12-22.jsonl`, append-only and complete in
//! itself: old days are deleted whole, and a damaged line costs that line.
//! Two kinds of line:
//!
//! ```text
//! {"part":"9f3c…","value":{…}}                  a window, or the monitors, once
//! {"snapshot":{"at":…,"name":"latest","clients":[["9f3c…",0,"title"],…],…}}
//! ```
//!
//! A window that did not change is one short reference in each later
//! snapshot, and a snapshot whose only news is a title or the focus order is
//! not recorded at all. That is what makes it affordable to record every
//! change.

use crate::background::Background;
use crate::session::{migrated, Origin, Session};
use crate::storage;
use crate::workspace::WorkspaceRef;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

/// Where history lives: with the sessions it is the past of.
pub fn dir_for(sessions_dir: &Path) -> PathBuf {
    sessions_dir.join("history")
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Part { part: String, value: Value },
    Snapshot { snapshot: Box<Record> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Record {
    at: DateTime<Utc>,
    name: String,
    #[serde(default)]
    instance: Option<String>,
    schema_version: u32,
    #[serde(default)]
    created_by: String,
    #[serde(default)]
    hyprland_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compositor: Option<Origin>,
    /// What makes it a context, and a template.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    monitors: String,
    /// What each monitor was showing, and whether it had the focus.
    views: Vec<(Option<WorkspaceRef>, bool)>,
    workspaces: String,
    browser_profiles: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    background: Vec<Background>,
    /// Each window's part, its place in the focus order, and its title.
    clients: Vec<(String, i32, String)>,
}

impl Record {
    /// Whether two records are the same desktop: all but when it was seen,
    /// titles, and where you were looking.
    fn same_desktop(&self, other: &Record) -> bool {
        let parts = |r: &Record| -> Vec<String> { r.clients.iter().map(|c| c.0.clone()).collect() };
        self.monitors == other.monitors
            && self.workspaces == other.workspaces
            && self.browser_profiles == other.browser_profiles
            && self.background == other.background
            && self.instance == other.instance
            && parts(self) == parts(other)
    }
}

/// One moment that can be gone back to.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub at: DateTime<Utc>,
    pub name: String,
    pub windows: usize,
    pub instance: Option<String>,
}

fn part(value: Value) -> (String, Value) {
    // Only ever compared with parts of the same file, so it need not mean
    // the same thing to the next version of the standard library.
    let mut h = DefaultHasher::new();
    value.to_string().hash(&mut h);
    (format!("{:016x}", h.finish()), value)
}

/// A session as a record and the parts it refers to.
fn take_apart(session: &Session) -> serde_json::Result<(Record, Vec<(String, Value)>)> {
    let mut monitors = serde_json::to_value(&session.monitors)?;
    for m in monitors.as_array_mut().into_iter().flatten() {
        if let Some(o) = m.as_object_mut() {
            o.remove("active_workspace");
            o.remove("focused");
        }
    }
    let monitors = part(monitors);
    let workspaces = part(serde_json::to_value(&session.workspaces)?);
    let profiles = part(serde_json::to_value(&session.browser_profiles)?);
    let mut parts = Vec::new();
    let mut clients = Vec::new();
    for client in &session.clients {
        let mut value = serde_json::to_value(client)?;
        if let Some(o) = value.as_object_mut() {
            o.remove("title");
            o.remove("focus_history_id");
        }
        let p = part(value);
        clients.push((p.0.clone(), client.focus_history_id, client.title.clone()));
        parts.push(p);
    }
    let record = Record {
        at: session.created_at,
        name: session.name.clone(),
        instance: session.instance.clone(),
        schema_version: session.schema_version,
        created_by: session.created_by.clone(),
        hyprland_version: session.hyprland_version.clone(),
        compositor: session.compositor.clone(),
        scope: session.scope.clone(),
        project: session.project.clone(),
        monitors: monitors.0.clone(),
        views: session
            .monitors
            .iter()
            .map(|m| (m.active_workspace.clone(), m.focused))
            .collect(),
        workspaces: workspaces.0.clone(),
        browser_profiles: profiles.0.clone(),
        background: session.background.clone(),
        clients,
    };
    parts.extend([monitors, workspaces, profiles]);
    Ok((record, parts))
}

/// A day's file, read.
#[derive(Default)]
struct Day {
    parts: HashMap<String, Value>,
    records: Vec<Record>,
}

fn read_day(path: &Path) -> Day {
    let mut day = Day::default();
    let content = std::fs::read(path).unwrap_or_default();
    for line in content.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        match serde_json::from_slice(line) {
            Ok(Line::Part { part, value }) => {
                day.parts.insert(part, value);
            }
            Ok(Line::Snapshot { snapshot }) => day.records.push(*snapshot),
            // A line cut short by a power cut. The rest still counts.
            Err(_) => {}
        }
    }
    day
}

/// What recording needs to know of a day's file: which parts it has, and
/// the last snapshot under a name. Recording happens on every change, so
/// this reads the names of the parts without parsing what they hold.
fn skim(content: &[u8], name: &str) -> (HashSet<String>, Option<Record>) {
    const PART: &[u8] = b"{\"part\":\"";
    let mut parts = HashSet::new();
    let mut snapshots: Vec<&[u8]> = Vec::new();
    for line in content.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        match line.strip_prefix(PART) {
            // Only a whole line has its part: one cut short is written again.
            Some(rest) if line.ends_with(b"}") => {
                if let Some(end) = rest.iter().position(|b| *b == b'"') {
                    parts.insert(String::from_utf8_lossy(&rest[..end]).into_owned());
                }
            }
            Some(_) => {}
            None => snapshots.push(line),
        }
    }
    let last = snapshots
        .into_iter()
        .rev()
        .find_map(|l| match serde_json::from_slice(l) {
            Ok(Line::Snapshot { snapshot }) if snapshot.name == name => Some(*snapshot),
            _ => None,
        });
    (parts, last)
}

impl Day {
    /// The session a record stands for, or `None` when a part of it is lost.
    fn assemble(&self, record: &Record) -> Option<Session> {
        let mut clients = Vec::new();
        for (hash, focus, title) in &record.clients {
            let mut value = self.parts.get(hash)?.clone();
            let o = value.as_object_mut()?;
            o.insert("title".into(), title.clone().into());
            o.insert("focus_history_id".into(), (*focus).into());
            clients.push(value);
        }
        let mut monitors = self.parts.get(&record.monitors)?.clone();
        for (m, (active, focused)) in monitors.as_array_mut()?.iter_mut().zip(&record.views) {
            let o = m.as_object_mut()?;
            o.insert(
                "active_workspace".into(),
                serde_json::to_value(active).ok()?,
            );
            o.insert("focused".into(), (*focused).into());
        }
        let whole = serde_json::json!({
            "schema_version": record.schema_version,
            "created_by": record.created_by,
            "instance": record.instance,
            "name": record.name,
            "created_at": record.at,
            "hyprland_version": record.hyprland_version,
            "compositor": record.compositor,
            "scope": record.scope,
            "project": record.project,
            "monitors": monitors,
            "workspaces": self.parts.get(&record.workspaces)?,
            "browser_profiles": self.parts.get(&record.browser_profiles)?,
            "background": record.background,
            "clients": clients,
        });
        migrated(whole).ok()
    }
}

/// Day files, newest first.
fn days(dir: &Path) -> Vec<(NaiveDate, PathBuf)> {
    let mut out: Vec<(NaiveDate, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .filter_map(|p| Some((p.file_stem()?.to_str()?.parse().ok()?, p)))
        .collect();
    out.sort_by_key(|d| std::cmp::Reverse(d.0));
    out
}

/// Record a session unless it is the desktop last recorded under its name.
/// Returns whether anything was written. `keep_days` prunes older files
/// whenever a new day begins.
pub fn record(session: &Session, dir: &Path, keep_days: u32) -> std::io::Result<bool> {
    let date = session.created_at.with_timezone(&Local).date_naive();
    let path = dir.join(format!("{date}.jsonl"));
    let new_day = !path.exists();
    if new_day {
        storage::private_dir(dir)?;
        prune(dir, date, keep_days);
    }
    let content = if new_day {
        Vec::new()
    } else {
        std::fs::read(&path)?
    };
    let (known, last) = skim(&content, &session.name);
    let (record, parts) = take_apart(session)?;
    if last.is_some_and(|last| last.same_desktop(&record)) {
        return Ok(false);
    }
    let mut out = String::new();
    // A file whose last line was cut short must not swallow the next one.
    if !content.is_empty() && !content.ends_with(b"\n") {
        out.push('\n');
    }
    let mut written: HashSet<String> = HashSet::new();
    for (hash, value) in parts {
        if !known.contains(&hash) && written.insert(hash.clone()) {
            out.push_str(&serde_json::to_string(&Line::Part { part: hash, value })?);
            out.push('\n');
        }
    }
    out.push_str(&serde_json::to_string(&Line::Snapshot {
        snapshot: Box::new(record),
    })?);
    out.push('\n');
    storage::append(&path, out.as_bytes())?;
    Ok(true)
}

fn prune(dir: &Path, today: NaiveDate, keep_days: u32) {
    for (date, path) in days(dir) {
        if (today - date).num_days() >= i64::from(keep_days) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Everything recorded under `name`, newest first.
pub fn entries(dir: &Path, name: &str) -> Vec<Entry> {
    days(dir)
        .into_iter()
        .flat_map(|(_, path)| {
            let mut records = read_day(&path).records;
            records.sort_by_key(|r| std::cmp::Reverse(r.at));
            records
        })
        .filter(|r| r.name == name)
        .map(|r| Entry {
            at: r.at,
            windows: r.clients.len(),
            name: r.name,
            instance: r.instance,
        })
        .collect()
}

/// The desktop as it stood at `when`: the last one recorded by then.
pub fn at(dir: &Path, name: &str, when: DateTime<Utc>) -> Option<Session> {
    newest(dir, |r| r.name == name && r.at <= when, |_| true)
}

/// Every desktop recorded after `when`, newest first, and last the one that
/// stood then.
pub fn since(dir: &Path, name: &str, when: DateTime<Utc>) -> Vec<Session> {
    let mut out = Vec::new();
    for (_, path) in days(dir) {
        let day = read_day(&path);
        let mut records: Vec<&Record> = day.records.iter().filter(|r| r.name == name).collect();
        records.sort_by_key(|r| std::cmp::Reverse(r.at));
        for r in records {
            out.extend(day.assemble(r));
            if r.at <= when {
                return out;
            }
        }
    }
    out
}

/// The newest recorded session that a record passes for and, once put back
/// together, a session passes for too. Days are read only as far as needed.
pub fn newest(
    dir: &Path,
    want: impl Fn(&RecordView) -> bool,
    accept: impl Fn(&Session) -> bool,
) -> Option<Session> {
    for (_, path) in days(dir) {
        let day = read_day(&path);
        let mut records: Vec<&Record> = day.records.iter().collect();
        records.sort_by_key(|r| std::cmp::Reverse(r.at));
        for r in records {
            let view = RecordView {
                at: r.at,
                name: &r.name,
                instance: r.instance.as_deref(),
                windows: r.clients.len(),
            };
            if want(&view) {
                if let Some(session) = day.assemble(r).filter(&accept) {
                    return Some(session);
                }
            }
        }
    }
    None
}

/// What can be asked of a record before it is put back together.
pub struct RecordView<'a> {
    pub at: DateTime<Utc>,
    pub name: &'a str,
    pub instance: Option<&'a str>,
    pub windows: usize,
}

// ── Times people type ──────────────────────────────────────────────────────

/// `17:00`, `yesterday 17:00`, `2026-12-21 17:00`, `2026-12-21`, `90m`,
/// `2h ago`. A time of day still ahead means the one before it: at 09:00,
/// `17:00` is yesterday's.
pub fn parse_when(text: &str, now: DateTime<Local>) -> Result<DateTime<Utc>, String> {
    let text = text.trim();
    let bad = || {
        format!(
            "'{text}' is not a time: try 17:00, \"yesterday 17:00\", \"2026-12-21 17:00\" or 2h"
        )
    };
    let local = |t: NaiveDateTime| {
        Local
            .from_local_datetime(&t)
            .earliest()
            .map(|t| t.with_timezone(&Utc))
            .ok_or_else(bad)
    };
    if let Ok(age) = crate::session::parse_max_age(text.strip_suffix("ago").unwrap_or(text).trim())
    {
        return Ok((now - age).with_timezone(&Utc));
    }
    let time = |s: &str| {
        NaiveTime::parse_from_str(s, "%H:%M:%S")
            .or_else(|_| NaiveTime::parse_from_str(s, "%H:%M"))
            .ok()
    };
    if text == "now" {
        return Ok(now.with_timezone(&Utc));
    }
    let today = now.date_naive();
    if let Some(t) = time(text) {
        let day = if t > now.time() {
            today.pred_opt().ok_or_else(bad)?
        } else {
            today
        };
        return local(day.and_time(t));
    }
    let (day, rest) = text.split_once([' ', 'T']).unwrap_or((text, ""));
    let day = match day {
        "today" => today,
        "yesterday" => today.pred_opt().ok_or_else(bad)?,
        d => d.parse().map_err(|_| bad())?,
    };
    match rest.trim() {
        // A day by itself is how it ended.
        "" => local(day.and_hms_opt(23, 59, 59).ok_or_else(bad)?),
        t => local(day.and_time(time(t).ok_or_else(bad)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::testing::session_with;
    use chrono::Duration;

    fn seen(classes: &[&str], minutes: i64) -> Session {
        let mut s = session_with("latest", classes);
        s.created_at = noon() + Duration::minutes(minutes);
        s
    }

    /// Midday local time, so a few hours either way stay on one day.
    fn noon() -> DateTime<Utc> {
        Local
            .with_ymd_and_hms(2026, 12, 21, 12, 0, 0)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn classes(s: &Session) -> Vec<&str> {
        s.clients.iter().map(|c| c.class.as_str()).collect()
    }

    #[test]
    fn a_session_comes_back_as_it_went_in() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = seen(&["foot", "code"], 0);
        s.clients[0].title = "vim — notes".into();
        s.clients[1].focus_history_id = 3;
        s.background = vec![Background {
            program: "slack".into(),
            argv: vec!["slack".into(), "-u".into()],
        }];
        s.scope = vec!["3".into()];
        s.project = Some("{home}/app".into());
        s.compositor = Some(Origin {
            name: "niri".into(),
            version: "26.04".into(),
        });
        record(&s, dir.path(), 14).unwrap();
        let back = at(dir.path(), "latest", noon()).unwrap();
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&s).unwrap()
        );
    }

    #[test]
    fn the_desktop_at_a_time_is_the_last_one_seen_by_then() {
        let dir = tempfile::tempdir().unwrap();
        record(&seen(&["foot"], 0), dir.path(), 14).unwrap();
        record(&seen(&["foot", "code"], 60), dir.path(), 14).unwrap();
        let when = |m| at(dir.path(), "latest", noon() + Duration::minutes(m));
        assert!(when(-1).is_none());
        assert_eq!(classes(&when(59).unwrap()), ["foot"]);
        assert_eq!(classes(&when(600).unwrap()), ["foot", "code"]);
    }

    #[test]
    fn a_new_title_or_focus_order_is_not_a_new_desktop() {
        let dir = tempfile::tempdir().unwrap();
        assert!(record(&seen(&["foot"], 0), dir.path(), 14).unwrap());
        let mut s = seen(&["foot"], 1);
        s.clients[0].title = "spinner ◐".into();
        s.clients[0].focus_history_id = 7;
        assert!(!record(&s, dir.path(), 14).unwrap());
        s.clients[0].at = [500, 500];
        assert!(record(&s, dir.path(), 14).unwrap());
        assert_eq!(entries(dir.path(), "latest").len(), 2);
    }

    #[test]
    fn a_line_cut_short_costs_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        record(&seen(&["foot"], 0), dir.path(), 14).unwrap();
        let file = days(dir.path())[0].1.clone();
        let mut content = std::fs::read(&file).unwrap();
        content.extend(b"{\"snapshot\":{\"at\":\"2026-1");
        std::fs::write(&file, content).unwrap();
        record(&seen(&["foot", "code"], 5), dir.path(), 14).unwrap();
        assert_eq!(entries(dir.path(), "latest").len(), 2);
        assert_eq!(
            classes(&at(dir.path(), "latest", noon() + Duration::hours(1)).unwrap()),
            ["foot", "code"]
        );
    }

    #[test]
    fn old_days_are_dropped_whole_when_a_new_one_begins() {
        let dir = tempfile::tempdir().unwrap();
        for day in 0..5 {
            let mut s = seen(&["foot"], 0);
            s.created_at += Duration::days(day);
            record(&s, dir.path(), 3).unwrap();
        }
        assert_eq!(days(dir.path()).len(), 3);
    }

    /// The roadmap's budget: under 1 MB for a working day.
    #[test]
    fn a_busy_day_costs_well_under_a_megabyte() {
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<String> = (0..12).map(|i| format!("application-{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        // 300 changes over ten hours, each moving one of twelve windows.
        for n in 0..300 {
            let mut s = seen(&names, -300 + n * 2);
            for (i, c) in s.clients.iter_mut().enumerate() {
                c.title = format!("{n} · a document with a fairly long title - {}", c.class);
                c.launch.argv = vec!["x".repeat(120), format!("/home/user/Work/project-{i}")];
                c.at = [i as i32 * 10, 0];
            }
            s.clients[n as usize % 12].at = [n as i32, 77];
            record(&s, dir.path(), 14).unwrap();
        }
        let size = std::fs::metadata(&days(dir.path())[0].1).unwrap().len();
        assert!(size < 1_000_000, "{size} bytes");
        assert_eq!(entries(dir.path(), "latest").len(), 300);
    }

    #[test]
    fn times_people_type() {
        let now = Local.with_ymd_and_hms(2026, 12, 22, 9, 0, 0).unwrap();
        let at = |s: &str| {
            parse_when(s, now)
                .unwrap()
                .with_timezone(&Local)
                .format("%m-%d %H:%M")
                .to_string()
        };
        assert_eq!(at("08:30"), "12-22 08:30");
        assert_eq!(at("17:00"), "12-21 17:00", "still ahead, so yesterday's");
        assert_eq!(at("yesterday 17:00"), "12-21 17:00");
        assert_eq!(at("today 07:15"), "12-22 07:15");
        assert_eq!(at("2026-12-20 10:05"), "12-20 10:05");
        assert_eq!(at("2026-12-20"), "12-20 23:59");
        assert_eq!(at("90m"), "12-22 07:30");
        assert_eq!(at("2h ago"), "12-22 07:00");
        assert!(parse_when("whenever", now).is_err());
        assert!(parse_when("yesterday noonish", now).is_err());
    }
}
