//! Agent ergonomics: a cheap map of the tool surface (`help`), on-demand docs, hints on errors,
//! and compact results — so an agent can find what it needs without loading every detail.
//!
//! `tools/list` carries one-sentence descriptions; the full text, arguments and examples come
//! from `help tool=<name>`, and workflows/settings/error advice from `help topic=<name>`.

use serde_json::{json, Value};

use crate::error::Error;

/// Tool groups, in the order an agent typically needs them. Every advertised tool is in exactly
/// one group (enforced by a test).
pub const GROUPS: &[(&str, &str, &[&str])] = &[
    ("start", "Orient yourself", &["overview", "help", "app_info", "activity"]),
    ("packs", "Packs", &["pack_list", "pack_init", "pack_show", "pack_delete", "pack_forget", "open_folder", "import_pack", "export_pack"]),
    ("settings", "Pack settings", &["pack_get", "pack_set", "pack_unset", "profile_show", "config_get", "config_set", "shared_settings"]),
    ("content", "Mods and content", &["search_mods", "mod_versions", "pack_add", "pack_remove", "update", "check_updates", "resolve"]),
    ("check", "Check and repair", &["check", "doctor", "diagnose", "repair", "sync", "install"]),
    ("insight", "Mod graph and runtime diagnostics", &["mod_graph", "mod_usage", "runtime_report", "runtime_sample", "memory_check", "benchmark_start", "benchmark_results", "benchmark_stop"]),
    ("history", "Snapshots and worlds", &["history_list", "history_diff", "history_save", "history_restore", "history_delete", "worlds", "world_check"]),
    ("bisect", "Find what breaks the game", &["bisect_start", "bisect_status", "bisect_answer", "bisect_stop"]),
    ("server", "Dedicated server", &["server_export", "server_sync", "server_test", "server_test_stop", "servers"]),
    ("run", "Run the game", &["launch", "stop", "restart", "sessions", "session_status", "wait_ready", "logs", "smoke_test"]),
    ("game", "In-game (needs the agent)", &["world_enter", "world_leave", "game_command", "screenshot", "reload", "agent_call"]),
    ("hot", "Hot reload", &["watch_start", "watch_stop", "watches", "watch_events", "hot_apply"]),
    ("versions", "Version catalogs", &["minecraft_versions", "loader_versions"]),
];

/// Old names that still work but are not advertised.
pub const ALIASES: &[(&str, &str)] =
    &[("agent_status", "session_status"), ("export_mrpack", "export_pack"), ("import_mrpack", "import_pack")];

/// First sentence of a description (what `tools/list` shows).
pub fn summary(desc: &str) -> String {
    // A sentence ends at ". " / ".\n" that is not inside parentheses (e.g. "(e.g. jvm.memory)").
    let mut depth = 0i32;
    let b = desc.as_bytes();
    for (i, c) in desc.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            '.' if depth <= 0 && b.get(i + 1).is_none_or(|n| *n == b' ' || *n == b'\n') => {
                let s = &desc[..=i];
                // Skip abbreviations like "e.g." / "i.e.".
                if !(s.ends_with("e.g.") || s.ends_with("i.e.") || s.ends_with("etc.")) {
                    return s.to_string();
                }
            }
            _ => {}
        }
    }
    desc.to_string()
}

const TOPICS: &[(&str, &str)] = &[
    (
        "workflows",
        "Common workflows (call the tools in this order):
- Orient: overview — packs, running games, watches, pending restarts, recent errors and suggested next calls.
- New pack: pack_init name=… minecraft=1.21.1 [loader=fabric|quilt|forge|neoforge|vanilla] → search_mods query=… pack=… → pack_add pack=… id=<slug> (dependencies are added automatically) → check pack=… → smoke_test pack=… profile=test.
- Import/share: import_pack file=x.mrpack|x.zip → look at `ready`, `todo` and `warnings` of the result → launch; export_pack pack=… format=mrpack|curseforge out=….
- Files that authors only offer on their website (error manual_download): the error lists names and pages; a person downloads them into the Downloads folder or <pack>/manual (mcpack recognizes them by their hash), then launch again. allow_missing=true starts without them.
- Play/test: launch pack=… [profile] [world=<level id>] (wait=true waits for the title screen) → session_status / logs tail=50 → stop (the game saves and closes itself, which can take a minute in a big world; a launch that still downloads is cancelled).
- Something broke: diagnose pack=… (log + crash report → problems with fixes) → doctor pack=… (applies fixes, also for the last crash; smoke=true launches the game as well) → check pack=…. repair pack=… replaces damaged files (corrupt jar, broken Java).
- It worked before, and nothing explains the crash: bisect_start pack=… finds the change that did it. What has changed: history_diff pack=… from=good. Back to how it was: history_restore pack=… id=good. See help topic=history.
- Before a mod is taken out or the version changes: world_check pack=… without=[<mod>] says what would vanish from the worlds. See help topic=worlds.
- A server for the pack: server_export → server_test → server_sync. See help topic=server.
- What a shader or resource pack costs: benchmark_start pack=…. See help topic=benchmark.
- Is a mod needed / who uses it: mod_usage pack=… (all mods) or mod=<id>; mod_graph for the whole picture. See help topic=insight.
- Lag, slow start, memory: play (launch), then runtime_report pack=…; while it lags runtime_sample; memory_check twice. See help topic=insight.
- Change a setting: help topic=pack-settings, then pack_set pack=… path=jvm.memory value=\"6G\".
- Pick a version: mod_versions id=<slug> pack=… → pack_add pack=… id=<slug> version=<version_number> (re-adding pins it); update pack=… ids=[slug] goes back to latest.
- In-game automation: launch → wait_ready → world_enter name=test flat=true (creates or joins) → game_command command=\"time set day\" → screenshot.
- Dev loop (mods/resources you are editing): launch → watch_start pack=… → edit files → watch_events watch=<id> since=<seq>. See help topic=hot-reload.",
    ),
    (
        "pack-settings",
        "pack_set / pack_get / pack_unset paths into pack.toml (comments are kept; invalid results are rejected):
- pack.name, pack.minecraft, pack.loader.kind (fabric|quilt|forge|neoforge|vanilla), pack.loader.version (\"latest\" = recommended/stable, or exact)
- jvm.memory (\"4G\"; without it mcpack chooses by the number of mods and the computer's memory), jvm.min_memory, jvm.args ([..]), jvm.game_args, jvm.java (path to a Java), jvm.width, jvm.height
- options.<key> — options.txt, e.g. options.renderDistance = 12, options.guiScale
- config.\"<file>\".<key> — patch a mod config (json/toml/properties/txt), e.g. config.\"config/sodium-options.json\".\"quality.weather_quality\" = \"FAST\"
- mods — prefer pack_add/pack_remove; mods[0].version pins an entry
- profiles.<p>.extends | agent (bool) | options.* | config.* | jvm.* | mods | disable ([ids]) | username — profiles overlay the base pack
- dev.restart (ask|auto), dev.config_reload (restart|resources|none), dev.hotswap (bool), dev.debounce_ms, dev.no_automation_defaults
Global launcher settings (not per pack): config_get / config_set key=curseforge_api_key|username|java_path|download_concurrency|history_limit|share_settings value=….
- history_limit: automatic snapshots kept for each pack (default 40; 0 = no history).
- share_settings = true: keys, sound, language, sensitivity and the like are the same in all packs: what is changed in one game is there in the next one that starts. What a pack sets under [options] stays its own. shared_settings shows them, or takes them from one pack.",
    ),
    (
        "hot-reload",
        "watch_start pack=… [profile] watches the pack (and local `source = \"file\"` mods) and applies each change to the running game:
- resource packs / data packs: reloaded live (action live_reload);
- configs: restart, or live with dev.config_reload = \"resources\" (mods that reload configs with F3+T);
- a rebuilt mod with dev.hotswap = true (set before launching): changed method bodies are hot-swapped over the JVM debug agent (action hotswapped). New classes, mixins, mod metadata (fabric.mod.json, mods.toml…), added/removed mods, or (on a standard JVM) new methods/fields need a restart; hotswap_failed says why;
- anything needing a restart: action restart_needed with restart_reasons (dev.restart = \"ask\", the default) — call restart session=… to apply; with dev.restart = \"auto\" it restarts and rejoins the world (action restarted).
Read results with watch_events watch=<id> since=<last seq>. hot_apply applies the current state once without watching. A game started by another process cannot be hot-swapped from here.",
    ),
    (
        "insight",
        "Mod graph (static, no game needed; pack=… or path=<instance folder or modpack zip of any launcher>):
- mod_usage: verdict per mod — required (another mod does not load without it), used (recipes, tags, scripts or code build on it), optional (only optional support or config mentions), unused. mod=<id> gives who uses it, what it uses, the evidence, what breaks without it. `unused` only means no other mod needs it: it may still be the reason to play the pack.
- mod_usage find=<text>: who adds, makes and uses an item, recipe, tag or config.
- mod_graph: all nodes, relations, issues and insights; out=x.graphml|.dot|.csv|.json|.trace.json for other tools.
Runtime (needs a game launched by mcpack with the agent, the default):
- runtime_report: the latest game — also after a crash. phases[].threads: core_pct (100 = one core full), who is behind it (mods), hot methods, waits. phases[].mods: own_ms is the mod's code, called_ms the Minecraft/library code it caused. memory.trend: steady | growing | tight | unknown (under 5 minutes).
- Read it like this: Render thread near 100% → its top mods cost FPS; waits mostly in graphics card → shaders, resolution, render distance; Server thread near 100% → tick lag; high gc_pct or trend tight → more jvm.memory.
- runtime_sample seconds=10 while it lags shows that moment only.
- memory_check now and again after 5+ minutes of standing still: growing objects of one mod, or old_world_kept after changing worlds, is a leak.",
    ),
    (
        "history",
        "Every launch, and every change made with mcpack, leaves a snapshot of the pack: pack.toml, pack.lock, mods, configs, options. A file is stored once, so it costs almost nothing.
- history_list pack=…: newest first, with the `reason`, what it changed, and played.outcome (ok: the game came to its menu with exactly this state; crashed; failed: an error screen).
- history_diff from=<id|good|latest> [to=now]: mods with their versions, and for every config the settings (keys: key, from, to) and lines that are different. file=<part of a path> shows a file completely.
- history_restore id=<id|good>: back to it. only=[\"run/default/config/x.toml\"] for single files; worlds=true also brings back the worlds in it, or as the next later snapshot has them. The state before is kept first: `undo` is its id.
- history_save label=… worlds=[<folder> or \"*\"]: keep the state of now, with worlds. These are never removed automatically.
Find the change that broke the game:
- bisect_start pack=… compares with the last snapshot that worked, and starts throw-away copies of the pack with halves of the changes until the culprit is left: a mod, a config file, or several that only fail together. good=<id> compares with another one, good=none searches among all mods.
- Broken means that the game does not come to its menu. enter_world=true or world=<folder> (a copy of it) for crashes that only happen in a world, play_secs=… if it takes a while there.
- manual=true for what is no crash: a person looks at each game and says so with bisect_answer outcome=good|bad|skip.
- It takes about log2(n)+2 launches; one that was stopped goes on with resume=true. Nothing in the pack is changed: take the culprit out with pack_remove, pin the old version with pack_add version=…, or history_restore with `only`.",
    ),
    (
        "worlds",
        "A world keeps what a mod added only as long as that mod is there, and a newer Minecraft converts a world for good.
- worlds pack=…: each one with the version and the mods it was last played with; `risk` says why opening it now would change it for good.
- world_check pack=… [world=…]: reads level.dat and every chunk, chest and inventory, compares that with what the installed mods add, and lists for each mod which blocks, items, entities and dimensions would vanish, and how many. without=[<ids, slugs or files of mods>] answers it before they are removed. Nothing is written.
- launch ask_worlds=true fails with worlds_at_risk instead of starting a game that would change a world. Ask the player, then launch without it. Without ask_worlds the game starts; the worlds are kept in the history first, and the result has a warning.
- To change the version of a pack somebody plays: pack_set path=pack.minecraft → world_check → launch. The worlds are kept right before they are converted. If it was no good idea: history_restore id=<the last one on the old version> worlds=true brings back the old version together with them.",
    ),
    (
        "server",
        "A dedicated server from a pack:
- server_export pack=… writes <pack>/server: docker-compose.yml, start.sh, start.bat, a README, and data/ with mods, configs, scripts and data packs. Mods that only players need are left out; `mods` says why for each one, and `unsure` where nobody says. server.include and server.exclude in pack.toml (lists of ids) overrule that.
- accept_eula=true only when the person who runs the server has said that they accept https://aka.ms/MinecraftEULA.
- server_test pack=… accept_eula=true starts it once in a throw-away folder and sees whether players could join. fix=true leaves out mods that turn out to be for players only, and tries again. server_test_stop ends it.
- server_sync pack=… target=<folder, user@host:/folder or ssh://user@host:port/folder> dry_run=true first, and show the person what would happen. Mods go to the server; configs go both ways, by what has changed since the last time. What changed on both sides is in `conflicts` until prefer=pack|server. setup=true puts a new server there. Worlds, players and logs are never touched. ssh never asks: the key has to work and the host has to be known.
- servers pack=…: where it was synced to.",
    ),
    (
        "benchmark",
        "benchmark_start pack=… measures the game without packs and then with each shader and resource pack, in the same view of the same world (world=<folder>: a copy of that one, where its player stands), in a throw-away copy with the player's settings. A game window opens for some minutes, and the computer should have nothing else to do.
- rows: fps (average), low (average of the slowest 1 % of the frames: stutter), median_ms, p99_ms, change (-0.4 = 40 % fewer frames than without), vram_mb of the whole graphics card (NVIDIA), more_vram_mb compared with no pack (NVIDIA and AMD; other cards do not say).
- noise: how far apart two measurements of the same game were. A change that is not bigger says nothing.
- Shaders need Iris or OptiFine in the pack. packs=[…] for some of them, seconds=… for longer measurements.
- This is about packs; which mod costs how much is in runtime_report.",
    ),
    (
        "testing",
        "smoke_test pack=… [profile=test] [timeout_secs] [world={\"name\":\"test\",\"flat\":true}] [commands=[\"time set day\"]] [screenshot=true] launches, waits for the title screen (optionally enters a world, runs commands, takes a screenshot), stops, and returns `passed` and `outcome` (passed | launch_failed | load_failed: an error screen instead of the title screen | crashed | timeout | world_failed) with a diagnosis on failure. keep_running=true leaves the game up for more calls. For a running game: wait_ready, session_status (agent: title_screen, in_world, fps…), logs grep=… tail=…, screenshot. Use a `test` profile (pack_init creates one) with low render distance for speed.",
    ),
    (
        "errors",
        "Errors are {code, message, hint?}. Codes and what to do:
- not_found: wrong id/slug/session/pack — search_mods, sessions, pack_list or overview to find the right one.
- invalid: bad arguments — help tool=<name>.
- resolve: no compatible version (Minecraft/loader mismatch) — mod_versions id=… pack=… to see what exists.
- launch: the game failed to start or crashed — diagnose pack=…, then doctor pack=….
- manual_download: files that only a person can download are missing — the message lists them with their pages; help topic=workflows says how to go on.
- agent: the in-game agent is not reachable or the action needs a world — session_status; world_enter for world commands.
- worlds_at_risk (launch with ask_worlds=true): the game would change worlds for good; details.worlds lists them — ask the player, then launch without ask_worlds. See help topic=worlds.
- config: missing configuration (e.g. CurseForge key) — config_set.
- cancelled: somebody stopped it before it was done (stop also cancels a launch that still downloads).
- interrupted (only in activity): the program that did it ended before it was done.
- http / io / hash_mismatch: network or disk problems — retry; check disk space.",
    ),
    (
        "results",
        "Results over MCP are compact: arrays longer than 25 items are cut (with a note of how many were left out) and null fields are dropped. Pass detail=true to any tool for the full result. Prefer narrow calls: logs tail=…/grep=…, pack_get path=…, profile_show for one profile, watch_events since=….",
    ),
];

/// `help`: the map (no arguments), a topic, or one tool's full description and arguments.
pub fn help(args: &Value, defs: &[Value]) -> Result<Value, Error> {
    let find = |name: &str| defs.iter().find(|d| d["name"] == name).cloned();
    if let Some(tool) = args.get("tool").and_then(|v| v.as_str()) {
        let name = ALIASES.iter().find(|(a, _)| *a == tool).map(|(_, t)| *t).unwrap_or(tool);
        let d = find(name).ok_or_else(|| Error::NotFound(format!("no tool '{tool}' (call help for the list)")))?;
        let group = GROUPS.iter().find(|(_, _, tools)| tools.contains(&name)).map(|(_, title, _)| *title);
        return Ok(json!({
            "tool": name,
            "group": group,
            "description": d["description"],
            "arguments": d["inputSchema"]["properties"],
            "required": d["inputSchema"]["required"],
        }));
    }
    if let Some(topic) = args.get("topic").and_then(|v| v.as_str()) {
        let (_, text) = TOPICS
            .iter()
            .find(|(t, _)| *t == topic)
            .ok_or_else(|| Error::NotFound(format!("no topic '{topic}'; topics: {}", topic_names().join(", "))))?;
        return Ok(json!({"topic": topic, "text": text}));
    }
    let groups: Vec<Value> = GROUPS
        .iter()
        .map(|(_, title, tools)| {
            let list: serde_json::Map<String, Value> = tools
                .iter()
                .map(|t| (t.to_string(), json!(find(t).and_then(|d| d["description"].as_str().map(summary)).unwrap_or_default())))
                .collect();
            json!({"group": title, "tools": list})
        })
        .collect();
    Ok(json!({
        "how": "help tool=<name> for a tool's full description and arguments; help topic=<name> for a guide. Start a task with overview.",
        "topics": topic_names(),
        "groups": groups,
    }))
}

pub(crate) fn topic_names() -> Vec<&'static str> {
    TOPICS.iter().map(|(t, _)| *t).collect()
}

/// A short suggestion for what to call after this error, if there is a useful one.
pub fn hint(tool: &str, e: &Error) -> Option<String> {
    let h = match (e.code(), tool) {
        ("not_found", "pack_add" | "mod_versions" | "pack_remove") => "search_mods query=<name> pack=<pack> finds the right slug; pack_show lists what the pack has",
        ("not_found", t) if t.contains("session") || matches!(t, "stop" | "restart" | "logs" | "screenshot" | "game_command" | "agent_call" | "wait_ready") => {
            "overview (or sessions) lists running games; launch pack=<dir> starts one"
        }
        ("not_found", "help") => "call help with no arguments for the list of tools and topics",
        ("not_found", _) => "overview lists packs, sessions and watches",
        ("invalid", t) => return Some(format!("help tool={t} shows the arguments")),
        ("resolve", _) => "mod_versions id=<slug> pack=<pack> shows the versions compatible with this Minecraft/loader",
        ("worlds_at_risk", _) => "ask the player; then launch again without ask_worlds. world_check tells block by block what would vanish, history_restore with `good` brings the old mods back",
        ("manual_download", _) => "a person has to download the listed files from their pages (into the Downloads folder or <pack>/manual), then launch again; allow_missing=true starts without them",
        ("launch", _) => "diagnose pack=<pack> explains the failure; doctor pack=<pack> fixes common problems",
        ("agent", _) => "session_status shows whether the game is at the title screen or in a world; world commands need world_enter first",
        ("config", _) => "config_set key=<name> value=<value> (e.g. curseforge_api_key)",
        ("http", _) => "network error: retry; for CurseForge check the API key (config_get)",
        _ => return None,
    };
    Some(h.into())
}

/// Shrink a result for an agent: cut long arrays and drop nulls (recursively).
pub fn compact(v: Value) -> Value {
    const MAX_ITEMS: usize = 25;
    match v {
        Value::Array(items) => {
            let total = items.len();
            let mut out: Vec<Value> = items.into_iter().take(MAX_ITEMS).map(compact).collect();
            if total > MAX_ITEMS {
                out.push(json!(format!("… {} more (pass detail=true for all)", total - MAX_ITEMS)));
            }
            Value::Array(out)
        }
        Value::Object(map) => Value::Object(map.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k, compact(v))).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_stop_at_the_first_sentence() {
        assert_eq!(summary("Launch the client (offline account). Syncs and installs first."), "Launch the client (offline account).");
        assert_eq!(summary("Set a value by path (e.g. jvm.memory). Invalid results are rejected."), "Set a value by path (e.g. jvm.memory).");
        assert_eq!(summary("No period here"), "No period here");
        assert_eq!(summary("Uses e.g. x. Then more."), "Uses e.g. x.");
    }

    #[test]
    fn compact_cuts_long_arrays_and_nulls() {
        let v = compact(json!({"a": null, "list": (0..30).collect::<Vec<_>>(), "nested": {"b": null, "c": 1}}));
        assert!(v.get("a").is_none());
        assert_eq!(v["list"].as_array().unwrap().len(), 26);
        assert_eq!(v["list"][25], "… 5 more (pass detail=true for all)");
        assert_eq!(v["nested"], json!({"c": 1}));
    }
}
