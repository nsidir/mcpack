//! Starting, stopping and following games: the session side of [`Launcher`].

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::Notify;

use super::{args, memory, ExitInfo, LaunchOptions, Session, SessionStatus, Start};
use crate::agent::{self, AgentEndpoint};
use crate::diagnose::{self, Diagnosis};
use crate::error::{Error, Result};
use crate::history::{History, Played};
use crate::pack::{self, EffectiveProfile, Pack};
use crate::testing::{ReadyOutcome, Want};
use crate::registry::{self, LogFile, SessionRecord};
use crate::worlds::Told;
use crate::{hotswap, install, instance, paths, process, runtime, util, LaunchResult, Launcher, LogsResult};

/// Ended games whose log stays in memory; the others are read from disk when asked for.
const ENDED_IN_MEMORY: usize = 5;
const KEEP_RECORDS_MS: u64 = 14 * 24 * 3_600_000;

/// How long a game may take to save its world and close, when nobody says it otherwise.
struct Patience {
    /// In any case.
    least: Duration,
    /// After that it gets more time as long as it works: big packs take minutes.
    step: Duration,
    most: Duration,
}

const TO_CLOSE: Patience = Patience { least: Duration::from_secs(60), step: Duration::from_secs(10), most: Duration::from_secs(300) };
/// A game that has not come to its menu yet has nothing to save.
const WHILE_LOADING: Duration = Duration::from_secs(10);

/// A launch in progress. It leaves the list with its launch, however that ends.
struct Starting {
    all: StartingGames,
    cancel: Arc<Notify>,
}

/// Pack folder, profile, and the way to stop the launch.
pub(crate) type StartingGames = Arc<Mutex<Vec<(PathBuf, String, Arc<Notify>)>>>;

impl Launcher {
    /// Pack folder and profile of the games that are being prepared: nothing runs for them yet.
    pub fn launches_in_progress(&self) -> Vec<(PathBuf, String)> {
        self.starting.lock().expect("starting games").iter().map(|(dir, profile, _)| (dir.clone(), profile.clone())).collect()
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        self.all.lock().expect("starting games").retain(|(.., c)| !Arc::ptr_eq(c, &self.cancel));
    }
}

/// A game started by this process, or by another mcpack process.
#[derive(Clone)]
pub(crate) enum SessionRef {
    Local(Arc<Session>),
    Remote(Box<SessionRecord>),
}

impl SessionRef {
    pub fn id(&self) -> &str {
        match self {
            Self::Local(s) => &s.id,
            Self::Remote(r) => &r.id,
        }
    }
    pub fn agent(&self) -> Option<&AgentEndpoint> {
        match self {
            Self::Local(s) => s.agent.as_ref(),
            Self::Remote(r) => r.agent.as_ref(),
        }
    }
    pub fn options(&self) -> &LaunchOptions {
        match self {
            Self::Local(s) => &s.options,
            Self::Remote(r) => &r.options,
        }
    }
    pub fn pack_dir(&self) -> PathBuf {
        match self {
            Self::Local(s) => s.pack_dir.clone(),
            Self::Remote(r) => PathBuf::from(&r.pack_dir),
        }
    }
    pub fn instance_dir(&self) -> PathBuf {
        match self {
            Self::Local(s) => s.instance_dir.clone(),
            Self::Remote(r) => PathBuf::from(&r.instance_dir),
        }
    }
    pub fn running(&self) -> bool {
        match self {
            Self::Local(s) => s.running(),
            Self::Remote(r) => r.running(),
        }
    }
    fn started_ms(&self) -> u64 {
        match self {
            Self::Local(s) => s.started_ms,
            Self::Remote(r) => r.started_ms,
        }
    }
    fn pid(&self) -> Option<u32> {
        match self {
            Self::Local(s) => s.pid,
            Self::Remote(r) => r.pid,
        }
    }
    fn exit(&self) -> Option<ExitInfo> {
        match self {
            Self::Local(s) => s.exit(),
            Self::Remote(r) => r.exit.clone(),
        }
    }

    /// Is the game still on its way to the menu?
    async fn loading(&self) -> bool {
        let (ready, watched) = match self {
            Self::Local(s) => (s.ready_after_ms().is_some(), true),
            Self::Remote(r) => (r.ready_after_ms.is_some(), r.supervised()),
        };
        let (Some(a), false) = (self.agent(), ready) else { return false };
        match a.call("status", json!({}), Duration::from_secs(3)).await {
            Ok(st) => !["in_world", "title_screen"].iter().any(|k| st[*k].as_bool() == Some(true)),
            Err(_) => watched,
        }
    }

    /// Wait for a game that was asked to close, as long as it seems to be busy with that.
    async fn closes(&self, patience: &Patience) -> bool {
        let asked = Instant::now();
        if self.ended_within(patience.least).await {
            return true;
        }
        let used = || self.pid().and_then(process::cpu_time);
        let mut before = used();
        while asked.elapsed() < patience.most {
            tracing::info!("the game is still saving and closing");
            if self.ended_within(patience.step).await {
                return true;
            }
            let now = used();
            // Less than a twentieth of a processor: it hangs.
            if !matches!((before, now), (Some(a), Some(b)) if b.saturating_sub(a) >= patience.step / 20) {
                break;
            }
            before = now;
        }
        false
    }

    /// Wait for the end of the game, at most this long. `false` if it still runs.
    async fn ended_within(&self, time: Duration) -> bool {
        match self {
            Self::Local(s) => s.wait_exit(time).await.is_some(),
            Self::Remote(r) => {
                let until = Instant::now() + time;
                while r.running() {
                    if Instant::now() >= until {
                        return false;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                true
            }
        }
    }
}

impl Launcher {
    /// All sessions known to any mcpack process: in-memory ones plus the on-disk registry
    /// (sessions launched by another process, e.g. an MCP server, show up here too).
    pub fn sessions(&self) -> Vec<SessionStatus> {
        let mut v: Vec<SessionStatus> = self.sessions.lock().expect("sessions").values().map(|s| s.status()).collect();
        let known: HashSet<String> = v.iter().map(|s| s.id.clone()).collect();
        let others = self.records.list(&self.ctx.paths).into_iter().filter(|r| !known.contains(&r.id));
        v.extend(others.map(|r| self.records.status(&r)));
        v.sort_by_key(|s| s.started_ms);
        v
    }

    /// Status of any session (local or from another process).
    pub fn session_status(&self, id: &str) -> Result<SessionStatus> {
        Ok(self.status_of(&self.session_ref(id)?))
    }

    fn status_of(&self, s: &SessionRef) -> SessionStatus {
        match s {
            SessionRef::Local(s) => s.status(),
            SessionRef::Remote(r) => self.records.status(r),
        }
    }

    pub(crate) fn session_ref(&self, id: &str) -> Result<SessionRef> {
        if let Some(s) = self.sessions.lock().expect("sessions").get(id).cloned() {
            return Ok(SessionRef::Local(s));
        }
        let r = self.records.get(&self.ctx.paths, id).ok_or_else(|| Error::NotFound(format!("session '{id}'")))?;
        Ok(SessionRef::Remote(Box::new(r)))
    }

    /// A session of this process.
    pub fn session(&self, id: &str) -> Result<Arc<Session>> {
        self.sessions.lock().expect("sessions").get(id).cloned().ok_or_else(|| Error::NotFound(format!("session '{id}'")))
    }

    /// Running session for a pack profile, started by this process.
    pub fn find_session(&self, dir: &Path, profile: &str) -> Option<Arc<Session>> {
        let dir = Self::norm(dir);
        let all = self.sessions.lock().expect("sessions");
        let of_profile = all.values().filter(|s| util::same_path(&s.pack_dir, &dir) && s.profile == profile && s.running());
        of_profile.max_by_key(|s| s.started_ms).cloned()
    }

    /// The running game of a pack profile, whichever mcpack process started it.
    pub fn running_session(&self, dir: &Path, profile: &str) -> Option<SessionStatus> {
        let dir = Self::norm(dir);
        self.sessions().into_iter().rev().find(|s| s.running && s.profile == profile && util::same_path(Path::new(&s.pack_dir), &dir))
    }

    /// Resolve a session id by id, or by (pack, profile), or the newest running session.
    /// Considers sessions owned by other mcpack processes too.
    pub fn pick_session(&self, id: Option<&str>, pack: Option<&Path>, profile: Option<&str>) -> Result<String> {
        if let Some(id) = id {
            return Ok(self.session_ref(id)?.id().to_string());
        }
        let dir = pack.map(Self::norm);
        let found = self.sessions().into_iter().rev().find(|s| {
            s.running
                && dir.as_ref().is_none_or(|d| util::same_path(Path::new(&s.pack_dir), d))
                // Without an explicit profile, any running profile of the pack matches.
                && (pack.is_none() || profile.is_none_or(|p| s.profile == p))
        });
        found.map(|s| s.id).ok_or_else(|| {
            Error::NotFound(match (pack, profile) {
                (Some(p), Some(profile)) => format!("no running session for {} ({profile})", p.display()),
                (Some(p), None) => format!("no running session for {}", p.display()),
                _ => "no running session".into(),
            })
        })
    }

    pub async fn launch(&self, dir: &Path, opts: LaunchOptions) -> Result<LaunchResult> {
        let dir = Self::norm(dir);
        let profile = profile_of(&opts);
        // On the heap: everything a launch goes through would be part of every future that launches.
        let steps = Box::pin(async {
            let _g = self.lock_pack(&dir).await?;
            self.launch_steps(&dir, opts).await
        });
        self.cancellable(&dir, profile, steps).await
    }

    /// Run the steps of a launch, which [`cancel_launch`](Self::cancel_launch) can end early. They only
    /// stop where they wait, and so never in the middle of writing a file; the game itself is started
    /// in the last one.
    async fn cancellable<T>(&self, dir: &Path, profile: String, steps: impl Future<Output = Result<T>>) -> Result<T> {
        let starting = Starting { all: self.starting.clone(), cancel: Arc::default() };
        self.starting.lock().expect("starting games").push((dir.to_path_buf(), profile, starting.cancel.clone()));
        tokio::select! {
            biased;
            () = starting.cancel.notified() => Err(Error::Cancelled("the launch")),
            r = steps => r,
        }
    }

    /// Stop launches of this process that have not come to the game itself yet. `false` if there is none.
    pub fn cancel_launch(&self, pack: Option<&Path>, profile: Option<&str>) -> bool {
        let pack = pack.map(Self::norm);
        let all = self.starting.lock().expect("starting games");
        let matching = all.iter().filter(|(d, p, _)| pack.as_ref().is_none_or(|x| util::same_path(d, x)) && profile.is_none_or(|x| p == x));
        matching.map(|(.., cancel)| cancel.notify_one()).count() > 0
    }

    async fn launch_steps(&self, dir: &Path, opts: LaunchOptions) -> Result<LaunchResult> {
        let profile = profile_of(&opts);
        if let Some(s) = self.running_session(dir, &profile) {
            return Err(Error::Launch(format!("profile '{profile}' is already running as session {} (stop or restart it)", s.id)));
        }
        let ev = self.ctx.events.clone();
        let pack_s = dir.display().to_string();
        let prog = |phase: &str, f: Option<f64>, d: String| ev.progress_profile(Some(&pack_s), Some(&profile), None, phase, f, d);
        prog("resolve", Some(0.0), "resolving pack".into());
        let pack = Pack::load(dir)?;
        let eff = pack.effective(&profile)?;
        let (lock, resolved) = self.ensure_lock(&pack).await?;
        prog("resolve", Some(1.0), format!("{} entries locked", lock.entries.len()));
        prog("download", None, "syncing pack content".into());
        let mut sync = instance::sync(&self.ctx, &pack, &lock, &profile, opts.agent, false).await?;
        if let Some(r) = resolved {
            sync.warnings.splice(0..0, r.warnings);
        }
        if !sync.errors.is_empty() {
            return Err(Error::Launch(format!("sync failed: {}", sync.errors.join("; "))));
        }
        if !sync.missing_manual.is_empty() && !opts.allow_missing {
            return Err(Error::ManualDownload(sync.missing_manual));
        }
        let game_dir = paths::instance_dir(dir, &profile);
        if let Some(w) = &opts.world {
            world_exists(&game_dir, w)?;
        }
        let (inst, summary) = install::install(&self.ctx, &eff.minecraft, lock.loader, &lock.loader_version, eff.jvm.java.as_deref(), false, &prog).await?;
        sync.warnings.extend(summary.warnings.iter().cloned());

        let wanted = opts.username.clone().or_else(|| eff.username.clone()).unwrap_or_else(|| self.ctx.cfg().username);
        let username = args::player_name(&wanted, &inst.minecraft);
        if username != wanted {
            sync.warnings.push(format!("Minecraft {} does not accept the player name '{wanted}'; this game uses '{username}'", inst.minecraft));
        }
        let mut extra_jvm = args::split(eff.jvm.args.iter().chain(&opts.extra_jvm_args));
        let (heap_mb, min_heap_mb) = heap(&eff, &game_dir, &mut extra_jvm, &mut sync.warnings)?;
        let agent = if sync.agent { self.agent_args(&inst, &game_dir, &mut extra_jvm, &mut sync.warnings).await? } else { None };
        let hotswap = match pack.file.dev.hotswap.then(|| hotswap::endpoint_for(&inst.java)) {
            Some(Ok(h)) => Some(h),
            Some(Err(why)) => {
                sync.warnings.push(format!("hot-swap unavailable: {why}"));
                None
            }
            None => None,
        };
        // Versions before 1.20 cannot open a world by themselves.
        let join = opts.world.clone().filter(|_| !args::has_quick_play(&inst.version));
        if join.is_some() && agent.is_none() {
            sync.warnings.push(format!("Minecraft {} can only open a world right away with the in-game agent, which is off", inst.minecraft));
        }
        let params = args::LaunchParams {
            uuid: util::offline_uuid(&username),
            username,
            game_dir,
            heap_mb,
            min_heap_mb,
            extra_jvm,
            extra_game: eff.jvm.game_args.iter().chain(&opts.extra_game_args).cloned().collect(),
            width: eff.jvm.width,
            height: eff.jvm.height,
            quick_play_world: opts.world.clone(),
        };
        install::link_legacy_resources(&inst, &params.game_dir)?;
        if let Err(e) = self.apply_shared_settings(dir, &profile) {
            sync.warnings.push(format!("the settings shared by all packs were not applied: {e}"));
        }
        let risks = if self.is_scratch(dir) { vec![] } else { self.worlds_at_risk(dir, &profile).await };
        let told = Told::read(dir);
        if opts.ask_worlds {
            let news = told.news(&profile, &risks);
            if !news.is_empty() {
                return Err(Error::WorldsAtRisk(news));
            }
        }
        sync.warnings.extend(risks.iter().map(|r| r.warning()));
        let worlds = risks.iter().filter(|r| r.kept).map(|r| format!("{profile}/{}", r.id)).collect();
        told.tell(&profile, &risks);
        let snapshot = self.remember_worlds(dir, "launch", worlds).await.map(|s| s.id);
        prog("launch", None, "starting the game".into());
        let session = super::spawn(&self.ctx, Start { install: &inst, params, pack_dir: dir, profile: &profile, agent, hotswap, options: LaunchOptions { ask_worlds: false, ..opts } })?;
        for w in &sync.warnings {
            session.push_log(&format!("[mcpack] warning: {w}"));
        }
        self.remember(&session);
        if session.agent.is_some() {
            ev.progress_profile(Some(&pack_s), Some(&profile), Some(&session.id), "agent", None, "waiting for the in-game agent");
        }
        let (this, s) = (self.clone(), session.clone());
        tokio::spawn(async move { this.accompany(s, join, snapshot).await });
        Ok(LaunchResult { session: session.status(), sync, install: summary })
    }

    fn remember(&self, session: &Arc<Session>) {
        let mut all = self.sessions.lock().expect("sessions");
        let mut ended: Vec<(u64, String)> = all.values().filter_map(|s| Some((s.exit()?.at_ms, s.id.clone()))).collect();
        ended.sort();
        for (_, id) in ended.iter().rev().skip(ENDED_IN_MEMORY) {
            all.remove(id);
        }
        all.insert(session.id.clone(), session.clone());
        drop(all);
        self.records.prune(&self.ctx.paths, KEEP_RECORDS_MS);
    }

    /// Stay with a game until it ends, and write down in the pack's history how it went.
    async fn accompany(&self, session: Arc<Session>, join: Option<String>, snapshot: Option<String>) {
        let snapshots: Mutex<Vec<String>> = Mutex::new(snapshot.into_iter().collect());
        let note = |outcome: &str| {
            for id in snapshots.lock().expect("snapshots").iter() {
                let played = Played { at_ms: session.started_ms, profile: session.profile.clone(), session: session.id.clone(), outcome: outcome.into() };
                if let Err(e) = History::open(&session.pack_dir).played(id, played) {
                    tracing::warn!("cannot write down how the game went: {e}");
                }
            }
        };
        note("started");
        let known = !snapshots.lock().expect("snapshots").is_empty();
        let mut settings = self.watch_settings(&session.pack_dir, &session.profile);
        self.accompany_start(&session, join, &note).await;
        if let Some(w) = settings.as_mut().filter(|_| session.running() && session.ready_after_ms().is_some()) {
            w.menu();
        }
        if known && session.running() && session.ready_after_ms().is_some() {
            // Mods write their settings while they start: what they make of them belongs to the state that works.
            // The one from before stays, for when a mod throws away what was in there.
            if let Some(s) = self.remember_state(&session.pack_dir, "came to the menu").await {
                let mut all = snapshots.lock().expect("snapshots");
                if !all.contains(&s.id) {
                    all.push(s.id);
                }
            }
            note("ok");
        }
        while session.running() {
            session.wait_exit(Duration::from_secs(3600)).await;
        }
        if session.exit().is_some_and(|e| e.crashed) {
            note("crashed");
        }
        if let Some(w) = settings {
            self.keep_settings(w);
        }
    }

    /// Notice when the game is there, for everyone who asks for its state, and open the world in
    /// versions that need help with that.
    async fn accompany_start(&self, session: &Arc<Session>, join: Option<String>, note: &(impl Fn(&str) + Sync)) {
        let s = SessionRef::Local(session.clone());
        let want = if join.is_some() { Want::Menu } else { Want::Any };
        loop {
            let r = self.wait_for(&s, Duration::from_secs(3600), want).await;
            match r.outcome {
                ReadyOutcome::Ready => break,
                ReadyOutcome::Exited | ReadyOutcome::Timeout => return,
                // Some of these screens have a button to go on anyway.
                ReadyOutcome::Failed => {
                    session.set_problem(r.detail.as_deref().unwrap_or("the game shows an error"));
                    note("failed");
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
        note("ok");
        let (Some(world), Some(a)) = (join, &session.agent) else { return };
        if let Err(e) = a.call("join_world", json!({"level_id": world}), Duration::from_secs(30)).await {
            session.push_log(&format!("[mcpack] cannot open the world '{world}': {e}"));
        }
    }

    /// Agent JVM arguments for this game, or `None` (with a warning) when it cannot be used.
    async fn agent_args(&self, inst: &install::GameInstall, game_dir: &Path, jvm: &mut Vec<String>, warnings: &mut Vec<String>) -> Result<Option<AgentEndpoint>> {
        let Some(jar) = agent::jar(&self.ctx.paths.agent_dir())? else {
            warnings.push("this mcpack build has no agent jar; in-game automation disabled".into());
            return Ok(None);
        };
        let support = match agent::mappings::prepare(&self.ctx, inst).await {
            Ok(s) => s,
            Err(e) => agent::AgentSupport::Unsupported(format!("agent name mappings unavailable: {e}")),
        };
        if let agent::AgentSupport::Unsupported(why) = &support {
            warnings.push(format!("{why}; in-game automation disabled"));
            return Ok(None);
        }
        jvm.extend(agent::jvm_args(&jar, &support, &inst.minecraft, inst.loader));
        jvm.push(format!("-Dmcpack.agent.record={}", runtime::recordings_dir(game_dir).display()));
        Ok(Some(AgentEndpoint::new()?))
    }

    /// Stop a session: ask the game to end, and kill it when it does not. It gets `grace` for that;
    /// without one, as long as it works on it. Works for sessions of other mcpack processes too.
    pub async fn stop(&self, id: &str, grace: Option<Duration>) -> Result<SessionStatus> {
        let s = self.session_ref(id)?;
        if s.running() {
            match &s {
                SessionRef::Local(s) => s.mark_stop_requested(),
                SessionRef::Remote(r) => registry::request_stop(&self.ctx.paths, &r.id),
            }
            let grace = match grace {
                None if s.loading().await => Some(WHILE_LOADING),
                g => g,
            };
            let at_once = grace == Some(Duration::ZERO);
            let mut asked = false;
            if let (Some(a), false) = (s.agent(), at_once) {
                asked = a.call("exit", json!({}), Duration::from_secs(5)).await.is_ok();
            }
            if let (false, Some(pid), false) = (asked, s.pid(), at_once) {
                // The game saves its world then, too.
                asked = tokio::task::spawn_blocking(move || process::ask_to_end(pid)).await.unwrap_or(false);
            }
            let ended = match grace {
                _ if !asked => false,
                Some(g) => s.ended_within(g).await,
                None => s.closes(&TO_CLOSE).await,
            };
            if !ended {
                match &s {
                    SessionRef::Local(s) => s.kill(),
                    SessionRef::Remote(r) => {
                        let (pid, started) = (r.pid, r.pid_started);
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Some(pid) = pid.filter(|_| process::is_alive(pid, started)) {
                                process::kill(pid);
                            }
                        })
                        .await;
                    }
                }
                s.ended_within(Duration::from_secs(15)).await;
            }
        }
        if let SessionRef::Remote(_) = &s {
            // The process that started the game writes down how it ended.
            for _ in 0..10 {
                match self.session_ref(id)? {
                    SessionRef::Remote(r) if r.exit.is_none() => tokio::time::sleep(Duration::from_millis(300)).await,
                    done => return Ok(self.status_of(&done)),
                }
            }
        }
        self.session_status(id)
    }

    /// Stop and relaunch with the same options (re-syncing first). Rejoins the current world if any.
    pub async fn restart(&self, id: &str) -> Result<LaunchResult> {
        let s = self.session_ref(id)?;
        let _g = self.lock_pack(&s.pack_dir()).await?;
        self.restart_inner(&s).await
    }

    pub(crate) async fn restart_inner(&self, s: &SessionRef) -> Result<LaunchResult> {
        let dir = s.pack_dir();
        let mut opts = s.options().clone();
        // What would keep the pack from starting again is said while the game still runs.
        let pack = Pack::load(&dir)?;
        pack.effective(&profile_of(&opts))?;
        self.ensure_lock(&pack).await?;
        if let (Some(a), true) = (s.agent(), s.running()) {
            if let Ok(st) = a.call("status", json!({}), Duration::from_secs(3)).await {
                if st["in_world"].as_bool() == Some(true) {
                    opts.world = st["level_id"].as_str().map(str::to_string).or(opts.world);
                }
            }
        }
        // Deleted or renamed since the game was started with it.
        opts.world = opts.world.filter(|w| world_exists(&s.instance_dir(), w).is_ok());
        self.stop(s.id(), None).await?;
        let profile = profile_of(&opts);
        self.cancellable(&dir, profile, Box::pin(self.launch_steps(&dir, opts))).await
    }

    pub fn logs(&self, id: &str, since: Option<u64>, tail: Option<usize>, grep: Option<&str>) -> Result<LogsResult> {
        let re = match grep {
            Some(g) if !g.is_empty() => Some(regex::Regex::new(g).map_err(|e| Error::Invalid(format!("bad grep regex: {e}")))?),
            _ => None,
        };
        let s = self.session_ref(id)?;
        let (lines, next_seq) = match &s {
            SessionRef::Local(s) => {
                let next = s.status().log_lines;
                (s.logs(since, tail, re.as_ref()), next)
            }
            SessionRef::Remote(r) => self.records.with_log(r, |l| (l.select(since, tail, re.as_ref()), l.lines())),
        };
        // Lines may have been added between the two.
        let next_seq = lines.last().map_or(next_seq, |l| next_seq.max(l.seq + 1));
        Ok(LogsResult { session: s.id().to_string(), running: s.running(), next_seq, lines })
    }

    /// Lines of the log that came since the last call with the same `seen`.
    pub(crate) fn new_log_lines(&self, s: &SessionRef, seen: &mut u64) -> Vec<super::LogLine> {
        let lines = match s {
            SessionRef::Local(s) => s.logs(Some(*seen), None, None),
            SessionRef::Remote(r) => self.records.with_log(r, |l| l.select(Some(*seen), None, None)),
        };
        *seen = lines.last().map_or(*seen, |l| l.seq + 1);
        lines
    }

    /// Call the in-game agent directly (works across processes).
    pub async fn agent_call(&self, id: &str, method: &str, params: serde_json::Value, timeout: Duration) -> Result<serde_json::Value> {
        let s = self.session_ref(id)?;
        let a = s.agent().ok_or_else(|| Error::Agent("this session has no agent (agent disabled, or unsupported Minecraft version)".into()))?;
        if !s.running() {
            return Err(Error::Agent("session is not running".into()));
        }
        a.call(method, params, timeout).await
    }

    /// Diagnose the latest run of a profile (or a specific session).
    pub fn diagnose(&self, dir: &Path, profile: &str, session: Option<&str>) -> Result<Diagnosis> {
        self.diagnose_since(dir, profile, session, None, false)
    }

    /// `started`: when the game behind the latest log began, if known from elsewhere. `failed`: it did
    /// not come as far as it should have, even if it still runs.
    pub(crate) fn diagnose_since(&self, dir: &Path, profile: &str, session: Option<&str>, started: Option<u64>, failed: bool) -> Result<Diagnosis> {
        let dir = Self::norm(dir);
        let run = match session {
            Some(id) => Some(self.session_ref(id)?),
            None => {
                let of_profile = |s: &SessionStatus| s.profile == profile && util::same_path(Path::new(&s.pack_dir), &dir);
                self.sessions().into_iter().rev().find(of_profile).and_then(|s| self.session_ref(&s.id).ok())
            }
        };
        let inst = run.as_ref().map_or_else(|| paths::instance_dir(&dir, profile), SessionRef::instance_dir);
        let Some(run) = run else {
            let crash = match started {
                Some(_) => diagnose::newest_crash_report(&inst, started),
                None => diagnose::crash_of_latest_log(&inst),
            };
            let run = diagnose::Run { instance: Some(&inst), crash: crash.as_deref(), exit: None, failed };
            return Ok(diagnose::of_run(&diagnose::latest_log(&inst), run));
        };
        let log = match &run {
            SessionRef::Local(s) => s.all_log_text(),
            // When mcpack was closed before the game, only the game's own log goes on to the end.
            SessionRef::Remote(r) if util::modified_ms(&inst.join("logs/latest.log")) > util::modified_ms(Path::new(&r.log_path)).map(|t| t + 5000) => {
                diagnose::latest_log(&inst)
            }
            SessionRef::Remote(r) => self.records.with_log(r, LogFile::text),
        };
        let crash = diagnose::newest_crash_report(&inst, Some(run.started_ms()));
        Ok(diagnose::of_run(&log, diagnose::Run { instance: Some(&inst), crash: crash.as_deref(), exit: run.exit().as_ref(), failed }))
    }
}

fn profile_of(opts: &LaunchOptions) -> String {
    opts.profile.clone().unwrap_or_else(|| pack::DEFAULT_PROFILE.to_string())
}

pub(crate) fn world_exists(game_dir: &Path, world: &str) -> Result<()> {
    let saves = game_dir.join("saves");
    if Path::new(world).file_name().is_some_and(|n| n == world) && saves.join(world).join("level.dat").is_file() {
        return Ok(());
    }
    let mut all: Vec<String> = std::fs::read_dir(&saves)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("level.dat").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    all.sort();
    let known = if all.is_empty() { "it has none yet".into() } else { format!("it has: {}", all.join(", ")) };
    Err(Error::NotFound(format!("world '{world}' in this profile ({known}); give the name of its folder in saves/")))
}

/// Largest and first heap size: from Java arguments, which are the more special setting, else from
/// `jvm.memory`, else what fits the pack and this computer.
fn heap(eff: &EffectiveProfile, game_dir: &Path, jvm: &mut Vec<String>, warnings: &mut Vec<String>) -> Result<(u64, Option<u64>)> {
    let setting = |name: &str, v: &Option<String>| v.as_deref().map(|v| memory::setting(name, v)).transpose();
    let max = args::take_size(jvm, "-Xmx").or(setting("jvm.memory", &eff.jvm.memory)?);
    let mut min = args::take_size(jvm, "-Xms").or(setting("jvm.min_memory", &eff.jvm.min_memory)?);
    let mut heap = max.unwrap_or_else(|| {
        let (mb, mods) = memory::default_for(&eff.minecraft, game_dir);
        tracing::info!("giving the game {mb} MB, by its {mods} mods and this computer's memory (set jvm.memory to change it)");
        mb.max(min.unwrap_or(0))
    });
    if let Some(most) = process::total_memory_mb().map(memory::most_for).filter(|m| heap > *m) {
        warnings.push(format!("the pack asks for {} of memory, more than this computer can spare; the game gets {}", memory::shown(heap), memory::shown(most)));
        heap = most;
    }
    if let Some(m) = min.filter(|m| *m > heap) {
        warnings.push(format!("jvm.min_memory ({}) is more than the game can get at most; it gets {} from the start", memory::shown(m), memory::shown(heap)));
        min = Some(heap);
    }
    Ok((heap, min))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_sizes() {
        let d = tempfile::tempdir().unwrap();
        let eff = |memory: Option<&str>, min: Option<&str>| {
            let text = format!(
                "[pack]\nname = \"x\"\nminecraft = \"1.12.2\"\n[jvm]\n{}{}",
                memory.map(|m| format!("memory = \"{m}\"\n")).unwrap_or_default(),
                min.map(|m| format!("min_memory = \"{m}\"\n")).unwrap_or_default()
            );
            std::fs::write(d.path().join("pack.toml"), text).unwrap();
            Pack::load(d.path()).unwrap().effective("default").unwrap()
        };
        let of = |e: &EffectiveProfile, jvm: &[&str]| {
            let (mut jvm, mut warnings) = (jvm.iter().map(|s| s.to_string()).collect(), vec![]);
            heap(e, d.path(), &mut jvm, &mut warnings).map(|(a, b)| (a, b, jvm, warnings.len()))
        };
        assert_eq!(of(&eff(Some("1G"), None), &["-Dx=y"]).unwrap(), (1024, None, vec!["-Dx=y".to_string()], 0));
        assert_eq!(of(&eff(Some("1G"), Some("2G")), &[]).unwrap(), (1024, Some(1024), vec![], 1));
        // The argument wins, and is not given twice.
        assert_eq!(of(&eff(Some("3G"), None), &["-Xmx1536m", "-Xms512m"]).unwrap(), (1536, Some(512), vec![], 0));
        // No computer has that much.
        let (mb, _, _, warnings) = of(&eff(Some("900000G"), None), &[]).unwrap();
        assert!(warnings == 1 && mb < process::total_memory_mb().unwrap());
        assert!(of(&eff(Some("a lot"), None), &[]).unwrap_err().to_string().contains("jvm.memory"));
        // Without a setting: what fits.
        assert!(of(&eff(None, None), &[]).unwrap().0 >= 1024);
    }

    #[test]
    fn worlds_must_exist() {
        let d = tempfile::tempdir().unwrap();
        assert!(world_exists(d.path(), "a").unwrap_err().to_string().contains("has none yet"));
        util::write_atomic(&d.path().join("saves/New World/level.dat"), b"").unwrap();
        assert!(world_exists(d.path(), "New World").is_ok());
        let e = world_exists(d.path(), "../saves/New World").unwrap_err();
        assert!(e.code() == "not_found" && e.to_string().contains("it has: New World"));
    }

    #[tokio::test]
    async fn sessions_of_other_processes() {
        let d = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(d.path()).unwrap();
        let (me, pack) = (std::process::id(), d.path().join("pack"));
        let mut r = SessionRecord {
            id: "s-other".into(),
            pack_dir: pack.display().to_string(),
            profile: "default".into(),
            minecraft: "1.12.2".into(),
            instance_dir: pack.join("run/default").display().to_string(),
            pid: Some(me),
            pid_started: process::start_time(me),
            started_ms: 1,
            agent: None,
            options: LaunchOptions::default(),
            log_path: crate::registry::session_log_path(&l.ctx.paths, "s-other").display().to_string(),
            owner_pid: me,
            owner_started: process::start_time(me),
            ready_after_ms: None,
            problem: None,
            log_lines: None,
            exit: None,
        };
        crate::registry::write_session(&l.ctx.paths, &r).unwrap();
        util::write_atomic(Path::new(&r.log_path), b"one\njava.lang.OutOfMemoryError: Java heap space\n").unwrap();
        assert_eq!(l.running_session(&pack, "default").unwrap().id, "s-other");
        assert!(l.find_session(&pack, "default").is_none());
        assert_eq!(l.pick_session(None, Some(&pack), None).unwrap(), "s-other");
        assert!(l.pick_session(None, Some(&pack), Some("test")).unwrap_err().to_string().contains("(test)"));
        // A second game in the same folder would damage its worlds.
        edit_pack(&pack);
        let e = l.launch(&pack, LaunchOptions::default()).await.unwrap_err();
        assert!(e.to_string().contains("already running as session s-other"), "{e}");
        let logs = l.logs("s-other", Some(1), None, None).unwrap();
        assert!(logs.running && logs.next_seq == 2 && logs.lines.len() == 1);
        assert!(l.diagnose(&pack, "default", None).unwrap().problems.iter().any(|p| p.kind == "out_of_memory"));
        assert!(l.diagnose(&pack, "default", Some("s-other")).is_ok());
        r.exit = Some(ExitInfo { code: Some(0), ..Default::default() });
        crate::registry::write_session(&l.ctx.paths, &r).unwrap();
        assert!(l.running_session(&pack, "default").is_none());
        assert!(l.stop("s-other", None).await.unwrap().exit.is_some());
    }

    /// A game of another process: the program `script` runs until it is stopped.
    #[cfg(unix)]
    fn game_of_another(l: &Launcher, id: &str, script: &str) -> std::process::Child {
        let child = std::process::Command::new("sh").args(["-c", script]).spawn().unwrap();
        let (me, pid) = (std::process::id(), child.id());
        let r = SessionRecord {
            id: id.into(),
            pack_dir: "/nowhere".into(),
            profile: "default".into(),
            minecraft: "1.12.2".into(),
            instance_dir: "/nowhere/run/default".into(),
            pid: Some(pid),
            pid_started: process::start_time(pid),
            started_ms: util::now_millis(),
            agent: None,
            options: LaunchOptions::default(),
            log_path: crate::registry::session_log_path(&l.ctx.paths, id).display().to_string(),
            owner_pid: me,
            owner_started: process::start_time(me),
            ready_after_ms: None,
            problem: None,
            log_lines: None,
            exit: None,
        };
        crate::registry::write_session(&l.ctx.paths, &r).unwrap();
        child
    }

    /// Saving a big world takes longer than any fixed time; a game that hangs is not waited for.
    #[cfg(unix)]
    #[tokio::test]
    async fn games_that_work_get_more_time_to_close() {
        let d = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(d.path()).unwrap();
        let mut busy = game_of_another(&l, "s-busy", "trap '' TERM; while :; do :; done");
        let mut idle = game_of_another(&l, "s-idle", "trap '' TERM; while :; do sleep 30; done");
        let patience = Patience { least: Duration::from_millis(50), step: Duration::from_millis(300), most: Duration::from_millis(1500) };
        let (a, b) = (l.session_ref("s-busy").unwrap(), l.session_ref("s-idle").unwrap());
        let started = Instant::now();
        let timed = |s: SessionRef| {
            let patience = &patience;
            async move { (s.closes(patience).await, started.elapsed()) }
        };
        let ((a_closed, a_took), (b_closed, b_took)) = tokio::join!(timed(a), timed(b));
        assert!(!a_closed && a_took >= patience.most, "{a_took:?}");
        assert!(!b_closed && b_took < patience.most, "{b_took:?}");
        // At once means at once, and the process that watches over the game learns that it was no crash.
        let started = Instant::now();
        let stop = |id: &'static str| l.stop(id, Some(Duration::ZERO));
        let _ = tokio::join!(stop("s-busy"), stop("s-idle"));
        assert!(!busy.wait().unwrap().success() && !idle.wait().unwrap().success());
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(crate::registry::take_stop_request(&l.ctx.paths, "s-busy"));
        assert!(!crate::registry::take_stop_request(&l.ctx.paths, "s-busy"), "once");
    }

    #[tokio::test]
    async fn launches_can_be_cancelled() {
        let d = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(d.path()).unwrap();
        let pack = d.path().join("pack");
        edit_pack(&pack);
        assert!(!l.cancel_launch(Some(&pack), None));
        // It waits for other work on the pack, as it would for a download.
        let other = l.lock_pack(&Launcher::norm(&pack)).await.unwrap();
        let (l2, p2) = (l.clone(), pack.clone());
        let launch = tokio::spawn(async move { l2.launch(&p2, LaunchOptions::default()).await });
        while l.launches_in_progress().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(l.launches_in_progress(), [(Launcher::norm(&pack), "default".to_string())]);
        assert!(l.cancel_launch(Some(&pack), Some("default")));
        let e = launch.await.unwrap().unwrap_err();
        assert_eq!((e.code(), e.to_string().as_str()), ("cancelled", "the launch was cancelled"));
        assert!(!l.cancel_launch(None, None), "gone from the list");
        assert!(l.launches_in_progress().is_empty());
        drop(other);
        assert!(l.lock_pack(&Launcher::norm(&pack)).await.is_ok(), "nothing stays locked");
    }

    fn edit_pack(dir: &Path) {
        util::write_atomic(&dir.join("pack.toml"), b"[pack]\nname = \"x\"\nminecraft = \"1.12.2\"\n").unwrap();
    }
}
