//! `doctor`: detect pack problems (resolution, jar metadata, what the last game crashed with, and
//! optionally a real launch) and fix what can be fixed automatically, iterating until clean.
//!
//! Automatic fixes:
//! - missing dependency (declared in a jar but not on Modrinth/CurseForge) → add the dependency
//! - mod built for another Minecraft version / dependency too old → re-resolve to latest compatible
//! - missing class owned by a known library → add that library
//! - out of memory → raise `jvm.memory`
//! - a mod that fails or crashes the game → update that mod once
//! - a core mod that old Forge loads before the library it is built on → rename the library's file
//!
//! Not auto-fixed (reported with suggestions): incompatible mod pairs, duplicates of
//! unmanaged jars, manual CurseForge downloads, graphics driver issues.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::check::CheckReport;
use crate::diagnose::Problem;
use crate::error::{Error, Result};
use crate::launch::memory;
use crate::pack::lock::LockFile;
use crate::pack::schema::{ModSpec, Source};
use crate::pack::{self, Pack};
use crate::resolve::UpdatePolicy;
use crate::source::modrinth::Modrinth;
use crate::source::SearchFilters;
use crate::testing::{SmokeOptions, SmokeResult};
use crate::{util, Launcher};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DoctorOptions {
    #[serde(default)]
    pub profile: Option<String>,
    /// Also launch the client (smoke test) to catch runtime errors (default false).
    #[serde(default)]
    pub smoke: bool,
    /// Apply fixes (default true). With false, only reports planned fixes.
    #[serde(default)]
    pub apply: Option<bool>,
    /// Maximum fix rounds (default 5).
    #[serde(default)]
    pub max_rounds: Option<u32>,
    /// Smoke test timeout in seconds.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Launch even when files are missing that only a person can download.
    #[serde(default)]
    pub allow_missing: bool,
    /// Only add what these files (names in the instance) need, and leave the rest of the pack alone.
    #[serde(skip)]
    pub only_needs_of: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorAction {
    pub round: u32,
    /// add_dependency | update_mod | update_all | raise_memory | rename_file
    pub kind: String,
    pub target: String,
    pub reason: String,
    pub applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub rounds: u32,
    pub actions: Vec<DoctorAction>,
    /// Problems still present (errors and warnings) after fixing.
    pub remaining: Vec<Problem>,
    /// The last game crashed, and some of this was done because of its log. Only the next game shows whether it helped.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub after_crash: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smoke: Option<SmokeResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Fix {
    /// To the base pack, or to the profile whose mod needs it.
    AddDependency { mod_id: String, profile: Option<String> },
    UpdateMod { ident: String },
    UpdateAll,
    RaiseMemory,
    /// Old Forge loads core mods in the order of their file names.
    LoadFirst { file: String },
}

/// Known mod ids (Fabric, Quilt, Forge, NeoForge) → Modrinth slugs.
fn known_slug(mod_id: &str) -> Option<&'static str> {
    let id = mod_id.to_ascii_lowercase();
    if id == "fabric" || id == "fabric-api" || id.starts_with("fabric-") && (id.ends_with("-v0") || id.ends_with("-v1") || id.ends_with("-v2") || id.ends_with("-v3") || id.ends_with("-base") || id.contains("-api")) {
        return Some("fabric-api");
    }
    const MAP: &[(&str, &str)] = &[
        ("cloth-config", "cloth-config"),
        ("cloth-config2", "cloth-config"),
        ("cloth_config", "cloth-config"),
        ("architectury", "architectury-api"),
        ("modmenu", "modmenu"),
        ("yet_another_config_lib_v3", "yacl"),
        ("yet-another-config-lib", "yacl"),
        ("yacl", "yacl"),
        ("geckolib", "geckolib"),
        ("owo", "owo-lib"),
        ("owo-lib", "owo-lib"),
        ("fabric-language-kotlin", "fabric-language-kotlin"),
        ("fabric_language_kotlin", "fabric-language-kotlin"),
        ("trinkets", "trinkets"),
        ("cardinal-components", "cardinal-components-api"),
        ("cardinal-components-base", "cardinal-components-api"),
        ("cardinal-components-entity", "cardinal-components-api"),
        ("puzzleslib", "puzzles-lib"),
        ("forgeconfigapiport", "forge-config-api-port"),
        ("midnightlib", "midnightlib"),
        ("balm-fabric", "balm"),
        ("balm", "balm"),
        ("resourcefullib", "resourceful-lib"),
        ("resourcefulconfig", "resourceful-config"),
        ("kotlinforforge", "kotlin-for-forge"),
        ("bookshelf", "bookshelf-lib"),
        ("collective", "collective"),
        ("lithostitched", "lithostitched"),
        ("terrablender", "terrablender"),
        ("indium", "indium"),
        ("sodium", "sodium"),
        ("iris", "iris"),
        ("qsl", "qsl"),
        ("quilted_fabric_api", "qsl"),
        ("placeholder-api", "placeholder-api"),
        ("libz", "libz"),
        ("azurelib", "azurelib"),
        ("patchouli", "patchouli"),
        ("playeranimator", "playeranimator"),
        // Common Forge / NeoForge library mods.
        ("jei", "jei"),
        ("curios", "curios"),
        ("citadel", "citadel"),
        ("moonlight", "moonlight"),
        ("framework", "framework"),
        ("creativecore", "creativecore"),
        ("blueprint", "blueprint"),
        ("ftblibrary", "ftb-library-forge"),
        ("rhino", "rhino"),
        ("kubejs", "kubejs"),
        ("mixinextras", "mixinextras"),
        ("zeta", "zeta"),
        ("placebo", "placebo"),
        ("cupboard", "cupboard"),
        ("configured", "configured"),
        ("supermartijn642corelib", "supermartijn642s-core-lib"),
        ("supermartijn642configlib", "supermartijn642s-config-lib"),
        ("sophisticatedcore", "sophisticated-core"),
        ("glitchcore", "glitchcore"),
        ("player-animator", "playeranimator"),
        ("cristellib", "cristel-lib"),
    ];
    MAP.iter().find(|(k, _)| *k == id).map(|(_, v)| *v)
}

fn normalize(s: &str) -> String {
    s.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

impl Launcher {
    /// Find a Modrinth project id/slug for a Fabric mod id.
    pub async fn find_project_for_mod_id(&self, mod_id: &str, minecraft: &str, loader: crate::LoaderKind) -> Option<String> {
        if let Some(s) = known_slug(mod_id) {
            return Some(s.to_string());
        }
        let mr = Modrinth::new(self.ctx.http.clone(), &self.ctx.cfg());
        for cand in [mod_id.to_string(), mod_id.replace('_', "-")] {
            if let Ok(p) = mr.project(&cand).await {
                if p.project_type == "mod" {
                    return Some(p.slug.unwrap_or(p.id));
                }
            }
        }
        let hits = mr
            .search(
                &mod_id.replace(['_', '-'], " "),
                &SearchFilters { minecraft: Some(minecraft.into()), loader: Some(loader), kind: None, limit: 5 },
            )
            .await
            .ok()?;
        let want = normalize(mod_id);
        hits.iter()
            .find(|h| h.slug.as_deref().map(normalize).as_deref() == Some(want.as_str()) || normalize(&h.title) == want)
            .map(|h| h.slug.clone().unwrap_or_else(|| h.id.clone()))
    }

    /// Detect and auto-fix pack problems. See module docs for what is fixed.
    pub async fn doctor(&self, dir: &Path, opts: DoctorOptions) -> Result<DoctorReport> {
        let dir = Self::norm(dir);
        let profile = opts.profile.clone().unwrap_or_else(|| crate::pack::DEFAULT_PROFILE.to_string());
        let apply = opts.apply.unwrap_or(true);
        let max_rounds = opts.max_rounds.unwrap_or(5).max(1);
        let mut actions: Vec<DoctorAction> = Vec::new();
        let mut tried: BTreeSet<Fix> = BTreeSet::new();
        let mut smoke: Option<SmokeResult> = None;
        let mut remaining: Vec<Problem>;
        let mut round = 0;
        // Of no use once the pack has changed: then it is another game that starts next.
        let of_last_game = match opts.smoke || opts.only_needs_of.is_some() {
            true => Vec::new(),
            false => self.crash_of_last_game(&dir, &profile),
        };
        let mut after_crash = false;

        loop {
            round += 1;
            // Resolution errors surface here as Err; report them as problems.
            let check = match self.check(&dir, &profile).await {
                Ok(c) => c,
                Err(e) => CheckReport {
                    ok: false,
                    problems: vec![Problem::error("resolve_failed", e.to_string())
                        .suggest("fix or remove the entry named in the message (mod_versions lists versions for this Minecraft/loader)")],
                    ..Default::default()
                },
            };
            let mut problems: Vec<Problem> = check.problems.clone();
            let launchable = check.problems.iter().all(|p| p.severity != "error" || (opts.allow_missing && p.kind == "manual_download"));
            if opts.smoke && launchable {
                let smoke_opts = SmokeOptions {
                    profile: Some(profile.clone()),
                    timeout_secs: opts.timeout_secs,
                    allow_missing: opts.allow_missing,
                    ..Default::default()
                };
                let r = self.smoke_test(&dir, smoke_opts).await?;
                if !r.passed {
                    if let Some(d) = &r.diagnosis {
                        problems.extend(d.problems.iter().cloned());
                    } else {
                        problems.push(Problem::error("smoke_failed", r.error.clone().unwrap_or_else(|| r.outcome.clone())));
                    }
                }
                smoke = Some(r);
            }
            if round == 1 {
                problems.extend(of_last_game.iter().filter(|p| !check.problems.iter().any(|c| c.kind == p.kind && c.mods == p.mods)).cloned());
            }
            if let Some(files) = &opts.only_needs_of {
                let of_files: BTreeSet<&str> = check.mods.iter().filter(|m| files.iter().any(|f| file_of(&m.file) == f)).map(|m| m.id.as_str()).collect();
                problems.retain(|p| p.kind == "missing_dependency" && p.mods.first().is_some_and(|m| of_files.contains(m.as_str())));
            }
            remaining = problems.clone();
            let errors: Vec<&Problem> = problems.iter().filter(|p| p.severity == "error").collect();
            if errors.is_empty() || round > max_rounds {
                break;
            }

            let pack = Pack::load(&dir)?;
            let lock = LockFile::load(&dir)?.unwrap_or_default();
            let mut fixes: Vec<(Fix, String)> = Vec::new();
            for p in &errors {
                if let Some(f) = self.plan_fix(p, &pack, &lock, &check, &profile).await {
                    if !tried.contains(&f) && !fixes.iter().any(|(x, _)| *x == f) {
                        fixes.push((f, p.message.clone()));
                    }
                }
            }
            if fixes.is_empty() {
                break;
            }
            if apply && actions.is_empty() {
                self.remember_state(&dir, "before the repair").await;
            }
            for (fix, reason) in fixes {
                tried.insert(fix.clone());
                after_crash |= apply && of_last_game.iter().any(|p| p.message == reason);
                let (kind, target) = match &fix {
                    Fix::AddDependency { mod_id, .. } => ("add_dependency", mod_id.clone()),
                    Fix::UpdateMod { ident } => ("update_mod", ident.clone()),
                    Fix::UpdateAll => ("update_all", "*".to_string()),
                    Fix::RaiseMemory => ("raise_memory", "jvm.memory".to_string()),
                    Fix::LoadFirst { file } => ("rename_file", file.clone()),
                };
                let mut action = DoctorAction { round, kind: kind.into(), target: target.clone(), reason, applied: false, error: None };
                if apply {
                    let res = self.apply_fix(&dir, &pack, &profile, &fix).await;
                    match res {
                        Ok(t) => {
                            action.applied = true;
                            action.target = t;
                        }
                        Err(e) => action.error = Some(e.to_string()),
                    }
                }
                actions.push(action);
            }
            if !apply {
                break;
            }
        }
        let ok = !remaining.iter().any(|p| p.severity == "error");
        Ok(DoctorReport { ok, rounds: round, actions, remaining, after_crash, smoke })
    }

    /// What the last game of a profile says about its crash, unless the pack was changed since.
    fn crash_of_last_game(&self, dir: &Path, profile: &str) -> Vec<Problem> {
        let of_profile = |s: &crate::SessionStatus| s.profile == profile && util::same_path(Path::new(&s.pack_dir), dir);
        let Some(last) = self.sessions().into_iter().rev().find(of_profile) else { return Vec::new() };
        let failed = last.problem.is_some() || last.exit.as_ref().is_some_and(|e| e.crashed && !e.requested);
        let changed = [pack::PACK_FILE, pack::lock::LOCK_FILE].iter().filter_map(|f| util::modified_ms(&dir.join(f))).max().unwrap_or(0);
        if !failed || changed > last.started_ms {
            return Vec::new();
        }
        self.diagnose(dir, profile, Some(&last.id)).map(|d| d.problems).unwrap_or_default()
    }

    async fn plan_fix(&self, p: &Problem, pack: &Pack, lock: &LockFile, check: &CheckReport, profile: &str) -> Option<Fix> {
        let mc = &pack.file.pack.minecraft;
        let loader = pack.file.pack.loader.kind;
        // Map a jar mod id to the pack entry identifier that provides it.
        let entry_for_mod_id = |mod_id: &str| {
            let file = check.mods.iter().find(|m| m.id == mod_id).map(|m| file_of(&m.file))?;
            lock.entries.iter().find(|e| e.filename == file)
        };
        let ident_for_mod_id = |mod_id: &str| entry_for_mod_id(mod_id).map(|e| e.slug.clone().unwrap_or_else(|| e.project_id.clone()));
        let is_top = |ident: &str| {
            let names = lock.names_of(ident);
            pack.all_specs().iter().any(|s| names.iter().any(|n| s.matches(n)))
        };
        match p.kind.as_str() {
            "missing_dependency" | "missing_class" => {
                let dep = if p.kind == "missing_class" { p.mods.first()? } else { p.mods.get(1)? };
                let mod_id = self.find_project_for_mod_id(dep, mc, loader).await?;
                // A mod that only this profile has needs it only here.
                let in_base = |e: &crate::pack::lock::LockEntry| {
                    let base = pack.effective(crate::pack::DEFAULT_PROFILE).map(|b| b.top_fingerprints()).unwrap_or_default();
                    lock.closure(&base).iter().any(|b| b.key == e.key)
                };
                let needs_it = (p.kind == "missing_dependency").then(|| p.mods.first().and_then(|m| entry_for_mod_id(m))).flatten();
                let only_here = profile != crate::pack::DEFAULT_PROFILE && needs_it.is_some_and(|e| !in_base(e));
                Some(Fix::AddDependency { mod_id, profile: only_here.then(|| profile.to_string()) })
            }
            "wrong_dependency_version" | "wrong_java" => {
                let modid = p.mods.first()?;
                let dep = p.mods.get(1).map(String::as_str).unwrap_or("");
                // Mod built for another MC/Java: update the mod itself. Otherwise update the dependency.
                let target = if matches!(dep, "minecraft" | "java" | "fabricloader" | "") { modid.as_str() } else { dep };
                match ident_for_mod_id(target) {
                    Some(ident) if is_top(&ident) => Some(Fix::UpdateMod { ident }),
                    Some(_) => Some(Fix::UpdateAll),
                    None => None,
                }
            }
            "out_of_memory" => self.more_memory(pack, profile).map(|_| Fix::RaiseMemory),
            "coremod_order" => {
                let file = p.files.get(1)?.rsplit('/').next()?;
                lock.entries.iter().any(|e| e.filename == file).then(|| Fix::LoadFirst { file: file.to_string() })
            }
            "mixin_failure" | "suspected_mods" | "mod_crash" => {
                let by_name = |n: &str| lock.entries.iter().find(|e| e.matches_ident(n)).map(|e| e.slug.clone().unwrap_or(e.project_id.clone()));
                let of_mod = p.mods.first().and_then(|m| ident_for_mod_id(m).or_else(|| by_name(m)));
                let ident = of_mod.or_else(|| by_name(p.files.first()?.rsplit('/').next()?))?;
                if is_top(&ident) {
                    Some(Fix::UpdateMod { ident })
                } else {
                    Some(Fix::UpdateAll)
                }
            }
            _ => None,
        }
    }

    /// The next larger heap for a pack that ran out of memory, in MB, if this computer has it.
    fn more_memory(&self, pack: &Pack, profile: &str) -> Option<u64> {
        let eff = pack.effective(profile).ok()?;
        let set = eff.jvm.memory.as_deref().and_then(memory::parse_mb);
        let now = set.unwrap_or_else(|| memory::default_for(&eff.minecraft, &crate::paths::instance_dir(&pack.dir, profile)).0);
        let most = crate::process::total_memory_mb().map_or(12 * 1024, memory::most_for).min(16 * 1024);
        let next = (now + 2048).min(most) / 512 * 512;
        (next > now).then_some(next)
    }

    async fn apply_fix(&self, dir: &Path, pack: &Pack, profile: &str, fix: &Fix) -> Result<String> {
        match fix {
            Fix::AddDependency { mod_id, profile } => {
                let spec = ModSpec { source: Source::Modrinth, id: Some(mod_id.clone()), ..Default::default() };
                self.pack_add(dir, profile.as_deref(), spec, true).await?;
                Ok(mod_id.clone())
            }
            Fix::UpdateMod { ident } => {
                self.update(dir, vec![ident.clone()]).await?;
                Ok(ident.clone())
            }
            Fix::UpdateAll => {
                self.resolve(dir, UpdatePolicy { all: true, only: vec![] }).await?;
                Ok("*".into())
            }
            Fix::LoadFirst { file } => {
                let new = format!("!{file}");
                self.rename_file(dir, file, &new).await?;
                Ok(format!("{file} → {new}"))
            }
            Fix::RaiseMemory => {
                let next = self.more_memory(pack, profile).ok_or_else(|| Error::Other("this computer has no more memory to give".into()))?;
                // Where the setting that is in force stands.
                let own = profile != crate::pack::DEFAULT_PROFILE && pack.file.profiles.get(profile).is_some_and(|p| p.jvm.memory.is_some());
                let path = if own { format!("profiles.\"{profile}\".jvm.memory") } else { "jvm.memory".into() };
                let value = if next % 1024 == 0 { format!("{}G", next / 1024) } else { format!("{next}M") };
                self.pack_set(dir, &path, &serde_json::json!(value)).await?;
                Ok(format!("{path} = {value}"))
            }
        }
    }
}

/// The jar in the instance, for a mod that may be inside another one (`a.jar!META-INF/jars/b.jar`).
fn file_of(file: &str) -> &str {
    file.split('!').next().unwrap_or(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(known_slug("fabric-api-base"), Some("fabric-api"));
        assert_eq!(known_slug("fabric-rendering-v1"), Some("fabric-api"));
        assert_eq!(known_slug("cloth-config2"), Some("cloth-config"));
        assert_eq!(known_slug("sodium"), Some("sodium"));
        assert_eq!(known_slug("something-else"), None);
    }

    /// A launcher that knows all there is to know about the game, so that nobody has to be asked, and a
    /// folder for a pack.
    fn offline() -> (tempfile::TempDir, Launcher, std::path::PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path()).unwrap();
        for (id, json) in [
            ("1.12.2", r#"{"id":"1.12.2","mainClass":"M","libraries":[],"javaVersion":{"component":"jre-legacy","majorVersion":8}}"#),
            ("forge-14.23.5.2860-1.12.2", r#"{"id":"forge-14.23.5.2860-1.12.2","inheritsFrom":"1.12.2","mainClass":"M","libraries":[]}"#),
        ] {
            let dir = l.ctx.paths.versions().join(id);
            crate::util::write_atomic(&dir.join(format!("{id}.json")), json.as_bytes()).unwrap();
            crate::util::write_atomic(&dir.join(crate::install::forge::SIDECAR), b"{}").unwrap();
        }
        let dir = home.path().join("packs/old");
        (home, l, dir)
    }

    fn lock_forge(dir: &Path) {
        let lock = LockFile { minecraft: "1.12.2".into(), loader: crate::LoaderKind::Forge, loader_version: "14.23.5.2860".into(), ..Default::default() };
        lock.save(dir).unwrap();
    }

    /// The log of a game that crashed tells what to do, as long as the pack is still the one that crashed.
    #[tokio::test]
    async fn learns_from_the_last_crash() {
        let (home, l, dir) = offline();
        let file = dir.join("pack.toml");
        crate::util::write_atomic(&file, b"[pack]\nname = \"old\"\nminecraft = \"1.12.2\"\nloader = { kind = \"forge\", version = \"latest\" }\n\n[jvm]\nmemory = \"1G\"\n").unwrap();
        lock_forge(&dir);
        assert!(l.doctor(&dir, DoctorOptions::default()).await.unwrap().actions.is_empty());

        let log = home.path().join("sessions/s-1.log");
        crate::util::write_atomic(&log, b"[main/FATAL]: Unreported exception thrown!\njava.lang.OutOfMemoryError: Java heap space\n").unwrap();
        let started = crate::util::modified_ms(&file).unwrap().max(crate::util::modified_ms(&dir.join("pack.lock")).unwrap()) + 5;
        let exit = crate::launch::session::ExitInfo { code: Some(1), signal: None, at_ms: started + 9000, crashed: true, crash_report: None, requested: false };
        let record = crate::registry::SessionRecord {
            id: "s-1".into(),
            pack_dir: dir.display().to_string(),
            profile: "default".into(),
            minecraft: "1.12.2".into(),
            instance_dir: dir.join("run/default").display().to_string(),
            pid: None,
            pid_started: None,
            started_ms: started,
            agent: None,
            options: Default::default(),
            log_path: log.display().to_string(),
            owner_pid: 0,
            owner_started: None,
            ready_after_ms: None,
            problem: None,
            log_lines: Some(2),
            exit: Some(exit),
        };
        crate::registry::write_session(&l.ctx.paths, &record).unwrap();
        let plan = l.doctor(&dir, DoctorOptions { apply: Some(false), ..Default::default() }).await.unwrap();
        assert!(!plan.ok && !plan.after_crash && plan.actions[0].kind == "raise_memory", "{plan:?}");

        std::thread::sleep(std::time::Duration::from_millis(20));
        let done = l.doctor(&dir, DoctorOptions::default()).await.unwrap();
        assert!(done.ok && done.after_crash && done.actions[0].applied, "{done:?}");
        assert!(std::fs::read_to_string(&file).unwrap().contains("memory = \"3G\""));
        // That log is of the pack as it was.
        let again = l.doctor(&dir, DoctorOptions::default()).await.unwrap();
        assert!(again.ok && !again.after_crash && again.actions.is_empty(), "{again:?}");
    }

    /// A pack as an older mcpack imported it: without the `!` that made the library load first.
    #[tokio::test]
    async fn puts_a_library_before_the_core_mod_that_needs_it() {
        let (_home, l, dir) = offline();
        crate::check::samples::coremod(&dir.join("jars/50Days.jar"));
        crate::check::samples::coremod_library(&dir.join("jars/_mixinbooter.jar"));
        let text = "[pack]\nname = \"old\"\nminecraft = \"1.12.2\"\nloader = { kind = \"forge\", version = \"latest\" }\n\n[[mods]]\nsource = \"file\"\npath = \"jars/50Days.jar\"\n\n# the library\n[[mods]]\nsource = \"file\"\npath = \"jars/_mixinbooter.jar\"\n";
        std::fs::write(dir.join("pack.toml"), text).unwrap();
        lock_forge(&dir);

        let plan = l.doctor(&dir, DoctorOptions { apply: Some(false), ..Default::default() }).await.unwrap();
        assert!(!plan.ok && !plan.actions[0].applied, "{plan:?}");
        assert_eq!(std::fs::read_to_string(dir.join("pack.toml")).unwrap(), text);

        let done = l.doctor(&dir, DoctorOptions::default()).await.unwrap();
        assert!(done.ok && done.rounds == 2, "{done:?}");
        assert_eq!((done.actions[0].kind.as_str(), done.actions[0].applied), ("rename_file", true));
        assert_eq!(std::fs::read_to_string(dir.join("pack.toml")).unwrap(), format!("{text}filename = \"!_mixinbooter.jar\"\n"));
        let mut files = crate::util::walk_files(&dir.join("run/default/mods")).unwrap();
        files.sort();
        assert_eq!(files, ["!_mixinbooter.jar", "50Days.jar"]);
    }
}
