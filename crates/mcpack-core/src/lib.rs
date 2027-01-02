//! # mcpack-core
//!
//! Automation-first Minecraft launcher library. Every operation is a plain async call on
//! [`Launcher`] returning serializable data, so it can be driven by scripts, a UI, or an AI
//! agent (see the `mcpack` MCP server).
//!
//! Model:
//! - A **pack** is a directory with `pack.toml` (declarative source of truth) and `pack.lock`
//!   (resolved, pinned content). Profiles in `pack.toml` overlay settings/mods.
//! - An **instance** is `<pack>/run/<profile>`, kept in sync with the pack by [`Launcher::sync`].
//! - A **session** is a running game process with captured logs and an in-game automation
//!   agent (a `-javaagent`, so it works on vanilla, Fabric, Quilt, Forge and NeoForge) for
//!   commands, screenshots, world control and live reloads.

pub mod agent;
pub mod cfpack;
pub mod benchmark;
pub mod bisect;
pub mod check;
pub mod config;
pub mod diagnose;
pub mod doctor;
pub mod events;
pub mod graph;
pub mod guide;
pub mod history;
pub mod hotswap;
pub mod import;
pub mod registry;
pub mod repair;
pub mod runtime;
pub mod prefs;
pub mod scratch;
pub mod server;
pub mod tools;
pub mod error;
pub mod export;
pub mod http;
pub mod install;
pub mod instance;
pub mod launch;
pub mod meta;
pub mod mrpack;
pub mod nbt;
pub mod pack;
pub mod paths;
pub mod process;
pub mod resolve;
pub mod source;
pub mod testing;
#[cfg(test)]
mod test_server;
pub mod util;
pub mod watch;
pub mod world;
pub mod worlds;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;

pub use config::GlobalConfig;
pub use error::{Error, Result};
pub use launch::{LaunchOptions, Session, SessionStatus};
pub use pack::schema::{LoaderKind, ModKind, ModSpec, Source};
pub use pack::Pack;

use crate::check::CheckReport;
use crate::diagnose::Problem;
use crate::install::InstallSummary;
use crate::instance::SyncReport;
use crate::pack::edit::{self, PackEditor};
use crate::pack::lock::LockFile;
use crate::paths::Paths;
use crate::resolve::{ResolveReport, UpdatePolicy};
use crate::source::curseforge::CurseForge;
use crate::source::modrinth::Modrinth;
use crate::source::{SearchFilters, SearchHit, VersionSummary};

/// Shared low-level context.
pub struct Ctx {
    pub paths: Paths,
    pub config: std::sync::RwLock<GlobalConfig>,
    pub http: http::Http,
    pub platform: meta::Platform,
    pub events: events::EventBus,
}

impl Ctx {
    /// Snapshot of the current global config.
    pub fn cfg(&self) -> GlobalConfig {
        self.config.read().expect("config lock").clone()
    }
}

/// The launcher. Cheap to clone; all state is shared.
#[derive(Clone)]
pub struct Launcher {
    pub(crate) ctx: Arc<Ctx>,
    pub(crate) sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    /// Games that other mcpack processes started.
    pub(crate) records: Arc<registry::Sessions>,
    pub(crate) starting: launch::control::StartingGames,
    pub(crate) watches: Arc<Mutex<HashMap<String, watch::WatchHandle>>>,
    pack_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Last mod graph per source path (rebuilt when its files change).
    graphs: Arc<Mutex<HashMap<PathBuf, Arc<graph::Graph>>>>,
    /// Held while a graph is built, so that a second request for it waits instead of building it again.
    graph_build: Arc<tokio::sync::Mutex<()>>,
    /// Work in throw-away copies of instances.
    jobs: scratch::Jobs,
}

/// The right to change a pack and its instances, for as long as this lives.
pub(crate) struct PackGuard {
    // In this order: the file is free before the next one in this process wants it.
    _between_processes: Option<process::FileLock>,
    _in_process: tokio::sync::OwnedMutexGuard<()>,
}

/// Longer than any download should take.
const PACK_LOCK_PATIENCE: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Serialize)]
pub struct LockSummaryEntry {
    pub key: String,
    /// Slug (Modrinth/CurseForge) or project id / filename.
    pub slug: String,
    pub name: String,
    pub version: String,
    pub kind: ModKind,
    /// modrinth | curseforge | local
    pub source: String,
    /// Pulled in as a dependency rather than declared in pack.toml.
    pub dependency: bool,
    pub size: u64,
    pub filename: String,
    /// Keys of the entries it needs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deps: Vec<String>,
    /// Its author only allows downloads from the project page.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
    /// Requested directly in pack.toml (vs. pulled in as a dependency).
    pub top_level: bool,
    /// pack.toml names an exact version, and updating everything leaves it alone.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackInfo {
    pub dir: String,
    pub name: String,
    pub minecraft: String,
    pub loader: LoaderKind,
    pub loader_version_spec: String,
    pub loader_version: Option<String>,
    pub profiles: Vec<String>,
    pub pack: serde_json::Value,
    pub lock_stale: bool,
    pub content: Vec<LockSummaryEntry>,
    pub running_sessions: Vec<String>,
    pub memory: MemoryInfo,
}

/// Memory for the game, in MB.
#[derive(Debug, Clone, Serialize)]
pub struct MemoryInfo {
    /// `jvm.memory` of the pack.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set: Option<u64>,
    /// What the game gets when the pack does not say: it depends on the mods and the computer.
    pub automatic: u64,
    /// What the computer has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computer: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditResult {
    pub pack: PackInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolve: Option<ResolveReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LaunchResult {
    pub session: SessionStatus,
    pub sync: SyncReport,
    pub install: InstallSummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogsResult {
    pub session: String,
    pub running: bool,
    pub lines: Vec<launch::LogLine>,
    /// Pass as `since` to get only newer lines next time.
    pub next_seq: u64,
}

impl Launcher {
    /// Use `$MCPACK_HOME` (or the platform data dir) for caches and config.
    pub fn new() -> Result<Self> {
        Self::with_paths(Paths::from_env())
    }

    pub fn with_home(home: impl Into<PathBuf>) -> Result<Self> {
        Self::with_paths(Paths::with_home(home))
    }

    fn with_paths(paths: Paths) -> Result<Self> {
        let config = GlobalConfig::load(&paths);
        let http = http::Http::new(config.download_concurrency)?;
        Ok(Self {
            ctx: Arc::new(Ctx { paths, config: std::sync::RwLock::new(config), http, platform: meta::Platform::current(), events: events::EventBus::default() }),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            records: Arc::default(),
            starting: Arc::default(),
            watches: Arc::new(Mutex::new(HashMap::new())),
            pack_locks: Arc::new(Mutex::new(HashMap::new())),
            graphs: Arc::new(Mutex::new(HashMap::new())),
            graph_build: Arc::default(),
            jobs: Arc::default(),
        })
    }

    pub fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    pub fn home(&self) -> &Path {
        &self.ctx.paths.home
    }

    /// The folder of a pack as an absolute path without `..`, given that folder or its `pack.toml`.
    pub(crate) fn norm(dir: &Path) -> PathBuf {
        let d = pack::pack_dir(dir);
        let d = std::path::absolute(&d).unwrap_or(d);
        match d.components().any(|c| c == std::path::Component::ParentDir) {
            true => std::fs::canonicalize(&d).unwrap_or(d),
            false => d,
        }
    }

    /// Wait until nothing else changes this pack: no other call, and no other mcpack process.
    pub(crate) async fn lock_pack(&self, dir: &Path) -> Result<PackGuard> {
        let key = util::path_key(dir);
        let m = self.pack_locks.lock().expect("pack locks").entry(key.clone()).or_default().clone();
        let in_process = m.lock_owned().await;
        let file = self.ctx.paths.home.join("locks").join(format!("{}.lock", util::sha1_bytes(key.as_bytes())));
        let wait = || self.ctx.events.progress(Some(&dir.display().to_string()), None, "resolve", None, "waiting for another mcpack program that works on this pack");
        let between_processes = process::FileLock::wait(&file, PACK_LOCK_PATIENCE, wait).await.map_err(|e| Error::io(dir, e))?;
        Ok(PackGuard { _between_processes: between_processes, _in_process: in_process })
    }

    /// Files that a mod (or other content) of the pack brings with it, by their names.
    pub(crate) fn files_of(&self, dir: &Path, spec: &ModSpec) -> Result<Vec<String>> {
        let lock = LockFile::load(dir)?.unwrap_or_default();
        Ok(lock.closure(&[spec.resolution_fingerprint()]).into_iter().map(|e| e.filename.clone()).collect())
    }

    // ------------------------------------------------------------------ meta

    pub async fn minecraft_versions(&self, include_snapshots: bool) -> Result<Vec<String>> {
        install::list_minecraft_versions(&self.ctx, include_snapshots).await
    }

    pub async fn loader_versions(&self, loader: LoaderKind, minecraft: &str) -> Result<Vec<serde_json::Value>> {
        let v = meta::loader::loader_versions(&self.ctx.http, loader, minecraft).await?;
        Ok(v.into_iter().map(|(v, s)| serde_json::json!({"version": v, "stable": s})).collect())
    }

    /// Where the in-game agent works.
    pub fn agent_support(&self) -> &'static str {
        agent::SUPPORT_SUMMARY
    }

    // ------------------------------------------------------------------ packs

    pub fn pack_init(&self, dir: &Path, name: &str, minecraft: &str, loader: LoaderKind, loader_version: Option<&str>) -> Result<PackInfo> {
        let dir = Self::norm(dir);
        edit::init(&dir, name, minecraft, loader, loader_version.unwrap_or("latest"))?;
        self.pack_show(&dir)
    }

    pub fn pack_show(&self, dir: &Path) -> Result<PackInfo> {
        let dir = Self::norm(dir);
        let pack = Pack::load(&dir)?;
        let lock = LockFile::load(&dir)?;
        let asked: HashMap<String, bool> = pack.all_specs().iter().map(|s| (s.resolution_fingerprint(), s.is_pinned())).collect();
        let content = lock
            .as_ref()
            .map(|l| {
                l.entries
                    .iter()
                    .map(|e| {
                        let by: Vec<bool> = e.requested_by.iter().filter_map(|f| asked.get(f).copied()).collect();
                        LockSummaryEntry {
                            key: e.key.clone(),
                            slug: e.slug.clone().unwrap_or_else(|| match e.source {
                                Source::Url | Source::File => e.filename.clone(),
                                _ => e.project_id.clone(),
                            }),
                            name: e.name.clone(),
                            version: e.version_number.clone(),
                            kind: e.kind,
                            source: match e.source {
                                Source::Modrinth => "modrinth",
                                Source::Curseforge => "curseforge",
                                Source::Url | Source::File => "local",
                            }
                            .into(),
                            dependency: by.is_empty(),
                            size: e.size.unwrap_or(0),
                            filename: e.filename.clone(),
                            deps: e.deps.clone(),
                            manual: e.manual,
                            top_level: !by.is_empty(),
                            pinned: !by.is_empty() && by.iter().all(|pinned| *pinned) && matches!(e.source, Source::Modrinth | Source::Curseforge),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mods = lock.as_ref().map_or(0, |l| l.entries.iter().filter(|e| e.kind == ModKind::Mod).count());
        let mods = mods.max(launch::memory::count_mods(&paths::instance_dir(&dir, pack::DEFAULT_PROFILE)));
        let computer = process::total_memory_mb();
        let memory = MemoryInfo {
            set: pack.file.jvm.memory.as_deref().and_then(launch::memory::parse_mb),
            automatic: launch::memory::default_mb(&pack.file.pack.minecraft, mods, computer),
            computer,
        };
        let sessions = self.sessions().into_iter();
        let running = sessions.filter(|s| s.running && util::same_path(Path::new(&s.pack_dir), &dir)).map(|s| s.id).collect();
        Ok(PackInfo {
            dir: dir.display().to_string(),
            name: pack.file.pack.name.clone(),
            minecraft: pack.file.pack.minecraft.clone(),
            loader: pack.file.pack.loader.kind,
            loader_version_spec: pack.file.pack.loader.version.clone(),
            loader_version: lock.as_ref().map(|l| l.loader_version.clone()).filter(|v| !v.is_empty()),
            profiles: pack.profile_names(),
            pack: serde_json::to_value(&pack.file)?,
            lock_stale: lock.as_ref().is_none_or(|l| l.inputs != pack.resolution_inputs()),
            content,
            running_sessions: running,
            memory,
        })
    }

    /// Effective (merged) settings of a profile.
    pub fn profile_show(&self, dir: &Path, profile: &str) -> Result<pack::EffectiveProfile> {
        Pack::load(Self::norm(dir))?.effective(profile)
    }

    /// Read any value from pack.toml by path (`jvm.memory`, `profiles.test`, `mods[0]`).
    pub fn pack_get(&self, dir: &Path, path: &str) -> Result<serde_json::Value> {
        let pack = Pack::load(Self::norm(dir))?;
        let mut v = serde_json::to_value(&pack.file)?;
        if path.trim().is_empty() {
            return Ok(v);
        }
        for seg in edit::parse_path(path)? {
            v = match (v, seg.parse::<usize>()) {
                (serde_json::Value::Array(mut a), Ok(i)) if i < a.len() => a.swap_remove(i),
                (serde_json::Value::Object(mut o), _) => o.remove(&seg).unwrap_or(serde_json::Value::Null),
                _ => serde_json::Value::Null,
            };
        }
        Ok(v)
    }

    /// Set a pack.toml value by path. Comments and layout are preserved; invalid results are rejected.
    pub async fn pack_set(&self, dir: &Path, path: &str, value: &serde_json::Value) -> Result<EditResult> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let mut ed = PackEditor::open(&dir)?;
        ed.set(&edit::parse_path(path)?, value)?;
        self.remember_state(&dir, &format!("before changing {path}")).await;
        ed.save()?;
        Ok(EditResult { pack: self.pack_show(&dir)?, resolve: None, replaced: None, removed: None })
    }

    pub async fn pack_unset(&self, dir: &Path, path: &str) -> Result<EditResult> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let mut ed = PackEditor::open(&dir)?;
        let removed = ed.unset(&edit::parse_path(path)?)?;
        self.remember_state(&dir, &format!("before changing {path}")).await;
        ed.save()?;
        Ok(EditResult { pack: self.pack_show(&dir)?, resolve: None, replaced: None, removed: Some(removed as usize) })
    }

    /// Add content. With `resolve`, the lock is updated immediately and the edit is rolled back
    /// if resolution fails (so the pack never ends up unresolvable).
    pub async fn pack_add(&self, dir: &Path, profile: Option<&str>, spec: ModSpec, resolve: bool) -> Result<EditResult> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let names = names_of(&dir, &format!("{}:{}", spec.source.as_str(), spec.ident()))?;
        let mut ed = PackEditor::open(&dir)?;
        let replaced = ed.add_mod(profile, &spec, &names)?;
        self.remember_state(&dir, &format!("before {} {}", if replaced { "changing" } else { "adding" }, spec.ident())).await;
        let report = self.save_edit(&dir, ed, resolve.then(|| UpdatePolicy { all: false, only: vec![spec.ident()] })).await?;
        Ok(EditResult { pack: self.pack_show(&dir)?, resolve: report, replaced: Some(replaced), removed: None })
    }

    /// Take content out of a profile; without one, out of the base pack, or else out of the profiles that have it.
    pub async fn pack_remove(&self, dir: &Path, profile: Option<&str>, ident: &str, resolve: bool) -> Result<EditResult> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let meant = meant(&dir, ident)?;
        let mut ed = PackEditor::open(&dir)?;
        let mut removed = ed.remove_mod(profile, &meant)?;
        if removed == 0 && profile.is_none() {
            for (name, p) in Pack::load(&dir)?.file.profiles {
                if p.mods.iter().any(&meant) {
                    removed += ed.remove_mod(Some(&name), &meant)?;
                }
            }
        }
        if removed == 0 {
            let needed_by = LockFile::load(&dir)?.map(|l| l.needed_by(ident)).unwrap_or_default();
            return Err(match needed_by.is_empty() {
                false => Error::Invalid(format!("'{ident}' is only there because {} needs it, and stays as long as that does", needed_by.join(", "))),
                true => Error::NotFound(format!("no mod matching '{ident}' in {}", profile.unwrap_or("this pack"))),
            });
        }
        let name = LockFile::load(&dir)?.and_then(|l| l.entries.into_iter().find(|e| e.matches_ident(ident))).map_or_else(|| ident.to_string(), |e| e.name);
        self.remember_state(&dir, &format!("before removing {name}")).await;
        let report = self.save_edit(&dir, ed, resolve.then(UpdatePolicy::default)).await?;
        Ok(EditResult { pack: self.pack_show(&dir)?, resolve: report, replaced: None, removed: Some(removed) })
    }

    /// Save an edit and resolve the pack with it. When that fails, the pack is as it was before.
    async fn save_edit(&self, dir: &Path, ed: PackEditor, resolve: Option<UpdatePolicy>) -> Result<Option<ResolveReport>> {
        let file = dir.join(pack::PACK_FILE);
        let before = std::fs::read(&file).map_err(|e| Error::io(&file, e))?;
        ed.save()?;
        let Some(policy) = resolve else { return Ok(None) };
        match self.resolve_inner(dir, policy).await {
            Ok(r) => Ok(Some(r)),
            Err(e) => {
                util::write_atomic(&file, &before)?;
                Err(e)
            }
        }
    }

    /// Bring content to the newest versions: everything, or only `ids`. Versions that `pack.toml` names
    /// are given up for that, in the base pack and in every profile.
    pub async fn update(&self, dir: &Path, ids: Vec<String>) -> Result<ResolveReport> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let pack = Pack::load(&dir)?;
        let lists = std::iter::once((None, &pack.file.mods)).chain(pack.file.profiles.iter().map(|(name, p)| (Some(name.as_str()), &p.mods)));
        let mut names = Vec::new();
        for id in &ids {
            names.push((id, names_of(&dir, id)?));
        }
        let mut ed = PackEditor::open(&dir)?;
        let mut known = HashSet::new();
        for (profile, specs) in lists {
            for spec in specs {
                let meant: Vec<&String> = names.iter().filter(|(_, n)| n.iter().any(|n| spec.matches(n))).map(|(id, _)| *id).collect();
                if meant.is_empty() && !ids.is_empty() {
                    continue;
                }
                known.extend(meant);
                if spec.is_pinned() && matches!(spec.source, Source::Modrinth | Source::Curseforge) {
                    let mut free = spec.clone();
                    free.unpin();
                    ed.replace_mod(profile, spec, &free)?;
                }
            }
        }
        // One that is only in the lock is a dependency; it can be updated by itself.
        if let Some((id, _)) = names.iter().find(|(id, n)| !known.contains(id) && n.len() == 1) {
            return Err(Error::NotFound(format!("'{id}' in this pack")));
        }
        let what = if ids.is_empty() { "everything".to_string() } else { ids.join(", ") };
        self.remember_state(&dir, &format!("before updating {what}")).await;
        let policy = UpdatePolicy { all: ids.is_empty(), only: ids.clone() };
        Ok(self.save_edit(&dir, ed, Some(policy)).await?.expect("asked to resolve"))
    }

    /// Install the file `old` of the pack under the name `new`.
    pub(crate) async fn rename_file(&self, dir: &Path, old: &str, new: &str) -> Result<ResolveReport> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let pack = Pack::load(&dir)?;
        let lock = LockFile::load(&dir)?.unwrap_or_default();
        let entry = lock.entries.iter().find(|e| e.filename == old).ok_or_else(|| Error::NotFound(format!("file '{old}' in this pack")))?;
        let names = lock.names_of(&entry.key);
        let mut ed = PackEditor::open(&dir)?;
        let mut listed = false;
        for (profile, specs) in std::iter::once((None, &pack.file.mods)).chain(pack.file.profiles.iter().map(|(name, p)| (Some(name.as_str()), &p.mods))) {
            for spec in specs.iter().filter(|s| names.iter().any(|n| s.matches(n))) {
                // Of several versions of a project, only the one meant.
                if spec.is_pinned() && !matches!(spec.version_spec(), v if v == entry.version_id || v == entry.version_number) {
                    continue;
                }
                listed |= ed.replace_mod(profile, spec, &ModSpec { filename: Some(new.to_string()), ..spec.clone() })?;
            }
        }
        if !listed {
            // Only there because another mod needs it: now it gets an entry of its own.
            let id = Some(entry.slug.clone().unwrap_or_else(|| entry.project_id.clone()));
            let spec = ModSpec { source: entry.source, id, filename: Some(new.to_string()), ..Default::default() };
            ed.add_mod(None, &spec, &names)?;
        }
        self.remember_state(&dir, &format!("before renaming {old}")).await;
        Ok(self.save_edit(&dir, ed, Some(UpdatePolicy::default())).await?.expect("asked to resolve"))
    }

    // ------------------------------------------------------------------ resolve / sync

    pub async fn resolve(&self, dir: &Path, policy: UpdatePolicy) -> Result<ResolveReport> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        self.remember_state(&dir, if policy.all || !policy.only.is_empty() { "before updating" } else { "before resolving" }).await;
        self.resolve_inner(&dir, policy).await
    }

    async fn resolve_inner(&self, dir: &Path, policy: UpdatePolicy) -> Result<ResolveReport> {
        let pack = Pack::load(dir)?;
        let old = LockFile::load(dir)?;
        let (lock, mut report) = resolve::resolve(&self.ctx, &pack, old.as_ref(), policy).await?;
        lock.save(dir)?;
        report.lock_written = true;
        Ok(report)
    }

    /// Which entries have newer compatible versions (nothing is written).
    pub async fn check_updates(&self, dir: &Path) -> Result<Vec<resolve::EntryChange>> {
        let dir = Self::norm(dir);
        let pack = Pack::load(&dir)?;
        let old = LockFile::load(&dir)?;
        let (_, report) = resolve::resolve(&self.ctx, &pack, old.as_ref(), UpdatePolicy { all: true, only: vec![] }).await?;
        Ok(report.changed)
    }

    /// Load the lock, re-resolving if pack.toml changed since it was written. Needs the pack's lock.
    pub(crate) async fn ensure_lock(&self, pack: &Pack) -> Result<(LockFile, Option<ResolveReport>)> {
        let old = LockFile::load(&pack.dir)?;
        if let Some(l) = old.as_ref().filter(|l| l.inputs == pack.resolution_inputs()) {
            return Ok((l.clone(), None));
        }
        let (lock, mut report) = resolve::resolve(&self.ctx, pack, old.as_ref(), UpdatePolicy::default()).await?;
        lock.save(&pack.dir)?;
        report.lock_written = true;
        Ok((lock, Some(report)))
    }

    /// Make the instance for `profile` match the pack. `dry_run` reports without writing.
    pub async fn sync(&self, dir: &Path, profile: &str, agent: Option<bool>, dry_run: bool) -> Result<SyncReport> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let pack = Pack::load(&dir)?;
        pack.effective(profile)?;
        let (lock, resolved) = self.ensure_lock(&pack).await?;
        let mut report = instance::sync(&self.ctx, &pack, &lock, profile, agent, dry_run).await?;
        if let Some(r) = resolved {
            report.warnings.splice(0..0, r.warnings);
        }
        if !dry_run && report.restart_required && self.running_session(&dir, profile).is_some() {
            report.warnings.push("a session for this profile is running; restart it to apply all changes".into());
        }
        Ok(report)
    }

    /// Download the game, loader, libraries, assets and Java for a pack.
    pub async fn install(&self, dir: &Path, profile: &str) -> Result<InstallSummary> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let pack = Pack::load(&dir)?;
        let eff = pack.effective(profile)?;
        let (lock, _) = self.ensure_lock(&pack).await?;
        let ev = self.ctx.events.clone();
        let pack_s = dir.display().to_string();
        let (_, summary) = install::install(&self.ctx, &eff.minecraft, lock.loader, &lock.loader_version, eff.jvm.java.as_deref(), false, &|phase, f, d| {
            ev.progress_profile(Some(&pack_s), Some(profile), None, phase, f, d)
        })
        .await?;
        Ok(summary)
    }

    /// Pre-launch validation: syncs the instance, then checks jars, deps, Java and manual downloads.
    pub async fn check(&self, dir: &Path, profile: &str) -> Result<CheckReport> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let pack = Pack::load(&dir)?;
        let (lock, _) = self.ensure_lock(&pack).await?;
        let running = self.running_session(&dir, profile).is_some();
        let sync = instance::sync(&self.ctx, &pack, &lock, profile, None, running).await?;
        let eff = pack.effective(profile)?;
        let mut problems: Vec<Problem> = Vec::new();
        for m in &sync.missing_manual {
            problems.push(
                Problem::error("manual_download", format!("{} ({}) must be downloaded manually", m.name, m.filename))
                    .suggest(format!(
                        "download from {} into <pack>/manual/ or your Downloads folder",
                        m.page_url.as_deref().unwrap_or("CurseForge")
                    )),
            );
        }
        for e in &sync.errors {
            problems.push(Problem::error("sync_error", e.clone()));
        }
        for w in &sync.warnings {
            problems.push(Problem::warning("sync_warning", w.clone()));
        }
        let entries = lock.closure(&eff.top_fingerprints());
        let keys: std::collections::BTreeSet<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        for e in &entries {
            for inc in &e.incompatible {
                if keys.contains(inc.as_str()) {
                    problems.push(
                        Problem::error("incompatible_mods", format!("{} declares incompatibility with {inc}", e.name))
                            .mods(vec![e.key.clone(), inc.clone()]),
                    );
                }
            }
        }
        let inst = paths::instance_dir(&dir, profile);
        let (at, loader, mc) = (inst.clone(), lock.loader, eff.minecraft.clone());
        let check::Scan { mods, unknown, problems: of_files } = tokio::task::spawn_blocking(move || check::scan(&at, loader, &mc)).await.map_err(|e| Error::Other(e.to_string()))?;
        problems.extend(of_files);
        let java_major = install::version_json(&self.ctx, &eff.minecraft, lock.loader, &lock.loader_version)
            .await
            .ok()
            .and_then(|v| v.java_version.map(|j| j.major_version));
        if lock.loader != LoaderKind::Vanilla {
            problems.extend(check::check_mods(&mods, &eff.minecraft, java_major, lock.loader, &lock.loader_version));
        } else if !mods.is_empty() {
            problems.push(Problem::warning("vanilla_with_mods", "pack is vanilla but mods/ contains mod jars; they will not load"));
        }
        for f in unknown {
            // Old Forge puts every file on the class path, so libraries can be there for a reason.
            let old = check::is_old_forge(lock.loader, &eff.minecraft);
            let p = Problem::warning("not_a_mod", format!("mods/{f} contains no mod"));
            problems.push(Problem { severity: if old { "info".into() } else { p.severity.clone() }, ..p });
        }
        problems.extend(self.check_settings(&eff, &inst, java_major).await);
        let ok = !problems.iter().any(|p| p.severity == "error");
        Ok(CheckReport {
            ok,
            mods_scanned: mods.len(),
            mods: mods
                .iter()
                .filter(|m| !m.id.is_empty())
                .map(|m| check::ModSummary { id: m.id.clone(), version: m.version.clone(), file: m.file.clone() })
                .collect(),
            problems,
        })
    }

    /// Settings that would keep the game from starting.
    async fn check_settings(&self, eff: &pack::EffectiveProfile, inst: &Path, java_needed: Option<u32>) -> Vec<Problem> {
        let mut out = Vec::new();
        let sizes = [("jvm.memory", &eff.jvm.memory), ("jvm.min_memory", &eff.jvm.min_memory)];
        let read = sizes.map(|(name, v)| v.as_deref().map(|v| launch::memory::setting(name, v)));
        for e in read.iter().flatten().filter_map(|r| r.as_ref().err()) {
            out.push(Problem::error("jvm_options", e.to_string()).suggest("pack_set path=\"jvm.memory\" value=\"4G\", or pack_unset it to let mcpack choose"));
        }
        let heap = read[0].as_ref().and_then(|r| r.as_ref().ok().copied());
        if let (Some(heap), Some(most)) = (heap, process::total_memory_mb().map(launch::memory::most_for)) {
            if heap > most {
                let (heap, most) = (launch::memory::shown(heap), launch::memory::shown(most));
                out.push(Problem::warning("system_memory", format!("jvm.memory is {heap}, but this computer can only spare {most}; the game gets {most}")));
            }
        }
        let (default, n) = launch::memory::default_for(&eff.minecraft, inst);
        if let Some(heap) = heap.filter(|h| h * 2 <= default) {
            let (heap, default) = (launch::memory::shown(heap), launch::memory::shown(default));
            out.push(Problem::warning("low_memory", format!("jvm.memory is {heap}, which is little for {n} mods: the game will be slow or run out of memory")).suggest(format!("pack_set path=\"jvm.memory\" value=\"{default}\"")));
        }
        if let Some(j) = eff.jvm.java.as_deref().filter(|j| !j.trim().is_empty()) {
            let why = match meta::java::detect_major(&meta::java::executable(j)).await {
                None => Some(format!("jvm.java is {j}, which is not a working Java")),
                Some(m) => java_needed.filter(|n| m < *n).map(|n| format!("jvm.java is {j}, which is Java {m}; this version of Minecraft needs Java {n}")),
            };
            out.extend(why.map(|w| Problem::error("wrong_java", w).suggest("pack_unset path=\"jvm.java\": mcpack then uses the right Java")));
        }
        out
    }

    /// How the pack's mods relate (see [`graph`]). Syncs the instance first when it never was.
    pub async fn mod_graph(&self, dir: &Path, profile: &str, refresh: bool) -> Result<Arc<graph::Graph>> {
        let dir = Self::norm(dir);
        let pack = Pack::load(&dir)?;
        let eff = pack.effective(profile)?;
        let inst = paths::instance_dir(&dir, profile);
        let lock = {
            let _g = self.lock_pack(&dir).await?;
            let (lock, _) = self.ensure_lock(&pack).await?;
            let running = self.running_session(&dir, profile).is_some();
            instance::sync(&self.ctx, &pack, &lock, profile, None, running).await?;
            lock
        };
        let name = pack.file.pack.name.clone();
        let src = graph::source::Source::instance(&inst, &name, &eff.minecraft, lock.loader, &lock.loader_version);
        self.build_graph(src, refresh).await
    }

    /// The same for any instance folder or zip (other launchers' packs included).
    pub async fn mod_graph_at(&self, path: &Path, refresh: bool) -> Result<Arc<graph::Graph>> {
        let path = path.to_path_buf();
        let src = tokio::task::spawn_blocking(move || graph::source::Source::open(&path)).await.map_err(|e| Error::Other(e.to_string()))??;
        self.build_graph(src, refresh).await
    }

    async fn build_graph(&self, src: graph::source::Source, refresh: bool) -> Result<Arc<graph::Graph>> {
        let _one = self.graph_build.lock().await;
        let key = src.path.clone();
        let cached = self.graphs.lock().expect("graphs").get(&key).cloned();
        let g = tokio::task::spawn_blocking(move || -> Result<Arc<graph::Graph>> {
            if let Some(g) = cached.filter(|g| !refresh && g.fingerprint == src.fingerprint()) {
                return Ok(g);
            }
            graph::build(&src).map(Arc::new)
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))??;
        self.graphs.lock().expect("graphs").insert(key, g.clone());
        Ok(g)
    }

    // ------------------------------------------------------------------ runtime diagnostics

    /// What the last (or current) game of a profile spent its time and memory on, per thread and mod.
    /// `file`: another recording of [`runtime::recordings`].
    pub async fn runtime_report(&self, dir: &Path, profile: &str, file: Option<&str>) -> Result<runtime::Report> {
        let inst = paths::instance_dir(&Self::norm(dir), profile);
        let latest = runtime::recordings(&inst).into_iter().rfind(|r| r.kind == "session");
        // Crash reports from before this game are old news.
        let log = self.diagnose_since(dir, profile, None, latest.as_ref().map(|r| r.started_ms), false)?;
        let Some(latest) = latest else {
            if file.is_none() {
                return Ok(runtime::Report::from_log(log));
            }
            return Err(Error::NotFound(format!("recording '{}'", file.unwrap_or_default())));
        };
        let g = self.mod_graph(dir, profile, false).await?;
        let mut rep = self.runtime_report_at(inst, g, file).await?;
        rep.log = (rep.file == latest.file).then_some(log);
        Ok(rep)
    }

    /// The same for an instance folder of another launcher: its log and crash report.
    pub fn runtime_report_path(&self, inst: &Path) -> runtime::Report {
        let crash = diagnose::crash_of_latest_log(inst);
        let run = diagnose::Run { instance: Some(inst), crash: crash.as_deref(), ..Default::default() };
        runtime::Report::from_log(diagnose::of_run(&diagnose::latest_log(inst), run))
    }

    async fn runtime_report_at(&self, inst: PathBuf, g: Arc<graph::Graph>, file: Option<&str>) -> Result<runtime::Report> {
        let list = runtime::recordings(&inst);
        let pick = match file {
            Some(f) => list.iter().find(|r| r.file == f).ok_or_else(|| Error::NotFound(format!("recording '{f}'")))?,
            None => list.iter().rev().find(|r| r.kind == "session").ok_or_else(|| Error::NotFound("no recorded game yet".into()))?,
        }
        .clone();
        tokio::task::spawn_blocking(move || {
            let r = runtime::load(&runtime::recordings_dir(&inst).join(&pick.file))?;
            let mut rep = runtime::analyze(&r, &g, pick.kind, &pick.file);
            rep.recordings = list;
            Ok(rep)
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))?
    }

    /// The raw recording behind a report (for exports).
    pub fn recording(&self, dir: &Path, profile: &str, file: &str) -> Result<runtime::Recording> {
        let inst = paths::instance_dir(&Self::norm(dir), profile);
        // Only names from the list: `file` never leaves the folder.
        if !runtime::recordings(&inst).iter().any(|r| r.file == file) {
            return Err(Error::NotFound(format!("recording '{file}'")));
        }
        runtime::load(&runtime::recordings_dir(&inst).join(file))
    }

    /// Watch a running game closely for a few seconds.
    pub async fn runtime_sample(&self, session: &str, length: Duration, interval_ms: u64) -> Result<runtime::Report> {
        let st = self.session_status(session)?;
        let params = serde_json::json!({"ms": length.as_millis() as u64, "interval_ms": interval_ms});
        let raw = self.agent_call(session, "sample", params, length + Duration::from_secs(30)).await?;
        let inst = PathBuf::from(&st.instance_dir);
        let started = raw.get("started_ms").and_then(|v| v.as_u64()).unwrap_or_else(util::now_millis);
        let file = runtime::save_sample(&inst, started, &raw)?;
        let g = self.mod_graph(Path::new(&st.pack_dir), &st.profile, false).await?;
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.runtime_report_at(inst, g, Some(&name)).await
    }

    /// Count live objects and compare with the previous count of the same game.
    /// With `wait`, counts now, waits, and counts again. The game pauses briefly for each count.
    pub async fn memory_check(&self, session: &str, wait: Option<Duration>) -> Result<runtime::LeakReport> {
        let st = self.session_status(session)?;
        let count = || async {
            let v = self.agent_call(session, "histogram", serde_json::json!({}), Duration::from_secs(120)).await?;
            let mut h: runtime::Histogram = serde_json::from_value(v)?;
            h.taken_ms = util::now_millis();
            Ok::<_, Error>(h)
        };
        let file = runtime::recordings_dir(Path::new(&st.instance_dir)).join("heap").join(format!("{session}.json"));
        let before = match wait {
            Some(w) => {
                let h = count().await?;
                tokio::time::sleep(w).await;
                Some(h)
            }
            None => std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()),
        };
        let now = count().await?;
        // One file per game; those of earlier games are of no use any more.
        if let Some(d) = file.parent() {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                if e.path() != file && e.path().extension().is_some_and(|x| x == "json") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        util::write_atomic(&file, serde_json::to_string(&now)?.as_bytes())?;
        let g = self.mod_graph(Path::new(&st.pack_dir), &st.profile, false).await?;
        Ok(runtime::compare(before.as_ref(), &now, &g))
    }

    /// Subscribe to push events (logs, session state, progress, activity, watch).
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<events::Event> {
        self.ctx.events.subscribe()
    }

    // ------------------------------------------------------------------ discovery

    pub async fn search(&self, source: Source, query: &str, filters: SearchFilters) -> Result<Vec<SearchHit>> {
        match source {
            Source::Modrinth => Modrinth::new(self.ctx.http.clone(), &self.ctx.cfg()).search(query, &filters).await,
            Source::Curseforge => {
                CurseForge::new(self.ctx.http.clone(), &self.ctx.cfg())?.search(query, &filters).await
            }
            other => Err(Error::Invalid(format!("cannot search source '{}'", other.as_str()))),
        }
    }

    pub async fn mod_versions(&self, source: Source, id: &str, minecraft: Option<&str>, loader: Option<LoaderKind>) -> Result<Vec<VersionSummary>> {
        match source {
            Source::Modrinth => Modrinth::new(self.ctx.http.clone(), &self.ctx.cfg()).list_versions(id, minecraft, loader).await,
            Source::Curseforge => {
                CurseForge::new(self.ctx.http.clone(), &self.ctx.cfg())?
                    .list_versions(id, minecraft, loader)
                    .await
            }
            other => Err(Error::Invalid(format!("source '{}' has no versions", other.as_str()))),
        }
    }

    // ------------------------------------------------------------------ config

    pub fn config(&self) -> GlobalConfig {
        let mut c = self.ctx.cfg();
        if c.curseforge_api_key.is_some() {
            c.curseforge_api_key = Some("<set>".into());
        } else if crate::source::curseforge::effective_key(None).is_some() {
            // The launcher's own key compiled into this build; never persisted to config.toml.
            c.curseforge_api_key = Some("<built-in>".into());
        }
        c
    }

    /// Persist a global config value (applies immediately).
    pub fn config_set(&self, key: &str, value: &str) -> Result<GlobalConfig> {
        // Not the merged settings: a key given by environment variable must not end up in the file.
        let mut c = GlobalConfig::load_to_edit(&self.ctx.paths)?;
        let value = value.trim();
        match key {
            "curseforge_api_key" if matches!(value, "<set>" | "<built-in>" | "<redacted>") => {}
            // Often pasted with the quotes around it.
            "curseforge_api_key" => c.curseforge_api_key = Some(value.trim_matches(['"', '\'']).trim().to_string()).filter(|v| !v.is_empty()),
            "curseforge_api" => c.curseforge_api = Some(value.to_string()).filter(|v| !v.is_empty()),
            "modrinth_api" => c.modrinth_api = Some(value.to_string()).filter(|v| !v.is_empty()),
            "username" if value.is_empty() || value.encode_utf16().count() > launch::args::MAX_NAME => {
                return Err(Error::Invalid(format!("a player name has 1 to {} characters", launch::args::MAX_NAME)));
            }
            "username" => c.username = value.to_string(),
            "java_path" => c.java_path = Some(value.to_string()).filter(|v| !v.is_empty()),
            "download_concurrency" => {
                let n = value.parse().ok().filter(|n| (1..=64).contains(n));
                c.download_concurrency = n.ok_or_else(|| Error::Invalid("download_concurrency must be a number from 1 to 64".into()))?
            }
            "history_limit" => {
                let n = value.parse().ok().filter(|n| *n <= 1000);
                c.history_limit = n.ok_or_else(|| Error::Invalid("history_limit must be a number from 0 (no history) to 1000".into()))?
            }
            "share_settings" => c.share_settings = value.parse().map_err(|_| Error::Invalid("share_settings must be true or false".into()))?,
            other => return Err(Error::Invalid(format!("unknown config key '{other}'"))),
        }
        c.save(&self.ctx.paths)?;
        *self.ctx.config.write().expect("config lock") = GlobalConfig::load(&self.ctx.paths);
        Ok(c)
    }
}

/// See [`LockFile::names_of`]; also for packs that were never resolved.
fn names_of(dir: &Path, ident: &str) -> Result<Vec<String>> {
    Ok(LockFile::load(dir)?.map_or_else(|| vec![ident.to_string()], |l| l.names_of(ident)))
}

/// Which entries of pack.toml `ident` means: a name, or the key of a lock entry.
fn meant(dir: &Path, ident: &str) -> Result<impl Fn(&ModSpec) -> bool> {
    let names = names_of(dir, ident)?;
    let pack = Pack::load(dir)?;
    let exactly: Vec<ModSpec> = match LockFile::load(dir)?.as_ref().and_then(|l| l.asked_for(ident)) {
        Some(asked) => pack.all_specs().into_iter().filter(|s| asked(s)).collect(),
        None => Vec::new(),
    };
    Ok(move |spec: &ModSpec| match exactly.is_empty() {
        true => names.iter().any(|n| spec.matches(n)),
        false => exactly.contains(spec),
    })
}
