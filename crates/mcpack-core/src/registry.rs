//! On-disk registries shared across processes (MCP server, CLI, UI):
//! - `<home>/sessions/<id>.json` + `<id>.log`: every launched game session
//! - `<home>/activity.jsonl`: append-only journal of every tool call
//! - `<home>/packs.json`: known pack directories

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::agent::AgentEndpoint;
use crate::error::{IoContext, Result};
use crate::launch::{ExitInfo, LaunchOptions, LogLine, SessionStatus};
use crate::paths::Paths;
use crate::{diagnose, process, util};

// ---------------------------------------------------------------- sessions

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub pack_dir: String,
    pub profile: String,
    pub minecraft: String,
    pub instance_dir: String,
    pub pid: Option<u32>,
    /// When that process began: its id may belong to another program later.
    #[serde(default)]
    pub pid_started: Option<u64>,
    pub started_ms: u64,
    pub agent: Option<AgentEndpoint>,
    pub options: LaunchOptions,
    pub log_path: String,
    /// Process id of the mcpack process that owns (supervises) the session.
    pub owner_pid: u32,
    #[serde(default)]
    pub owner_started: Option<u64>,
    #[serde(default)]
    pub ready_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Lines in the log file, once the game has ended.
    #[serde(default)]
    pub log_lines: Option<u64>,
    #[serde(default)]
    pub exit: Option<ExitInfo>,
}

impl SessionRecord {
    pub fn running(&self) -> bool {
        self.exit.is_none() && process::is_alive(self.pid, self.pid_started)
    }

    /// Is the mcpack process that started the game still there?
    pub fn supervised(&self) -> bool {
        process::is_alive(Some(self.owner_pid), self.owner_started)
    }
}

pub fn sessions_dir(paths: &Paths) -> PathBuf {
    paths.home.join("sessions")
}

pub fn session_log_path(paths: &Paths, id: &str) -> PathBuf {
    sessions_dir(paths).join(format!("{id}.log"))
}

fn stop_request_path(paths: &Paths, id: &str) -> PathBuf {
    sessions_dir(paths).join(format!("{id}.stop"))
}

/// Tell the process that watches over a game that it is being stopped and does not crash.
pub fn request_stop(paths: &Paths, id: &str) {
    if let Err(e) = util::write_atomic(&stop_request_path(paths, id), b"") {
        tracing::debug!("{e}");
    }
}

pub fn take_stop_request(paths: &Paths, id: &str) -> bool {
    std::fs::remove_file(stop_request_path(paths, id)).is_ok()
}

pub fn write_session(paths: &Paths, rec: &SessionRecord) -> Result<()> {
    let p = sessions_dir(paths).join(format!("{}.json", rec.id));
    // With the word that lets a program control the game.
    util::write_private(&p, serde_json::to_string_pretty(rec)?.as_bytes())
}

/// Sessions as their files tell about them, for those that another mcpack process started.
/// Front ends ask every second or two, so nothing is read again that did not change.
#[derive(Default)]
pub struct Sessions {
    records: Mutex<HashMap<PathBuf, (SystemTime, u64, SessionRecord)>>,
    logs: Mutex<HashMap<String, LogFile>>,
}

impl Sessions {
    pub fn list(&self, paths: &Paths) -> Vec<SessionRecord> {
        let mut known = self.records.lock().expect("records");
        let mut seen = HashSet::new();
        for e in std::fs::read_dir(sessions_dir(paths)).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let Ok((modified, len)) = e.metadata().and_then(|m| Ok((m.modified()?, m.len()))) else { continue };
            if !known.get(&p).is_some_and(|k| k.0 == modified && k.1 == len) {
                let Some(rec) = read_record(&p) else { continue };
                known.insert(p.clone(), (modified, len, rec));
            }
            seen.insert(p);
        }
        known.retain(|p, _| seen.contains(p));
        let mut out: Vec<SessionRecord> = known.values().map(|k| k.2.clone()).collect();
        drop(known);
        out.iter_mut().for_each(|r| settle(paths, r));
        out.sort_by_key(|r| r.started_ms);
        out
    }

    pub fn get(&self, paths: &Paths, id: &str) -> Option<SessionRecord> {
        // Comes from the caller and becomes part of a path.
        if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return None;
        }
        let mut r = read_record(&sessions_dir(paths).join(format!("{id}.json")))?;
        settle(paths, &mut r);
        Some(r)
    }

    pub fn status(&self, r: &SessionRecord) -> SessionStatus {
        let running = r.running();
        SessionStatus {
            id: r.id.clone(),
            pack_dir: r.pack_dir.clone(),
            profile: r.profile.clone(),
            minecraft: r.minecraft.clone(),
            instance_dir: r.instance_dir.clone(),
            pid: r.pid,
            started_ms: r.started_ms,
            running,
            exit: r.exit.clone().or_else(|| (!running).then(ExitInfo::default)),
            agent_port: r.agent.as_ref().map(|a| a.port),
            // Hot-swap is driven by the process that launched the game.
            hotswap_port: None,
            ready_after_ms: r.ready_after_ms,
            problem: r.problem.clone().filter(|_| running),
            log_lines: r.log_lines.unwrap_or_else(|| self.with_log(r, LogFile::lines)),
        }
    }

    pub fn with_log<T>(&self, r: &SessionRecord, f: impl FnOnce(&mut LogFile) -> T) -> T {
        let mut logs = self.logs.lock().expect("log files");
        f(logs.entry(r.id.clone()).or_insert_with(|| LogFile::new(Path::new(&r.log_path))))
    }

    /// Remove records (and logs) of finished sessions older than `max_age_ms`.
    pub fn prune(&self, paths: &Paths, max_age_ms: u64) {
        let now = util::now_millis();
        for r in self.list(paths) {
            if r.exit.as_ref().is_some_and(|e| now.saturating_sub(e.at_ms.max(r.started_ms)) > max_age_ms) {
                let _ = std::fs::remove_file(sessions_dir(paths).join(format!("{}.json", r.id)));
                let _ = std::fs::remove_file(session_log_path(paths, &r.id));
                let _ = take_stop_request(paths, &r.id);
                self.logs.lock().expect("log files").remove(&r.id);
            }
        }
    }
}

fn read_record(p: &Path) -> Option<SessionRecord> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// Nobody was there to see how the game ended when mcpack was closed before it: find out afterwards.
fn settle(paths: &Paths, r: &mut SessionRecord) {
    if r.exit.is_some() || r.running() || r.supervised() {
        return;
    }
    let inst = Path::new(&r.instance_dir);
    let crash = diagnose::newest_crash_report(inst, Some(r.started_ms));
    let last_sign = [inst.join("logs/latest.log"), PathBuf::from(&r.log_path)].iter().filter_map(|p| util::modified_ms(p)).max();
    r.exit = Some(ExitInfo {
        at_ms: last_sign.unwrap_or_default().max(r.started_ms),
        crashed: crash.is_some(),
        crash_report: crash.map(|p| p.display().to_string()),
        requested: take_stop_request(paths, &r.id),
        ..ExitInfo::default()
    });
    r.log_lines = Some(LogFile::new(Path::new(&r.log_path)).lines());
    if let Err(e) = write_session(paths, r) {
        tracing::warn!("cannot update session {}: {e}", r.id);
    }
}

/// A log file that another process may still write to. Remembers where lines begin, so that only what
/// was added is read again.
pub struct LogFile {
    path: PathBuf,
    /// Where every `STEP`th line begins.
    marks: Vec<u64>,
    lines: u64,
    size: u64,
}

const STEP: u64 = 512;

impl LogFile {
    pub fn new(path: &Path) -> Self {
        Self { path: path.to_path_buf(), marks: vec![0], lines: 0, size: 0 }
    }

    /// Complete lines in the file.
    pub fn lines(&mut self) -> u64 {
        // What cannot be read now is there the next time.
        let _ = self.update();
        self.lines
    }

    fn update(&mut self) -> std::io::Result<()> {
        let mut f = std::fs::File::open(&self.path)?;
        if f.metadata()?.len() < self.size {
            *self = Self::new(&self.path);
        }
        f.seek(SeekFrom::Start(self.size))?;
        let mut r = std::io::BufReader::with_capacity(64 * 1024, f);
        loop {
            let buf = r.fill_buf()?;
            if buf.is_empty() {
                return Ok(());
            }
            for (i, _) in buf.iter().enumerate().filter(|(_, b)| **b == b'\n') {
                self.lines += 1;
                if self.lines.is_multiple_of(STEP) {
                    self.marks.push(self.size + i as u64 + 1);
                }
            }
            let n = buf.len();
            self.size += n as u64;
            r.consume(n);
        }
    }

    /// Call `f` with every complete line from number `from` on.
    pub fn read(&mut self, from: u64, mut f: impl FnMut(LogLine)) {
        let total = self.lines();
        let mark = ((from / STEP) as usize).min(self.marks.len() - 1);
        let Ok(mut file) = std::fs::File::open(&self.path) else { return };
        if file.seek(SeekFrom::Start(self.marks[mark])).is_err() {
            return;
        }
        let mut r = std::io::BufReader::with_capacity(64 * 1024, file);
        let mut line = Vec::new();
        for seq in mark as u64 * STEP..total {
            line.clear();
            if !r.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                return;
            }
            if seq >= from {
                f(LogLine { seq, text: util::text_of_line(&line) });
            }
        }
    }

    /// Lines from `since` on that match, and of those the last `tail`.
    pub fn select(&mut self, since: Option<u64>, tail: Option<usize>, grep: Option<&regex::Regex>) -> Vec<LogLine> {
        let mut from = since.unwrap_or(0);
        if let (Some(n), None) = (tail, grep) {
            from = from.max(self.lines().saturating_sub(n as u64));
        }
        let mut out = VecDeque::new();
        self.read(from, |l| {
            if grep.is_none_or(|g| g.is_match(&l.text)) {
                out.push_back(l);
                if tail.is_some_and(|n| out.len() > n) {
                    out.pop_front();
                }
            }
        });
        out.into()
    }

    pub fn text(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        self.read(0, |l| out.push(l.text));
        out
    }
}

// ---------------------------------------------------------------- activity

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityEntry {
    pub id: String,
    /// unix ms of the start
    pub ts: u64,
    /// mcp | cli | app
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<String>,
    pub args: serde_json::Value,
    /// running | ok | error
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// While it is running: the mcpack process that works on it, and when that one began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_started: Option<u64>,
}

impl ActivityEntry {
    /// The program was closed before this was done, so nobody will ever write how it ended.
    fn settle(&mut self) {
        if self.status == "running" && !process::is_alive(self.pid, self.pid_started) {
            self.status = "error".into();
            self.error_code = Some("interrupted".into());
            self.error = Some("mcpack was closed before this was done".into());
        }
    }
}

/// When the journal is this long, a new one is begun; the previous one stays until then.
const JOURNAL_MAX: u64 = 8 * 1024 * 1024;

pub fn activity_path(paths: &Paths) -> PathBuf {
    paths.home.join("activity.jsonl")
}

fn older_activity_path(paths: &Paths) -> PathBuf {
    paths.home.join("activity.1.jsonl")
}

pub fn append_activity(paths: &Paths, e: &ActivityEntry) -> Result<()> {
    let p = activity_path(paths);
    util::ensure_parent(&p)?;
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > JOURNAL_MAX) {
        // Another process may have done it in the same moment.
        let _ = std::fs::rename(&p, older_activity_path(paths));
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p).ctx(&p)?;
    let mut line = serde_json::to_string(e)?;
    line.push('\n');
    f.write_all(line.as_bytes()).ctx(&p)
}

/// Read the journal, merging start/end records by id (latest record wins). Newest first.
pub fn read_activity(paths: &Paths, limit: usize, since_ts: Option<u64>, tool: Option<&str>) -> Vec<ActivityEntry> {
    let mut seen = HashSet::new();
    let mut out: Vec<ActivityEntry> = Vec::new();
    // From the end, so that only what is asked for is parsed. A call stands where it ended; a few more
    // than wanted make up for those that took long.
    let enough = limit.saturating_add(50);
    'files: for p in [activity_path(paths), older_activity_path(paths)] {
        let text = std::fs::read(&p).unwrap_or_default();
        for line in text.rsplit(|b| *b == b'\n') {
            let Ok(e) = serde_json::from_slice::<ActivityEntry>(line) else { continue };
            if !seen.insert(e.id.clone()) {
                continue;
            }
            if since_ts.is_some_and(|s| e.ts + JOURNAL_LONGEST_CALL < s) || out.len() >= enough {
                break 'files;
            }
            if since_ts.is_none_or(|s| e.ts > s) && tool.is_none_or(|t| e.tool == t) {
                out.push(e);
            }
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.ts));
    out.truncate(limit);
    out.iter_mut().for_each(ActivityEntry::settle);
    out
}

/// An entry this much older than asked for means that no newer ones come before it.
const JOURNAL_LONGEST_CALL: u64 = 6 * 3_600_000;

// ---------------------------------------------------------------- packs

pub fn packs_path(paths: &Paths) -> PathBuf {
    paths.home.join("packs.json")
}

pub fn known_packs(paths: &Paths) -> Vec<String> {
    let p = packs_path(paths);
    let Ok(text) = std::fs::read(&p) else { return vec![] };
    if let Ok(list) = serde_json::from_slice::<Vec<String>>(&text) {
        return list;
    }
    // Damaged: the packs themselves are still there.
    let dirs = std::fs::read_dir(paths.home.join("packs")).into_iter().flatten().flatten().map(|e| e.path());
    let mut list: Vec<String> = dirs.filter(|d| d.join(crate::pack::PACK_FILE).is_file()).map(|d| d.display().to_string()).collect();
    list.sort();
    tracing::warn!("{} is damaged; kept it as packs.json.damaged and listed the packs in {}", p.display(), paths.home.join("packs").display());
    let _ = std::fs::rename(&p, p.with_extension("json.damaged"));
    let _ = write_packs(paths, &list);
    list
}

fn write_packs(paths: &Paths, list: &[String]) -> Result<()> {
    util::write_atomic(&packs_path(paths), serde_json::to_string_pretty(list)?.as_bytes())
}

pub fn remember_pack(paths: &Paths, dir: &Path) {
    let mut list = known_packs(paths);
    if list.iter().any(|x| util::same_path(Path::new(x), dir)) {
        return;
    }
    list.push(dir.display().to_string());
    if let Err(e) = write_packs(paths, &list) {
        tracing::warn!("cannot add {} to the list of packs: {e}", dir.display());
    }
}

pub fn forget_pack(paths: &Paths, dir: &Path) -> Result<bool> {
    let mut list = known_packs(paths);
    let before = list.len();
    list.retain(|x| !util::same_path(Path::new(x), dir));
    if list.len() == before {
        return Ok(false);
    }
    write_packs(paths, &list)?;
    Ok(true)
}

/// At most `max` bytes of a file, the beginning and the end if it is longer.
pub(crate) fn read_ends(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut out = Vec::new();
    if len <= max {
        f.read_to_end(&mut out)?;
        return Ok(out);
    }
    Read::by_ref(&mut f).take(max / 2).read_to_end(&mut out)?;
    out.extend_from_slice(b"\n[mcpack] ... the middle of this file is left out ...\n");
    f.seek(SeekFrom::Start(len - max / 2))?;
    f.take(max / 2).read_to_end(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, Paths) {
        let d = tempfile::tempdir().unwrap();
        let p = Paths::with_home(d.path());
        (d, p)
    }

    /// A process that has ended.
    fn gone() -> (u32, Option<u64>) {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let r = (c.id(), process::start_time(c.id()).or(Some(1)));
        c.wait().unwrap();
        r
    }

    fn record(paths: &Paths, id: &str) -> SessionRecord {
        SessionRecord {
            id: id.into(),
            pack_dir: "/p".into(),
            profile: "default".into(),
            minecraft: "1.12.2".into(),
            instance_dir: paths.home.join("inst").display().to_string(),
            pid: Some(std::process::id()),
            pid_started: process::start_time(std::process::id()),
            started_ms: 1000,
            agent: None,
            options: LaunchOptions::default(),
            log_path: session_log_path(paths, id).display().to_string(),
            owner_pid: std::process::id(),
            owner_started: process::start_time(std::process::id()),
            ready_after_ms: None,
            problem: None,
            log_lines: None,
            exit: None,
        }
    }

    #[test]
    fn sessions_of_a_closed_launcher_get_their_end() {
        let (_d, paths) = paths();
        let all = Sessions::default();
        let (pid, started) = gone();
        write_session(&paths, &record(&paths, "s-running")).unwrap();
        // mcpack is still there and will tell the end itself.
        write_session(&paths, &SessionRecord { pid: Some(pid), pid_started: started, ..record(&paths, "s-ending") }).unwrap();
        let lost = SessionRecord { pid: Some(pid), pid_started: started, owner_pid: pid, owner_started: started, ..record(&paths, "s-lost") };
        write_session(&paths, &lost).unwrap();
        util::write_atomic(&session_log_path(&paths, "s-lost"), b"a\nb\n").unwrap();
        util::write_atomic(&paths.home.join("inst/crash-reports/crash.txt"), b"x").unwrap();

        let list = all.list(&paths);
        let of = |id: &str| all.status(list.iter().find(|r| r.id == id).unwrap());
        assert!(of("s-running").running && of("s-running").exit.is_none());
        assert!(!of("s-ending").running && of("s-ending").exit.is_some_and(|e| !e.crashed));
        let s = of("s-lost");
        assert!(!s.running && s.log_lines == 2);
        let exit = s.exit.unwrap();
        assert!(exit.crashed && exit.crash_report.unwrap().ends_with("crash.txt") && exit.at_ms > 1000);
        // Written down, unlike for the one whose mcpack is still there.
        let written = |id: &str| read_record(&sessions_dir(&paths).join(format!("{id}.json"))).unwrap();
        assert!(written("s-lost").exit.is_some() && written("s-ending").exit.is_none());
        assert!(all.get(&paths, "../s-lost").is_none() && all.get(&paths, "s-lost").is_some());
    }

    #[test]
    fn records_are_read_again_when_they_change() {
        let (_d, paths) = paths();
        let all = Sessions::default();
        let mut r = record(&paths, "s-1");
        write_session(&paths, &r).unwrap();
        assert!(all.list(&paths)[0].exit.is_none());
        r.exit = Some(ExitInfo { at_ms: 2000, ..ExitInfo::default() });
        write_session(&paths, &r).unwrap();
        assert!(all.list(&paths)[0].exit.is_some());
        // Damaged ones are left out, and old ones go with their log.
        std::fs::write(sessions_dir(&paths).join("s-2.json"), "{").unwrap();
        util::write_atomic(&session_log_path(&paths, "s-1"), b"x\n").unwrap();
        all.prune(&paths, 1000);
        assert!(all.list(&paths).is_empty() && !session_log_path(&paths, "s-1").exists());
    }

    #[test]
    fn log_files_are_read_from_any_line_while_they_grow() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.log");
        let text = |r: std::ops::Range<u64>| r.map(|i| format!("line {i}\n")).collect::<String>();
        let mut log = LogFile::new(&p);
        assert!(log.lines() == 0 && log.select(None, None, None).is_empty());
        std::fs::write(&p, text(0..1500) + "not finis").unwrap();
        assert_eq!(log.lines(), 1500);
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"hed\r\n").unwrap();
        f.write_all(text(1501..2000).as_bytes()).unwrap();
        for from in [0, 1, 511, 512, 513, 1023, 1024, 1500, 1999, 2000, 9999] {
            let got = log.select(Some(from), None, None);
            assert_eq!(got.len() as u64, 2000u64.saturating_sub(from), "{from}");
            assert!(got.iter().all(|l| l.text == if l.seq == 1500 { "not finished".into() } else { format!("line {}", l.seq) }), "{from}");
        }
        let seqs = |v: Vec<LogLine>| v.iter().map(|l| l.seq).collect::<Vec<_>>();
        assert_eq!(seqs(log.select(None, Some(3), None)), [1997, 1998, 1999]);
        assert_eq!(seqs(log.select(Some(1999), Some(3), None)), [1999]);
        let re = regex::Regex::new("99$").unwrap();
        assert_eq!(seqs(log.select(Some(100), Some(2), Some(&re))), [1899, 1999]);
        // Another, shorter file in its place.
        std::fs::write(&p, "new\n").unwrap();
        assert_eq!(log.text(), ["new"]);
    }

    #[test]
    fn journal_is_merged_and_begun_anew_when_long() {
        let (_d, paths) = paths();
        // Written by a process that is still there.
        let entry = |id: &str, ts: u64, status: &str| ActivityEntry {
            pid: Some(std::process::id()),
            pid_started: None,
            id: id.into(),
            ts,
            origin: "cli".into(),
            client: None,
            tool: if ts % 2 == 0 { "sync" } else { "launch" }.into(),
            pack: None,
            args: serde_json::json!({}),
            status: status.into(),
            error_code: None,
            error: None,
            duration_ms: None,
            result: None,
        };
        append_activity(&paths, &entry("long", 1, "running")).unwrap();
        for i in 2..10 {
            append_activity(&paths, &entry(&format!("a{i}"), i, "ok")).unwrap();
        }
        append_activity(&paths, &entry("long", 1, "ok")).unwrap();
        let all = read_activity(&paths, 100, None, None);
        assert_eq!(all.iter().map(|e| e.ts).collect::<Vec<_>>(), [9, 8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(all.last().unwrap().status, "ok");
        assert_eq!(read_activity(&paths, 2, None, Some("sync")).iter().map(|e| e.ts).collect::<Vec<_>>(), [8, 6]);
        assert_eq!(read_activity(&paths, 9, Some(7), None).len(), 2);
        // Filled up: the next entry goes into a new file, and both are read.
        let mut f = std::fs::OpenOptions::new().append(true).open(activity_path(&paths)).unwrap();
        f.write_all(&vec![b' '; JOURNAL_MAX as usize]).unwrap();
        f.write_all(b"\n").unwrap();
        append_activity(&paths, &entry("b", 10, "ok")).unwrap();
        assert!(std::fs::metadata(activity_path(&paths)).unwrap().len() < 1000);
        assert_eq!(read_activity(&paths, 100, None, None).len(), 10);
        // Still at work, and closed in the middle of it: no process has the highest id of all.
        append_activity(&paths, &entry("now", 11, "running")).unwrap();
        append_activity(&paths, &ActivityEntry { pid: Some(u32::MAX - 1), ..entry("gone", 12, "running") }).unwrap();
        let last = read_activity(&paths, 2, None, None);
        assert_eq!(last.iter().map(|e| (e.status.as_str(), e.error_code.as_deref())).collect::<Vec<_>>(), [("error", Some("interrupted")), ("running", None)]);
    }

    #[test]
    fn damaged_pack_list_is_rebuilt() {
        let (_d, paths) = paths();
        let pack = paths.home.join("packs").join("one");
        util::write_atomic(&pack.join(crate::pack::PACK_FILE), b"").unwrap();
        util::write_atomic(&packs_path(&paths), b"[\"/a\", ").unwrap();
        remember_pack(&paths, Path::new("/b"));
        assert_eq!(known_packs(&paths), [pack.display().to_string(), "/b".into()]);
        assert!(forget_pack(&paths, Path::new("/b")).unwrap() && !forget_pack(&paths, Path::new("/b")).unwrap());
    }
}
