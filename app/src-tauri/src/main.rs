// No console window behind the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Desktop shell: hosts the UI and links mcpack-core in-process.
//!
//! - `mcpack_call(tool, args)` runs any core tool (same names as `mcpack call` / MCP) and rejects
//!   with `{ code, message, details }` from the core's `Error`.
//! - `mcpack://event` carries `BackendEvent`s (see app/src/api/types.ts), made by [`bridge`].
//! - `mcpack_instances`, `mcpack_log`, `mcpack_image`, `mcpack_open_home`: what the UI needs besides.
//!
//! What goes wrong is written to `<home>/logs/launcher.log`: a windowed app has no console.

mod bridge;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use bridge::Bridge;
use mcpack_core::paths::Paths;
use mcpack_core::tools::{self, CallContext};
use mcpack_core::{Error, Launcher};
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_opener::OpenerExt;

const EVENT: &str = "mcpack://event";
/// A new log file is begun when the old one is this long; that one is kept until the next time.
const LOG_MAX: u64 = 1024 * 1024;
/// No game window makes a larger picture.
const IMAGE_MAX: u64 = 64 * 1024 * 1024;

#[derive(Debug, serde::Serialize)]
struct CallError {
    code: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Value>,
}

impl CallError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), details: None }
    }
}

impl From<Error> for CallError {
    fn from(e: Error) -> Self {
        Self { details: e.details(), ..Self::new(e.code(), e.to_string()) }
    }
}

/// The launcher and what follows it. Made with the first call, so that the window can say what is
/// wrong when that does not work, and try again.
#[derive(Default)]
struct Shell(Mutex<Option<(Launcher, Arc<Bridge>)>>);

impl Shell {
    fn open(&self, app: &AppHandle) -> Result<(Launcher, Arc<Bridge>), CallError> {
        let mut opened = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(both) = &*opened {
            return Ok(both.clone());
        }
        let launcher = Launcher::new().map_err(|e| CallError::new("start", format!("the launcher could not start: {e}")))?;
        let app = app.clone();
        let bridge = Bridge::new(launcher.clone(), move |event| {
            if let Err(e) = app.emit(EVENT, event) {
                tracing::warn!("the window was not told: {e}");
            }
        });
        bridge.start();
        *opened = Some((launcher.clone(), bridge.clone()));
        Ok((launcher, bridge))
    }
}

#[tauri::command]
async fn mcpack_call(app: AppHandle, shell: State<'_, Shell>, tool: String, args: Value) -> Result<Value, CallError> {
    let (launcher, bridge) = shell.open(&app)?;
    let pack = args.get("pack").and_then(Value::as_str).map(str::to_string);
    let call = bridge.begin(&tool, pack.as_deref());
    // In a task of its own: should it panic, the UI gets an error and not a spinner without end.
    let run = {
        let tool = tool.clone();
        tauri::async_runtime::spawn(async move { tools::call(&launcher, &tool, args, &CallContext::new("app")).await })
    };
    let result = match run.await {
        Ok(r) => r.map_err(CallError::from),
        Err(e) => Err(CallError::new("internal", format!("something in mcpack broke while doing this ({e}); see logs/launcher.log in its folder"))),
    };
    bridge.end(call, &tool, pack.as_deref()).await;
    result
}

/// What every pack's game is doing. The UI asks when it opens: a game may run already, started by an
/// earlier run of the app, the command line or an agent.
#[tauri::command]
async fn mcpack_instances(app: AppHandle, shell: State<'_, Shell>) -> Result<Value, CallError> {
    Ok(shell.open(&app)?.1.instances().await)
}

/// The end of the log of a pack's last game.
#[tauri::command]
async fn mcpack_log(app: AppHandle, shell: State<'_, Shell>, pack: String) -> Result<Value, CallError> {
    Ok(shell.open(&app)?.1.log(&pack))
}

/// A screenshot of a game, as a `data:` URL.
#[tauri::command]
async fn mcpack_image(path: PathBuf) -> Result<String, CallError> {
    let data = tauri::async_runtime::spawn_blocking(move || screenshot(&path)).await;
    let data = data.map_err(|e| CallError::new("internal", e.to_string()))??;
    Ok(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(data)))
}

/// Only what games save as screenshots: the window has no business in other files.
fn screenshot(path: &Path) -> Result<Vec<u8>, CallError> {
    let is = |p: Option<&std::ffi::OsStr>, what: &str| p.is_some_and(|p| p.eq_ignore_ascii_case(what));
    if !is(path.extension(), "png") || !is(path.parent().and_then(Path::file_name), "screenshots") {
        return Err(CallError::new("invalid", format!("{} is no screenshot", path.display())));
    }
    let io = |e| CallError::from(Error::io(path, e));
    let len = std::fs::metadata(path).map_err(io)?.len();
    if len > IMAGE_MAX {
        return Err(CallError::new("invalid", format!("{} is too large to show", path.display())));
    }
    std::fs::read(path).map_err(io)
}

/// Show the launcher's own folder (settings, logs, downloads) in the file manager.
#[tauri::command]
async fn mcpack_open_home(app: AppHandle) -> Result<(), CallError> {
    let home = Paths::from_env().home;
    std::fs::create_dir_all(&home).map_err(|e| CallError::from(Error::io(&home, e)))?;
    app.opener().open_path(home.to_string_lossy(), None::<&str>).map_err(|e| CallError::new("open", format!("could not open {}: {e}", home.display())))
}

/// `<home>/logs/launcher.log` gets the core's warnings and everything that breaks.
fn open_log(home: &Path) -> std::io::Result<()> {
    let file = home.join("logs").join("launcher.log");
    std::fs::create_dir_all(home.join("logs"))?;
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > LOG_MAX) {
        std::fs::rename(&file, file.with_file_name("launcher.1.log"))?;
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(&file)?;
    let _ = tracing_subscriber::fmt().with_writer(Mutex::new(log)).with_ansi(false).with_target(false).try_init();
    Ok(())
}

/// The last resort: there is no window to show it in.
fn say_goodbye(problem: &str) {
    tracing::error!("{problem}");
    eprintln!("{problem}");
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("mcpack").set_description(problem).show();
}

fn main() {
    let home = Paths::from_env().home;
    if let Err(e) = open_log(&home) {
        eprintln!("no log file in {}: {e}", home.display());
    }
    let main = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("{info}");
        eprintln!("{info}");
        // Elsewhere only the call that broke is over; without this thread there is no window.
        if std::thread::current().id() == main {
            say_goodbye(&format!("mcpack has to close: {info}"));
        }
    }));
    if cfg!(windows) && tauri::webview_version().is_err() {
        say_goodbye(
            "mcpack shows its window with the \"Microsoft Edge WebView2 Runtime\", which is missing on this computer.\n\n\
             Install it from https://go.microsoft.com/fwlink/p/?LinkId=2124703 and start mcpack again.",
        );
        std::process::exit(1);
    }
    let app = tauri::Builder::default()
        .manage(Shell::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![mcpack_call, mcpack_instances, mcpack_log, mcpack_image, mcpack_open_home])
        .run(tauri::generate_context!());
    if let Err(e) = app {
        say_goodbye(&format!("mcpack could not open its window: {e}"));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_screenshots_are_shown() {
        let d = tempfile::tempdir().unwrap();
        let shots = d.path().join("screenshots");
        std::fs::create_dir(&shots).unwrap();
        std::fs::write(shots.join("2027-01-02.png"), b"picture").unwrap();
        std::fs::write(shots.join("notes.txt"), b"text").unwrap();
        std::fs::write(d.path().join("secret.png"), b"other").unwrap();
        assert_eq!(screenshot(&shots.join("2027-01-02.png")).unwrap(), b"picture");
        for (path, code) in [(shots.join("notes.txt"), "invalid"), (d.path().join("secret.png"), "invalid"), (shots.join("gone.png"), "io")] {
            assert_eq!(screenshot(&path).unwrap_err().code, code, "{}", path.display());
        }
    }

    #[test]
    fn the_log_is_begun_anew_when_long() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("logs/launcher.log");
        open_log(d.path()).unwrap();
        std::fs::write(&file, vec![b'x'; LOG_MAX as usize + 1]).unwrap();
        open_log(d.path()).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
        assert!(d.path().join("logs/launcher.1.log").is_file());
    }
}
