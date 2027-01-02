//! The tool surface: every launcher action as `call(tool, json_args) -> json`.
//!
//! One dispatcher serves every front end — the desktop UI (in-process), the `mcpack call` CLI,
//! and the optional MCP server for AI agents — so they all drive exactly the same operations.
//! Every call is recorded in the activity journal (`<home>/activity.jsonl`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::doctor::DoctorOptions;
use crate::guide;
use crate::error::{Error, Result};
use crate::events::Event;
use crate::launch::LaunchOptions;
use crate::pack::schema::{Channel, ModKind, ModSpec, Source};
use crate::pack::{Pack, DEFAULT_PROFILE};
use crate::registry::{self, ActivityEntry};
use crate::resolve::UpdatePolicy;
use crate::source::SearchFilters;
use crate::testing::{SmokeOptions, WorldOptions};
use crate::{bisect, history, util, Launcher, LoaderKind};

/// Who is calling (recorded in the activity journal).
#[derive(Debug, Clone)]
pub struct CallContext {
    /// `mcp` | `cli` | `app`
    pub origin: String,
    /// MCP client name (from `initialize`), if any.
    pub client: Option<String>,
}

impl CallContext {
    pub fn new(origin: &str) -> Self {
        Self { origin: origin.into(), client: None }
    }
}

/// Do two paths mean the same folder, however they are written?
fn same(a: &str, b: &str) -> bool {
    util::same_path(Path::new(a), Path::new(b))
}

/// How long a world may take to open.
const WORLD_PATIENCE: Duration = Duration::from_secs(300);

/// Read-only tools that UIs poll; not journaled when called by the app.
const QUIET: &[&str] = &[
    "app_info", "config_get", "pack_list", "pack_show", "pack_get", "profile_show", "sessions", "session_status", "logs",
    "activity", "watch_events", "watches", "minecraft_versions", "loader_versions", "agent_status", "help", "overview",
    "mod_graph", "mod_usage", "runtime_report", "search_mods", "mod_versions", "check_updates", "worlds", "world_check",
    "history_list", "history_diff", "bisect_status", "benchmark_results", "servers",
];

// ---------------------------------------------------------------- definitions

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": props, "required": required},
    })
}

fn p_pack() -> Value {
    json!({"type": "string", "description": "Pack directory (or path to pack.toml)"})
}
fn p_profile() -> Value {
    json!({"type": "string", "description": "Profile name (default: \"default\")"})
}
fn p_session() -> Value {
    json!({"type": "string", "description": "Session id. Optional: defaults to the running session of `pack`/`profile`, or the newest running session"})
}

/// What `tools/list` advertises: every tool except old aliases, with a one-sentence
/// description each (the full text is one `help tool=<name>` call away). Keeps the list an
/// agent loads up front small.
pub fn definitions() -> Vec<Value> {
    all_definitions()
        .into_iter()
        .filter(|d| !guide::ALIASES.iter().any(|(alias, _)| d["name"] == *alias))
        .map(|mut d| {
            let short = guide::summary(d["description"].as_str().unwrap_or_default());
            d["description"] = json!(short);
            // The pack/profile/session conventions are stated once in the server instructions
            // instead of in every schema (they were most of the list's size).
            if let Some(props) = d["inputSchema"]["properties"].as_object_mut() {
                for k in ["pack", "profile", "session"] {
                    if let Some(p) = props.get_mut(k).and_then(|p| p.as_object_mut()) {
                        p.remove("description");
                    }
                }
            }
            if d["inputSchema"]["required"].as_array().is_some_and(|r| r.is_empty()) {
                d["inputSchema"].as_object_mut().map(|s| s.remove("required"));
            }
            d
        })
        .collect()
}

/// Full JSON descriptions of every tool, aliases included (name, description, inputSchema).
pub fn all_definitions() -> Vec<Value> {
    let sess = || json!({"session": p_session(), "pack": p_pack(), "profile": p_profile()});
    let with_sess = |extra: Value| {
        let mut base = sess();
        if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                b.insert(k.clone(), v.clone());
            }
        }
        base
    };
    let spec_props = json!({
        "pack": p_pack(),
        "id": {"type": "string", "description": "Modrinth slug/id or CurseForge slug/numeric id (alias: slug)"},
        "source": {"type": "string", "enum": ["modrinth", "curseforge", "url", "file"], "description": "default modrinth"},
        "version": {"type": "string", "description": "\"latest\" (default) or exact version number / version id / CurseForge file id"},
        "kind": {"type": "string", "enum": ["mod", "resourcepack", "shaderpack", "datapack"], "description": "inferred when omitted"},
        "channel": {"type": "string", "enum": ["release", "beta", "alpha"]},
        "url": {"type": "string", "description": "for source=url"},
        "path": {"type": "string", "description": "for source=file (relative to the pack or absolute) — great for mods you are developing"},
        "filename": {"type": "string", "description": "file name to install it under (url and file)"},
        "folder": {"type": "string", "description": "folder inside the instance, when it is not the usual one for its kind (e.g. mods/1.12.2)"},
        "sha1": {"type": "string", "description": "for source=url: refuse the download when it is another file"},
        "optional_deps": {"type": "boolean", "description": "also install optional dependencies"},
        "profile": {"type": "string", "description": "add to this profile only (default: base pack)"},
        "resolve": {"type": "boolean", "description": "resolve immediately (default true); the edit is rolled back if resolution fails"},
        "check": {"type": "boolean", "description": "after resolving, scan jars and auto-add dependencies they declare but the source did not (default true)"},
    });
    vec![
        tool(
            "overview",
            "Start here: packs, running games (with in-game state), hot-reload watches and pending restarts, recent errors, and suggested next calls — in one call.",
            json!({}),
            &[],
        ),
        tool(
            "help",
            "Map of all tools by group. help tool=<name> gives a tool's full description and arguments; help topic=<name> gives a guide (workflows, pack-settings, hot-reload, testing, errors, results).",
            json!({"tool": {"type": "string"}, "topic": {"type": "string", "enum": crate::guide::topic_names()}}),
            &[],
        ),
        tool("app_info", "Launcher version, home directory, agent-supported Minecraft versions.", json!({}), &[]),
        tool("config_get", "Global launcher config (CurseForge key masked).", json!({}), &[]),
        tool(
            "config_set",
            "Set global config: key+value, or `config` object with any of curseforge_api_key, username, java_path, download_concurrency, history_limit (automatic snapshots kept per pack, 0 = none), share_settings (true: keys, sound and language changed in one pack are changed in all).",
            json!({"key": {"type": "string"}, "value": {"type": "string"}, "config": {"type": "object"}}),
            &[],
        ),
        tool("minecraft_versions", "List Minecraft versions.", json!({"snapshots": {"type": "boolean"}}), &[]),
        tool(
            "loader_versions",
            "List loader versions for a Minecraft version.",
            json!({"loader": {"type": "string", "enum": ["fabric", "quilt", "forge", "neoforge"]}, "minecraft": {"type": "string"}}),
            &["loader", "minecraft"],
        ),
        tool("pack_list", "Known packs with status (lock synced/stale, watch, running).", json!({}), &[]),
        tool(
            "pack_init",
            "Create a new pack (pack.toml with a `test` profile). Without `dir`, creates <home>/packs/<name>.",
            json!({
                "dir": {"type": "string"}, "name": {"type": "string"}, "minecraft": {"type": "string", "description": "e.g. 1.21.1"},
                "loader": {"type": "string", "enum": ["fabric", "quilt", "forge", "neoforge", "vanilla"], "description": "default fabric"},
                "loader_version": {"type": "string"},
            }),
            &["minecraft"],
        ),
        tool("pack_forget", "Remove a pack from the known-packs list (files are kept).", json!({"pack": p_pack()}), &["pack"]),
        tool(
            "pack_delete",
            "Delete a pack: stops its watches and removes it from the known-packs list. files=true also deletes the pack folder (worlds, configs, everything) — only for packs inside <home>/packs. Refused while the game is running for the pack.",
            json!({"pack": p_pack(), "files": {"type": "boolean", "description": "also delete the pack folder (default false)"}}),
            &["pack"],
        ),
        tool(
            "open_folder",
            "Open a pack's instance folder (game dir: mods, config, saves, logs) or the pack folder in the system file manager. Returns the path.",
            json!({"pack": p_pack(), "profile": p_profile(), "what": {"type": "string", "enum": ["instance", "pack", "manual", "server"], "description": "default instance; manual: where files go that were downloaded by hand; server: what server_export wrote"}}),
            &["pack"],
        ),
        tool("pack_show", "Pack summary: settings, profiles, resolved content (with dependency flags), lock state, running sessions.", json!({"pack": p_pack()}), &["pack"]),
        tool("pack_get", "Read a pack.toml value by path (e.g. jvm.memory, profiles.test, mods[0]).", json!({"pack": p_pack(), "path": {"type": "string"}}), &["pack"]),
        tool(
            "pack_set",
            "Set a pack.toml value by path, preserving comments. Paths: pack.minecraft, jvm.memory, jvm.args, options.renderDistance, config.\"config/x.json\".key, profiles.<p>.jvm.memory, profiles.<p>.disable, dev.config_reload (restart|resources|none), dev.restart (ask|auto), dev.hotswap (bool) ... Invalid results are rejected.",
            json!({"pack": p_pack(), "path": {"type": "string"}, "value": {"description": "any JSON value"}}),
            &["pack", "path", "value"],
        ),
        tool("pack_unset", "Remove a pack.toml value by path.", json!({"pack": p_pack(), "path": {"type": "string"}}), &["pack", "path"]),
        tool("profile_show", "Effective (merged) settings and mod list of a profile.", json!({"pack": p_pack(), "profile": p_profile()}), &["pack"]),
        tool(
            "pack_add",
            "Add a mod / resource pack / shader pack / datapack. Required dependencies are resolved automatically (transitively); jar-declared dependencies missing from the source are added too.",
            spec_props,
            &["pack"],
        ),
        tool(
            "pack_remove",
            "Remove content by id/slug/filename. Dependencies no longer needed are dropped from the lock. Without `profile` it is taken out of the base pack or, if it is not there, out of the profiles that list it.",
            json!({"pack": p_pack(), "id": {"type": "string"}, "profile": p_profile(), "resolve": {"type": "boolean"}}),
            &["pack", "id"],
        ),
        tool(
            "resolve",
            "Resolve pack.toml into pack.lock (pins versions, walks dependencies, reports incompatibilities).",
            json!({"pack": p_pack(), "update": {"description": "true = update everything to latest compatible; or a list of ids to update"}}),
            &["pack"],
        ),
        tool("update", "Update content to the newest compatible versions (unpins explicit versions of the named entries).", json!({"pack": p_pack(), "ids": {"type": "array", "items": {"type": "string"}, "description": "omit for all"}}), &["pack"]),
        tool("check_updates", "Show which entries have newer compatible versions without changing anything.", json!({"pack": p_pack()}), &["pack"]),
        tool(
            "sync",
            "Make the instance (<pack>/run/<profile>) match the pack. dry_run reports what would change and whether a restart is needed.",
            json!({"pack": p_pack(), "profile": p_profile(), "dry_run": {"type": "boolean"}, "agent": {"type": "boolean"}}),
            &["pack"],
        ),
        tool("check", "Pre-launch validation: syncs, then checks every jar's dependencies, Minecraft/Java versions, breaks/duplicates, manual downloads.", json!({"pack": p_pack(), "profile": p_profile()}), &["pack"]),
        tool(
            "repair",
            "Read every file of the game, its loader, Java and the mods again and replace the damaged ones. For crashes that no mod explains (corrupt jar, missing class or library, broken Java). Worlds, settings and your own files are not touched. Refused while the game is running.",
            json!({"pack": p_pack(), "profile": p_profile()}),
            &["pack"],
        ),
        tool(
            "doctor",
            "Detect and automatically fix pack problems (missing deps, wrong-version mods, out of memory, core mods in the wrong order...), iterating until clean. If the last game crashed and the pack is still the same, its log is used as well. smoke=true also launches the game to catch runtime crashes.",
            json!({
                "pack": p_pack(), "profile": p_profile(), "smoke": {"type": "boolean"}, "apply": {"type": "boolean", "description": "false: only say what would be done"},
                "max_rounds": {"type": "integer"}, "timeout_secs": {"type": "integer"},
                "allow_missing": {"type": "boolean", "description": "with smoke: launch although files that only a person can download are missing"},
            }),
            &["pack"],
        ),
        tool(
            "mod_graph",
            "Graph how the pack's mods relate: dependencies, recipes and items, tags, load conditions, code, configs, scripts. Also lists issues (missing or broken content), insights (unused libraries, leftover configs, missing optional mods) and doubles (materials, ores and jobs that more than one mod brings). Give `pack`, or `path` for any instance folder or modpack zip (other launchers too, Forge 1.7.10 – 1.12.2 included). `out` writes a file instead: .json, .dot, .graphml, .csv, or .trace.json (how the scan ran).",
            json!({
                "pack": p_pack(), "profile": p_profile(),
                "path": {"type": "string", "description": "instance folder or .zip/.mrpack instead of a pack"},
                "evidence": {"type": "integer", "description": "examples kept per relation (default 3)"},
                "refresh": {"type": "boolean", "description": "scan again even if nothing changed"},
                "out": {"type": "string", "description": "file to write"},
            }),
            &[],
        ),
        tool(
            "mod_usage",
            "Is this mod used by anything? Says who uses it and how (dependency, recipe, tag, code, config, script), what it uses, what would break without it, and which libraries only it needs. Without `mod`: a verdict for every mod, least used first (unused | optional | used | required).",
            json!({
                "pack": p_pack(), "profile": p_profile(),
                "path": {"type": "string", "description": "instance folder or .zip/.mrpack instead of a pack"},
                "mod": {"type": "string", "description": "mod id, name or file"},
                "evidence": {"type": "integer", "description": "examples per relation (default 10)"},
                "content": {"type": "boolean", "description": "also list its items, recipes, tags and configs"},
                "find": {"type": "string", "description": "instead of a mod: an item, recipe, tag or config to look up — who adds it, makes it and uses it"},
                "limit": {"type": "integer", "description": "with find: how many results (default 40)"},
            }),
            &[],
        ),
        tool(
            "runtime_report",
            "What the last (or running) game spent its time and memory on: CPU per thread, which mod is behind it and in which method, startup cost per mod, garbage collection and memory growth. Read from the recording every game launched with the agent leaves behind, so it also works after a crash. `out` writes a file: .json, .txt, .trace.json (Chrome trace) or .folded (stacks for a flame graph viewer).",
            json!({
                "pack": p_pack(), "profile": p_profile(),
                "file": {"type": "string", "description": "an older recording (see `recordings` in the result)"},
                "out": {"type": "string", "description": "file to write"},
                "path": {"type": "string", "description": "another launcher's instance folder instead of a pack (only its log and crash report can be read)"},
            }),
            &[],
        ),
        tool(
            "runtime_sample",
            "Profile the running game for a few seconds and report CPU per thread and mod. Do it while the problem (lag, low FPS) is happening.",
            with_sess(json!({"seconds": {"type": "integer", "description": "default 10, max 120"}, "interval_ms": {"type": "integer", "description": "default 20"}})),
            &[],
        ),
        tool(
            "memory_check",
            "Look for memory leaks in the running game: counts live objects per mod and compares with the previous count of this session. The first call only counts, unless `seconds` is given (count, wait, count again). Each count makes the game pause briefly.",
            with_sess(json!({"seconds": {"type": "integer", "description": "wait between two counts (300 or more tells most)"}})),
            &[],
        ),
        tool("install", "Download Minecraft, loader, libraries, assets and Java for a pack (launch does this too).", json!({"pack": p_pack(), "profile": p_profile()}), &["pack"]),
        tool(
            "launch",
            "Launch the client (offline account). Syncs and installs first. wait=true waits for the title screen (or `world`).",
            json!({
                "pack": p_pack(), "profile": p_profile(), "world": {"type": "string", "description": "join this world folder directly"},
                "agent": {"type": "boolean"}, "username": {"type": "string"},
                "extra_jvm_args": {"type": "array", "items": {"type": "string"}}, "extra_game_args": {"type": "array", "items": {"type": "string"}},
                "allow_missing": {"type": "boolean", "description": "start although files that only a person can download are missing (default false: the error manual_download lists them)"},
                "ask_worlds": {"type": "boolean", "description": "do not start when that would change a world for good (mods with content are gone, another version), but fail with worlds_at_risk, which lists them; the next launch without this goes on and is not asked about the same again. Without it, such worlds are kept in the history and the result has a warning"},
                "wait": {"type": "boolean"}, "timeout_secs": {"type": "integer", "description": "with wait; by default longer the more mods there are"},
            }),
            &["pack"],
        ),
        tool(
            "stop",
            "Stop a running game: it saves and closes itself, and is ended only if it does not. Also cancels a launch of the pack that has not come to the game itself yet.",
            with_sess(json!({"grace_secs": {"type": "integer", "description": "end it when it has not saved and closed by then (default: it gets at least a minute, and up to 5 as long as it still works; 0 ends it at once, unsaved progress is lost)"}})),
            &[],
        ),
        tool("restart", "Restart a game with re-synced files, rejoining the current world.", sess(), &[]),
        tool("sessions", "All game sessions (including ones started by other mcpack processes).", json!({}), &[]),
        tool("session_status", "Status of a session, including the live in-game agent status.", sess(), &[]),
        tool(
            "logs",
            "Game log lines. Use `since` (= previous next_seq) to stream, `grep` (regex) to filter.",
            with_sess(json!({"since": {"type": "integer"}, "tail": {"type": "integer", "description": "default 100"}, "grep": {"type": "string"}})),
            &[],
        ),
        tool("wait_ready", "Wait until the title screen (or in-world with world=true).", with_sess(json!({"world": {"type": "boolean"}, "timeout_secs": {"type": "integer", "description": "by default longer the more mods there are"}})), &[]),
        tool(
            "smoke_test",
            "Launch → wait for title screen → optionally create/join a world and run commands → screenshot → stop. Returns pass/fail with a structured diagnosis on failure.",
            json!({
                "pack": p_pack(), "profile": p_profile(), "timeout_secs": {"type": "integer"}, "keep_running": {"type": "boolean"},
                "world": {
                    "type": "object", "description": "also enter this world, made if it is not there; {} or only a name will do",
                    "properties": {"name": {"type": "string"}, "create": {"type": "boolean"}, "flat": {"type": "boolean"}, "seed": {"type": "integer"}, "game_mode": {"type": "string", "enum": ["survival", "creative", "adventure", "spectator"]}},
                },
                "commands": {"type": "array", "items": {"type": "string"}, "description": "to run in the world; their output is returned"}, "play_secs": {"type": "integer", "description": "stay in the world this long"}, "screenshot": {"type": "boolean"},
                "allow_missing": {"type": "boolean", "description": "test although files that only a person can download are missing"},
            }),
            &["pack"],
        ),
        tool("worlds", "Singleplayer worlds of a profile: version, size, mods they were last played with, and `risk` when opening one now would change it for good.", json!({"pack": p_pack(), "profile": p_profile()}), &["pack"]),
        tool(
            "world_check",
            "Look through worlds block by block: what would vanish if they were opened with the mods as they are now. With `without`, if these mods were taken out as well. Nothing is changed.",
            json!({"pack": p_pack(), "profile": p_profile(), "world": {"type": "string", "description": "folder in saves/ (default: all)"}, "without": {"type": "array", "items": {"type": "string"}, "description": "ids, slugs or filenames of mods to imagine away"}}),
            &["pack"],
        ),
        tool(
            "history_list",
            "Snapshots of a pack, newest first: mods, locked versions, configs and options, made before every change and at every launch. `played.outcome` ok means the game came to its menu with it.",
            json!({"pack": p_pack(), "limit": {"type": "integer", "description": "default 50"}}),
            &["pack"],
        ),
        tool(
            "history_save",
            "Keep the state of the pack as it is now, under a name. Not removed automatically.",
            json!({"pack": p_pack(), "profile": p_profile(), "label": {"type": "string"}, "worlds": {"type": "array", "items": {"type": "string"}, "description": "also these worlds (folders in saves/), or \"*\" for all; only what has changed is stored again"}}),
            &["pack"],
        ),
        tool(
            "history_diff",
            "What changed between two snapshots: mods with their versions, and the exact settings and lines in every config file.",
            json!({"pack": p_pack(), "from": {"type": "string", "description": "snapshot id, `latest`, or `good` for the last one that worked"}, "to": {"type": "string", "description": "the same, or `now` (default)"}, "file": {"type": "string", "description": "only files whose path has this in it, with every line"}}),
            &["pack", "from"],
        ),
        tool(
            "history_restore",
            "Go back to a snapshot. The state before is kept first (`undo` in the result). Worlds are only touched with worlds=true.",
            json!({"pack": p_pack(), "id": {"type": "string", "description": "snapshot id, `latest` or `good`"}, "only": {"type": "array", "items": {"type": "string"}, "description": "only these files or folders, as history_diff names them"}, "worlds": {"type": "boolean", "description": "also replace the worlds by those in the snapshot, or in the next later one that has any: worlds are kept when the next launch would change them for good"}}),
            &["pack", "id"],
        ),
        tool("history_delete", "Delete snapshots and the files only they have.", json!({"pack": p_pack(), "ids": {"type": "array", "items": {"type": "string"}}}), &["pack", "ids"]),
        tool(
            "bisect_start",
            "Find the mod or setting that breaks the game, by trying halves of what changed since it worked. Runs in a throw-away copy; worlds and settings are not touched. Takes about log2(n) launches, several minutes each in large packs.",
            json!({
                "pack": p_pack(), "profile": p_profile(),
                "good": {"type": "string", "description": "snapshot that worked (default: the last one known to), or `none` to search among all mods"},
                "enter_world": {"type": "boolean", "description": "go into a new world as well, for crashes that only happen there"},
                "world": {"type": "string", "description": "go into a copy of this world of yours"},
                "play_secs": {"type": "integer", "description": "stay in the world this long"},
                "manual": {"type": "boolean", "description": "a person looks at every try and answers with bisect_answer: for problems that are no crash"},
                "timeout_secs": {"type": "integer", "description": "for one launch"},
                "resume": {"type": "boolean", "description": "go on with the search that was stopped"},
                "wait": {"type": "boolean", "description": "return when it is done (default). false returns at once, follow with bisect_status; only where mcpack goes on running (app, server)"},
            }),
            &["pack"],
        ),
        tool("bisect_status", "How far the search for the culprit is, every try so far, and the result.", json!({"pack": p_pack()}), &["pack"]),
        tool(
            "bisect_answer",
            "In a manual search: say how the game was, and start the next try.",
            json!({"pack": p_pack(), "outcome": {"type": "string", "enum": ["good", "bad", "skip"], "description": "skip: cannot tell"}, "wait": {"type": "boolean"}}),
            &["pack", "outcome"],
        ),
        tool("bisect_stop", "Stop the search; it can go on later with resume=true. forget=true deletes what it found out.", json!({"pack": p_pack(), "forget": {"type": "boolean"}}), &["pack"]),
        tool(
            "benchmark_start",
            "Measure what each shader and resource pack costs: average FPS, 1% lows, frame times and graphics memory, in the same view of the same world. Runs in a throw-away copy with your settings and opens a game window for a few minutes.",
            json!({
                "pack": p_pack(), "profile": p_profile(),
                "packs": {"type": "array", "items": {"type": "string"}, "description": "file names in shaderpacks/ or resourcepacks/ (default: all)"},
                "seconds": {"type": "integer", "description": "of one measurement (default 15)"},
                "world": {"type": "string", "description": "measure in a copy of this world, where its player stands (default: a new one, always the same)"},
                "width": {"type": "integer"}, "height": {"type": "integer"},
                "wait": {"type": "boolean", "description": "return when it is done (default). false returns at once, follow with benchmark_results; only where mcpack goes on running (app, server)"},
            }),
            &["pack"],
        ),
        tool("benchmark_results", "Benchmarks of this pack, newest first; one that is running fills up row by row.", json!({"pack": p_pack()}), &["pack"]),
        tool("benchmark_stop", "Stop the benchmark; the rows so far are kept.", json!({"pack": p_pack()}), &["pack"]),
        tool(
            "shared_settings",
            "Keys, sound volume, language and the like that are the same in all packs (when share_settings is on): shows them, takes them from one pack, or forgets them. What a pack sets under [options] in pack.toml stays with that pack.",
            json!({
                "take_from": {"type": "string", "description": "pack whose present settings become those of all packs"}, "profile": p_profile(),
                "forget": {"type": "boolean", "description": "the packs keep what they have"},
            }),
            &[],
        ),
        tool(
            "server_export",
            "Write a dedicated server for the pack: docker-compose.yml, start scripts and data/ with the configs and the mods, without those only players need. Run it again to bring the folder up to date. `mods` in the result says for each one why it is there or not.",
            json!({
                "pack": p_pack(), "profile": p_profile(),
                "out": {"type": "string", "description": "folder (default: <pack>/server)"},
                "memory": {"type": "string", "description": "for the server's Java, e.g. 6G (default: server.memory of pack.toml, or 4G)"},
                "port": {"type": "integer", "description": "default 25565"},
                "world": {"type": "string", "description": "take this singleplayer world (folder in saves/) along"},
                "accept_eula": {"type": "boolean", "description": "true only if the person who runs the server has accepted https://aka.ms/MinecraftEULA; without it the server does not start until they write it into the files"},
            }),
            &["pack"],
        ),
        tool(
            "server_sync",
            "Make the pack and its server the same again, in a folder or on another computer over ssh: mods go to the server, changed configs in both directions. Worlds, players and logs are never touched. Start with dry_run=true.",
            json!({
                "pack": p_pack(), "profile": p_profile(),
                "target": {"type": "string", "description": "folder, user@host:/folder or ssh://user@host:port/folder (default: the one used last). ssh has to work without a password"},
                "direction": {"type": "string", "enum": ["both", "push", "pull"], "description": "push: only to the server, pull: only from it (default both)"},
                "prefer": {"type": "string", "enum": ["pack", "server"], "description": "who is right about files that changed on both sides (default: they are listed in `conflicts` and left alone)"},
                "dry_run": {"type": "boolean", "description": "only say what would happen"},
                "setup": {"type": "boolean", "description": "put a whole new server there when the folder is empty or missing"},
                "accept_eula": {"type": "boolean", "description": "with setup: as in server_export"},
            }),
            &["pack"],
        ),
        tool(
            "server_test",
            "Start the server of the pack once in a throw-away folder, and see whether players could join. With fix=true, mods that only players need and that keep it from starting are left out (server.exclude in pack.toml) until it starts.",
            json!({
                "pack": p_pack(), "profile": p_profile(),
                "accept_eula": {"type": "boolean", "description": "true only if the person has accepted https://aka.ms/MinecraftEULA; needed"},
                "fix": {"type": "boolean"}, "memory": {"type": "string"}, "timeout_secs": {"type": "integer", "description": "for one start (default 600)"},
            }),
            &["pack", "accept_eula"],
        ),
        tool("server_test_stop", "Stop the test of the server that is going on.", json!({"pack": p_pack()}), &["pack"]),
        tool("servers", "Places this pack was synced with, the last one first.", json!({"pack": p_pack()}), &["pack"]),
        tool("diagnose", "Analyze the latest run's log + crash report into structured problems with suggested fixes.", json!({"pack": p_pack(), "profile": p_profile(), "session": p_session()}), &["pack"]),
        tool(
            "search_mods",
            "Search Modrinth (default) or CurseForge. With `pack`, filters by its Minecraft version and loader.",
            json!({
                "query": {"type": "string"}, "pack": p_pack(), "source": {"type": "string", "enum": ["modrinth", "curseforge"]},
                "kind": {"type": "string", "enum": ["mod", "resourcepack", "shaderpack", "datapack"]},
                "minecraft": {"type": "string"}, "loader": {"type": "string"}, "limit": {"type": "integer"},
            }),
            &["query"],
        ),
        tool(
            "mod_versions",
            "List versions of a project (filtered by the pack's Minecraft/loader when `pack` is given).",
            json!({"id": {"type": "string"}, "pack": p_pack(), "source": {"type": "string", "enum": ["modrinth", "curseforge"]}, "minecraft": {"type": "string"}, "loader": {"type": "string"}}),
            &["id"],
        ),
        tool("game_command", "Run a command in the current singleplayer world; returns its output.", with_sess(json!({"command": {"type": "string"}})), &["command"]),
        tool("screenshot", "Capture the game window to PNG.", sess(), &[]),
        tool("reload", "Live-reload resources or datapacks in the running game.", with_sess(json!({"what": {"type": "string", "enum": ["resources", "datapacks"]}})), &[]),
        tool(
            "world_enter",
            "Create (or join if it exists) a singleplayer world and wait until in-game.",
            with_sess(json!({"name": {"type": "string"}, "create": {"type": "boolean"}, "flat": {"type": "boolean"}, "seed": {"type": "integer"}, "game_mode": {"type": "string"}, "timeout_secs": {"type": "integer"}})),
            &[],
        ),
        tool("world_leave", "Save and leave the current world.", with_sess(json!({"timeout_secs": {"type": "integer", "description": "default 60"}})), &[]),
        tool(
            "agent_call",
            "Call any in-game agent method: ping, status, command, client_command, chat, reload_resources, reload_datapacks, screenshot, join_world, leave_world, exit (create worlds with world_enter). The agent works on every loader for Minecraft 1.14.4+ and on vanilla/Forge 1.7.10 – 1.12.2.",
            with_sess(json!({"method": {"type": "string"}, "params": {"type": "object"}, "timeout_secs": {"type": "integer", "description": "default 60"}})),
            &["method"],
        ),
        tool(
            "watch_start",
            "Hot reload: watch the pack and apply each change to the running game: resource packs/datapacks (and configs with dev.config_reload=\"resources\") reload live; changed mod code is hot-swapped when dev.hotswap = true (method-body changes; takes effect from the next launch); anything else needs a restart, which happens automatically with dev.restart = \"auto\" or is reported as action `restart_needed` with `restart_reasons` (default \"ask\": call `restart` to apply). See watch_events.",
            json!({"pack": p_pack(), "profile": p_profile(), "session": p_session()}),
            &["pack"],
        ),
        tool("watch_stop", "Stop a watch (by id, or by pack/profile).", json!({"watch": {"type": "string"}, "pack": p_pack(), "profile": p_profile()}), &[]),
        tool("watches", "Active watches.", json!({}), &[]),
        tool("watch_events", "Hot-reload events of a watch (since = last seq seen).", json!({"watch": {"type": "string"}, "since": {"type": "integer"}}), &["watch"]),
        tool("hot_apply", "Apply the current pack state now (what the watcher does on change).", json!({"pack": p_pack(), "profile": p_profile(), "session": p_session()}), &["pack"]),
        tool(
            "export_pack",
            "Export a profile as a modpack archive: Modrinth .mrpack (default) or CurseForge modpack .zip (manifest.json).",
            json!({"pack": p_pack(), "profile": p_profile(), "format": {"type": "string", "enum": ["mrpack", "curseforge"]}, "out": {"type": "string"}}),
            &["pack"],
        ),
        tool(
            "import_pack",
            "Import a modpack archive (.mrpack or CurseForge .zip, auto-detected) into a new pack directory (default <home>/packs/<name>). CurseForge files are fetched in batches with the configured (or built-in) API key; files whose authors block API downloads are taken from Modrinth by SHA-1 when identical, otherwise reported as manual downloads.",
            json!({"file": {"type": "string"}, "dir": {"type": "string"}, "resolve": {"type": "boolean"}}),
            &["file"],
        ),
        tool("export_mrpack", "Export a profile as a Modrinth .mrpack.", json!({"pack": p_pack(), "profile": p_profile(), "out": {"type": "string"}}), &["pack"]),
        tool("import_mrpack", "Import a .mrpack into a new pack directory.", json!({"file": {"type": "string"}, "dir": {"type": "string"}, "resolve": {"type": "boolean"}}), &["file", "dir"]),
        tool("activity", "Activity journal of tool calls (newest first) from all front ends (app, cli, mcp).", json!({"limit": {"type": "integer"}, "since": {"type": "integer"}, "tool": {"type": "string"}}), &[]),
    ]
}

// ---------------------------------------------------------------- arg helpers

fn s(a: &Value, k: &str) -> Option<String> {
    match a.get(k) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}
fn req(a: &Value, k: &str) -> Result<String> {
    s(a, k).ok_or_else(|| Error::Invalid(format!("missing required argument `{k}`")))
}
fn b(a: &Value, k: &str) -> Option<bool> {
    a.get(k).and_then(|v| v.as_bool().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
}
fn u(a: &Value, k: &str) -> Option<u64> {
    let whole = |f: f64| (f >= 0.0 && f.fract() == 0.0).then_some(f as u64);
    a.get(k).and_then(|v| v.as_u64().or_else(|| v.as_f64().and_then(whole)).or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
}
fn secs(a: &Value, k: &str) -> Option<Duration> {
    u(a, k).map(Duration::from_secs)
}
/// The pack's folder, absolute.
fn pack_arg(a: &Value) -> Result<PathBuf> {
    let p = s(a, "pack").or_else(|| s(a, "packId")).or_else(|| s(a, "dir"));
    p.map(|p| Launcher::norm(Path::new(&p))).ok_or_else(|| Error::Invalid("missing required argument `pack`".into()))
}
/// A file to write, as the person who calls sees it.
fn out_arg(out: &str) -> PathBuf {
    std::path::absolute(out).unwrap_or_else(|_| PathBuf::from(out))
}
fn open_in_file_manager(dir: &Path) -> Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    crate::process::background(program)
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| Error::Other(format!("could not open {} with {program}: {e}", dir.display())))
}

fn profile_arg(a: &Value) -> String {
    s(a, "profile").unwrap_or_else(|| DEFAULT_PROFILE.to_string())
}
/// A list of names; one alone (or several with commas) may come without the brackets.
fn names(a: &Value, k: &str) -> Result<Vec<String>> {
    let split = |s: &str| s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>();
    match a.get(k) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::String(s)) => Ok(split(s)),
        Some(Value::Number(n)) => Ok(vec![n.to_string()]),
        Some(Value::Array(list)) => list
            .iter()
            .map(|x| match x {
                Value::String(s) => Ok(s.clone()),
                Value::Number(n) => Ok(n.to_string()),
                _ => Err(Error::Invalid(format!("`{k}` must be a list of names"))),
            })
            .collect(),
        Some(_) => Err(Error::Invalid(format!("`{k}` must be a list of names"))),
    }
}
fn kind_arg(a: &Value) -> Result<Option<ModKind>> {
    s(a, "kind").map(|k| ModKind::parse(&k).ok_or_else(|| Error::Invalid(format!("unknown kind '{k}' (mod, resourcepack, shaderpack, datapack)")))).transpose()
}
/// Where to search: only the two sites can be searched.
fn site_arg(a: &Value) -> Result<Source> {
    match s(a, "source").as_deref() {
        None => Ok(Source::Modrinth),
        Some(x) => Source::parse(x)
            .filter(|s| matches!(s, Source::Modrinth | Source::Curseforge))
            .ok_or_else(|| Error::Invalid(format!("unknown source '{x}' (modrinth, curseforge)"))),
    }
}
fn from<T: serde::de::DeserializeOwned>(a: &Value) -> Result<T> {
    serde_json::from_value(a.clone()).map_err(|e| Error::Invalid(format!("bad arguments: {e}")))
}
fn to<T: serde::Serialize>(v: T) -> Result<Value> {
    Ok(serde_json::to_value(v)?)
}

fn session_arg(l: &Launcher, a: &Value) -> Result<String> {
    let pack = s(a, "pack").or_else(|| s(a, "packId")).map(|p| Launcher::norm(Path::new(&p)));
    l.pick_session(s(a, "session").as_deref(), pack.as_deref(), s(a, "profile").as_deref())
}

fn spec_from_args(a: &Value) -> Result<ModSpec> {
    let source = match s(a, "source") {
        Some(x) if x == "local" => {
            if s(a, "url").is_some() {
                Source::Url
            } else {
                Source::File
            }
        }
        Some(x) => Source::parse(&x).ok_or_else(|| Error::Invalid(format!("unknown source '{x}'")))?,
        None if s(a, "url").is_some() => Source::Url,
        None if s(a, "path").is_some() && s(a, "id").is_none() => Source::File,
        None => Source::Modrinth,
    };
    let kind = kind_arg(a)?;
    let channel = match s(a, "channel").as_deref() {
        Some("release") => Some(Channel::Release),
        Some("beta") => Some(Channel::Beta),
        Some("alpha") => Some(Channel::Alpha),
        Some(other) => return Err(Error::Invalid(format!("unknown channel '{other}'"))),
        None => None,
    };
    let version = s(a, "version").filter(|v| v != "latest");
    let spec = ModSpec {
        source,
        id: s(a, "id").or_else(|| s(a, "slug")),
        version,
        kind,
        channel,
        url: s(a, "url"),
        path: s(a, "path"),
        sha1: s(a, "sha1"),
        filename: s(a, "filename"),
        dir: s(a, "folder"),
        optional_deps: b(a, "optional_deps"),
        deps: None,
    };
    Ok(spec)
}

/// Without the list of everything in it, which is long and the same in most snapshots.
fn brief_snapshot(s: &history::Snapshot) -> Result<Value> {
    let mut v = serde_json::to_value(s)?;
    if let Some(o) = v.as_object_mut() {
        o.remove("tree");
        o.remove("content");
        o.insert("mods".into(), json!(s.content.iter().filter(|c| c.kind == ModKind::Mod).count()));
        o.insert("worked".into(), json!(s.worked()));
    }
    Ok(v)
}

/// Without the hashes of the files.
fn brief_bisect(r: &bisect::Bisect) -> Result<Value> {
    let mut v = serde_json::to_value(r)?;
    for k in ["signature", "pid", "pid_started"] {
        v.as_object_mut().map(|o| o.remove(k));
    }
    for (c, full) in v["changes"].as_array_mut().into_iter().flatten().zip(&r.changes) {
        let Some(o) = c.as_object_mut() else { continue };
        for k in ["old", "new", "needs"] {
            o.remove(k);
        }
        let files: std::collections::BTreeSet<&String> = full.old.keys().chain(full.new.keys()).collect();
        o.insert("files".into(), json!(files));
    }
    Ok(v)
}

// ---------------------------------------------------------------- dispatcher

/// Call a tool by name. Records the call in the activity journal and emits activity events.
pub async fn call(l: &Launcher, tool: &str, args: Value, cx: &CallContext) -> Result<Value> {
    let args = if args.is_null() { json!({}) } else { args };
    let pack = s(&args, "pack").or_else(|| s(&args, "packId")).map(|p| Launcher::norm(Path::new(&p)).display().to_string());
    let journal = !(cx.origin == "app" && QUIET.contains(&tool));
    let started = Instant::now();
    let mut entry = ActivityEntry {
        id: format!("a-{}", &util::sha1_bytes(format!("{tool}{}{}", util::now_millis(), rand_tag()).as_bytes())[..10]),
        ts: util::now_millis(),
        origin: cx.origin.clone(),
        client: cx.client.clone(),
        tool: tool.to_string(),
        pack: pack.clone(),
        args: redact(&args),
        status: "running".into(),
        error_code: None,
        error: None,
        duration_ms: None,
        result: None,
        pid: Some(std::process::id()),
        pid_started: crate::process::start_time(std::process::id()),
    };
    if journal {
        let _ = registry::append_activity(&l.ctx.paths, &entry);
        l.ctx.events.emit(Event::Activity { entry: Box::new(entry.clone()) });
    }
    // The app knows its tools; a person or an agent can mistype a name, and would wonder why
    // nothing came of it.
    let known = if cx.origin == "app" { Ok(()) } else { check_names(tool, &args) };
    let res = match known {
        Ok(()) => dispatch(l, tool, &args).await,
        Err(e) => Err(e),
    };
    // Any successful call on a pack registers it — except the calls whose point is to unregister it.
    if let (Ok(_), Some(p), false) = (&res, &pack, matches!(tool, "pack_forget" | "pack_delete")) {
        if Path::new(p).join(crate::pack::PACK_FILE).exists() {
            registry::remember_pack(&l.ctx.paths, Path::new(p));
        }
    }
    if journal {
        (entry.pid, entry.pid_started) = (None, None);
        entry.duration_ms = Some(started.elapsed().as_millis() as u64);
        match &res {
            Ok(v) => {
                entry.status = "ok".into();
                entry.result = Some(truncate_result(v));
            }
            Err(e) => {
                entry.status = "error".into();
                entry.error_code = Some(e.code().into());
                entry.error = Some(e.to_string());
            }
        }
        let _ = registry::append_activity(&l.ctx.paths, &entry);
        l.ctx.events.emit(Event::Activity { entry: Box::new(entry) });
    }
    // Agents get compact results unless they ask for everything (see `help topic=results`).
    if cx.origin == "mcp" && !b(&args, "detail").unwrap_or(false) {
        return res.map(guide::compact);
    }
    res
}

/// Hint for an error, for front ends that show one (the MCP server adds it to error results).
pub fn error_hint(tool: &str, e: &Error) -> Option<String> {
    guide::hint(tool, e)
}

/// Refuse arguments that the tool does not have.
fn check_names(tool: &str, args: &Value) -> Result<()> {
    let Some(given) = args.as_object() else { return Err(Error::Invalid("the arguments must be a JSON object".into())) };
    let defs = all_definitions();
    let Some(def) = defs.iter().find(|d| d["name"] == tool) else { return Ok(()) };
    let schema = &def["inputSchema"];
    only_known(tool, given, schema, &["detail", "packId", "dir", "id", "slug"])?;
    for (name, value) in given {
        if let Some(inner) = value.as_object() {
            only_known(&format!("`{name}` of {tool}"), inner, &schema["properties"][name], &[])?;
        }
    }
    Ok(())
}

fn only_known(what: &str, given: &serde_json::Map<String, Value>, schema: &Value, also: &[&str]) -> Result<()> {
    let Some(props) = schema["properties"].as_object() else { return Ok(()) };
    let Some(wrong) = given.keys().find(|k| !props.contains_key(*k) && !also.contains(&k.as_str())) else { return Ok(()) };
    let near = props.keys().filter(|p| util::similar(p, wrong)).map(|p| format!("`{p}`")).next();
    let has = props.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
    Err(Error::Invalid(match near {
        Some(n) => format!("{what} has no argument `{wrong}`; did you mean {n}?"),
        None if has.is_empty() => format!("{what} takes no arguments (got `{wrong}`)"),
        None => format!("{what} has no argument `{wrong}`; it has: {has}"),
    }))
}

fn rand_tag() -> u64 {
    use rand::Rng;
    rand::thread_rng().gen()
}

fn redact(args: &Value) -> Value {
    let mut a = args.clone();
    if let Some(o) = a.as_object_mut() {
        if o.get("key").and_then(|k| k.as_str()) == Some("curseforge_api_key") {
            o.insert("value".into(), json!("<redacted>"));
        }
        if let Some(c) = o.get_mut("config").and_then(|c| c.as_object_mut()) {
            if c.contains_key("curseforge_api_key") {
                c.insert("curseforge_api_key".into(), json!("<redacted>"));
            }
        }
    }
    a
}

fn truncate_result(v: &Value) -> Value {
    let text = v.to_string();
    if text.len() <= 16 * 1024 {
        v.clone()
    } else {
        json!({"truncated": true, "bytes": text.len(), "preview": text.chars().take(2000).collect::<String>()})
    }
}

async fn dispatch(l: &Launcher, tool: &str, a: &Value) -> Result<Value> {
    match tool {
        "help" => guide::help(a, &all_definitions()),
        "overview" => overview(l).await,
        "app_info" => Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "home": l.home().display().to_string(),
            "mode": "native",
            "agent_support": l.agent_support(),
            "loaders": ["vanilla", "fabric", "quilt", "forge", "neoforge"],
        })),
        "config_get" => to(l.config()),
        "config_set" => {
            if let Some(cfg) = a.get("config").and_then(|c| c.as_object()) {
                for (k, v) in cfg {
                    let val = match v {
                        Value::Null => String::new(),
                        Value::String(s) if s == "<set>" => continue,
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    l.config_set(k, &val)?;
                }
            } else {
                l.config_set(&req(a, "key")?, &s(a, "value").unwrap_or_default())?;
            }
            to(l.config())
        }
        "minecraft_versions" => to(l.minecraft_versions(b(a, "snapshots").unwrap_or(false)).await?),
        "loader_versions" => to(l.loader_versions(LoaderKind::parse(&req(a, "loader")?)?, &req(a, "minecraft")?).await?),
        "pack_list" => pack_list(l),
        "pack_init" => {
            let name = s(a, "name").unwrap_or_else(|| "my-pack".into());
            let dir = match s(a, "dir").or_else(|| s(a, "pack")) {
                Some(d) => PathBuf::from(d),
                None => l.home().join("packs").join(util::safe_component(&name)),
            };
            let loader = LoaderKind::parse(&s(a, "loader").unwrap_or_else(|| "fabric".into()))?;
            let info = l.pack_init(&dir, &name, &req(a, "minecraft")?, loader, s(a, "loader_version").as_deref())?;
            registry::remember_pack(&l.ctx.paths, Path::new(&info.dir));
            to(info)
        }
        "pack_forget" => {
            Ok(json!({"removed": registry::forget_pack(&l.ctx.paths, &pack_arg(a)?)?}))
        }
        "open_folder" => {
            let d = pack_arg(a)?;
            let target = match s(a, "what").as_deref() {
                None | Some("instance") => {
                    Pack::load(&d)?.effective(&profile_arg(a))?;
                    crate::paths::instance_dir(&d, &profile_arg(a))
                }
                Some("pack") => d.clone(),
                Some("manual") => d.join(crate::pack::MANUAL_DIR),
                Some("server") => match d.join(crate::server::FOLDER) {
                    p if p.is_dir() => p,
                    p => return Err(Error::NotFound(format!("no server in {}; server_export makes one", p.display()))),
                },
                Some(other) => return Err(Error::Invalid(format!("what must be instance, pack, manual or server, not '{other}'"))),
            };
            if !d.join(crate::pack::PACK_FILE).exists() {
                return Err(Error::NotFound(format!("no pack at {}", d.display())));
            }
            // The instance folder appears on first sync/launch; create it so there is something to open.
            crate::util::ensure_dir(&target)?;
            open_in_file_manager(&target)?;
            Ok(json!({"opened": target.display().to_string()}))
        }
        "pack_delete" => {
            let d = pack_arg(a)?;
            let key = d.display().to_string();
            let _g = l.lock_pack(&d).await?;
            if l.sessions().iter().any(|s| s.running && util::same_path(Path::new(&s.pack_dir), &d)) {
                return Err(Error::Invalid("the game is running for this pack; stop it first".into()));
            }
            let files = b(a, "files").unwrap_or(false);
            if files {
                // Only folders the launcher created itself are deleted; a pack that lives in
                // someone's project directory is just forgotten.
                let root = l.home().join("packs");
                let root = std::path::absolute(&root).unwrap_or(root);
                if !(d.starts_with(&root) && d != root) {
                    return Err(Error::Invalid(format!(
                        "{} is outside {}; it can be removed from the list (files=false) but its folder is not deleted",
                        d.display(),
                        root.display()
                    )));
                }
                if !d.join(crate::pack::PACK_FILE).exists() {
                    return Err(Error::NotFound(format!("no pack in {}", d.display())));
                }
            }
            for w in l.watches().into_iter().filter(|w| util::same_path(Path::new(&w.pack_dir), &d)) {
                let _ = l.watch_stop(&w.id);
            }
            if files {
                std::fs::remove_dir_all(&d).map_err(|e| Error::io(&d, e))?;
            }
            let removed = registry::forget_pack(&l.ctx.paths, &d)?;
            Ok(json!({"removed": removed, "files_deleted": files, "dir": key}))
        }
        "pack_show" => to(l.pack_show(&pack_arg(a)?)?),
        "pack_get" => l.pack_get(&pack_arg(a)?, &s(a, "path").unwrap_or_default()),
        "pack_set" => {
            let v = a.get("value").cloned().ok_or_else(|| Error::Invalid("missing required argument `value`".into()))?;
            to(l.pack_set(&pack_arg(a)?, &req(a, "path")?, &v).await?)
        }
        "pack_unset" => to(l.pack_unset(&pack_arg(a)?, &req(a, "path")?).await?),
        "profile_show" => to(l.profile_show(&pack_arg(a)?, &profile_arg(a))?),
        "pack_add" => {
            let dir = pack_arg(a)?;
            let spec = spec_from_args(a)?;
            let resolve = b(a, "resolve").unwrap_or(true);
            let profile = s(a, "profile");
            let is_mod = spec.kind.unwrap_or_default() == ModKind::Mod;
            let edit = l.pack_add(&dir, profile.as_deref(), spec.clone(), resolve).await?;
            let files = l.files_of(&dir, &spec)?;
            let mut out = to(edit)?;
            if resolve && is_mod && b(a, "check").unwrap_or(true) {
                // Catch dependencies declared in jars but missing from the source's metadata.
                let opts = DoctorOptions { profile: profile.clone(), max_rounds: Some(3), only_needs_of: Some(files), ..Default::default() };
                let doc = l.doctor(&dir, opts).await?;
                if let Some(o) = out.as_object_mut() {
                    o.insert("doctor".into(), to(&doc)?);
                    o.insert("pack".into(), to(l.pack_show(&dir)?)?);
                }
            }
            Ok(out)
        }
        "pack_remove" => {
            let id = s(a, "id").or_else(|| s(a, "slug")).ok_or_else(|| Error::Invalid("missing required argument `id`".into()))?;
            to(l.pack_remove(&pack_arg(a)?, s(a, "profile").as_deref(), &id, b(a, "resolve").unwrap_or(true)).await?)
        }
        "resolve" => {
            let policy = match a.get("update") {
                Some(Value::Bool(true)) => UpdatePolicy { all: true, only: vec![] },
                Some(Value::Array(_) | Value::String(_)) => UpdatePolicy { all: false, only: names(a, "update")? },
                _ => UpdatePolicy::default(),
            };
            to(l.resolve(&pack_arg(a)?, policy).await?)
        }
        "update" => {
            let dir = pack_arg(a)?;
            let mut ids = names(a, "ids")?;
            ids.extend(s(a, "id").or_else(|| s(a, "slug")));
            to(l.update(&dir, ids).await?)
        }
        "check_updates" => to(l.check_updates(&pack_arg(a)?).await?),
        "sync" => to(l.sync(&pack_arg(a)?, &profile_arg(a), b(a, "agent"), b(a, "dry_run").unwrap_or(false)).await?),
        "check" => to(l.check(&pack_arg(a)?, &profile_arg(a)).await?),
        "repair" => to(l.repair(&pack_arg(a)?, &profile_arg(a)).await?),
        "doctor" => {
            let opts: DoctorOptions = from(a)?;
            to(l.doctor(&pack_arg(a)?, opts).await?)
        }
        "install" => to(l.install(&pack_arg(a)?, &profile_arg(a)).await?),
        "launch" => {
            let dir = pack_arg(a)?;
            let opts: LaunchOptions = from(a)?;
            let r = l.launch(&dir, opts).await?;
            let mut v = to(&r)?;
            if b(a, "wait").unwrap_or(false) {
                let ready = l.wait_ready(&r.session.id, secs(a, "timeout_secs"), s(a, "world").is_some()).await?;
                if let Some(o) = v.as_object_mut() {
                    o.insert("ready".into(), to(ready)?);
                    o.insert("session".into(), to(l.session_status(&r.session.id)?)?);
                }
            }
            Ok(v)
        }
        "stop" => match session_arg(l, a) {
            Ok(id) => to(l.stop(&id, secs(a, "grace_secs")).await?),
            // Still on its way: it downloads, or waits for other work on the pack.
            Err(e) => {
                let pack = s(a, "pack").or_else(|| s(a, "packId")).map(PathBuf::from);
                match s(a, "session").is_none() && l.cancel_launch(pack.as_deref(), s(a, "profile").as_deref()) {
                    true => Ok(json!({"cancelled": true})),
                    false => Err(e),
                }
            }
        },
        "restart" => to(l.restart(&session_arg(l, a)?).await?),
        "sessions" => to(l.sessions()),
        "session_status" | "agent_status" => {
            let id = session_arg(l, a)?;
            let st = l.session_status(&id)?;
            let agent = if st.running && st.agent_port.is_some() {
                l.agent_call(&id, "status", json!({}), Duration::from_secs(2)).await.ok()
            } else {
                None
            };
            let mut v = to(st)?;
            if let Some(o) = v.as_object_mut() {
                o.insert("agent".into(), agent.unwrap_or(Value::Null));
            }
            Ok(v)
        }
        "logs" => {
            let id = session_arg(l, a)?;
            to(l.logs(&id, u(a, "since"), Some(u(a, "tail").unwrap_or(100) as usize), s(a, "grep").as_deref())?)
        }
        "wait_ready" => to(l.wait_ready(&session_arg(l, a)?, secs(a, "timeout_secs"), b(a, "world").unwrap_or(false)).await?),
        "smoke_test" => {
            let opts: SmokeOptions = from(a)?;
            to(l.smoke_test(&pack_arg(a)?, opts).await?)
        }
        "worlds" => to(l.worlds(&pack_arg(a)?, &profile_arg(a)).await?),
        "world_check" => to(l.world_check(&pack_arg(a)?, &profile_arg(a), s(a, "world").as_deref(), &names(a, "without")?).await?),
        "history_list" => {
            let all = l.history_list(&pack_arg(a)?).await?;
            let total = all.len();
            let all: Result<Vec<Value>> = all.iter().take(u(a, "limit").unwrap_or(50) as usize).map(brief_snapshot).collect();
            Ok(json!({"snapshots": all?, "total": total}))
        }
        "history_save" => brief_snapshot(&l.history_save(&pack_arg(a)?, &profile_arg(a), &s(a, "label").unwrap_or_default(), &names(a, "worlds")?).await?),
        "history_diff" => {
            let to_ = s(a, "to").unwrap_or_else(|| "now".into());
            to(l.history_diff(&pack_arg(a)?, &req(a, "from")?, &to_, s(a, "file").as_deref()).await?)
        }
        "history_restore" => {
            let what = history::What { only: names(a, "only")?, worlds: b(a, "worlds").unwrap_or(false) };
            to(l.history_restore(&pack_arg(a)?, &req(a, "id")?, what).await?)
        }
        "history_delete" => {
            let ids = names(a, "ids")?;
            l.history_delete(&pack_arg(a)?, &ids).await?;
            Ok(json!({"deleted": ids}))
        }
        "bisect_start" => {
            let (pack, wait) = (pack_arg(a)?, b(a, "wait").unwrap_or(true));
            let r = match b(a, "resume").unwrap_or(false) {
                true => l.bisect_resume(&pack, wait).await?,
                false => l.bisect_start(&pack, from(a)?, wait).await?,
            };
            brief_bisect(&r)
        }
        "bisect_status" => match l.bisect_status(&pack_arg(a)?) {
            Some(r) => brief_bisect(&r),
            None => Ok(Value::Null),
        },
        "bisect_answer" => {
            let outcome = from(&json!(req(a, "outcome")?))?;
            brief_bisect(&l.bisect_answer(&pack_arg(a)?, outcome, b(a, "wait").unwrap_or(true)).await?)
        }
        "bisect_stop" => match l.bisect_stop(&pack_arg(a)?, b(a, "forget").unwrap_or(false)).await? {
            Some(r) => brief_bisect(&r),
            None => Ok(json!({"forgotten": true})),
        },
        "benchmark_start" => to(l.benchmark_start(&pack_arg(a)?, from(a)?, b(a, "wait").unwrap_or(true)).await?),
        "benchmark_results" => to(l.benchmarks(&pack_arg(a)?)),
        "benchmark_stop" => Ok(json!({"stopped": l.benchmark_stop(&pack_arg(a)?)})),
        "shared_settings" => match s(a, "take_from") {
            Some(p) => to(l.take_shared_settings(Path::new(&p), &profile_arg(a))?),
            None if b(a, "forget").unwrap_or(false) => {
                l.forget_shared_settings()?;
                Ok(json!({"forgotten": true}))
            }
            None => to(l.shared_settings()),
        },
        "server_export" => to(l.server_export(&pack_arg(a)?, &profile_arg(a), from(a)?).await?),
        "server_sync" => to(l.server_sync(&pack_arg(a)?, &profile_arg(a), from(a)?).await?),
        "server_test" => to(l.server_test(&pack_arg(a)?, &profile_arg(a), from(a)?).await?),
        "server_test_stop" => Ok(json!({"stopped": l.server_test_stop(&pack_arg(a)?)})),
        "servers" => {
            let all = l.servers(&pack_arg(a)?).into_iter().map(|(target, k)| json!({"target": target, "profile": k.profile, "at_ms": k.at_ms, "files": k.files.len()}));
            Ok(Value::Array(all.collect()))
        }
        "mod_graph" => {
            let g = graph_arg(l, a).await?;
            let Some(out) = s(a, "out") else { return to(g.trimmed(u(a, "evidence").unwrap_or(3) as usize)) };
            use crate::graph::export;
            let text = match () {
                _ if out.ends_with(".trace.json") => export::trace(&g.run),
                _ if out.ends_with(".json") => serde_json::to_string_pretty(&*g)?,
                _ if out.ends_with(".dot") => export::dot(&g),
                _ if out.ends_with(".graphml") => export::graphml(&g),
                _ if out.ends_with(".csv") => export::csv(&g),
                _ => return Err(Error::Invalid("out must end in .json, .dot, .graphml, .csv or .trace.json".into())),
            };
            let out = out_arg(&out);
            util::write_atomic(&out, text.as_bytes())?;
            Ok(json!({"path": out.display().to_string(), "bytes": text.len(), "summary": g.summary}))
        }
        "mod_usage" => {
            let g = graph_arg(l, a).await?;
            use crate::graph::usage;
            if let Some(q) = s(a, "find") {
                return to(usage::search(&g, &q, u(a, "limit").unwrap_or(40) as usize));
            }
            let Some(m) = s(a, "mod") else {
                let list: Vec<Value> = usage::all(&g)
                    .into_iter()
                    .map(|x| json!({"id": x.id, "name": x.name, "file": x.file, "library": x.library, "verdict": x.verdict, "reason": x.reason, "used_by": x.used_by.len()}))
                    .collect();
                return Ok(Value::Array(list));
            };
            let n = g.find(&m).ok_or_else(|| Error::NotFound(format!("no mod '{m}' in {}", g.source.name)))?;
            let mut v = to(usage::of(&g, n, u(a, "evidence").unwrap_or(10) as usize))?;
            if b(a, "content").unwrap_or(false) {
                v["content"] = usage::content(n, 500);
            }
            Ok(v)
        }
        "runtime_report" if s(a, "path").is_some() => to(l.runtime_report_path(Path::new(&req(a, "path")?))),
        "runtime_report" => {
            let (dir, profile) = (pack_arg(a)?, profile_arg(a));
            let rep = l.runtime_report(&dir, &profile, s(a, "file").as_deref()).await?;
            let Some(out) = s(a, "out") else { return to(rep) };
            let text = match () {
                _ if out.ends_with(".trace.json") => crate::runtime::trace(&rep),
                _ if out.ends_with(".json") => serde_json::to_string_pretty(&rep)?,
                _ if out.ends_with(".txt") => rep.text.clone(),
                _ if out.ends_with(".folded") => crate::runtime::folded(&l.recording(&dir, &profile, &rep.file)?),
                _ => return Err(Error::Invalid("out must end in .json, .txt, .trace.json or .folded".into())),
            };
            let out = out_arg(&out);
            util::write_atomic(&out, text.as_bytes())?;
            Ok(json!({"path": out.display().to_string(), "bytes": text.len()}))
        }
        "runtime_sample" => {
            let secs = u(a, "seconds").unwrap_or(10).clamp(1, 120);
            to(l.runtime_sample(&session_arg(l, a)?, Duration::from_secs(secs), u(a, "interval_ms").unwrap_or(20)).await?)
        }
        "memory_check" => to(l.memory_check(&session_arg(l, a)?, u(a, "seconds").map(|s| Duration::from_secs(s.clamp(1, 3600)))).await?),
        "diagnose" => to(l.diagnose(&pack_arg(a)?, &profile_arg(a), s(a, "session").as_deref())?),
        "search_mods" => {
            let limit = u(a, "limit").unwrap_or(10).clamp(1, 100) as u32;
            let mut f = SearchFilters { minecraft: s(a, "minecraft"), loader: None, kind: kind_arg(a)?, limit };
            if let Some(lo) = s(a, "loader") {
                f.loader = Some(LoaderKind::parse(&lo)?);
            }
            if let Some(p) = s(a, "pack").or_else(|| s(a, "packId")) {
                let pack = Pack::load(&p)?;
                f.minecraft.get_or_insert(pack.file.pack.minecraft.clone());
                if f.loader.is_none() && pack.file.pack.loader.kind != LoaderKind::Vanilla {
                    f.loader = Some(pack.file.pack.loader.kind);
                }
            }
            // No query: what is popular.
            let hits = l.search(site_arg(a)?, &s(a, "query").unwrap_or_default(), f).await?;
            Ok(Value::Array(
                hits.into_iter()
                    .map(|h| {
                        json!({
                            "slug": h.slug.clone().unwrap_or_else(|| h.id.clone()),
                            "id": h.id, "name": h.title.clone(), "title": h.title,
                            "kind": h.kind.unwrap_or_default(), "source": h.source,
                            "description": h.description, "downloads": h.downloads,
                            "author": h.author, "url": h.url, "latest": "",
                        })
                    })
                    .collect(),
            ))
        }
        "mod_versions" => {
            let (mut mc, mut loader) = (s(a, "minecraft"), s(a, "loader").map(|x| LoaderKind::parse(&x)).transpose()?);
            if let Some(p) = s(a, "pack").or_else(|| s(a, "packId")) {
                let pack = Pack::load(&p)?;
                mc.get_or_insert(pack.file.pack.minecraft.clone());
                if loader.is_none() && pack.file.pack.loader.kind != LoaderKind::Vanilla {
                    loader = Some(pack.file.pack.loader.kind);
                }
            }
            to(l.mod_versions(site_arg(a)?, &req(a, "id")?, mc.as_deref(), loader).await?)
        }
        "game_command" => l.game_command(&session_arg(l, a)?, &req(a, "command")?).await,
        "screenshot" => Ok(json!({"path": l.screenshot(&session_arg(l, a)?).await?})),
        "reload" => {
            let id = session_arg(l, a)?;
            let method = match s(a, "what").as_deref() {
                Some("datapacks") => "reload_datapacks",
                _ => "reload_resources",
            };
            l.agent_call(&id, method, json!({}), Duration::from_secs(180)).await
        }
        "world_enter" => {
            let id = session_arg(l, a)?;
            let opts: WorldOptions = from(a)?;
            l.world_enter(&id, opts, secs(a, "timeout_secs").unwrap_or(WORLD_PATIENCE)).await
        }
        "world_leave" => l.world_leave(&session_arg(l, a)?, secs(a, "timeout_secs").unwrap_or(Duration::from_secs(60))).await,
        "agent_call" => {
            let id = session_arg(l, a)?;
            let params = a.get("params").cloned().unwrap_or_else(|| json!({}));
            let method = req(a, "method")?;
            if method == "create_world" {
                // Worlds are created by the launcher now (works on every version); keep the old method.
                let p = |k: &str| params.get(k).cloned();
                let opts = WorldOptions {
                    name: p("level_id").or_else(|| p("name")).and_then(|v| v.as_str().map(str::to_string)),
                    create: Some(true),
                    flat: p("flat").and_then(|v| v.as_bool()).unwrap_or(false),
                    seed: p("seed").and_then(|v| v.as_i64()),
                    game_mode: p("game_mode").and_then(|v| v.as_str().map(str::to_string)),
                };
                return l.world_enter(&id, opts, secs(a, "timeout_secs").unwrap_or(WORLD_PATIENCE)).await;
            }
            l.agent_call(&id, &method, params, secs(a, "timeout_secs").unwrap_or(Duration::from_secs(60))).await
        }
        "watch_start" => to(l.watch_start(&pack_arg(a)?, &profile_arg(a), s(a, "session")).await?),
        "watch_stop" => {
            let id = match s(a, "watch") {
                Some(w) => w,
                None => {
                    let dir = pack_arg(a)?;
                    let prof = profile_arg(a);
                    l.watches()
                        .into_iter()
                        .find(|w| util::same_path(Path::new(&w.pack_dir), &dir) && w.profile == prof)
                        .map(|w| w.id)
                        .ok_or_else(|| Error::NotFound("no watch for this pack/profile".into()))?
                }
            };
            to(l.watch_stop(&id)?)
        }
        "watches" => to(l.watches()),
        "watch_events" => to(l.watch_events(&req(a, "watch")?, u(a, "since"))?),
        "hot_apply" => to(l.hot_apply(&pack_arg(a)?, &profile_arg(a), s(a, "session").as_deref()).await),
        "export_pack" => {
            let format = crate::cfpack::PackFormat::parse(&s(a, "format").unwrap_or_else(|| "mrpack".into()))
                .ok_or_else(|| Error::Invalid("format must be mrpack or curseforge".into()))?;
            to(l.export_pack(&pack_arg(a)?, &profile_arg(a), format, s(a, "out").as_deref().map(Path::new)).await?)
        }
        "import_pack" => {
            let file = PathBuf::from(req(a, "file")?);
            let dir = match s(a, "dir") {
                Some(d) => PathBuf::from(d),
                None => {
                    let stem = file.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "imported".into());
                    crate::import::free_dir(&l.home().join("packs").join(util::safe_component(&stem)))
                }
            };
            let r = l.import_pack(&file, &dir, b(a, "resolve").unwrap_or(true)).await?;
            registry::remember_pack(&l.ctx.paths, Path::new(&r.pack_dir));
            to(r)
        }
        "export_mrpack" => to(l.export_mrpack(&pack_arg(a)?, &profile_arg(a), s(a, "out").as_deref().map(Path::new)).await?),
        "import_mrpack" => {
            let r = l.import_pack(Path::new(&req(a, "file")?), Path::new(&req(a, "dir")?), b(a, "resolve").unwrap_or(true)).await?;
            registry::remember_pack(&l.ctx.paths, Path::new(&r.pack_dir));
            to(r)
        }
        "activity" => to(registry::read_activity(&l.ctx.paths, u(a, "limit").unwrap_or(200) as usize, u(a, "since"), s(a, "tool").as_deref())),
        other => Err(Error::NotFound(format!("unknown tool '{other}' (see tools/list)"))),
    }
}

/// The graph a call is about: a pack's, or any folder / archive given as `path`.
async fn graph_arg(l: &Launcher, a: &Value) -> Result<std::sync::Arc<crate::graph::Graph>> {
    let refresh = b(a, "refresh").unwrap_or(false);
    match s(a, "path") {
        Some(p) => l.mod_graph_at(Path::new(&p), refresh).await,
        None => l.mod_graph(&pack_arg(a)?, &profile_arg(a), refresh).await,
    }
}

/// A pack of the list that cannot be read: its folder is gone, or `pack.toml` has a mistake in it.
fn broken_pack(dir: &str, e: &Error) -> (String, String) {
    let path = Path::new(dir);
    let name = path.file_name().map_or_else(|| dir.to_string(), |n| n.to_string_lossy().into_owned());
    let why = if path.join(crate::pack::PACK_FILE).exists() { e.to_string() } else { "the folder of this pack is gone or not reachable".into() };
    (name, why)
}

/// Everything an agent needs to get its bearings, with suggested next calls.
async fn overview(l: &Launcher) -> Result<Value> {
    let sessions: Vec<_> = l.sessions().into_iter().filter(|s| s.running).collect();
    let watches = l.watches();
    let mut next: Vec<String> = Vec::new();

    let mut packs = Vec::new();
    for dir in registry::known_packs(&l.ctx.paths) {
        let info = match l.pack_show(Path::new(&dir)) {
            Ok(i) => i,
            Err(e) => {
                let (name, error) = broken_pack(&dir, &e);
                packs.push(json!({"name": name, "dir": dir, "error": error}));
                continue;
            }
        };
        let running: Vec<&str> = sessions.iter().filter(|s| same(&s.pack_dir, &info.dir)).map(|s| s.id.as_str()).collect();
        if info.lock_stale {
            next.push(format!("resolve pack={} (pack.toml changed since the last resolve)", info.dir));
        }
        packs.push(json!({
            "name": info.name,
            "dir": info.dir,
            "minecraft": info.minecraft,
            "loader": info.loader,
            "profiles": info.profiles,
            "content": info.content.iter().filter(|c| c.top_level).count(),
            "lock": if info.lock_stale { "stale" } else { "synced" },
            "running": running,
            "watch": watches.iter().any(|w| same(&w.pack_dir, &info.dir)),
        }));
    }

    let mut games = Vec::new();
    for s in &sessions {
        let game = match s.agent_port {
            Some(_) => l.agent_call(&s.id, "status", json!({}), Duration::from_millis(1500)).await.ok().map(|st| {
                json!({
                    "title_screen": st["title_screen"], "in_world": st["in_world"], "world": st.get("level_id"),
                    "loading": st["loading"], "screen": st.get("screen_title"), "fps": st["fps"],
                })
            }),
            None => None,
        };
        games.push(json!({
            "session": s.id, "pack": s.pack_dir, "profile": s.profile, "minecraft": s.minecraft,
            "uptime_s": util::now_millis().saturating_sub(s.started_ms) / 1000,
            "agent": game.unwrap_or_else(|| json!(if s.agent_port.is_some() { "starting" } else { "off" })),
            "hotswap": s.hotswap_port.is_some(),
        }));
    }

    for (dir, profile) in l.launches_in_progress() {
        games.push(json!({"pack": dir, "profile": profile, "launching": true}));
    }

    let mut watch_list = Vec::new();
    for w in &watches {
        let last = l.watch_events(&w.id, None).ok().and_then(|e| e.into_iter().last());
        if let Some(e) = last.as_ref().filter(|e| e.action == "restart_needed") {
            if let Some(s) = sessions.iter().find(|s| same(&s.pack_dir, &w.pack_dir) && s.profile == w.profile && s.started_ms <= e.at_ms) {
                next.push(format!("restart session={} to apply: {}", s.id, e.restart_reasons.first().cloned().unwrap_or_default()));
            }
        }
        watch_list.push(json!({
            "watch": w.id, "pack": w.pack_dir, "profile": w.profile,
            "last": last.map(|e| json!({"seq": e.seq, "action": e.action, "paths": e.paths, "restart_reasons": e.restart_reasons, "error": e.error})),
        }));
    }

    let hour_ago = util::now_millis().saturating_sub(3_600_000);
    let errors: Vec<Value> = registry::read_activity(&l.ctx.paths, 200, Some(hour_ago), None)
        .into_iter()
        .filter(|e| e.status == "error")
        .take(5)
        .map(|e| json!({"tool": e.tool, "pack": e.pack, "code": e.error_code, "error": e.error, "at_ms": e.ts}))
        .collect();

    if packs.is_empty() {
        next.push("pack_init name=<name> minecraft=1.21.1 (or import_pack file=<.mrpack|.zip>) to create a pack".into());
    } else if sessions.is_empty() {
        next.push("launch pack=<dir> to play, or smoke_test pack=<dir> profile=test to check it starts".into());
    }
    if !errors.is_empty() {
        next.push("diagnose pack=<dir> explains a failed launch; help topic=errors for the others".into());
    }
    next.push("help for the tool map; help topic=workflows for common sequences".into());

    Ok(json!({"packs": packs, "games": games, "watches": watch_list, "recent_errors": errors, "next": next}))
}

/// Known packs in the shape the desktop UI uses.
fn pack_list(l: &Launcher) -> Result<Value> {
    let watches = l.watches();
    let sessions = l.sessions();
    let mut out = Vec::new();
    for dir in registry::known_packs(&l.ctx.paths) {
        let info = match l.pack_show(Path::new(&dir)) {
            Ok(i) => i,
            Err(e) => {
                let (name, error) = broken_pack(&dir, &e);
                out.push(json!({
                    "id": dir, "path": dir, "name": name, "error": error,
                    "minecraft": "", "loader": "vanilla", "loaderVersion": "", "profiles": [DEFAULT_PROFILE], "lock": "stale",
                    "watch": false, "running": [], "hotswap": false, "restartPolicy": "ask", "configReload": "restart",
                }));
                continue;
            }
        };
        let running = sessions.iter().filter(|s| s.running && same(&s.pack_dir, &info.dir)).map(|s| s.id.clone()).collect::<Vec<_>>();
        out.push(json!({
            "id": info.dir,
            "path": info.dir,
            "name": info.name,
            "minecraft": info.minecraft,
            "loader": info.loader,
            "loaderVersion": info.loader_version.clone().unwrap_or(info.loader_version_spec.clone()),
            "profiles": info.profiles,
            "lock": if info.lock_stale { "stale" } else { "synced" },
            "watch": watches.iter().any(|w| same(&w.pack_dir, &info.dir)),
            "running": running,
            "hotswap": info.pack.pointer("/dev/hotswap").and_then(|v| v.as_bool()).unwrap_or(false),
            "restartPolicy": info.pack.pointer("/dev/restart").and_then(|v| v.as_str()).unwrap_or("ask"),
            "configReload": info.pack.pointer("/dev/config_reload").and_then(|v| v.as_str()).unwrap_or("restart"),
        }));
    }
    Ok(Value::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pack_delete_removes_managed_folders_and_only_forgets_others() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path()).unwrap();
        let cx = CallContext::new("test");

        let managed = call(&l, "pack_init", json!({"name": "doomed", "minecraft": "1.21.1"}), &cx).await.unwrap();
        let managed = PathBuf::from(managed["dir"].as_str().unwrap());
        let other = call(&l, "pack_init", json!({"dir": outside.path().display().to_string(), "name": "mine", "minecraft": "1.21.1"}), &cx).await.unwrap();
        let other = PathBuf::from(other["dir"].as_str().unwrap());
        assert_eq!(pack_list(&l).unwrap().as_array().unwrap().len(), 2);

        // A pack outside <home>/packs never has its folder deleted.
        let err = call(&l, "pack_delete", json!({"pack": other.display().to_string(), "files": true}), &cx).await.unwrap_err();
        assert_eq!(err.code(), "invalid");
        assert!(other.join(crate::pack::PACK_FILE).exists());
        assert_eq!(pack_list(&l).unwrap().as_array().unwrap().len(), 2);

        let r = call(&l, "pack_delete", json!({"pack": other.display().to_string()}), &cx).await.unwrap();
        assert_eq!(r["removed"], true);
        assert!(other.join(crate::pack::PACK_FILE).exists(), "files=false keeps the folder");

        let r = call(&l, "pack_delete", json!({"pack": managed.display().to_string(), "files": true}), &cx).await.unwrap();
        assert_eq!(r["files_deleted"], true);
        assert!(!managed.exists());
        assert!(pack_list(&l).unwrap().as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn content_is_removed_where_it_is_listed() {
        let home = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path()).unwrap();
        let cx = CallContext::new("test");
        let dir = call(&l, "pack_init", json!({"name": "p", "minecraft": "1.21.1"}), &cx).await.unwrap()["dir"].as_str().unwrap().to_string();
        let file = Path::new(&dir).join(crate::pack::PACK_FILE);
        let base = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{base}\n[[mods]]\nid = \"lithium\"\n\n[[profiles.dev.mods]]\nid = \"spark\"\n\n[profiles.other]\n")).unwrap();
        let entry = |id: &str, name: &str, deps: &str| format!("[[entry]]\nkey = \"modrinth:{id}\"\nsource = \"modrinth\"\nkind = \"mod\"\nproject_id = \"{id}\"\nname = \"{name}\"\nfilename = \"{id}.jar\"\ndeps = [{deps}]\n");
        let lock = format!("lock_version = 2\ninputs = \"\"\nminecraft = \"1.21.1\"\nloader = \"fabric\"\nloader_version = \"\"\n{}{}", entry("lithium", "Lithium", "\"modrinth:api\""), entry("api", "The API", ""));
        std::fs::write(Path::new(&dir).join(crate::pack::lock::LOCK_FILE), lock).unwrap();
        let remove = |args: Value| {
            let (l, cx, mut args) = (&l, &cx, args);
            args["pack"] = json!(dir);
            args["resolve"] = json!(false);
            async move { call(l, "pack_remove", args, cx).await }
        };

        // A dependency is not listed anywhere; whoever needs it is named.
        let err = remove(json!({"id": "api"})).await.unwrap_err();
        assert!(err.code() == "invalid" && err.to_string().contains("because Lithium needs it"), "{err}");
        assert_eq!(remove(json!({"id": "nothing"})).await.unwrap_err().code(), "not_found");
        // Only what the profile itself lists.
        assert_eq!(remove(json!({"id": "lithium", "profile": "dev"})).await.unwrap_err().code(), "not_found");

        assert_eq!(remove(json!({"id": "spark"})).await.unwrap()["removed"], 1);
        let left = std::fs::read_to_string(&file).unwrap();
        assert!(!left.contains("spark") && left.contains("lithium"), "{left}");
        assert_eq!(remove(json!({"id": "lithium"})).await.unwrap()["removed"], 1);
    }

    /// The app names content by the key of its lock entry.
    #[tokio::test]
    async fn content_is_removed_by_its_key() {
        let home = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path()).unwrap();
        let cx = CallContext::new("test");
        let dir = call(&l, "pack_init", json!({"name": "p", "minecraft": "1.21.1"}), &cx).await.unwrap()["dir"].as_str().unwrap().to_string();
        let dir = Path::new(&dir);
        let mods = [
            "source = \"url\"\nurl = \"https://example.com/get/Some%20Mod.jar\"",
            "source = \"url\"\nurl = \"https://example.com/download?id=5\"",
            "source = \"file\"\npath = \"../dev/build/libs/mine.jar\"",
            "id = \"two\"\nversion = \"1.0\"",
            "id = \"two\"\nversion = \"2.0\"",
        ];
        let file = dir.join(crate::pack::PACK_FILE);
        let base = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{base}\n{}", mods.map(|m| format!("[[mods]]\n{m}\n")).join("\n"))).unwrap();
        let asked: Vec<String> = Pack::load(dir).unwrap().file.mods.iter().map(|m| m.resolution_fingerprint()).collect();
        let entry = |key: &str, id: &str, filename: &str, more: &str, asked: &str| {
            let source = key.split(':').next().unwrap();
            format!("[[entry]]\nkey = \"{key}\"\nsource = \"{source}\"\nkind = \"mod\"\nproject_id = \"{id}\"\nname = \"{filename}\"\nfilename = \"{filename}\"\n{more}\nrequested_by = [\"{asked}\"]\n")
        };
        let entries = [
            entry("url:Some Mod.jar", "Some Mod.jar", "Some Mod.jar", "url = \"https://example.com/get/Some%20Mod.jar\"", &asked[0]),
            entry("url:download.jar", "download.jar", "download.jar", "url = \"https://example.com/download?id=5\"", &asked[1]),
            entry("file:../dev/build/libs/mine.jar", "../dev/build/libs/mine.jar", "mine.jar", "path = \"../dev/build/libs/mine.jar\"", &asked[2]),
            entry("modrinth:AAbb", "AAbb", "two-1.jar", "slug = \"two\"\nversion_id = \"v1\"", &asked[3]),
            entry("modrinth:AAbb#v2", "AAbb", "two-2.jar", "slug = \"two\"\nversion_id = \"v2\"", &asked[4]),
        ];
        let lock = format!("lock_version = 2\ninputs = \"\"\nminecraft = \"1.21.1\"\nloader = \"fabric\"\nloader_version = \"\"\n{}", entries.join(""));
        std::fs::write(dir.join(crate::pack::lock::LOCK_FILE), lock).unwrap();
        let remove = async |id: &str| call(&l, "pack_remove", json!({"pack": dir, "id": id, "resolve": false}), &cx).await.map(|r| r["removed"].clone());
        let text = || std::fs::read_to_string(&file).unwrap();

        // Of two versions of a project only the one that is meant.
        assert_eq!(remove("modrinth:AAbb#v2").await.unwrap(), 1);
        assert!(text().contains("\"1.0\"") && !text().contains("\"2.0\""), "{}", text());
        // By the project's name all of it.
        assert_eq!(remove("two").await.unwrap(), 1);
        assert_eq!(remove("url:download.jar").await.unwrap(), 1);
        assert!(text().contains("Some%20Mod") && !text().contains("id=5"), "{}", text());
        assert_eq!(remove("Some Mod.jar").await.unwrap(), 1);
        assert_eq!(remove("file:../dev/build/libs/mine.jar").await.unwrap(), 1);
        assert!(Pack::load(dir).unwrap().file.mods.is_empty(), "{}", text());
    }

    /// Every advertised tool is in exactly one help group, every group entry is a real tool, and
    /// the advertised list is the short form.
    /// What a call needs on the stack. The futures of everything a tool waits for are part of its own, so
    /// those of the large ones are put on the heap; a thread has 2 MB, and debug builds copy these around.
    #[tokio::test]
    async fn calls_fit_on_the_stack() {
        let home = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path()).unwrap();
        let a = json!({});
        let d = Path::new("x");
        let sizes = [
            ("dispatch", std::mem::size_of_val(&dispatch(&l, "help", &a))),
            ("launch", std::mem::size_of_val(&l.launch(d, LaunchOptions::default()))),
            ("smoke_test", std::mem::size_of_val(&l.smoke_test(d, SmokeOptions::default()))),
            ("resolve", std::mem::size_of_val(&l.resolve(d, UpdatePolicy::default()))),
            ("doctor", std::mem::size_of_val(&l.doctor(d, DoctorOptions::default()))),
            ("restore", std::mem::size_of_val(&l.history_restore(d, "x", history::What::default()))),
            ("bisect", std::mem::size_of_val(&l.bisect_start(d, bisect::BisectOptions::default(), true))),
        ];
        assert!(sizes.iter().all(|(_, n)| *n < 16_000), "{sizes:?}");
    }

    #[test]
    fn help_groups_cover_every_tool() {
        let names: Vec<String> = definitions().iter().map(|d| d["name"].as_str().unwrap().to_string()).collect();
        for n in &names {
            let n_groups = guide::GROUPS.iter().filter(|(_, _, tools)| tools.contains(&n.as_str())).count();
            assert_eq!(n_groups, 1, "tool {n} must be in exactly one help group");
        }
        for (_, _, tools) in guide::GROUPS {
            for t in *tools {
                assert!(names.iter().any(|n| n == t), "help group lists unknown tool {t}");
            }
        }
        for (alias, target) in guide::ALIASES {
            assert!(!names.iter().any(|n| n == alias), "alias {alias} must not be advertised");
            assert!(names.iter().any(|n| n == target));
        }
        let advertised: usize = definitions().iter().map(|d| d["description"].as_str().unwrap().len()).sum();
        let full: usize = all_definitions().iter().map(|d| d["description"].as_str().unwrap().len()).sum();
        assert!(advertised < full, "tools/list should carry the short descriptions");
    }

    #[tokio::test]
    async fn help_overview_and_compact_results_for_agents() {
        let home = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path()).unwrap();
        let mcp = CallContext::new("mcp");

        let map = call(&l, "help", json!({}), &mcp).await.unwrap();
        assert!(map["groups"].as_array().unwrap().len() >= 5);
        let one = call(&l, "help", json!({"tool": "pack_set"}), &mcp).await.unwrap();
        assert!(one["description"].as_str().unwrap().contains("dev.hotswap"), "help tool= gives the full text");
        assert!(one["arguments"]["path"].is_object());
        let alias = call(&l, "help", json!({"tool": "export_mrpack"}), &mcp).await.unwrap();
        assert_eq!(alias["tool"], "export_pack");
        let topic = call(&l, "help", json!({"topic": "hot-reload"}), &mcp).await.unwrap();
        assert!(topic["text"].as_str().unwrap().contains("restart_needed"));
        let err = call(&l, "help", json!({"topic": "nope"}), &mcp).await.unwrap_err();
        assert_eq!(err.code(), "not_found");

        let empty = call(&l, "overview", json!({}), &mcp).await.unwrap();
        assert!(empty["next"][0].as_str().unwrap().starts_with("pack_init"), "{empty}");
        call(&l, "pack_init", json!({"name": "o", "minecraft": "1.21.1", "loader": "vanilla"}), &mcp).await.unwrap();
        let one_pack = call(&l, "overview", json!({}), &mcp).await.unwrap();
        assert_eq!(one_pack["packs"][0]["name"], "o");
        assert!(one_pack["next"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().starts_with("launch")));

        // Hints for common mistakes.
        let e = call(&l, "stop", json!({"session": "s-nope"}), &mcp).await.unwrap_err();
        assert!(error_hint("stop", &e).unwrap().contains("overview"), "{e}");
        let e = Error::Invalid("x".into());
        assert_eq!(error_hint("pack_set", &e).unwrap(), "help tool=pack_set shows the arguments");
    }

    #[test]
    fn arguments_a_tool_does_not_have() {
        let wrong = |tool: &str, args: Value| check_names(tool, &args).unwrap_err().to_string();
        assert!(wrong("launch", json!({"pack": "p", "profil": "x"})).contains("did you mean `profile`?"));
        assert!(wrong("pack_list", json!({"pak": 1})).contains("takes no arguments"));
        assert!(wrong("smoke_test", json!({"pack": "p", "world": {"mode": "survival"}})).contains("`world` of smoke_test has no argument `mode`"));
        assert!(wrong("launch", json!(["p"])).contains("must be a JSON object"));
        for (tool, good) in [
            ("smoke_test", json!({"pack": "p", "world": {"game_mode": "survival"}, "commands": ["say hi"]})),
            ("launch", json!({"packId": "p", "detail": true})),
            // Free parameters stay free.
            ("agent_call", json!({"method": "status", "params": {"anything": 1}})),
            ("pack_set", json!({"pack": "p", "path": "options", "value": {"fov": 1}})),
        ] {
            check_names(tool, &good).unwrap();
        }
        let opts: SmokeOptions = from(&json!({"pack": "p", "world": "my world", "commands": "say hi"})).unwrap();
        assert_eq!((opts.world.unwrap().name.as_deref(), opts.commands), (Some("my world"), vec!["say hi".to_string()]));
        assert!(from::<SmokeOptions>(&json!({"world": true})).unwrap().world.is_some());
        assert!(from::<SmokeOptions>(&json!({"world": null})).unwrap().world.is_none());
        assert_eq!(names(&json!({"ids": "sodium, lithium"}), "ids").unwrap(), ["sodium", "lithium"]);
        assert_eq!(names(&json!({"ids": ["sodium", 238222]}), "ids").unwrap(), ["sodium", "238222"]);
    }

    /// A pack that cannot be read is still in the list, with the reason.
    #[tokio::test]
    async fn broken_packs_stay_visible() {
        let home = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path()).unwrap();
        let cx = CallContext::new("test");
        let dir = PathBuf::from(call(&l, "pack_init", json!({"name": "b", "minecraft": "1.21.1"}), &cx).await.unwrap()["dir"].as_str().unwrap());
        std::fs::write(dir.join(crate::pack::PACK_FILE), "[pack]\nname = ").unwrap();
        let list = pack_list(&l).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
        assert!(list[0]["error"].as_str().is_some_and(|e| !e.is_empty()), "{list}");
        let e = call(&l, "check", json!({"pack": dir.display().to_string()}), &cx).await.unwrap_err();
        assert!(e.to_string().contains("pack.toml") || e.code() == "toml", "{} {e}", e.code());
    }

    /// What the watcher relies on: why a restart is needed, holding mod jars back while a game
    /// runs, and local mods being copies (rebuilding the source must not touch the instance).
    #[tokio::test]
    async fn sync_reports_restart_reasons_and_holds_mods() {
        use std::io::Write;
        let home = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path()).unwrap();
        let cx = CallContext::new("test");
        let jar_at = |path: &Path, body: &[u8]| {
            let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
            z.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(br#"{"schemaVersion":1,"id":"devmod","version":"1.0.0"}"#).unwrap();
            z.start_file("dev/Mod.class", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(body).unwrap();
            z.finish().unwrap();
        };
        let dir = PathBuf::from(
            call(&l, "pack_init", json!({"name": "dev", "minecraft": "1.21.1", "loader": "vanilla"}), &cx).await.unwrap()["dir"]
                .as_str()
                .unwrap(),
        );
        let src = home.path().join("devmod.jar");
        jar_at(&src, b"v1");
        call(&l, "pack_add", json!({"pack": dir.display().to_string(), "source": "file", "path": src.display().to_string(), "kind": "mod", "check": false}), &cx)
            .await
            .unwrap();

        let pack = Pack::load(&dir).unwrap();
        let (lock, _) = l.ensure_lock(&pack).await.unwrap();
        let first = crate::instance::sync(&l.ctx, &pack, &lock, "default", Some(false), false).await.unwrap();
        assert!(first.errors.is_empty(), "{:?}", first.errors);
        let inst_jar = crate::paths::instance_dir(&dir, "default").join("mods").join("devmod.jar");
        let original = std::fs::read(&inst_jar).unwrap();

        // Rebuild the mod in place: the instance keeps its own copy.
        jar_at(&src, b"v2");
        assert_eq!(std::fs::read(&inst_jar).unwrap(), original, "local mods must be copied, not hard-linked");

        let (lock, _) = l.ensure_lock(&pack).await.unwrap();
        let plan = crate::instance::sync(&l.ctx, &pack, &lock, "default", Some(false), true).await.unwrap();
        assert!(plan.restart_required);
        assert_eq!(plan.mod_changes.len(), 1);
        assert_eq!(plan.mod_changes[0].status, "updated");
        assert!(plan.restart_reasons.iter().any(|r| r.starts_with("mods changed")), "{:?}", plan.restart_reasons);

        // Held: nothing else needs a restart, the jar is untouched and still pending afterwards.
        let held = crate::instance::sync_opts(&l.ctx, &pack, &lock, "default", Some(false), false, true).await.unwrap();
        assert!(!held.restart_required, "{:?}", held.restart_reasons);
        assert_eq!(held.held.len(), 1);
        assert_eq!(std::fs::read(&inst_jar).unwrap(), original);
        let again = crate::instance::sync(&l.ctx, &pack, &lock, "default", Some(false), true).await.unwrap();
        assert_eq!(again.mod_changes.len(), 1, "a held change stays pending");

        // A normal sync (e.g. at launch) applies it.
        crate::instance::sync(&l.ctx, &pack, &lock, "default", Some(false), false).await.unwrap();
        assert_ne!(std::fs::read(&inst_jar).unwrap(), original);
    }
}
