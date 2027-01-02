//! Running game sessions: process supervision + log capture.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::{oneshot, watch};

use super::Start;
use crate::agent::AgentEndpoint;
use crate::events::{log_level, Event, EventBus};
use crate::hotswap::HotswapEndpoint;
use crate::paths::Paths;
use crate::registry::{self, LogFile, SessionRecord};
use crate::{process, util, Ctx};

/// Lines kept in memory; the file has them all.
const LOG_CAP: usize = 20_000;
/// Some mods print whole data files in one line.
const LINE_MAX: usize = 32 * 1024;
/// A game that logs the same error every tick would fill the disk.
const FILE_MAX: u64 = 64 * 1024 * 1024;

/// Options used to start a session (kept for restarts).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LaunchOptions {
    /// Profile name (default: "default").
    #[serde(default)]
    pub profile: Option<String>,
    /// Force agent on/off (default: profile setting; on for fabric/quilt).
    #[serde(default)]
    pub agent: Option<bool>,
    /// Open this singleplayer world (folder name) right away.
    #[serde(default)]
    pub world: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub extra_jvm_args: Vec<String>,
    #[serde(default)]
    pub extra_game_args: Vec<String>,
    /// Start even when files are missing that only a person can download.
    #[serde(default)]
    pub allow_missing: bool,
    /// Fail with [`Error::WorldsAtRisk`] instead of starting a game that would change worlds for good, unless
    /// somebody was told about it before.
    #[serde(default)]
    pub ask_worlds: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExitInfo {
    pub code: Option<i32>,
    /// The signal that ended the game (Linux, macOS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    pub at_ms: u64,
    /// Ended by an error, or a crash report was written during the session.
    pub crashed: bool,
    pub crash_report: Option<String>,
    /// Stopped on request (stop/restart), not by itself.
    pub requested: bool,
}

impl ExitInfo {
    pub fn new(status: Option<std::process::ExitStatus>, requested: bool, crash: Option<PathBuf>) -> Self {
        let code = status.and_then(|s| s.code());
        #[cfg(unix)]
        let signal = status.and_then(|s| std::os::unix::process::ExitStatusExt::signal(&s));
        #[cfg(not(unix))]
        let signal = None;
        let failed = match (code, signal) {
            // Somebody asked it to end: a terminal, the system when it shuts down. The codes are Java's
            // answer to these signals; the last one is Windows' for a closed console.
            (_, Some(1 | 2 | 15)) | (Some(0 | 129 | 130 | 143 | -1_073_741_510), _) => false,
            (None, None) => false,
            _ => true,
        };
        Self {
            code,
            signal,
            at_ms: util::now_millis(),
            crashed: crash.is_some() || (failed && !requested),
            crash_report: crash.map(|p| p.display().to_string()),
            requested,
        }
    }

    /// `with code 1`, `by signal 9 (SIGKILL)`
    pub fn how(&self) -> String {
        match (self.code, self.signal) {
            (_, Some(n)) => {
                let name = match n {
                    1 => " (SIGHUP)",
                    2 => " (SIGINT)",
                    6 => " (SIGABRT)",
                    7 => " (SIGBUS)",
                    9 => " (SIGKILL)",
                    11 => " (SIGSEGV)",
                    15 => " (SIGTERM)",
                    _ => "",
                };
                format!("by signal {n}{name}")
            }
            // Windows' own codes are known by their hexadecimal form.
            (Some(c), _) if c < -1000 => format!("with code {c} (0x{c:08X})"),
            (Some(c), _) => format!("with code {c}"),
            _ => "without telling how".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LogLine {
    pub seq: u64,
    pub text: String,
}

struct Log {
    lines: VecDeque<LogLine>,
    next: u64,
    /// Line `n` of the file is the line with seq `n`.
    file: Option<std::io::BufWriter<std::fs::File>>,
    /// Bytes in the file.
    written: u64,
}

pub struct Session {
    pub id: String,
    pub pack_dir: PathBuf,
    pub profile: String,
    pub instance_dir: PathBuf,
    pub pid: Option<u32>,
    pid_started: Option<u64>,
    pub started_ms: u64,
    pub agent: Option<AgentEndpoint>,
    pub options: LaunchOptions,
    pub minecraft: String,
    log: Mutex<Log>,
    kill_tx: Mutex<Option<oneshot::Sender<()>>>,
    stop_requested: AtomicBool,
    exit_tx: watch::Sender<Option<ExitInfo>>,
    ready: Mutex<Option<u64>>,
    problem: Mutex<Option<String>>,
    events: EventBus,
    paths: Paths,
    /// JVM debug agent for hot-swapping mod code (launched with `dev.hotswap`).
    pub hotswap: Option<HotswapEndpoint>,
    /// Mod jars hot-swapped into this session: `mods/<file>` → sha1 of the version now running.
    pub swapped: Mutex<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionStatus {
    pub id: String,
    pub pack_dir: String,
    pub profile: String,
    pub minecraft: String,
    pub instance_dir: String,
    pub pid: Option<u32>,
    pub started_ms: u64,
    pub running: bool,
    pub exit: Option<ExitInfo>,
    pub agent_port: Option<u16>,
    /// Debug-agent port when the session can hot-swap mod code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotswap_port: Option<u16>,
    /// ms since start when the title screen was first observed.
    pub ready_after_ms: Option<u64>,
    /// What the game shows instead of its menu, like the error screen of a mod loader.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    pub log_lines: u64,
}

impl Session {
    pub fn new(ctx: &Ctx, start: Start, pid: Option<u32>, kill_tx: oneshot::Sender<()>) -> Self {
        let id = super::new_id();
        let log_path = registry::session_log_path(&ctx.paths, &id);
        let file = util::ensure_parent(&log_path).and_then(|()| std::fs::File::create(&log_path).map_err(|e| crate::Error::io(&log_path, e)));
        if let Err(e) = &file {
            tracing::warn!("no log file for session {id}: {e}");
        }
        Self {
            id,
            pack_dir: start.pack_dir.to_path_buf(),
            profile: start.profile.to_string(),
            instance_dir: start.params.game_dir,
            pid,
            pid_started: pid.and_then(process::start_time),
            started_ms: util::now_millis(),
            agent: start.agent,
            options: start.options,
            minecraft: start.install.minecraft.clone(),
            log: Mutex::new(Log { lines: VecDeque::new(), next: 0, file: file.ok().map(std::io::BufWriter::new), written: 0 }),
            kill_tx: Mutex::new(Some(kill_tx)),
            stop_requested: AtomicBool::new(false),
            exit_tx: watch::Sender::new(None),
            ready: Mutex::new(None),
            problem: Mutex::new(None),
            events: ctx.events.clone(),
            paths: ctx.paths.clone(),
            hotswap: start.hotswap,
            swapped: Mutex::new(HashMap::new()),
        }
    }

    /// Persist this session to the cross-process registry.
    pub fn persist(&self) {
        let me = std::process::id();
        let exit = self.exit();
        let rec = SessionRecord {
            id: self.id.clone(),
            pack_dir: self.pack_dir.display().to_string(),
            profile: self.profile.clone(),
            minecraft: self.minecraft.clone(),
            instance_dir: self.instance_dir.display().to_string(),
            pid: self.pid,
            pid_started: self.pid_started,
            started_ms: self.started_ms,
            agent: self.agent.clone(),
            options: self.options.clone(),
            log_path: registry::session_log_path(&self.paths, &self.id).display().to_string(),
            owner_pid: me,
            owner_started: process::start_time(me),
            ready_after_ms: self.ready_after_ms(),
            problem: self.problem(),
            log_lines: exit.is_some().then(|| self.log.lock().expect("log lock").next),
            exit,
        };
        if let Err(e) = registry::write_session(&self.paths, &rec) {
            tracing::warn!("cannot persist session {}: {e}", self.id);
        }
    }

    fn emit_state(&self, state: &str) {
        self.events.emit(Event::Session { session: self.id.clone(), state: state.into(), status: Box::new(self.status()) });
    }

    /// Add text of our own to the log.
    pub fn push_log(&self, text: &str) {
        text.lines().for_each(|l| self.push_line(l.to_string()));
        self.flush_log();
    }

    /// Add one line, which reaches the file with the next [`flush_log`](Self::flush_log).
    fn push_line(&self, text: String) {
        let source = if text.starts_with("[stderr] ") {
            "stderr"
        } else if text.starts_with("[mcpack]") {
            "mcpack"
        } else {
            "game"
        };
        let mut log = self.log.lock().expect("log lock");
        let seq = log.next;
        log.next += 1;
        log.written += text.len() as u64 + 1;
        if let Some(f) = log.file.as_mut() {
            let _ = writeln!(f, "{text}");
        }
        if log.written > FILE_MAX {
            log.file = None;
        }
        log.lines.push_back(LogLine { seq, text: text.clone() });
        if log.lines.len() > LOG_CAP {
            log.lines.pop_front();
        }
        // While the log is locked, so that lines are announced in their order.
        self.events.emit(Event::Log { session: self.id.clone(), seq, t: util::now_millis(), level: log_level(&text).into(), source: source.into(), text });
    }

    fn flush_log(&self) {
        if let Some(f) = self.log.lock().expect("log lock").file.as_mut() {
            let _ = f.flush();
        }
    }

    /// Log lines with seq >= `since`, optionally filtered, last `tail` of them.
    pub fn logs(&self, since: Option<u64>, tail: Option<usize>, grep: Option<&regex::Regex>) -> Vec<LogLine> {
        let log = self.log.lock().expect("log lock");
        // From the end: front ends ask for a few new lines at a time.
        let wanted = log.lines.iter().rev().take_while(|l| since.is_none_or(|s| l.seq >= s)).filter(|l| grep.is_none_or(|g| g.is_match(&l.text)));
        let mut v: Vec<LogLine> = wanted.take(tail.unwrap_or(usize::MAX)).cloned().collect();
        v.reverse();
        v
    }

    /// The whole log, also what is no longer in memory.
    pub fn all_log_text(&self) -> Vec<String> {
        let log = self.log.lock().expect("log lock");
        let first = log.lines.front().map_or(0, |l| l.seq) as usize;
        let recent: Vec<String> = log.lines.iter().map(|l| l.text.clone()).collect();
        drop(log);
        if first == 0 {
            return recent;
        }
        let mut all = LogFile::new(&registry::session_log_path(&self.paths, &self.id)).text();
        all.truncate(first);
        all.extend(recent);
        all
    }

    pub fn log_contains(&self, needle: &str) -> bool {
        self.log.lock().expect("log lock").lines.iter().any(|l| l.text.contains(needle))
    }

    pub fn exit(&self) -> Option<ExitInfo> {
        self.exit_tx.borrow().clone()
    }

    pub fn running(&self) -> bool {
        self.exit_tx.borrow().is_none()
    }

    pub fn mark_ready(&self) {
        let mut r = self.ready.lock().expect("ready lock");
        if r.is_none() {
            *r = Some(util::now_millis().saturating_sub(self.started_ms));
            drop(r);
            *self.problem.lock().expect("problem lock") = None;
            self.persist();
            self.emit_state("ready");
        }
    }

    /// The game runs, but shows this instead of its menu.
    pub fn set_problem(&self, what: &str) {
        let mut p = self.problem.lock().expect("problem lock");
        if p.as_deref() != Some(what) {
            *p = Some(what.to_string());
            drop(p);
            self.push_log(&format!("[mcpack] {what}"));
            self.persist();
            self.emit_state("problem");
        }
    }

    fn problem(&self) -> Option<String> {
        self.problem.lock().expect("problem lock").clone()
    }

    pub fn ready_after_ms(&self) -> Option<u64> {
        *self.ready.lock().expect("ready lock")
    }

    /// Request a hard kill.
    pub fn kill(&self) {
        self.mark_stop_requested();
        if let Some(tx) = self.kill_tx.lock().expect("kill lock").take() {
            let _ = tx.send(());
        }
    }

    pub fn mark_stop_requested(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
    }

    /// Also by another mcpack process. Asked once, when the game has ended.
    pub fn stop_was_requested(&self) -> bool {
        let from_outside = registry::take_stop_request(&self.paths, &self.id);
        from_outside || self.stop_requested.load(Ordering::SeqCst)
    }

    pub fn set_exit(&self, info: ExitInfo) {
        let state = if info.crashed { "crashed" } else if info.requested { "stopped" } else { "exited" };
        self.exit_tx.send_replace(Some(info));
        self.persist();
        self.emit_state(state);
    }

    pub fn announce_start(&self) {
        self.persist();
        self.emit_state("starting");
    }

    /// Wait until the process exits (or timeout). Returns the exit info if exited.
    pub async fn wait_exit(&self, timeout: Duration) -> Option<ExitInfo> {
        let mut rx = self.exit_tx.subscribe();
        let ended = tokio::time::timeout(timeout, rx.wait_for(Option::is_some)).await.ok()?.ok()?.clone();
        ended
    }

    pub fn status(&self) -> SessionStatus {
        let exit = self.exit();
        SessionStatus {
            id: self.id.clone(),
            pack_dir: self.pack_dir.display().to_string(),
            profile: self.profile.clone(),
            minecraft: self.minecraft.clone(),
            instance_dir: self.instance_dir.display().to_string(),
            pid: self.pid,
            started_ms: self.started_ms,
            running: exit.is_none(),
            exit,
            agent_port: self.agent.as_ref().map(|a| a.port),
            hotswap_port: self.hotswap.as_ref().map(|h| h.port),
            ready_after_ms: self.ready_after_ms(),
            problem: self.problem().filter(|_| self.running()),
            log_lines: self.log.lock().expect("log lock").next,
        }
    }
}

/// Read what the game prints into the session log, one entry per line.
pub async fn pump<R: AsyncRead + Unpin>(session: Arc<Session>, stream: R, prefix: &'static str) {
    let mut reader = BufReader::with_capacity(64 * 1024, stream);
    let mut line: Vec<u8> = Vec::new();
    let mut left_out = 0;
    loop {
        let buf = match reader.fill_buf().await {
            Ok(b) if !b.is_empty() => b,
            _ => break,
        };
        let end = buf.iter().position(|b| *b == b'\n');
        let part = &buf[..end.unwrap_or(buf.len())];
        let room = part.len().min(LINE_MAX - line.len());
        line.extend_from_slice(&part[..room]);
        left_out += part.len() - room;
        let used = part.len() + end.is_some() as usize;
        reader.consume(used);
        if end.is_some() {
            session.push_line(finish(prefix, &line, left_out));
            line.clear();
            left_out = 0;
        }
        if reader.buffer().is_empty() {
            session.flush_log();
        }
    }
    if !line.is_empty() {
        session.push_line(finish(prefix, &line, left_out));
    }
    session.flush_log();
}

fn finish(prefix: &str, line: &[u8], left_out: usize) -> String {
    let text = util::text_of_line(line);
    match left_out {
        0 => format!("{prefix}{text}"),
        n => format!("{prefix}{text} [mcpack: {n} more bytes left out]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::tests::fake_install;
    use crate::launch::args::tests::params;

    fn session(d: &tempfile::TempDir) -> Arc<Session> {
        let l = crate::Launcher::with_home(d.path()).unwrap();
        let install = fake_install();
        let start = Start { install: &install, params: params(), pack_dir: d.path(), profile: "default", agent: None, hotswap: None, options: LaunchOptions::default() };
        Arc::new(Session::new(l.ctx(), start, None, oneshot::channel().0))
    }

    #[tokio::test]
    async fn any_output_becomes_lines() {
        let d = tempfile::tempdir().unwrap();
        let s = session(&d);
        s.push_log("[mcpack] two\nlines");
        let mut out = b"plain\r\n\ncaf\xe9\n".to_vec();
        out.extend(vec![b'x'; LINE_MAX + 7]);
        out.extend("\nΑθήνα\nno end".as_bytes());
        pump(s.clone(), &out[..], "").await;
        pump(s.clone(), &b"bad\n"[..], "[stderr] ").await;
        let text = s.all_log_text();
        assert_eq!(text[..5], ["[mcpack] two", "lines", "plain", "", "café"]);
        assert!(text[5].ends_with("x [mcpack: 7 more bytes left out]") && text[5].len() < LINE_MAX + 50);
        assert_eq!(text[6..], ["Αθήνα", "no end", "[stderr] bad"]);
        // The file has the same lines under the same numbers.
        assert_eq!(LogFile::new(&registry::session_log_path(&s.paths, &s.id)).text(), text);
        let seqs = |v: Vec<LogLine>| v.iter().map(|l| l.seq).collect::<Vec<_>>();
        assert_eq!(seqs(s.logs(Some(7), None, None)), [7, 8]);
        assert_eq!(seqs(s.logs(None, Some(2), Some(&regex::Regex::new("^[a-z]").unwrap()))), [5, 7]);
    }

    #[tokio::test]
    async fn long_logs_are_complete() {
        let d = tempfile::tempdir().unwrap();
        let s = session(&d);
        let out: String = (0..LOG_CAP + 100).map(|i| format!("{i}\n")).collect();
        pump(s.clone(), out.as_bytes(), "").await;
        assert_eq!(s.logs(Some(0), None, None).len(), LOG_CAP);
        let all = s.all_log_text();
        assert!(all.len() == LOG_CAP + 100 && all.iter().enumerate().all(|(i, l)| *l == i.to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn what_counts_as_a_crash() {
        use std::os::unix::process::ExitStatusExt;
        let exit = |raw: i32, requested: bool| ExitInfo::new(Some(std::process::ExitStatus::from_raw(raw)), requested, None);
        for (raw, crashed, how) in [
            (0, false, "with code 0"),
            (1 << 8, true, "with code 1"),
            (143 << 8, false, "with code 143"),
            (9, true, "by signal 9 (SIGKILL)"),
            (11, true, "by signal 11 (SIGSEGV)"),
            (15, false, "by signal 15 (SIGTERM)"),
        ] {
            assert_eq!((exit(raw, false).crashed, exit(raw, false).how().as_str()), (crashed, how));
            assert!(!exit(raw, true).crashed);
        }
        let report = ExitInfo::new(None, true, Some("crash-reports/a.txt".into()));
        assert!(report.crashed && report.how() == "without telling how");
        assert_eq!(ExitInfo { code: Some(-1_073_741_819), ..Default::default() }.how(), "with code -1073741819 (0xC0000005)");
    }

    #[tokio::test]
    async fn waiting_for_the_end() {
        let d = tempfile::tempdir().unwrap();
        let s = session(&d);
        assert!(s.wait_exit(Duration::from_millis(20)).await.is_none());
        let waiting = { let s = s.clone(); tokio::spawn(async move { s.wait_exit(Duration::from_secs(10)).await }) };
        s.set_exit(ExitInfo { code: Some(3), ..Default::default() });
        assert_eq!(waiting.await.unwrap().unwrap().code, Some(3));
        assert_eq!(s.wait_exit(Duration::ZERO).await.unwrap().code, Some(3));
        let rec = registry::Sessions::default().get(&s.paths, &s.id).unwrap();
        assert!(rec.exit.is_some() && rec.log_lines == Some(0));
    }
}
