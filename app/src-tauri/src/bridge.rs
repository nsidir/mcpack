//! Turns what happens in the launcher into what the UI shows (`BackendEvent`s in app/src/api/types.ts).
//!
//! What a game is doing is always worked out from what the core knows at that moment: its newest
//! session, and whether a launch is in progress. Events only say that it is time to look again, so a
//! lost one leaves nothing behind that stays on the screen for ever.
//!
//! Games and tool calls of *other* processes (an AI agent's `mcpack serve`, the command line) are in
//! the session records and the journal on disk, which are looked at every second or two.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use mcpack_core::events::Event;
use mcpack_core::registry::{self, ActivityEntry};
use mcpack_core::tools::{self, CallContext};
use mcpack_core::{util, Launcher, SessionStatus};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

/// How often the UI hears about changes at most: a launch reports thousands of files, a game
/// sometimes hundreds of lines a second.
const FLUSH: Duration = Duration::from_millis(100);
const POLL: Duration = Duration::from_millis(1500);
/// The agent takes a second to find out that the game is too busy to answer.
const ANSWER: Duration = Duration::from_secs(4);
/// An agent that has not said anything for this long is not answering.
const SILENT: Duration = Duration::from_secs(15);
/// Lines of a log that the UI gets at once; it keeps no more.
pub const LOG_LINES: usize = 3000;

/// Tools after which the list of packs or their content can look different. Some of them change it
/// even when they fail later on: a launch first brings `pack.lock` up to date.
const CHANGING: &[&str] = &[
    "pack_init", "pack_add", "pack_remove", "pack_set", "pack_unset", "pack_forget", "pack_delete", "resolve", "update", "sync", "check", "doctor", "repair",
    "install", "launch", "restart", "smoke_test", "hot_apply", "watch_start", "watch_stop", "import_pack", "import_mrpack", "history_restore", "server_sync",
    "server_test",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    #[default]
    Stopped,
    /// From the click on Launch to the menu.
    Preparing,
    Running,
    Stopping,
    Crashed,
}

/// The game of a pack, as the UI shows it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Instance {
    status: Status,
    profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
    /// 0 – 1 within the phase.
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// What the game shows instead of its menu.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hotswap_port: Option<u16>,
    /// How the last game ended: `with code 1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    exit: Option<String>,
}

/// How far something is: a launch, an import, a repair.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
struct Progress {
    #[serde(skip_serializing_if = "String::is_empty")]
    tool: String,
    phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<f64>,
    detail: String,
}

/// A launch that is being prepared.
struct Launch {
    profile: String,
    since: u64,
    at: Progress,
}

/// A tool call of this window that has not ended yet.
struct Call {
    id: u64,
    tool: String,
    pack: Option<String>,
}

#[derive(Default)]
struct PackState {
    /// The running game, or the one that ran last.
    game: Option<SessionStatus>,
    /// The agent sees the menu or a world. The program that launched the game notes that too, if it
    /// is still there.
    seen_ready: bool,
    launch: Option<Launch>,
    work: Option<(u64, Progress)>,
    agent: Option<Value>,
    agent_at: Option<Instant>,
    /// The next line of the game's log that the UI does not have.
    log_next: u64,
    log_grew: bool,
    /// What the UI was told last.
    told: Told,
}

#[derive(Default)]
struct Told {
    instance: Option<Instance>,
    work: Option<Progress>,
    agent: Option<Value>,
}

impl PackState {
    fn set_game(&mut self, st: &SessionStatus) {
        let other = self.game.as_ref().is_none_or(|g| g.id != st.id);
        if other {
            (self.seen_ready, self.agent, self.log_next) = (false, None, 0);
        }
        if !st.running {
            self.agent = None;
        }
        self.log_grew |= other || self.game.as_ref().is_some_and(|g| g.log_lines != st.log_lines || g.running != st.running);
        self.game = Some(st.clone());
    }

    fn view(&self, stop_asked: bool) -> Instance {
        let game = self.game.as_ref().map(|s| of_session(s, self.seen_ready));
        match (&self.launch, game) {
            (Some(l), Some(g)) if self.game.as_ref().is_some_and(|s| s.running) => match g.started_at >= Some(l.since) {
                true => g,
                // A restart: the old game has to end first.
                false => Instance { status: Status::Stopping, detail: Some("It starts again right after".into()), ..g },
            },
            (Some(l), _) => Instance {
                status: Status::Preparing,
                profile: l.profile.clone(),
                phase: Some(l.at.phase.clone()).filter(|p| !p.is_empty()),
                progress: l.at.progress,
                detail: Some(l.at.detail.clone()).filter(|d| !d.is_empty()),
                ..Default::default()
            },
            (None, Some(g)) if stop_asked && matches!(g.status, Status::Running | Status::Preparing) => Instance { status: Status::Stopping, ..g },
            (None, Some(g)) => g,
            (None, None) => Instance { profile: "default".into(), ..Default::default() },
        }
    }
}

fn of_session(st: &SessionStatus, seen_ready: bool) -> Instance {
    let game = Instance { profile: st.profile.clone(), session: Some(st.id.clone()), ..Default::default() };
    if !st.running {
        let exit = st.exit.clone().unwrap_or_default();
        return Instance {
            status: if exit.crashed { Status::Crashed } else { Status::Stopped },
            // Nobody saw how it ended when the program that launched it was closed before.
            exit: (exit.code.is_some() || exit.signal.is_some()).then(|| exit.how()),
            ..game
        };
    }
    let loading = st.ready_after_ms.is_none() && !seen_ready && st.problem.is_none();
    Instance {
        status: if loading { Status::Preparing } else { Status::Running },
        phase: loading.then(|| "agent".into()),
        problem: st.problem.clone(),
        started_at: Some(st.started_ms),
        pid: st.pid,
        agent_port: st.agent_port,
        hotswap_port: st.hotswap_port,
        ..game
    }
}

#[derive(Default)]
struct State {
    /// By the id that the UI knows the pack under.
    packs: HashMap<String, PackState>,
    calls: Vec<Call>,
    last_call: u64,
    /// Ids of the packs by what their path comes down to.
    ids: HashMap<String, String>,
    /// Activity id → the status that the UI knows.
    activity: HashMap<String, String>,
    /// Size and time of the journal when it was read last.
    journal: Option<(u64, SystemTime)>,
    journal_read: bool,
}

impl State {
    fn pack(&mut self, dir: &str) -> &mut PackState {
        let id = self.ids.get(&util::path_key(Path::new(dir))).cloned().unwrap_or_else(|| dir.to_string());
        self.packs.entry(id).or_default()
    }
}

pub struct Bridge {
    launcher: Launcher,
    emit: Box<dyn Fn(Value) + Send + Sync>,
    state: Mutex<State>,
}

impl Bridge {
    pub fn new(launcher: Launcher, emit: impl Fn(Value) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { launcher, emit: Box::new(emit), state: Mutex::default() })
    }

    /// Follow the launcher for as long as the app runs.
    pub fn start(self: &Arc<Self>) {
        let (events, flush, poll) = (self.clone(), self.clone(), self.clone());
        let mut rx = self.launcher.subscribe();
        tauri::async_runtime::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(e) => events.on_event(e),
                    // Too many at once. What they told is still known elsewhere.
                    Err(RecvError::Lagged(_)) => events.look_around().await,
                    Err(RecvError::Closed) => break,
                }
            }
        });
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(FLUSH).await;
                flush.flush();
            }
        });
        tauri::async_runtime::spawn(async move {
            loop {
                poll.look_around().await;
                poll.ask_games().await;
                tokio::time::sleep(POLL).await;
            }
        });
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic elsewhere is no reason to stop showing things.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------ tool calls

    /// A tool call of the UI begins.
    pub fn begin(&self, tool: &str, pack: Option<&str>) -> u64 {
        let mut s = self.state();
        s.last_call += 1;
        let call = Call { id: s.last_call, tool: tool.into(), pack: pack.map(|p| util::path_key(Path::new(p))) };
        s.calls.push(call);
        s.last_call
    }

    pub async fn end(&self, call: u64, tool: &str, pack: Option<&str>) {
        {
            let mut s = self.state();
            s.calls.retain(|c| c.id != call);
            s.packs.values_mut().for_each(|p| p.work = p.work.take().filter(|(of, _)| *of != call));
        }
        self.sync_launches();
        if CHANGING.contains(&tool) {
            self.refresh(pack).await;
        }
    }

    // --------------------------------------------------------------- looking

    fn on_event(&self, e: Event) {
        match e {
            Event::Log { session, .. } => {
                let mut s = self.state();
                if let Some(p) = s.packs.values_mut().find(|p| p.game.as_ref().is_some_and(|g| g.id == session)) {
                    p.log_grew = true;
                }
            }
            // The games of a search or a benchmark are not the game of a pack.
            Event::Session { status, .. } if self.launcher.is_scratch(Path::new(&status.pack_dir)) => {}
            Event::Session { status, .. } => {
                let mut s = self.state();
                let p = s.pack(&status.pack_dir);
                // Two profiles of a pack can run at the same time: the newest game is shown.
                if p.game.as_ref().is_none_or(|g| g.id == status.id || g.started_ms <= status.started_ms || !g.running) {
                    p.set_game(&status);
                }
            }
            Event::Progress { pack: Some(pack), .. } if self.launcher.is_scratch(Path::new(&pack)) => {}
            Event::Progress { pack: Some(pack), profile, phase, fraction, detail, .. } => {
                self.sync_launches();
                let mut s = self.state();
                let key = util::path_key(Path::new(&pack));
                let about = |c: &&Call| match &c.pack {
                    Some(p) => *p == key,
                    // There is no pack yet when it is called.
                    None => c.tool.starts_with("import_"),
                };
                let call = s.calls.iter().rev().find(about).map(|c| (c.id, c.tool.clone()));
                let p = s.pack(&pack);
                let at = Progress { tool: String::new(), phase, progress: fraction, detail };
                if let Some(l) = &mut p.launch {
                    l.at = at;
                    l.profile = profile.unwrap_or_else(|| l.profile.clone());
                } else if let Some((id, tool)) = call {
                    p.work = Some((id, Progress { tool, ..at }));
                }
            }
            Event::Progress { pack: None, .. } => {}
            Event::Activity { entry } => self.tell_activity(&entry),
            Event::Watch { watch, event } => (self.emit)(json!({"type": "watch", "packId": event.pack, "watch": watch, "event": event})),
        }
    }

    /// The core knows which launches are in progress, however they began and ended.
    fn sync_launches(&self) {
        let now: Vec<(String, String)> = self.launcher.launches_in_progress().into_iter().filter(|(d, _)| !self.launcher.is_scratch(d)).map(|(d, p)| (d.display().to_string(), p)).collect();
        let mut s = self.state();
        for (dir, profile) in &now {
            let p = s.pack(dir);
            if p.launch.is_none() {
                p.launch = Some(Launch { profile: profile.clone(), since: util::now_millis(), at: Progress::default() });
            }
        }
        let keys: Vec<String> = now.iter().map(|(d, _)| util::path_key(Path::new(d))).collect();
        for (id, p) in &mut s.packs {
            if p.launch.is_some() && !keys.contains(&util::path_key(Path::new(id))) {
                p.launch = None;
            }
        }
    }

    /// Everything that no event has to tell.
    pub async fn look_around(&self) {
        let l = self.launcher.clone();
        let Ok((packs, mut sessions)) = tauri::async_runtime::spawn_blocking(move || (registry::known_packs(&l.ctx().paths), l.sessions())).await else { return };
        sessions.retain(|s| !self.launcher.is_scratch(Path::new(&s.pack_dir)));
        {
            let mut s = self.state();
            s.ids = packs.into_iter().map(|p| (util::path_key(Path::new(&p)), p)).collect();
            let mut newest: HashMap<String, &SessionStatus> = HashMap::new();
            for st in &sessions {
                let best = newest.entry(util::path_key(Path::new(&st.pack_dir))).or_insert(st);
                if (st.running, st.started_ms) > (best.running, best.started_ms) {
                    *best = st;
                }
            }
            newest.values().for_each(|st| s.pack(&st.pack_dir).set_game(st));
        }
        self.sync_launches();
        self.read_journal().await;
    }

    /// What the running games say about themselves.
    async fn ask_games(&self) {
        let running: Vec<(String, String)> = {
            let s = self.state();
            let games = s.packs.iter().filter_map(|(id, p)| Some((id, p.game.as_ref()?)));
            games.filter(|(_, g)| g.running && g.agent_port.is_some()).map(|(id, g)| (id.clone(), g.id.clone())).collect()
        };
        // All at the same time: one that takes long must not keep the others waiting.
        let mut asked = tokio::task::JoinSet::new();
        for (id, session) in running {
            let launcher = self.launcher.clone();
            asked.spawn(async move {
                let answer = launcher.agent_call(&session, "status", json!({}), ANSWER).await;
                (id, session, answer)
            });
        }
        while let Some(answered) = asked.join_next().await {
            let Ok((id, session, answer)) = answered else { continue };
            let mut s = self.state();
            let Some(p) = s.packs.get_mut(&id).filter(|p| p.game.as_ref().is_some_and(|g| g.id == session && g.running)) else { continue };
            let Ok(status) = answer else {
                p.agent = p.agent.take().filter(|_| p.agent_at.is_some_and(|t| t.elapsed() < SILENT));
                continue;
            };
            let is = |k: &str| status[k].as_bool() == Some(true);
            p.seen_ready |= is("title_screen") || is("in_world");
            p.agent_at = Some(Instant::now());
            // The agent answers long before there is a game to speak of.
            p.agent = (!is("starting")).then_some(status);
        }
    }

    async fn read_journal(&self) {
        let paths = self.launcher.ctx().paths.clone();
        let now = std::fs::metadata(registry::activity_path(&paths)).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
        let first = {
            let mut s = self.state();
            // While something is running, its program may be closed without another word.
            if s.journal_read && s.journal == now && !s.activity.values().any(|st| st == "running") {
                return;
            }
            s.journal = now;
            !std::mem::replace(&mut s.journal_read, true)
        };
        let Ok(entries) = tauri::async_runtime::spawn_blocking(move || registry::read_activity(&paths, 100, None, None)).await else { return };
        if first {
            // The UI reads what was before by itself.
            let mut s = self.state();
            for e in entries {
                s.activity.entry(e.id).or_insert(e.status);
            }
            return;
        }
        let mut changed = Vec::new();
        for e in entries.iter().rev() {
            if self.is_news(e) {
                self.tell_activity(e);
                if e.status != "running" && CHANGING.contains(&e.tool.as_str()) {
                    changed.push(e.pack.clone());
                }
            }
        }
        {
            let mut s = self.state();
            if s.activity.len() > 1000 {
                s.activity.retain(|id, _| entries.iter().any(|e| e.id == *id));
            }
        }
        changed.sort();
        changed.dedup();
        for pack in changed {
            self.refresh(pack.as_deref()).await;
        }
    }

    fn is_news(&self, e: &ActivityEntry) -> bool {
        self.state().activity.get(&e.id) != Some(&e.status)
    }

    fn tell_activity(&self, e: &ActivityEntry) {
        if self.is_news(e) {
            self.state().activity.insert(e.id.clone(), e.status.clone());
            (self.emit)(json!({"type": "activity", "event": e}));
        }
    }

    // --------------------------------------------------------------- telling

    /// Tell the UI what has changed since the last time.
    fn flush(&self) {
        let mut s = self.state();
        let State { packs, calls, .. } = &mut *s;
        for (id, p) in packs.iter_mut() {
            let key = util::path_key(Path::new(id));
            let view = p.view(calls.iter().any(|c| c.tool == "stop" && c.pack.as_ref() == Some(&key)));
            if p.told.instance.as_ref() != Some(&view) {
                (self.emit)(json!({"type": "instance", "packId": id, "state": view}));
                p.told.instance = Some(view);
            }
            let work = p.work.as_ref().map(|(_, w)| w.clone()).filter(|_| p.launch.is_none());
            if p.told.work != work {
                (self.emit)(json!({"type": "work", "packId": id, "work": work}));
                p.told.work = work;
            }
            if p.told.agent != p.agent {
                (self.emit)(json!({"type": "agent", "packId": id, "status": p.agent}));
                p.told.agent = p.agent.clone();
            }
            if let (Some(g), true) = (&p.game, std::mem::take(&mut p.log_grew)) {
                // The log of a game that ended long ago is only read when somebody wants to see it.
                let wanted = g.running || p.log_next > 0;
                if let Some(Ok(r)) = wanted.then(|| self.launcher.logs(&g.id, Some(p.log_next), Some(LOG_LINES), None)) {
                    p.log_next = r.next_seq;
                    if !r.lines.is_empty() {
                        (self.emit)(json!({"type": "log", "packId": id, "session": g.id, "t": util::now_millis(), "lines": r.lines}));
                    }
                }
            }
        }
    }

    /// The games as they are now, for a UI that has just been opened.
    pub async fn instances(&self) -> Value {
        self.look_around().await;
        let s = self.state();
        Value::Object(s.packs.iter().map(|(id, p)| (id.clone(), json!(p.view(false)))).collect())
    }

    /// The end of the log of the game that is shown for this pack.
    pub fn log(&self, pack: &str) -> Value {
        let Some(game) = self.state().pack(pack).game.clone() else { return Value::Null };
        match self.launcher.logs(&game.id, None, Some(LOG_LINES), None) {
            Ok(r) => json!({"session": game.id, "t": util::now_millis(), "lines": r.lines}),
            Err(_) => Value::Null,
        }
    }

    /// Tell the UI how the packs look now.
    async fn refresh(&self, pack: Option<&str>) {
        let cx = CallContext::new("app");
        if let Ok(packs) = tools::call(&self.launcher, "pack_list", json!({}), &cx).await {
            (self.emit)(json!({"type": "packs", "packs": packs}));
        }
        let Some(pack) = pack else { return };
        if let Ok(info) = tools::call(&self.launcher, "pack_show", json!({"pack": pack}), &cx).await {
            (self.emit)(json!({"type": "content", "packId": info["dir"], "info": info}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcpack_core::launch::ExitInfo;

    fn game(id: &str, started_ms: u64) -> SessionStatus {
        SessionStatus {
            id: id.into(),
            pack_dir: "/p".into(),
            profile: "default".into(),
            minecraft: "1.12.2".into(),
            instance_dir: "/p/run/default".into(),
            pid: Some(7),
            started_ms,
            running: true,
            exit: None,
            agent_port: Some(4000),
            hotswap_port: None,
            ready_after_ms: None,
            problem: None,
            log_lines: 0,
        }
    }

    fn launch(since: u64) -> Option<Launch> {
        let at = Progress { phase: "download".into(), progress: Some(0.5), detail: "mods 5/10".into(), ..Default::default() };
        Some(Launch { profile: "test".into(), since, at })
    }

    /// From the click on Launch to a crash, and again with a restart.
    #[test]
    fn a_game_from_launch_to_end() {
        let mut p = PackState::default();
        let status = |p: &PackState| (p.view(false).status, p.view(false).phase);
        assert_eq!(status(&p), (Status::Stopped, None));
        p.launch = launch(100);
        assert_eq!(status(&p), (Status::Preparing, Some("download".into())));
        assert_eq!(p.view(false).profile, "test");
        // The game is there while the launch is still being tidied up.
        p.set_game(&game("a", 150));
        assert_eq!(status(&p), (Status::Preparing, Some("agent".into())));
        p.launch = None;
        p.set_game(&SessionStatus { problem: Some("a mod is missing".into()), ..game("a", 150) });
        assert_eq!((p.view(false).status, p.view(false).problem.as_deref()), (Status::Running, Some("a mod is missing")));
        p.set_game(&SessionStatus { ready_after_ms: Some(50), ..game("a", 150) });
        assert_eq!(status(&p), (Status::Running, None));
        assert_eq!(p.view(true).status, Status::Stopping);

        // A restart ends the old game first.
        p.launch = launch(200);
        assert_eq!(p.view(false).status, Status::Stopping);
        p.set_game(&SessionStatus { running: false, exit: Some(ExitInfo::default()), ..game("a", 150) });
        assert_eq!(p.view(false).status, Status::Preparing);
        p.set_game(&game("b", 210));
        p.launch = None;
        // Nobody notes when it is ready if the program that launched it is gone; the agent still knows.
        p.seen_ready = true;
        assert_eq!(p.view(false).status, Status::Running);
        let exit = ExitInfo { code: Some(1), crashed: true, ..Default::default() };
        p.set_game(&SessionStatus { running: false, exit: Some(exit), ..game("b", 210) });
        let end = p.view(true);
        assert_eq!((end.status, end.exit.as_deref(), end.pid), (Status::Crashed, Some("with code 1"), None));
    }

    /// What the window is told about a launch that fails, a log that grows and other programs' calls.
    #[test]
    fn nothing_stays_on_the_screen() {
        let d = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(d.path()).unwrap();
        let told: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = told.clone();
        let b = Bridge::new(l.clone(), move |e| sink.lock().unwrap().push(e));
        let take = || std::mem::take(&mut *told.lock().unwrap());
        let pack = d.path().join("p").display().to_string();
        let progress = |detail: &str| Event::Progress {
            pack: Some(pack.clone()),
            profile: None,
            session: None,
            phase: "download".into(),
            fraction: Some(0.25),
            detail: detail.into(),
        };
        tauri::async_runtime::block_on(async {
            // An import: its folder is only known from what it reports.
            let call = b.begin("import_pack", None);
            b.on_event(progress("mods 1/4"));
            b.flush();
            let work: Vec<Value> = take().into_iter().filter(|e| e["type"] == "work").collect();
            assert_eq!(work, [json!({"type": "work", "packId": pack, "work": {"tool": "import_pack", "phase": "download", "progress": 0.25, "detail": "mods 1/4"}})]);
            b.end(call, "import_pack", None).await;
            b.flush();
            let now = take();
            assert!(now.iter().any(|e| e["type"] == "work" && e["work"].is_null()), "{now:?}");
            assert!(now.iter().any(|e| e["type"] == "packs"));
            // Late news of something that is over.
            b.on_event(progress("mods 2/4"));
            b.flush();
            assert_eq!(take(), [] as [Value; 0]);

            // A call of another program is told once per change, and not what was before this window.
            let entry = |id: &str, status: &str| ActivityEntry {
                id: id.into(),
                ts: util::now_millis(),
                origin: "mcp".into(),
                client: None,
                tool: "search_mods".into(),
                pack: None,
                args: json!({}),
                status: status.into(),
                error_code: None,
                error: None,
                duration_ms: None,
                result: None,
                pid: Some(std::process::id()),
                pid_started: None,
            };
            let paths = &l.ctx().paths;
            registry::append_activity(paths, &entry("old", "ok")).unwrap();
            b.look_around().await;
            assert_eq!(take(), [] as [Value; 0]);
            registry::append_activity(paths, &entry("new", "running")).unwrap();
            b.look_around().await;
            b.look_around().await;
            registry::append_activity(paths, &entry("new", "ok")).unwrap();
            b.look_around().await;
            let heard: Vec<String> = take().iter().map(|e| format!("{} {}", e["event"]["id"], e["event"]["status"])).collect();
            assert_eq!(heard, ["\"new\" \"running\"", "\"new\" \"ok\""]);
        });
    }
}
