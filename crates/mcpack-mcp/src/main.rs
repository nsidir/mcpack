//! `mcpack` — CLI and (optional) MCP server for the mcpack launcher.
//!
//!   mcpack call <tool> [json | key=value ...]   run any tool, print JSON (`call` can be left out)
//!   mcpack tools                                list tools
//!   mcpack dev <pack> [profile]                 launch + hot reload + stream logs (Ctrl+C to stop)
//!   mcpack serve                                MCP server over stdio (for AI agents)

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use mcpack_core::tools::{self, CallContext};
use mcpack_core::Launcher;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, Mutex};

const HELP: &str = "mcpack — automation-first Minecraft launcher

USAGE:
  mcpack call <tool> [json | key=value ...]   Run a tool and print its JSON result (`call` can be left out)
  mcpack tools [name]                         List tools (or show one tool's arguments)
  mcpack dev <pack> [profile]                 Launch, hot-reload on file changes, stream logs
  mcpack serve                                Run as an MCP server on stdio (AI agents)
  mcpack help

EXAMPLES:
  mcpack call pack_init dir=./mypack minecraft=1.21.1 loader=fabric
  mcpack call pack_add pack=./mypack id=sodium
  mcpack call smoke_test pack=./mypack profile=test
  mcpack call pack_set '{\"pack\":\"./mypack\",\"path\":\"jvm.memory\",\"value\":\"6G\"}'
  mcpack import_pack file=./modpack.zip
  mcpack dev ./mypack test

`-` instead of the arguments reads them as JSON from stdin. Exit codes: 0 done, 1 failed (also a
smoke_test that did not pass), 2 wrong usage.

ENV: MCPACK_HOME (data dir), CURSEFORGE_API_KEY, MCPACK_USERNAME, MCPACK_JAVA, RUST_LOG";

/// Wrong usage: say so and end with code 2.
fn usage(message: impl std::fmt::Display) -> ! {
    eprintln!("{message}");
    std::process::exit(2)
}

/// Print a result. Whoever reads it may stop early (`| head`), which is no reason to crash.
fn show(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}").and_then(|_| out.flush());
}

fn show_json(v: &Value) {
    show(&serde_json::to_string_pretty(v).unwrap_or_default());
}

fn parse_args(tool: &str, rest: &[String]) -> Result<Value, String> {
    let object = |text: &str| match serde_json::from_str::<Value>(text) {
        Ok(v) if v.is_object() => Ok(v),
        Ok(_) => Err("the arguments must be a JSON object".to_string()),
        Err(e) => Err(format!("invalid JSON arguments: {e}")),
    };
    match rest {
        [one] if one.trim_start().starts_with('{') => return object(one),
        [one] if one == "-" => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s).map_err(|e| format!("cannot read the arguments from stdin: {e}"))?;
            return object(&s);
        }
        _ => {}
    }
    let defs = tools::all_definitions();
    let props = defs.iter().find(|d| d["name"] == tool).map(|d| &d["inputSchema"]["properties"]);
    let mut map = serde_json::Map::new();
    let mut rest = rest.iter().peekable();
    while let Some(arg) = rest.next() {
        // `key=value`, `--key=value`, `--key value` and `--key` for yes.
        let (key, text) = match (arg.split_once('='), arg.strip_prefix("--")) {
            (Some((k, v)), _) => (k.trim_start_matches("--").to_string(), v.to_string()),
            (None, Some(k)) => (k.to_string(), rest.next_if(|n| !n.starts_with("--") && !n.contains('=')).cloned().unwrap_or_else(|| "true".into())),
            (None, None) => return Err(format!("expected key=value, got '{arg}'")),
        };
        let has = |k: &str| props.is_some_and(|p| p.get(k).is_some());
        let key = if has(&key) { key } else { Some(key.replace('-', "_")).filter(|k| has(k)).unwrap_or(key) };
        let text_wanted = props.is_some_and(|p| p[&key]["type"] == "string");
        map.insert(key, value_of(&text, text_wanted));
    }
    Ok(Value::Object(map))
}

/// Numbers, yes/no, lists and objects are taken as such, everything else as text: also numbers that
/// would become others, like the version 1.20.
fn value_of(text: &str, text_wanted: bool) -> Value {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::String(s)) => Value::String(s),
        Ok(v) if !text_wanted && (!v.is_number() || serde_json::to_string(&v).is_ok_and(|t| t == text.trim())) => v,
        _ => Value::String(text.to_string()),
    }
}

fn init_logging(default: &str) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_target(false).try_init();
}

fn error_json(tool: &str, e: &mcpack_core::Error) -> Value {
    let mut err = json!({"code": e.code(), "message": e.to_string()});
    if let Some(h) = tools::error_hint(tool, e) {
        err["hint"] = json!(h);
    }
    json!({ "error": err })
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    match cmd {
        "serve" => {
            init_logging("warn");
            if let Err(e) = serve().await {
                eprintln!("mcpack serve: {e}");
                std::process::exit(1);
            }
        }
        "call" => match args.get(1) {
            Some(tool) => call(tool, &args[2..]).await,
            None => usage("usage: mcpack call <tool> [json | key=value ...]"),
        },
        "tools" => {
            let defs = tools::definitions();
            match args.get(1) {
                // One tool: the full description (the list shows one sentence each).
                Some(name) => match tools::all_definitions().into_iter().find(|d| d["name"] == name.as_str()) {
                    Some(d) => show_json(&d),
                    None => usage(format!("unknown tool '{name}' (`mcpack tools` lists them)")),
                },
                None => {
                    for d in defs {
                        show(&format!("{:<20} {}", d["name"].as_str().unwrap_or(""), d["description"].as_str().unwrap_or("")));
                    }
                }
            }
        }
        "dev" => {
            init_logging("info");
            let Some(pack) = args.get(1) else { usage("usage: mcpack dev <pack> [profile]") };
            let profile = args.get(2).cloned().unwrap_or_else(|| "default".into());
            dev(pack, &profile).await;
        }
        "version" | "--version" | "-V" => show(&format!("mcpack {}", env!("CARGO_PKG_VERSION"))),
        "--help" | "-h" => show(HELP),
        // `mcpack help tool=launch` is the tool, `mcpack help` this text.
        "help" if args.len() < 2 => show(HELP),
        tool if tools::all_definitions().iter().any(|d| d["name"] == tool) => call(tool, &args[1..]).await,
        other => usage(format!("unknown command '{other}'\n\n{HELP}")),
    }
}

async fn call(tool: &str, args: &[String]) {
    init_logging("info");
    let a = parse_args(tool, args).unwrap_or_else(|e| usage(e));
    let launcher = launcher_or_exit();
    match tools::call(&launcher, tool, a, &CallContext::new("cli")).await {
        Ok(v) => {
            show_json(&v);
            // Keep supervising a game this process launched, so its logs/state are captured.
            let session = v.pointer("/session/id").or(v.get("session")).and_then(|s| s.as_str());
            if let Some(s) = session.and_then(|id| launcher.session(id).ok()).filter(|s| s.running()) {
                wait_for_game(&s).await;
            }
            if tool == "smoke_test" && v["passed"] != true {
                std::process::exit(1);
            }
        }
        Err(e) => {
            show_json(&error_json(tool, &e));
            std::process::exit(1);
        }
    }
}

fn launcher_or_exit() -> Launcher {
    match Launcher::new() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot initialize launcher: {e}");
            std::process::exit(1);
        }
    }
}

async fn wait_for_game(s: &mcpack_core::launch::Session) {
    eprintln!("[mcpack] game running; press Ctrl+C to detach (the game keeps running)");
    let ended = async {
        loop {
            if let Some(exit) = s.wait_exit(Duration::from_secs(3600)).await {
                break exit;
            }
        }
    };
    tokio::select! {
        exit = ended => match exit.crashed {
            true => eprintln!("[mcpack] the game crashed (it ended {}); `mcpack diagnose pack=\"{}\" profile={}` explains it", exit.how(), s.pack_dir.display(), s.profile),
            false => eprintln!("[mcpack] the game ended"),
        },
        _ = tokio::signal::ctrl_c() => {}
    }
}

/// Launch + watch + stream logs: the no-AI hot reload workflow.
async fn dev(pack: &str, profile: &str) {
    let l = launcher_or_exit();
    let cx = CallContext::new("cli");
    let session = match tools::call(&l, "launch", json!({"pack": pack, "profile": profile}), &cx).await {
        Ok(v) => v["session"]["id"].as_str().unwrap_or_default().to_string(),
        Err(e) => {
            eprintln!("launch failed: {e}");
            if let Some(h) = tools::error_hint("launch", &e) {
                eprintln!("{h}");
            }
            std::process::exit(1);
        }
    };
    let watch = match tools::call(&l, "watch_start", json!({"pack": pack, "profile": profile, "session": session}), &cx).await {
        Ok(v) => v["id"].as_str().unwrap_or_default().to_string(),
        Err(e) => {
            eprintln!("watch failed: {e}");
            String::new()
        }
    };
    eprintln!("[mcpack] session {session} running; edit the pack to hot-reload (r + Enter restarts, Ctrl+C stops the game)");
    let mut events = l.subscribe();
    let mut seen_watch = 0u64;
    let mut current = session;
    // Typed commands: "r" restarts the game (to apply changes that need a restart).
    let (line_tx, mut lines) = tokio::sync::mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });
    // Not a sleep: that would begin anew with every line of the log.
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            ev = events.recv() => {
                if let Ok(mcpack_core::events::Event::Log { text, .. }) = ev {
                    show(&text);
                }
            }
            Some(line) = lines.recv() => {
                if line.trim().eq_ignore_ascii_case("r") {
                    eprintln!("[mcpack] restarting…");
                    match tools::call(&l, "restart", json!({"session": current}), &cx).await {
                        Ok(v) => current = v["session"]["id"].as_str().unwrap_or(&current).to_string(),
                        Err(e) => eprintln!("[mcpack] restart failed: {e}"),
                    }
                }
            }
            _ = tick.tick() => {
                if !watch.is_empty() {
                    if let Ok(evs) = l.watch_events(&watch, Some(seen_watch)) {
                        for e in evs {
                            seen_watch = e.seq;
                            if let Some(s) = &e.session {
                                current = s.clone();
                            }
                            eprintln!("[mcpack] hot reload: {} ({}){}", e.action, e.paths.join(", "),
                                e.error.as_ref().map(|x| format!(" — error: {x}")).unwrap_or_default());
                            if let Some(h) = &e.hotswap {
                                eprintln!("[mcpack]   hot-swapped {} class(es) from {}", h.classes.len(), h.mods.join(", "));
                                if !h.not_loaded.is_empty() {
                                    eprintln!("[mcpack]   not loaded yet (old code until restart): {}", h.not_loaded.join(", "));
                                }
                            }
                            if let Some(why) = &e.hotswap_failed {
                                eprintln!("[mcpack]   not hot-swapped: {why}");
                            }
                            for r in &e.restart_reasons {
                                eprintln!("[mcpack]   needs a restart: {r}");
                            }
                            if e.action == "restart_needed" {
                                eprintln!("[mcpack]   type r + Enter to restart now (or set dev.restart = \"auto\")");
                            }
                        }
                    }
                }
                let own = || l.find_session(std::path::Path::new(pack), profile);
                if !l.session(&current).is_ok_and(|s| s.running()) {
                    // A restart briefly has no running session; only give up when none comes.
                    if own().is_none() {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                    if let Some(s) = own() {
                        current = s.id.clone();
                        continue;
                    }
                    if l.watch_events(&watch, None).is_ok_and(|e| e.last().is_some_and(|e| e.action == "restarted" && e.seq > seen_watch)) {
                        continue;
                    }
                    eprintln!("[mcpack] game exited");
                    if let Ok(d) = tools::call(&l, "diagnose", json!({"pack": pack, "profile": profile}), &cx).await {
                        if d["problems"].as_array().is_some_and(|p| !p.is_empty()) {
                            eprintln!("{}", serde_json::to_string_pretty(&d).unwrap_or_default());
                        }
                    }
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                eprintln!("[mcpack] the game saves and closes… (Ctrl+C again ends it at once)");
                tokio::select! {
                    _ = tools::call(&l, "stop", json!({"session": current}), &cx) => {}
                    _ = tokio::signal::ctrl_c() => {
                        let _ = tools::call(&l, "stop", json!({"session": current, "grace_secs": 0}), &cx).await;
                    }
                }
                break;
            }
        }
    }
}

// ---------------------------------------------------------------- MCP server

const INSTRUCTIONS: &str = "mcpack is a Minecraft launcher where every action is a tool. \
Start a task with `overview` (packs, running games, watches, pending restarts, recent errors, suggested next calls). \
Tool descriptions here are one sentence: `help tool=<name>` gives the full description and arguments, `help` the tool map by group, \
`help topic=workflows|pack-settings|hot-reload|testing|errors|results` a short guide. \
Typical loop: pack_init → search_mods → pack_add (dependencies resolved automatically) → check / doctor → smoke_test. \
Results are compact (long lists cut, nulls dropped); pass detail=true to any tool for everything. \
Errors carry a code and often a hint with the next call to make. \
Common arguments: pack = pack directory (or its pack.toml), prefer absolute paths; profile defaults to \"default\"; \
session is optional and defaults to the running game of pack/profile (or the newest running game).";

async fn serve() -> anyhow::Result<()> {
    let launcher = Launcher::new().map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    // Writer: one JSON message per line on stdout (stdout carries protocol only).
    let writer = tokio::spawn(async move {
        let mut out = std::io::stdout();
        while let Some(msg) = rx.recv().await {
            let line = serde_json::to_string(&msg).unwrap_or_default();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    });
    let client: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}}));
                continue;
            }
        };
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let Some(id) = msg.get("id").cloned() else {
            continue; // notification (e.g. notifications/initialized)
        };
        match method.as_str() {
            "initialize" => {
                *client.lock().await = params.pointer("/clientInfo/name").and_then(|v| v.as_str()).map(str::to_string);
                let version = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18").to_string();
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "mcpack", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS,
                }}));
            }
            "ping" => {
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": {}}));
            }
            "tools/list" => {
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools::definitions()}}));
            }
            "tools/call" => {
                let launcher = launcher.clone();
                let tx = tx.clone();
                let client = client.lock().await.clone();
                // Calls run concurrently: a long smoke test doesn't block logs/status calls.
                tokio::spawn(async move {
                    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let args = params.get("arguments").cloned().unwrap_or(json!({}));
                    let cx = CallContext { origin: "mcp".into(), client };
                    let result = match tools::call(&launcher, &name, args, &cx).await {
                        Ok(v) => {
                            let mut content = vec![json!({"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default()})];
                            let shot = if name == "screenshot" { v.get("path") } else { v.get("screenshot") };
                            if let Some(path) = shot.and_then(|p| p.as_str()) {
                                if let Ok(bytes) = std::fs::read(path) {
                                    content.push(json!({
                                        "type": "image",
                                        "mimeType": "image/png",
                                        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
                                    }));
                                }
                            }
                            json!({"content": content, "isError": false})
                        }
                        Err(e) => json!({
                            "content": [{"type": "text", "text": serde_json::to_string_pretty(&error_json(&name, &e)).unwrap_or_default()}],
                            "isError": true,
                        }),
                    };
                    let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                });
            }
            "resources/list" => {
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": {"resources": []}}));
            }
            "prompts/list" => {
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": {"prompts": []}}));
            }
            other => {
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("method not found: {other}")}}));
            }
        }
    }
    drop(tx);
    let _ = writer.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(tool: &str, words: &[&str]) -> Value {
        parse_args(tool, &words.iter().map(|w| w.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn arguments_keep_what_was_typed() {
        // Versions look like numbers and are none.
        assert_eq!(args("pack_init", &["name=2024", "minecraft=1.20", "loader=forge"]), json!({"name": "2024", "minecraft": "1.20", "loader": "forge"}));
        assert_eq!(args("pack_set", &["path=pack.minecraft", "value=1.20"])["value"], json!("1.20"));
        assert_eq!(args("pack_set", &["path=x", "value=12"])["value"], json!(12));
        assert_eq!(args("pack_set", &["path=x", r#"value="2G""#])["value"], json!("2G"));
        assert_eq!(args("pack_set", &["path=x", "value=[1, 2]"])["value"], json!([1, 2]));
        assert_eq!(args("launch", &["pack=C:\\packs\\a=b", "wait=true", "timeout_secs=90"]), json!({"pack": "C:\\packs\\a=b", "wait": true, "timeout_secs": 90}));
        // The way other programs take them.
        assert_eq!(args("smoke_test", &["--pack", "./x", "--keep-running", "--timeout-secs=5"]), json!({"pack": "./x", "keep_running": true, "timeout_secs": 5}));
        assert_eq!(args("launch", &[r#"{"pack": "x"}"#]), json!({"pack": "x"}));
        for bad in [vec!["pack"], vec!["{bad"], vec!["{}", "x"]] {
            let bad: Vec<String> = bad.into_iter().map(str::to_string).collect();
            assert!(parse_args("launch", &bad).is_err(), "{bad:?}");
        }
    }
}
