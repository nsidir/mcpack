//! Throw-away copies of an instance, to try things without touching what the player has: their worlds, settings
//! and logs never see what happens in there.
//!
//! A copy is a small pack of its own in `<home>/scratch`, so that it is launched, watched and stopped like any
//! other. It lists no content; its mods are links to the files of the real instance.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::error::{Error, IoContext, Result};
use crate::meta::loader::LoaderKind;
use crate::pack::lock::{LockFile, LOCK_VERSION};
use crate::pack::schema::{LoaderSpec, PackFile, PackMeta};
use crate::pack::{EffectiveProfile, Pack, DEFAULT_PROFILE, PACK_FILE};
use crate::{paths, util, Launcher};

/// What a test does not need: worlds, what was logged, and data that mods collect about worlds.
const LEFT_OUT: &[&str] = &[
    "saves", "logs", "crash-reports", "screenshots", ".mcpack", "backups", "simplebackups", ".mixin.out", ".fabric", "replay_recordings", "replay_videos", "schematics",
    "XaeroWorldMap", "XaeroWaypoints", "xaero", "Distant_Horizons_server_data", "journeymap", "voxelmap", "bluemap", "downloads",
];

/// Files of an instance a game changes when it likes.
const LINKED: &[&str] = &["mods", "resourcepacks", "shaderpacks"];

/// The work that is going on in scratch copies: one per pack and kind, and how to end it.
pub(crate) type Jobs = Arc<Mutex<HashMap<String, Arc<Notify>>>>;

pub(crate) struct Job {
    all: Jobs,
    key: String,
    pub cancel: Arc<Notify>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.all.lock().expect("jobs").remove(&self.key);
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Scratch {
    /// The pack.
    pub dir: PathBuf,
}

/// What the game is started with.
#[derive(Debug, Clone)]
pub(crate) struct Setup {
    pub eff: EffectiveProfile,
    pub loader: LoaderKind,
    pub loader_version: String,
}

impl Setup {
    /// From the texts of a `pack.toml` and its lock.
    pub fn read(pack: &str, lock: &str, profile: &str) -> Result<Self> {
        let pack = Pack { dir: PathBuf::new(), file: toml::from_str(pack)? };
        let lock: LockFile = toml::from_str(lock)?;
        Ok(Self { eff: pack.effective(profile)?, loader: lock.loader, loader_version: lock.loader_version })
    }

    /// Is the game itself the same, whatever its mods are?
    pub fn same_game(&self, other: &Self) -> bool {
        let of = |s: &Self| (s.eff.minecraft.clone(), s.loader, s.loader_version.clone(), s.eff.jvm.clone());
        of(self) == of(other)
    }
}

impl Scratch {
    pub fn instance(&self) -> PathBuf {
        paths::instance_dir(&self.dir, DEFAULT_PROFILE)
    }

    /// Write the pack. Its lock is made here, so that no server has to be asked.
    pub fn write_pack(&self, name: &str, s: &Setup) -> Result<()> {
        let file = PackFile {
            pack: PackMeta {
                name: name.into(),
                minecraft: s.eff.minecraft.clone(),
                loader: LoaderSpec { kind: s.loader, version: s.loader_version.clone() },
                ..Default::default()
            },
            jvm: s.eff.jvm.clone(),
            options: s.eff.options.clone(),
            ..Default::default()
        };
        util::write_atomic(&self.dir.join(PACK_FILE), toml::to_string(&file)?.as_bytes())?;
        let pack = Pack::load(&self.dir)?;
        let lock = LockFile {
            lock_version: LOCK_VERSION,
            inputs: pack.resolution_inputs(),
            minecraft: s.eff.minecraft.clone(),
            loader: s.loader,
            loader_version: s.loader_version.clone(),
            entries: vec![],
        };
        lock.save(&self.dir)
    }

    /// Copy an instance, without what a test does not need. `skip`: folders and files that come from elsewhere.
    pub fn copy_instance(&self, from: &Path, skip: &(dyn Fn(&str) -> bool + Sync)) -> Result<()> {
        let to = self.instance();
        util::ensure_dir(&to)?;
        let mut files = Vec::new();
        for e in std::fs::read_dir(from).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if LEFT_OUT.contains(&name.as_str()) || name.ends_with(".log") {
                continue;
            }
            match e.path().is_dir() {
                true => files.extend(util::walk_files(&e.path())?.into_iter().map(|f| format!("{name}/{f}"))),
                false => files.push(name),
            }
        }
        files.retain(|f| !skip(f));
        let done = util::in_parallel(&files, |rel| {
            let (a, b) = (from.join(rel), to.join(rel));
            let top = rel.split('/').next().unwrap_or(rel);
            let whole = rel.ends_with(".jar") || rel.ends_with(".zip");
            match LINKED.contains(&top) && whole {
                true => util::link_or_copy(&a, &b),
                false => util::replace_with_copy(&a, &b),
            }
        });
        done.into_iter().collect()
    }

    /// Copy a world of the player into it. The one that was there goes.
    pub fn copy_world(&self, from: &Path, folder: &str) -> Result<()> {
        let to = self.instance().join("saves").join(folder);
        if to.exists() {
            std::fs::remove_dir_all(&to).ctx(&to)?;
        }
        for rel in util::walk_files(from)?.into_iter().filter(|f| f != "session.lock") {
            util::replace_with_copy(&from.join(&rel), &to.join(&rel))?;
        }
        Ok(())
    }

    pub fn delete(&self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("cannot delete {}: {e}", self.dir.display());
            }
        }
    }
}

/// No sound, no full screen, and nothing that waits for a click.
pub(crate) const QUIET: &[(&str, &str)] = &[("soundCategory_master", "0.0"), ("fullscreen", "false"), ("pauseOnLostFocus", "false")];
/// Tells the agent to keep the window out of the way.
pub(crate) const BACKGROUND: &str = "-Dmcpack.agent.background=true";

impl Launcher {
    pub(crate) fn scratch(&self, what: &str, pack: &Path) -> Scratch {
        let key = util::sha1_bytes(util::path_key(pack).as_bytes());
        Scratch { dir: self.ctx.paths.home.join("scratch").join(format!("{what}-{}", &key[..10])) }
    }

    /// Is this one of the throw-away copies in which a search, a benchmark or a server test runs?
    pub fn is_scratch(&self, dir: &Path) -> bool {
        dir.starts_with(self.ctx.paths.home.join("scratch"))
    }

    /// Begin work in a scratch copy, unless the same is going on already.
    pub(crate) fn begin_job(&self, what: &'static str, pack: &Path) -> Result<Job> {
        let key = format!("{what} {}", util::path_key(pack));
        let mut all = self.jobs.lock().expect("jobs");
        if all.contains_key(&key) {
            return Err(Error::Invalid(format!("a {what} of this pack is running already")));
        }
        let cancel: Arc<Notify> = Arc::default();
        all.insert(key.clone(), cancel.clone());
        Ok(Job { all: self.jobs.clone(), key, cancel })
    }

    pub(crate) fn job_running(&self, what: &str, pack: &Path) -> bool {
        self.jobs.lock().expect("jobs").contains_key(&format!("{what} {}", util::path_key(pack)))
    }

    /// `false` if there is none in this process.
    pub(crate) fn cancel_job(&self, what: &str, pack: &Path) -> bool {
        let all = self.jobs.lock().expect("jobs");
        all.get(&format!("{what} {}", util::path_key(pack))).map(|c| c.notify_one()).is_some()
    }

    /// Do `work` in a scratch copy until it is done or cancelled. Either way, its game does not stay behind.
    pub(crate) async fn run_job<T>(&self, job: &Job, name: &'static str, s: &Scratch, work: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        let r = tokio::select! {
            biased;
            () = job.cancel.notified() => Err(Error::Cancelled(name)),
            r = work => r,
        };
        if r.is_err() {
            self.end_scratch(s).await;
        }
        r
    }

    /// Nothing in there is worth saving, so the game is ended at once.
    pub(crate) async fn end_scratch(&self, s: &Scratch) {
        self.cancel_launch(Some(&s.dir), None);
        for g in self.sessions().into_iter().filter(|g| g.running && util::same_path(Path::new(&g.pack_dir), &s.dir)) {
            let _ = self.stop(&g.id, Some(Duration::ZERO)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_is_independent() {
        let t = tempfile::tempdir().unwrap();
        let (real, s) = (t.path().join("run/default"), Scratch { dir: t.path().join("scratch/x") });
        for (f, text) in [("mods/a.jar", "jar"), ("config/a.toml", "x = 1"), ("saves/w/level.dat", "w"), ("logs/latest.log", "l"), ("options.txt", "fov:0.0\nsoundCategory_master:1.0\n"), ("structures/b.nbt", "s")] {
            util::write_atomic(&real.join(f), text.as_bytes()).unwrap();
        }
        s.copy_instance(&real, &|f| f == "structures/b.nbt").unwrap();
        let mut have = util::walk_files(&s.instance()).unwrap();
        have.sort();
        assert_eq!(have, ["config/a.toml", "mods/a.jar", "options.txt"]);
        std::fs::write(s.instance().join("config/a.toml"), "x = 2").unwrap();
        assert_eq!(std::fs::read_to_string(real.join("config/a.toml")).unwrap(), "x = 1");

        s.copy_world(&real.join("saves/w"), "w").unwrap();
        assert!(s.instance().join("saves/w/level.dat").is_file());
        // The lock fits, so a launch asks no server about it.
        let setup = Setup::read("[pack]\nname = \"p\"\nminecraft = \"1.20.1\"\nloader = { kind = \"forge\" }\n[jvm]\nmemory = \"3G\"", "lock_version = 2\ninputs = \"\"\nminecraft = \"1.20.1\"\nloader = \"forge\"\nloader_version = \"47.3.0\"", "default").unwrap();
        s.write_pack("test", &setup).unwrap();
        let (pack, lock) = (Pack::load(&s.dir).unwrap(), LockFile::load(&s.dir).unwrap().unwrap());
        assert_eq!((lock.inputs, pack.file.pack.loader.version.as_str(), pack.file.jvm.memory.as_deref()), (pack.resolution_inputs(), "47.3.0", Some("3G")));
        s.delete();
        assert!(!s.dir.exists() && real.join("mods/a.jar").exists());
    }

    #[tokio::test]
    async fn one_job_at_a_time() {
        let t = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(t.path()).unwrap();
        let s = l.scratch("bisect", Path::new("/p"));
        let job = l.begin_job("bisect", Path::new("/p")).unwrap();
        assert!(l.begin_job("bisect", Path::new("/p")).is_err() && l.begin_job("bisect", Path::new("/q")).is_ok());
        assert!(l.cancel_job("bisect", Path::new("/p")) && !l.cancel_job("bisect", Path::new("/other")));
        let r = l.run_job(&job, "the search", &s, std::future::pending::<Result<()>>()).await;
        assert_eq!(r.unwrap_err().code(), "cancelled");
        drop(job);
        assert!(!l.job_running("bisect", Path::new("/p")));
        assert!(l.is_scratch(&s.dir) && !l.is_scratch(Path::new("/p")));
    }
}
