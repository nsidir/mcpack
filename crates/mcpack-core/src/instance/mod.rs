//! Instance sync: make `<pack>/run/<profile>` match the pack + lock.
//!
//! Sync is two-phase: [`sync`] with `dry_run = true` computes exactly what would change
//! (used by hot reload to decide restart vs live reload *before* touching files that a
//! running game may hold open); `dry_run = false` applies it.

pub mod configpatch;
mod files;
pub mod options;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::pack::lock::{LockEntry, LockFile};
use crate::pack::schema::{ConfigReload, ModKind, Source};
use crate::pack::Pack;
use crate::paths::instance_dir;
use crate::resolve::ManualDownload;
use crate::util;
use crate::Ctx;

use files::ManualFiles;
pub(crate) use files::{Hashes, Stamp};

const STATE_FILE: &str = ".mcpack/state.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct InstanceState {
    /// Managed content files: relative path → sha1.
    files: BTreeMap<String, String>,
    /// Override files: relative path → sha1 of the source.
    overrides: BTreeMap<String, String>,
    launch_fp: String,
    /// Fingerprint of the options the pack asked for.
    #[serde(default)]
    options_fp: String,
    /// Hashes of the pack's own files, to read only the changed ones next time.
    #[serde(default)]
    hashed: BTreeMap<String, Stamp>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LiveAction {
    ReloadResources,
    ReloadDatapacks,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SyncReport {
    pub profile: String,
    pub instance_dir: String,
    pub dry_run: bool,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: usize,
    pub overrides_changed: Vec<String>,
    pub config_changed: Vec<String>,
    pub options_changed: bool,
    pub launch_changed: bool,
    pub agent: bool,
    pub missing_manual: Vec<ManualDownload>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    /// The running client must restart for these changes to take effect.
    pub restart_required: bool,
    /// Changes that can be applied to a running client without restarting.
    pub live_actions: Vec<LiveAction>,
    /// Resource packs (`file/<name>`) newly added that should be enabled live.
    pub enable_resourcepacks: Vec<String>,
    /// Human-readable reasons for `restart_required` (empty when no restart is needed).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub restart_reasons: Vec<String>,
    /// Mod jars that changed: what hot-swap compares.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mod_changes: Vec<ModFileChange>,
    /// Mod changes left for the next launch (`hold_mods`), e.g. after a hot-swap.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModFileChange {
    /// `mods/<filename>`
    pub rel: String,
    pub label: String,
    /// added | updated | removed
    pub status: String,
    /// The file the instance should have (absent for `removed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub src: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
}

impl SyncReport {
    pub fn has_changes(&self) -> bool {
        !(self.added.is_empty()
            && self.removed.is_empty()
            && self.updated.is_empty()
            && self.overrides_changed.is_empty()
            && self.config_changed.is_empty()
            && !self.options_changed
            && !self.launch_changed)
    }
}

/// Fingerprint of everything that requires a relaunch when changed.
pub fn launch_fingerprint(pack: &Pack, lock: &LockFile, profile: &str, agent: bool) -> Result<String> {
    let eff = pack.effective(profile)?;
    Ok(util::fingerprint(&(
        &eff.minecraft,
        lock.loader,
        &lock.loader_version,
        &eff.jvm,
        agent,
        &eff.username,
    )))
}

/// Should the agent be injected for this profile?
pub fn agent_enabled(pack: &Pack, profile: &str, override_: Option<bool>) -> Result<bool> {
    let eff = pack.effective(profile)?;
    Ok(override_.unwrap_or(eff.agent))
}

/// The files that mcpack put into an instance: path in it → SHA-1.
pub(crate) fn managed_files(inst: &Path) -> BTreeMap<String, String> {
    let state: Option<InstanceState> = std::fs::read(inst.join(STATE_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    state.map(|s| s.files).unwrap_or_default()
}

/// Delete files that mcpack put into an instance and that are not what they were any more; the next sync
/// brings them back. Returns their names.
pub(crate) fn remove_damaged(inst: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for (rel, sha1) in managed_files(inst) {
        let path = inst.join(&rel);
        if path.is_file() && util::sha1_file(&path).ok().as_deref() != Some(sha1.as_str()) {
            util::remove_if_exists(&path)?;
            names.push(rel.rsplit('/').next().unwrap_or(&rel).to_string());
        }
    }
    Ok(names)
}

struct Desired {
    rel: String,
    src: PathBuf,
    sha1: String,
    kind: Option<ModKind>,
    label: String,
    /// A file of the user's (`source = "file"`): copied, never hard-linked, so rebuilding it
    /// does not change (or get blocked by) the copy a running game has open.
    local: bool,
}

pub async fn sync(
    ctx: &Ctx,
    pack: &Pack,
    lock: &LockFile,
    profile: &str,
    agent_override: Option<bool>,
    dry_run: bool,
) -> Result<SyncReport> {
    sync_opts(ctx, pack, lock, profile, agent_override, dry_run, false).await
}

/// [`sync`], optionally leaving mod jars untouched (`hold_mods`): a running game keeps its mod
/// jars open (on Windows they cannot be replaced), so after a hot-swap the files are left as
/// they are and recorded as still pending; the next sync (at launch) applies them.
pub async fn sync_opts(
    ctx: &Ctx,
    pack: &Pack,
    lock: &LockFile,
    profile: &str,
    agent_override: Option<bool>,
    dry_run: bool,
    hold_mods: bool,
) -> Result<SyncReport> {
    let eff = pack.effective(profile)?;
    let inst = instance_dir(&pack.dir, profile);
    let state_path = inst.join(STATE_FILE);
    let state: InstanceState = std::fs::read_to_string(&state_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let mut report = SyncReport {
        profile: profile.to_string(),
        instance_dir: inst.display().to_string(),
        dry_run,
        ..Default::default()
    };
    if !dry_run {
        for d in ["mods", "config", "resourcepacks", "shaderpacks", "saves"] {
            util::ensure_dir(&inst.join(d))?;
        }
    }

    // ---- 1. What the pack wants ----
    let mut hashes = Hashes::new(&pack.dir, state.hashed.clone());
    let override_srcs = override_files(pack, profile)?;

    let entries = lock.closure(&eff.top_fingerprints());
    let in_place: BTreeSet<&str> = state.files.iter().filter(|(rel, _)| inst.join(rel).exists()).map(|(_, sha)| sha.as_str()).collect();
    files::fetch(ctx, pack, profile, &entries, &in_place).await?;

    let worlds = list_worlds(&inst);
    let mut desired: Vec<Desired> = Vec::new();
    // Windows and macOS do not tell `A.jar` from `a.jar`.
    let mut taken: HashMap<String, String> = HashMap::new();
    let mut manual = ManualFiles::new(&pack.dir, &inst);
    for e in &entries {
        let Some((src, sha1, filename)) = locate_entry(ctx, pack, e, &mut manual, &mut hashes, &mut report)? else { continue };
        let Some(mut rel) = util::archive_path(&format!("{}/{filename}", e.target_dir())) else {
            report.errors.push(format!("{}: '{}' is not a folder inside the instance", e.name, e.target_dir()));
            continue;
        };
        match taken.get(&rel.to_lowercase()) {
            Some(other) if *other == sha1 => continue,
            Some(_) => {
                // Two projects can call their file `core.jar`. Neither may push the other out.
                let id: String = util::safe_component(&e.project_id).chars().take(40).collect();
                let renamed = match rel.rsplit_once('.') {
                    Some((stem, ext)) => format!("{stem}-{id}.{ext}"),
                    None => format!("{rel}-{id}"),
                };
                report.warnings.push(format!("{}: another mod's file is also called {filename}; installed as {renamed}", e.name));
                rel = renamed;
            }
            None => {}
        }
        taken.insert(rel.to_lowercase(), sha1.clone());
        // A file the pack ships itself goes before the downloaded one.
        if override_srcs.contains_key(&rel) {
            continue;
        }
        let local = e.source == Source::File;
        // A file with a folder of its own goes there only, and counts as what that folder is for.
        let kind = if e.dir.is_some() { kind_of_rel(&rel) } else { Some(e.kind) };
        if e.kind == ModKind::Datapack && e.dir.is_none() {
            for w in &worlds {
                desired.push(Desired {
                    rel: format!("saves/{w}/datapacks/{filename}"),
                    src: src.clone(),
                    sha1: sha1.clone(),
                    kind: Some(ModKind::Datapack),
                    label: format!("{} (world {w})", label(e)),
                    local,
                });
            }
        }
        desired.push(Desired { rel, src, sha1, kind, label: label(e), local });
    }

    // ---- 2. Agent ----
    // The agent is a -javaagent added at launch (not a mod), so it has no files here. A jar
    // left in mods/ by older mcpack versions is removed below as unmanaged-by-now content.
    report.agent = agent_enabled(pack, profile, agent_override)?;

    // ---- 3. Apply content ----
    let desired_rels: BTreeSet<&str> = desired.iter().map(|d| d.rel.as_str()).collect();
    let mut new_files: BTreeMap<String, String> = BTreeMap::new();
    let mut kinds_changed: BTreeSet<ModKind> = BTreeSet::new();
    // Files in folders of their own: nothing is known about them, so they need a restart.
    let mut others_changed: Vec<String> = Vec::new();
    for d in &desired {
        let target = inst.join(&d.rel);
        // The size tells a file that was cut short (a full disk, a crash).
        let same = state.files.get(&d.rel) == Some(&d.sha1) && files::same_size(&d.src, &target);
        if same {
            report.unchanged += 1;
            new_files.insert(d.rel.clone(), d.sha1.clone());
            continue;
        }
        let existed = state.files.contains_key(&d.rel) || target.exists();
        if d.kind == Some(ModKind::Mod) {
            report.mod_changes.push(ModFileChange {
                rel: d.rel.clone(),
                label: d.label.clone(),
                status: if existed { "updated" } else { "added" }.into(),
                src: Some(d.src.display().to_string()),
                sha1: Some(d.sha1.clone()),
            });
            if hold_mods {
                // Keep the old record so the change is still pending next time.
                if let Some(old) = state.files.get(&d.rel) {
                    new_files.insert(d.rel.clone(), old.clone());
                }
                report.held.push(d.label.clone());
                kinds_changed.insert(ModKind::Mod);
                continue;
            }
        }
        if !dry_run {
            let placed = if d.local { util::replace_with_copy(&d.src, &target) } else { util::link_or_copy(&d.src, &target) };
            if let Err(e) = placed {
                report.errors.push(format!("{}: {e}", d.rel));
                // Still ours: without the old record it would stay behind when the pack drops it.
                if let Some(old) = state.files.get(&d.rel) {
                    new_files.insert(d.rel.clone(), old.clone());
                }
                continue;
            }
        }
        new_files.insert(d.rel.clone(), d.sha1.clone());
        match d.kind {
            Some(k) => drop(kinds_changed.insert(k)),
            None => others_changed.push(d.rel.clone()),
        }
        if existed {
            report.updated.push(d.label.clone());
        } else {
            report.added.push(d.label.clone());
        }
        if d.kind == Some(ModKind::Resourcepack) && !existed {
            if let Some(name) = Path::new(&d.rel).file_name() {
                report.enable_resourcepacks.push(format!("file/{}", name.to_string_lossy()));
            }
        }
    }
    for (rel, _) in state.files.iter().filter(|(r, _)| !desired_rels.contains(r.as_str())) {
        let target = inst.join(rel);
        match kind_of_rel(rel) {
            Some(k) => drop(kinds_changed.insert(k)),
            None => others_changed.push(rel.clone()),
        }
        if kind_of_rel(rel) == Some(ModKind::Mod) {
            report.mod_changes.push(ModFileChange { rel: rel.clone(), label: rel.clone(), status: "removed".into(), src: None, sha1: None });
            if hold_mods {
                new_files.insert(rel.clone(), state.files[rel].clone());
                report.held.push(rel.clone());
                continue;
            }
        }
        report.removed.push(rel.clone());
        if !dry_run {
            if let Err(e) = util::remove_if_exists(&target) {
                report.errors.push(format!("remove {rel}: {e}"));
                new_files.insert(rel.clone(), state.files[rel].clone());
            }
        }
    }

    // ---- 4. Overrides ----
    let mut new_overrides = BTreeMap::new();
    for (rel, src) in &override_srcs {
        let sha = hashes.sha1(src)?;
        let target = inst.join(rel);
        if state.overrides.get(rel) != Some(&sha) || !target.exists() {
            report.overrides_changed.push(rel.clone());
            if !dry_run {
                if let Err(e) = util::replace_with_copy(src, &target) {
                    report.errors.push(format!("override {rel}: {e}"));
                    // Try again next time.
                    new_overrides.insert(rel.clone(), String::new());
                    continue;
                }
            }
        }
        new_overrides.insert(rel.clone(), sha);
    }
    for rel in state.overrides.keys().filter(|r| !override_srcs.contains_key(*r)) {
        report.overrides_changed.push(rel.clone());
        // Unless a downloaded file just took its place.
        if !dry_run && !new_files.contains_key(rel) {
            let _ = std::fs::remove_file(inst.join(rel));
        }
    }

    // ---- 5. Config patches ----
    for (file, table) in &eff.config {
        let path = inst.join(file);
        match configpatch::patch(&path, table, dry_run) {
            Ok(true) => report.config_changed.push(file.clone()),
            Ok(false) => {}
            Err(e) => report.errors.push(format!("config {file}: {e}")),
        }
    }

    // ---- 6. options.txt ----
    let pack_names = |files: &BTreeMap<String, String>, not_in: &BTreeMap<String, String>| -> Vec<String> {
        let rels = files.keys().filter(|r| !not_in.contains_key(*r));
        rels.filter_map(|r| r.strip_prefix("resourcepacks/")).filter(|n| !n.contains('/')).map(str::to_string).collect()
    };
    let options_path = inst.join("options.txt");
    let base = options::DEFAULT_OPTIONS_FILES.iter().find_map(|f| override_srcs.get(*f)).map(PathBuf::as_path);
    // Which packs are on is the pack author's choice if they ship options that say so.
    let chosen = [override_srcs.get("options.txt").map(PathBuf::as_path), base]
        .into_iter()
        .flatten()
        .any(|p| options::read(p).iter().any(|(k, _)| k == "resourcePacks"));
    let (all, new) = match chosen {
        true => (vec![], vec![]),
        false => (pack_names(&new_files, &BTreeMap::new()), pack_names(&new_files, &state.files)),
    };
    let wanted_options = options::to_lines(&eff.options);
    let other_version: Vec<String> = all
        .iter()
        .filter(|n| desired.iter().find(|d| d.rel == format!("resourcepacks/{n}")).is_some_and(|d| options::for_other_version(&d.src, &eff.minecraft)))
        .cloned()
        .collect();
    let wanted = options::Wanted {
        options: &wanted_options,
        // Once: old versions do not know all of these and drop them from the file again.
        automation_defaults: !pack.file.dev.no_automation_defaults && (state.options_fp.is_empty() || !options_path.exists()),
        plain_pack_names: options::plain_pack_names(&eff.minecraft),
        packs: &all,
        new_packs: &new,
        removed_packs: &pack_names(&state.files, &new_files),
        other_version: &other_version,
    };
    let options_fp = util::fingerprint(&eff.options);
    match options::apply(&options_path, base, &wanted, dry_run) {
        // The game rewrites this file all the time. Only what the pack changed counts as a change.
        Ok(changed) => report.options_changed = changed && state.options_fp != options_fp,
        Err(e) => report.errors.push(format!("options.txt: {e}")),
    }

    // ---- 7. Launch fingerprint ----
    let launch_fp = launch_fingerprint(pack, lock, profile, report.agent)?;
    report.launch_changed = !state.launch_fp.is_empty() && state.launch_fp != launch_fp;

    // ---- 8. Classify ----
    let reload = pack.file.dev.config_reload;
    let overrides_need_restart = report
        .overrides_changed
        .iter()
        .any(|r| !(r.starts_with("resourcepacks/") || r.contains("/datapacks/") || r.starts_with("datapacks/") || (r.starts_with("config/") && reload != ConfigReload::Restart)));
    let config_changed_any = !report.config_changed.is_empty() || report.overrides_changed.iter().any(|r| r.starts_with("config/"));
    let mods_changed = kinds_changed.contains(&ModKind::Mod) && !hold_mods;
    report.restart_required = mods_changed
        || !others_changed.is_empty()
        || report.launch_changed
        || report.options_changed
        || overrides_need_restart
        || (config_changed_any && reload == ConfigReload::Restart);
    if mods_changed {
        let names = |status: &str| report.mod_changes.iter().filter(|c| c.status == status).map(|c| c.label.clone()).collect::<Vec<_>>();
        for (status, verb) in [("added", "added"), ("updated", "changed"), ("removed", "removed")] {
            let n = names(status);
            if !n.is_empty() {
                report.restart_reasons.push(format!("mods {verb}: {}", list(&n)));
            }
        }
    }
    if !others_changed.is_empty() {
        report.restart_reasons.push(format!("files changed: {}", list(&others_changed)));
    }
    if report.launch_changed {
        report.restart_reasons.push("launch settings changed (Minecraft/loader version, JVM settings or username)".into());
    }
    if report.options_changed {
        report.restart_reasons.push("options.txt settings changed".into());
    }
    if overrides_need_restart {
        let n: Vec<String> = report
            .overrides_changed
            .iter()
            .filter(|r| !(r.starts_with("resourcepacks/") || r.contains("datapacks/") || (r.starts_with("config/") && reload != ConfigReload::Restart)))
            .cloned()
            .collect();
        report.restart_reasons.push(format!("override files changed: {}", list(&n)));
    }
    if config_changed_any && reload == ConfigReload::Restart {
        let mut n = report.config_changed.clone();
        n.extend(report.overrides_changed.iter().filter(|r| r.starts_with("config/")).cloned());
        report.restart_reasons.push(format!("configs changed: {} (most mods read configs at startup; set dev.config_reload = \"resources\" for mods that reload them)", list(&n)));
    }
    if kinds_changed.contains(&ModKind::Resourcepack)
        || kinds_changed.contains(&ModKind::Shaderpack)
        || report.overrides_changed.iter().any(|r| r.starts_with("resourcepacks/"))
        || (config_changed_any && reload == ConfigReload::Resources)
    {
        report.live_actions.push(LiveAction::ReloadResources);
    }
    if kinds_changed.contains(&ModKind::Datapack) || report.overrides_changed.iter().any(|r| r.contains("datapacks/")) {
        report.live_actions.push(LiveAction::ReloadDatapacks);
    }

    if !dry_run {
        let new_state = InstanceState { files: new_files, overrides: new_overrides, launch_fp, options_fp, hashed: hashes.into_known() };
        util::write_atomic(&state_path, serde_json::to_string_pretty(&new_state)?.as_bytes())?;
    }
    Ok(report)
}

/// The files a pack ships itself: path in the instance → file. Those of a profile win.
pub fn override_files(pack: &Pack, profile: &str) -> Result<BTreeMap<String, PathBuf>> {
    let mut files = BTreeMap::new();
    let mut roots = vec![pack.dir.join("overrides")];
    for name in pack.profile_chain_names(profile)? {
        roots.push(pack.dir.join("profiles").join(&name).join("overrides"));
    }
    for root in roots {
        for rel in util::walk_files(&root)? {
            let file = root.join(&rel);
            files.insert(rel, file);
        }
    }
    Ok(files)
}

/// "a, b, c" or "a, b, c and 4 more".
fn list(items: &[String]) -> String {
    const SHOW: usize = 4;
    if items.len() <= SHOW {
        items.join(", ")
    } else {
        format!("{} and {} more", items[..SHOW].join(", "), items.len() - SHOW)
    }
}

fn label(e: &LockEntry) -> String {
    if e.version_number.is_empty() {
        e.name.clone()
    } else {
        format!("{} {}", e.name, e.version_number)
    }
}

fn kind_of_rel(rel: &str) -> Option<ModKind> {
    let first = rel.split('/').next()?;
    match first {
        "mods" => Some(ModKind::Mod),
        "resourcepacks" => Some(ModKind::Resourcepack),
        "shaderpacks" => Some(ModKind::Shaderpack),
        "datapacks" | "saves" => Some(ModKind::Datapack),
        _ => None,
    }
}

pub fn list_worlds(inst: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(inst.join("saves")) {
        for e in rd.flatten() {
            if e.path().join("level.dat").exists() {
                out.push(e.file_name().to_string_lossy().to_string());
            }
        }
    }
    out.sort();
    out
}

/// Find (and stage into the file store) the file for a lock entry: where it is, its SHA-1 and the
/// name it gets in the instance.
fn locate_entry(
    ctx: &Ctx,
    pack: &Pack,
    e: &LockEntry,
    manual: &mut ManualFiles,
    hashes: &mut Hashes,
    report: &mut SyncReport,
) -> Result<Option<(PathBuf, String, String)>> {
    if e.source == Source::File {
        let abs = util::resolve_rel(&pack.dir, e.path.as_deref().unwrap_or_default());
        if !abs.exists() {
            report.warnings.push(format!("local file {} not found; skipped", abs.display()));
            return Ok(None);
        }
        let sha = hashes.sha1(&abs)?;
        return Ok(Some((abs, sha, e.filename.clone())));
    }
    if let Some(sha) = &e.sha1 {
        if let Some(stored) = ctx.paths.find_stored(sha, &e.filename) {
            let name = files::true_name(&e.filename, &stored);
            return Ok(Some((stored, sha.clone(), name)));
        }
    }
    if !e.manual {
        report.errors.push(format!("{}: file not available in store", e.name));
        return Ok(None);
    }
    match manual.find(e, hashes, report) {
        Some((found, sha)) => {
            let name = files::true_name(&e.filename, &found);
            let stored = ctx.paths.stored_file(&sha, &name);
            util::replace_with_copy(&found, &stored)?;
            Ok(Some((stored, sha, name)))
        }
        None => {
            report.missing_manual.push(ManualDownload::from(e));
            Ok(None)
        }
    }
}

/// Files that have to be downloaded by hand and are in none of the places where [`sync`] looks.
pub fn missing_files(ctx: &Ctx, pack: &Pack, lock: &LockFile) -> Vec<ManualDownload> {
    let mut manual = ManualFiles::new(&pack.dir, &instance_dir(&pack.dir, crate::pack::DEFAULT_PROFILE));
    let mut hashes = Hashes::new(&pack.dir, BTreeMap::new());
    let stored = |e: &LockEntry| e.sha1.as_ref().is_some_and(|sha| ctx.paths.find_stored(sha, &e.filename).is_some());
    let missing = lock.entries.iter().filter(|e| e.manual && !stored(e));
    missing.filter(|e| manual.find(e, &mut hashes, &mut SyncReport::default()).is_none()).map(ManualDownload::from).collect()
}

#[cfg(test)]
mod tests;
