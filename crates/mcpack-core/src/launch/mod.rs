//! Launching the client.

pub mod args;
pub mod control;
pub mod memory;
pub mod session;

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;

use crate::agent::AgentEndpoint;
use crate::error::{Error, Result};
use crate::hotswap::HotswapEndpoint;
use crate::install::GameInstall;
use crate::{process, util, Ctx};
pub use session::{ExitInfo, LaunchOptions, LogLine, Session, SessionStatus};

/// Everything a game is started with.
pub struct Start<'a> {
    pub install: &'a GameInstall,
    pub params: args::LaunchParams,
    pub pack_dir: &'a Path,
    pub profile: &'a str,
    pub agent: Option<AgentEndpoint>,
    pub hotswap: Option<HotswapEndpoint>,
    pub options: LaunchOptions,
}

/// They change how Java starts, and with it every setting of the pack.
pub(crate) const JAVA_VARIABLES: &[&str] = &["_JAVA_OPTIONS", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "JAVA_OPTIONS", "CLASSPATH"];

/// Start the game and return a supervised session.
pub fn spawn(ctx: &Ctx, mut start: Start) -> Result<Arc<Session>> {
    if let Some(a) = &start.agent {
        start.params.extra_jvm.extend(a.jvm_args());
    }
    if let Some(h) = &start.hotswap {
        start.params.extra_jvm.extend(h.jvm_args());
    }
    let cmd = args::build(start.install, &start.params, &ctx.platform);
    util::ensure_dir(&start.params.game_dir)?;

    let mut command = process::background(&cmd.java);
    command.args(&cmd.args).current_dir(&start.params.game_dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    JAVA_VARIABLES.iter().for_each(|v| {
        command.env_remove(v);
    });
    if let Some(c) = &cmd.classpath_env {
        command.env("CLASSPATH", c);
    }
    // Ctrl+C in a terminal goes to all processes of a group: the game would end with mcpack.
    #[cfg(unix)]
    command.process_group(0);
    tracing::debug!(java = %cmd.java.display(), args = ?cmd.args, "starting the game");
    let mut child = command.spawn().map_err(|e| Error::Launch(format!("cannot start {}: {e}", cmd.java.display())))?;

    let (kill_tx, kill_rx) = oneshot::channel::<()>();
    let hotswap = start.hotswap.clone();
    let session = Arc::new(Session::new(ctx, start, child.id(), kill_tx));
    session.announce_start();
    session.push_log(&format!("[mcpack] starting Minecraft {} with {}", session.minecraft, cmd.java.display()));
    session.push_log(&format!("[mcpack] Java options: {}", shown(&cmd.args).join(" ")));
    if let Some(h) = &hotswap {
        let how = if h.enhanced { "JetBrains Runtime: enhanced class redefinition" } else { "method-body changes" };
        session.push_log(&format!("[mcpack] hot-swap on: debug agent at 127.0.0.1:{} ({how})", h.port));
    }

    let out = child.stdout.take().map(|o| tokio::spawn(session::pump(session.clone(), o, "")));
    let err = child.stderr.take().map(|e| tokio::spawn(session::pump(session.clone(), e, "[stderr] ")));
    let s = session.clone();
    tokio::spawn(async move {
        let status = tokio::select! {
            st = child.wait() => st,
            _ = kill_rx => {
                if let Some(pid) = s.pid {
                    let _ = tokio::task::spawn_blocking(move || process::kill(pid)).await;
                }
                let _ = child.start_kill();
                child.wait().await
            }
        };
        // What the game wrote last is still in the pipes. Programs it started can keep them open.
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            for pump in [out, err].into_iter().flatten() {
                let _ = pump.await;
            }
        })
        .await;
        let crash = crate::diagnose::newest_crash_report(&s.instance_dir, Some(s.started_ms));
        let exit = ExitInfo::new(status.ok(), s.stop_was_requested(), crash);
        s.push_log(&format!("[mcpack] the game ended {}", exit.how()));
        s.set_exit(exit);
    });
    Ok(session)
}

/// Java's own options, without the classpath, the mods' settings and what lets programs control the game.
fn shown(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).take_while(|a| *a != "-cp").filter(|a| a.starts_with("-X")).collect()
}

/// An id no other session has.
fn new_id() -> String {
    format!("s-{:08x}", rand::random::<u32>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_harmless_options_are_shown() {
        let args: Vec<String> = ["-Xmx4G", "-XX:+UseG1GC", "-Dmcpack.agent.token=secret", "-cp", "a.jar", "Main", "-X"].map(String::from).to_vec();
        assert_eq!(shown(&args), ["-Xmx4G", "-XX:+UseG1GC"]);
    }
}
