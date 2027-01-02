//! Automated client testing: readiness detection, smoke tests, world control, screenshots.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::diagnose::Diagnosis;
use crate::error::{Error, Result};
use crate::launch::control::SessionRef;
use crate::launch::{memory, LaunchOptions};
use crate::{util, LaunchResult, Launcher};

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadyOutcome {
    /// Title screen reached (or in world when a world was requested).
    Ready,
    /// The game runs, but shows an error instead.
    Failed,
    /// The process exited before becoming ready.
    Exited,
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Want {
    Menu,
    World,
    /// Whichever comes first.
    Any,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadyResult {
    pub outcome: ReadyOutcome,
    pub elapsed_ms: u64,
    /// Last agent status (if the agent is available).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<serde_json::Value>,
    /// How this was noticed: `agent`, `log`, `exit` or `timeout`.
    pub detected_by: String,
    /// What the game shows instead of its menu or the world.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorldOptions {
    /// World folder name (default `mcpack-test`).
    #[serde(default)]
    pub name: Option<String>,
    /// Create it if missing (default true).
    #[serde(default)]
    pub create: Option<bool>,
    #[serde(default)]
    pub flat: bool,
    #[serde(default)]
    pub seed: Option<i64>,
    /// survival | creative | adventure | spectator (default creative)
    #[serde(default)]
    pub game_mode: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SmokeOptions {
    #[serde(default)]
    pub profile: Option<String>,
    /// Overall timeout in seconds (default: 300, and 3 more for every mod).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Leave the game running after the test (default false).
    #[serde(default)]
    pub keep_running: bool,
    /// Also enter a world after reaching the title screen.
    #[serde(default, deserialize_with = "world_or_name")]
    pub world: Option<WorldOptions>,
    /// Stay in the world this many seconds, to see whether the game gets through them.
    #[serde(default)]
    pub play_secs: u64,
    /// Commands to run in the world (requires `world`), outputs are returned.
    #[serde(default, deserialize_with = "one_or_many")]
    pub commands: Vec<String>,
    /// Take a screenshot at the end.
    #[serde(default)]
    pub screenshot: bool,
    #[serde(default)]
    pub username: Option<String>,
    /// Start even when files are missing that only a person can download.
    #[serde(default)]
    pub allow_missing: bool,
}

fn world_or_name<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<WorldOptions>, D::Error> {
    match Value::deserialize(d)? {
        Value::Null | Value::Bool(false) => Ok(None),
        Value::Bool(true) => Ok(Some(WorldOptions::default())),
        Value::String(name) => Ok(Some(WorldOptions { name: Some(name), ..Default::default() })),
        v => serde_json::from_value(v).map(Some).map_err(serde::de::Error::custom),
    }
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<String>, D::Error> {
    match Value::deserialize(d)? {
        Value::Null => Ok(vec![]),
        Value::String(one) => Ok(vec![one]),
        v => serde_json::from_value(v).map_err(serde::de::Error::custom),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandOutput {
    pub command: String,
    pub output: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SmokeResult {
    /// passed | crashed | timeout | launch_failed | load_failed | world_failed
    pub outcome: String,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_to_menu_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_to_world_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<Diagnosis>,
    pub log_tail: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub still_running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A mod's own menu counts as the menu once it has been there for this long.
const OWN_MENU: Duration = Duration::from_secs(5);
/// A screen that stays this long instead of the world wanted does not go away by itself.
const STUCK: Duration = Duration::from_secs(60);
/// How long an agent may stay silent before the log is believed instead.
const SILENT_AGENT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(750);

/// What the agent's status tells about the state waited for.
#[derive(Debug, PartialEq)]
enum Seen {
    There,
    Loading,
    /// Another screen of the game or a mod.
    Screen(String),
    Error(String),
}

fn look(st: &Value, want: Want) -> Seen {
    let is = |k: &str| st[k].as_bool() == Some(true);
    let (menu, world) = (is("title_screen"), is("in_world"));
    if is("loading") {
        return Seen::Loading;
    }
    if (menu && want != Want::World) || (world && want != Want::Menu) {
        return Seen::There;
    }
    if let (Want::World, Some(why)) = (want, st["join_error"].as_str()) {
        return Seen::Error(why.to_string());
    }
    let class = st["screen"].as_str().unwrap_or_default();
    let name = class.rsplit(['.', '$']).next().unwrap_or_default();
    // Mod loaders and the game itself show these when something does not work: LoadingErrorScreen,
    // GuiModsMissing, GuiDupesFound, GuiWrongMinecraft, DatapackLoadFailureScreen, DisconnectedScreen …
    const ERRORS: &[&str] = &["Error", "Missing", "Failure", "DupesFound", "WrongMinecraft", "SortingProblem", "Disconnected", "OutOfMemory", "RecoverWorldData"];
    match ERRORS.iter().any(|e| name.contains(e)) {
        true => Seen::Error(match st["screen_title"].as_str().filter(|t| !t.is_empty()) {
            Some(title) => format!("the game shows an error: {title} ({name})"),
            None => format!("the game shows an error ({name})"),
        }),
        false if class.is_empty() || world => Seen::Loading,
        false => Seen::Screen(class.to_string()),
    }
}

/// Finds out from the log when the game is there, for games without an agent.
#[derive(Default)]
struct LogSigns {
    old_forge: bool,
    there: Option<Instant>,
}

impl LogSigns {
    fn read(&mut self, line: &str) {
        // Forge before 1.13 starts the sound in the middle of loading the mods.
        self.old_forge |= line.contains("Forge Mod Loader has identified");
        let sign = match self.old_forge {
            true => line.contains("Forge Mod Loader has successfully loaded"),
            // The last step before the title screen; the second one is from before 1.7.
            false => line.contains("Sound engine started") || line.contains("OpenAL initialized."),
        };
        if sign {
            self.there = Some(Instant::now());
        } else if self.old_forge && line.contains("Forge Mod Loader has identified") {
            self.there = None;
        }
    }
}

impl Launcher {
    /// How long a pack may take to start: big ones need many minutes.
    fn patience(&self, instance: &Path) -> Duration {
        Duration::from_secs(300 + 3 * memory::count_mods(instance) as u64)
    }

    /// Wait until the client reaches the title screen (or a world when `want_world`).
    pub async fn wait_ready(&self, id: &str, timeout: Option<Duration>, want_world: bool) -> Result<ReadyResult> {
        let s = self.session_ref(id)?;
        let timeout = timeout.unwrap_or_else(|| self.patience(&s.instance_dir()));
        Ok(self.wait_for(&s, timeout, if want_world { Want::World } else { Want::Menu }).await)
    }

    pub(crate) async fn wait_for(&self, s: &SessionRef, timeout: Duration, want: Want) -> ReadyResult {
        let start = Instant::now();
        let mut status: Option<Value> = None;
        let mut last_answer: Option<Instant> = None;
        let mut screen: Option<(String, Instant)> = None;
        let (mut signs, mut lines_seen) = (LogSigns::default(), 0);
        let (outcome, by, detail) = loop {
            if !s.running() {
                break (ReadyOutcome::Exited, "exit", None);
            }
            if let Some(a) = s.agent() {
                if let Ok(st) = a.call("status", json!({}), Duration::from_secs(3)).await {
                    let seen = look(&st, want);
                    if st["starting"].as_bool() != Some(true) {
                        last_answer = Some(Instant::now());
                    }
                    let title = st["screen_title"].as_str().filter(|t| !t.is_empty()).map(str::to_string);
                    status = Some(st);
                    match seen {
                        Seen::There => break (ReadyOutcome::Ready, "agent", None),
                        Seen::Error(why) => break (ReadyOutcome::Failed, "agent", Some(why)),
                        Seen::Loading => screen = None,
                        Seen::Screen(name) => {
                            let since = screen.take().filter(|(n, _)| *n == name).map_or_else(Instant::now, |(_, t)| t);
                            if want != Want::World && since.elapsed() >= OWN_MENU {
                                break (ReadyOutcome::Ready, "agent", Some(format!("the menu is {name}")));
                            }
                            if want == Want::World && since.elapsed() >= STUCK {
                                break (ReadyOutcome::Failed, "agent", Some(format!("the game shows \"{}\" instead", title.unwrap_or(name))));
                            }
                            screen = Some((name, since));
                        }
                    }
                }
            }
            if want != Want::World {
                self.new_log_lines(s, &mut lines_seen).iter().for_each(|l| signs.read(&l.text));
                let patience = if s.agent().is_some() { SILENT_AGENT } else { Duration::from_secs(3) };
                let silent = last_answer.is_none_or(|t| t.elapsed() >= SILENT_AGENT);
                if silent && signs.there.is_some_and(|t| t.elapsed() >= patience) {
                    break (ReadyOutcome::Ready, "log", None);
                }
            }
            if start.elapsed() >= timeout {
                break (ReadyOutcome::Timeout, "timeout", screen.map(|(name, _)| format!("the game shows {name}")));
            }
            tokio::time::sleep(POLL).await;
        };
        if let (ReadyOutcome::Ready, SessionRef::Local(s)) = (outcome, s) {
            s.mark_ready();
        }
        ReadyResult { outcome, elapsed_ms: start.elapsed().as_millis() as u64, status, detected_by: by.into(), detail }
    }

    /// Launch, wait for the title screen (and optionally a world), run commands, report.
    pub async fn smoke_test(&self, dir: &Path, opts: SmokeOptions) -> Result<SmokeResult> {
        let started = Instant::now();
        let profile = opts.profile.clone().unwrap_or_else(|| crate::pack::DEFAULT_PROFILE.to_string());
        let launch_opts = LaunchOptions {
            profile: Some(profile.clone()),
            agent: Some(true),
            username: opts.username.clone(),
            allow_missing: opts.allow_missing,
            ..Default::default()
        };
        let LaunchResult { session, sync, .. } = match self.launch(dir, launch_opts).await {
            Ok(l) => l,
            Err(e) => return Ok(SmokeResult { outcome: "launch_failed".into(), error: Some(e.to_string()), ..Default::default() }),
        };
        let mut result = SmokeResult { session: Some(session.id.clone()), warnings: sync.warnings, ..Default::default() };
        let s = self.session(&session.id)?;
        let timeout = opts.timeout_secs.map_or_else(|| self.patience(&s.instance_dir), Duration::from_secs);

        // Counted from the launch: downloads do not take away from it.
        let launched = Instant::now();
        let ready = self.wait_for(&SessionRef::Local(s.clone()), timeout, Want::Menu).await;
        result.status = ready.status;
        result.error = ready.detail.filter(|_| ready.outcome != ReadyOutcome::Ready);
        result.outcome = match ready.outcome {
            ReadyOutcome::Ready => "passed",
            ReadyOutcome::Failed => "load_failed",
            ReadyOutcome::Exited => "crashed",
            ReadyOutcome::Timeout => "timeout",
        }
        .into();
        if ready.outcome == ReadyOutcome::Ready {
            result.time_to_menu_ms = Some(ready.elapsed_ms);
            if let Some(w) = &opts.world {
                let remaining = timeout.saturating_sub(launched.elapsed()).max(Duration::from_secs(180));
                match self.world_enter(&s.id, w.clone(), remaining).await {
                    Ok(st) => {
                        result.time_to_world_ms = Some(started.elapsed().as_millis() as u64);
                        result.status = Some(st);
                        for c in &opts.commands {
                            let r = self.game_command(&s.id, c).await;
                            let lines = |v: &Value| v["output"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();
                            result.commands.push(CommandOutput {
                                command: c.clone(),
                                output: r.as_ref().map(lines).unwrap_or_default(),
                                error: r.err().map(|e| e.to_string()),
                            });
                        }
                        if opts.play_secs > 0 {
                            s.wait_exit(Duration::from_secs(opts.play_secs.min(3600))).await;
                        }
                    }
                    Err(e) => {
                        result.outcome = "world_failed".into();
                        result.error = Some(e.to_string());
                    }
                }
            } else if !opts.commands.is_empty() {
                result.warnings.push("commands need a world; none of them was run (give `world` as well)".into());
            }
            if opts.screenshot && s.running() {
                match self.screenshot(&s.id).await {
                    Ok(p) => result.screenshot = Some(p),
                    Err(e) => result.warnings.push(format!("screenshot failed: {e}")),
                }
            }
            if !s.running() {
                // Also when everything asked for had worked until then.
                result.outcome = "crashed".into();
            }
        }
        result.passed = result.outcome == "passed";
        if !result.passed {
            result.diagnosis = self.diagnose_since(dir, &profile, Some(&s.id), None, true).ok();
        }
        result.log_tail = s.logs(None, Some(40), None).into_iter().map(|l| l.text).collect();
        if !opts.keep_running && s.running() {
            self.stop(&s.id, None).await?;
            if let Some(exit) = s.exit().filter(|e| e.crashed && result.passed) {
                result.warnings.push(format!("the game crashed while it was closed{}", exit.crash_report.map(|r| format!(": {r}")).unwrap_or_default()));
            }
        }
        result.still_running = s.running();
        Ok(result)
    }

    /// Create (or join, if it exists) a singleplayer world and wait until in-game.
    pub async fn world_enter(&self, id: &str, w: WorldOptions, timeout: Duration) -> Result<Value> {
        let s = self.session_ref(id)?;
        let instance = s.instance_dir();
        let name = w.name.clone().unwrap_or_else(|| "mcpack-test".into());
        let exists = |folder: &str| instance.join("saves").join(folder).join("level.dat").is_file();
        // The name of a world that is there, whoever made it; else one that is safe as a folder name.
        let as_given = Path::new(&name).file_name().is_some_and(|n| n == name.as_str()) && exists(&name);
        let level_id = if as_given { name.clone() } else { util::safe_component(&name) };
        // The world the game is in would look like the one it is to enter.
        if let Ok(st) = self.agent_call(id, "status", json!({}), Duration::from_secs(5)).await {
            if st["in_world"].as_bool() == Some(true) {
                if st["level_id"].as_str() == Some(&level_id) {
                    return Ok(st);
                }
                self.world_leave(id, timeout).await?;
            }
        }
        let fresh = !exists(&level_id);
        if fresh {
            if !w.create.unwrap_or(true) {
                return Err(Error::NotFound(format!("world '{level_id}' does not exist")));
            }
            // Created on disk (version-independent), then joined like any existing world.
            crate::world::create(
                &instance,
                &crate::world::NewWorld {
                    level_id: level_id.clone(),
                    name,
                    seed: w.seed,
                    game_mode: w.game_mode.clone().unwrap_or_else(|| "creative".into()),
                    flat: w.flat,
                    cheats: true,
                },
            )?;
        }
        self.agent_call(id, "join_world", json!({"level_id": level_id, "fresh": fresh}), Duration::from_secs(10)).await?;
        let r = self.wait_for(&s, timeout, Want::World).await;
        let detail = r.detail.map(|d| format!(": {d}")).unwrap_or_default();
        match r.outcome {
            ReadyOutcome::Ready => Ok(r.status.unwrap_or_default()),
            ReadyOutcome::Exited => Err(Error::Launch("game exited while entering the world".into())),
            ReadyOutcome::Failed => Err(Error::Launch(format!("cannot enter the world{detail}"))),
            ReadyOutcome::Timeout => Err(Error::Launch(format!("timed out entering the world{detail}"))),
        }
    }

    /// Leave the current world and wait for the title screen.
    pub async fn world_leave(&self, id: &str, timeout: Duration) -> Result<Value> {
        self.agent_call(id, "leave_world", json!({}), Duration::from_secs(10)).await?;
        let r = self.wait_for(&self.session_ref(id)?, timeout, Want::Menu).await;
        match r.outcome {
            ReadyOutcome::Ready => Ok(r.status.unwrap_or_default()),
            _ => Err(Error::Agent(format!("did not return to the title screen{}", r.detail.map(|d| format!(": {d}")).unwrap_or_default()))),
        }
    }

    /// Take a screenshot; returns the PNG path.
    pub async fn screenshot(&self, id: &str) -> Result<String> {
        let v = self.agent_call(id, "screenshot", json!({}), Duration::from_secs(30)).await?;
        v["path"].as_str().map(str::to_string).ok_or_else(|| Error::Agent("screenshot returned no path".into()))
    }

    /// Run a server command in the current singleplayer world and return its output lines.
    pub async fn game_command(&self, id: &str, command: &str) -> Result<Value> {
        self.agent_call(id, "command", json!({"command": command}), Duration::from_secs(60)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_worlds_and_errors() {
        let st = |screen: &str, title: bool, world: bool, loading: bool| json!({"screen": screen, "title_screen": title, "in_world": world, "loading": loading});
        let menu = st("net.minecraft.client.gui.GuiMainMenu", true, false, false);
        assert_eq!((look(&menu, Want::Menu), look(&menu, Want::Any)), (Seen::There, Seen::There));
        assert_eq!(look(&menu, Want::World), Seen::Screen("net.minecraft.client.gui.GuiMainMenu".into()));
        assert_eq!(look(&st("net.minecraft.client.gui.screens.TitleScreen", true, false, true), Want::Menu), Seen::Loading);
        let world = json!({"screen": null, "in_world": true, "loading": false});
        assert_eq!((look(&world, Want::World), look(&world, Want::Any), look(&world, Want::Menu)), (Seen::There, Seen::There, Seen::Loading));
        // The menu of a mod, and error screens of mod loaders and the game.
        assert!(matches!(look(&st("lumien.custommainmenu.gui.GuiCustom", false, false, false), Want::Menu), Seen::Screen(_)));
        for e in [
            "net.minecraftforge.fml.client.GuiModsMissing",
            "net.minecraftforge.fml.client.GuiWrongMinecraft",
            "net.neoforged.neoforge.client.gui.LoadingErrorScreen",
            "net.minecraft.client.gui.screens.DatapackLoadFailureScreen",
        ] {
            assert!(matches!(look(&st(e, false, false, false), Want::Any), Seen::Error(_)), "{e}");
        }
        assert_eq!(look(&json!({"screen": "a.B", "join_error": "no such world"}), Want::World), Seen::Error("no such world".into()));
        assert_eq!(look(&json!({"starting": true, "loading": true}), Want::Any), Seen::Loading);
    }

    #[test]
    fn signs_in_the_log() {
        let there = |lines: &[&str]| {
            let mut s = LogSigns::default();
            lines.iter().for_each(|l| s.read(l));
            s.there.is_some()
        };
        assert!(there(&["Sound engine started"]) && there(&["OpenAL initialized."]) && !there(&["Setting user: Player"]));
        let old = ["Forge Mod Loader has identified 75 mods to load", "Sound engine started"];
        assert!(!there(&old));
        assert!(there(&[old[0], old[1], "Forge Mod Loader has successfully loaded 75 mods"]));
    }
}
