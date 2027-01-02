//! Turn `pack.toml` specs into a fully pinned `pack.lock` (with dependency closure).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use futures::stream::{self, StreamExt};
use serde::Serialize;

use crate::error::{Error, Result};
use crate::http::DownloadItem;
use crate::meta::loader::{self, LoaderKind};
use crate::pack::lock::{LockEntry, LockFile, LOCK_VERSION};
use crate::pack::schema::{ModKind, ModSpec, Source};
use crate::pack::Pack;
use crate::source::curseforge::CurseForge;
use crate::source::modrinth::{self, Modrinth};
use crate::source::{DepRef, ResolvedVersion};
use crate::util;
use crate::Ctx;

/// Which entries to re-resolve instead of reusing the existing lock.
#[derive(Debug, Clone, Default)]
pub struct UpdatePolicy {
    pub all: bool,
    /// Mod identifiers (slug/id/filename) to update.
    pub only: Vec<String>,
}

/// A file that has to be downloaded by hand.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ManualDownload {
    pub name: String,
    pub filename: String,
    pub page_url: Option<String>,
    pub sha1: Option<String>,
}

impl From<&LockEntry> for ManualDownload {
    fn from(e: &LockEntry) -> Self {
        Self { name: e.name.clone(), filename: e.filename.clone(), page_url: e.page_url.clone(), sha1: e.sha1.clone() }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EntryChange {
    pub key: String,
    pub name: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolveReport {
    pub minecraft: String,
    pub loader: LoaderKind,
    pub loader_version: String,
    pub entries: usize,
    pub added: Vec<EntryChange>,
    pub removed: Vec<EntryChange>,
    pub changed: Vec<EntryChange>,
    pub warnings: Vec<String>,
    pub manual_downloads: Vec<ManualDownload>,
    pub lock_written: bool,
}

struct Resolver<'a> {
    ctx: &'a Ctx,
    pack_dir: &'a Path,
    mc: String,
    loader: LoaderKind,
    old: Option<&'a LockFile>,
    policy: UpdatePolicy,
    mr: Modrinth,
    cf: Option<CurseForge>,
    /// Exact versions pinned by top-level specs (`source:id` -> version), so a dependency
    /// that is also pinned (e.g. by an imported CurseForge manifest) gets that version, not latest.
    pins: HashMap<String, String>,
    entries: BTreeMap<String, LockEntry>,
    warnings: Vec<String>,
    errors: Vec<String>,
}

pub async fn resolve(ctx: &Ctx, pack: &Pack, old: Option<&LockFile>, mut policy: UpdatePolicy) -> Result<(LockFile, ResolveReport)> {
    if let Some(o) = old {
        policy.only = policy.only.iter().flat_map(|i| o.names_of(i)).collect();
    }
    let mc = pack.file.pack.minecraft.clone();
    let loader_spec = &pack.file.pack.loader;
    let compatible_old = old.filter(|o| o.minecraft == mc && o.loader == loader_spec.kind);

    let latest = loader_spec.version == "latest" || loader_spec.version.is_empty();
    let locked_loader = compatible_old.map(|o| &o.loader_version).filter(|v| !v.is_empty() && if latest { !policy.all } else { **v == loader_spec.version });
    let loader_version = match locked_loader {
        _ if loader_spec.kind == LoaderKind::Vanilla => String::new(),
        Some(v) => v.clone(),
        None => loader::resolve_loader_version(&ctx.http, loader_spec.kind, &mc, &loader_spec.version).await?,
    };

    let mut pins = HashMap::new();
    for s in pack.all_specs() {
        if let (Source::Modrinth | Source::Curseforge, Some(id)) = (s.source, &s.id) {
            let v = s.version_spec();
            if !v.is_empty() && v != "latest" {
                pins.insert(format!("{}:{id}", s.source.as_str()), v.to_string());
            }
        }
    }
    // Fetch what is not locked yet in a few batches: modpack imports pin hundreds of files, and
    // updates ask for the newest version of every mod.
    let locked: BTreeSet<&str> = compatible_old.iter().flat_map(|o| &o.entries).flat_map(|e| &e.requested_by).map(String::as_str).collect();
    let fetch: Vec<ModSpec> = pack
        .all_specs()
        .into_iter()
        .filter(|s| policy.all || policy.only.iter().any(|i| s.matches(i)) || !locked.contains(s.resolution_fingerprint().as_str()))
        .collect();
    let needs_cf = pack.all_specs().iter().any(|s| s.source == Source::Curseforge);
    let cf = match needs_cf.then(|| CurseForge::new(ctx.http.clone(), &ctx.cfg())) {
        // Without a key a mod can still be taken out, when all the others are locked.
        Some(Err(e)) if fetch.iter().any(|s| s.source == Source::Curseforge) => return Err(e),
        cf => cf.and_then(Result::ok),
    };
    let of = |source: Source, pinned: bool| fetch.iter().filter(move |s| s.source == source && s.is_pinned() == pinned);
    if let Some(cf) = &cf {
        let files: Vec<u64> = of(Source::Curseforge, true).filter_map(|s| s.version_spec().parse().ok()).collect();
        match cf.prefetch(&files).await {
            // A refused key fails every other request as well.
            Err(e @ Error::Config(_)) => return Err(e),
            Err(e) => tracing::debug!("CurseForge batch prefetch failed, falling back to per-file requests: {e}"),
            Ok(()) => {}
        }
        cf.prefetch_latest(of(Source::Curseforge, false), &mc, loader_spec.kind).await;
    }
    let mr = Modrinth::new(ctx.http.clone(), &ctx.cfg());
    let versions: Vec<String> = of(Source::Modrinth, true).map(|s| s.version_spec().to_string()).collect();
    if let Err(e) = mr.prefetch(&versions).await {
        tracing::debug!("Modrinth batch prefetch failed: {e}");
    }
    mr.prefetch_latest(of(Source::Modrinth, false), &mc, loader_spec.kind).await;

    let mut r = Resolver {
        ctx,
        pack_dir: &pack.dir,
        mc: mc.clone(),
        loader: loader_spec.kind,
        old: compatible_old,
        policy,
        mr,
        cf,
        pins,
        entries: BTreeMap::new(),
        warnings: Vec::new(),
        errors: Vec::new(),
    };

    if loader_spec.kind == LoaderKind::Vanilla
        && pack.all_specs().iter().any(|s| s.kind.unwrap_or_default() == ModKind::Mod && s.source != Source::Modrinth)
    {
        r.warnings.push("pack is vanilla but contains mods; set pack.loader.kind (fabric, quilt, forge or neoforge)".into());
    }

    for spec in pack.all_specs() {
        if let Err(e) = r.top_level(&spec).await {
            r.errors.push(format!("{}: {e}", describe(&spec)));
        }
    }

    if !r.errors.is_empty() {
        return Err(Error::Resolve(r.errors.join("\n")));
    }

    r.fill_manual_from_modrinth().await;
    r.learn_hashes().await?;

    // Incompatibility report.
    let keys: BTreeSet<String> = r.entries.keys().cloned().collect();
    for e in r.entries.values() {
        for inc in &e.incompatible {
            if keys.contains(inc) {
                let other = r.entries.get(inc).map(|o| o.name.clone()).unwrap_or_else(|| inc.clone());
                r.warnings.push(format!("{} declares itself incompatible with {}", e.name, other));
            }
        }
    }

    let mut lock = LockFile {
        lock_version: LOCK_VERSION,
        inputs: pack.resolution_inputs(),
        minecraft: mc.clone(),
        loader: loader_spec.kind,
        loader_version: loader_version.clone(),
        entries: r.entries.values().cloned().collect(),
    };
    // Dependencies of a version that another one replaced are not needed by anything any more.
    let needed: HashSet<String> = lock.entries.iter().flat_map(|e| reachable(&lock, e)).collect();
    lock.entries.retain(|e| needed.contains(&e.key));

    let (added, removed, changed) = diff(old, &lock);
    let manual_downloads = lock.entries.iter().filter(|e| e.manual).map(ManualDownload::from).collect();
    let report = ResolveReport {
        minecraft: mc,
        loader: loader_spec.kind,
        loader_version,
        entries: lock.entries.len(),
        added,
        removed,
        changed,
        warnings: r.warnings,
        manual_downloads,
        lock_written: false,
    };
    Ok((lock, report))
}

/// Keys of an entry a spec asked for, and of everything it needs.
fn reachable(lock: &LockFile, e: &LockEntry) -> Vec<String> {
    if e.requested_by.is_empty() {
        return vec![];
    }
    lock.closure(&e.requested_by).into_iter().map(|e| e.key.clone()).collect()
}

fn describe(s: &ModSpec) -> String {
    format!("{}:{}", s.source.as_str(), s.ident())
}

fn diff(old: Option<&LockFile>, new: &LockFile) -> (Vec<EntryChange>, Vec<EntryChange>, Vec<EntryChange>) {
    let empty = LockFile::default();
    let old = old.unwrap_or(&empty);
    let om = old.by_key();
    let nm = new.by_key();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    for (k, e) in &nm {
        match om.get(k) {
            None => added.push(EntryChange { key: k.to_string(), name: e.name.clone(), from: None, to: Some(e.version_number.clone()) }),
            Some(o) if o.version_id != e.version_id || o.sha1 != e.sha1 => changed.push(EntryChange {
                key: k.to_string(),
                name: e.name.clone(),
                from: Some(o.version_number.clone()),
                to: Some(e.version_number.clone()),
            }),
            _ => {}
        }
    }
    for (k, o) in &om {
        if !nm.contains_key(k) {
            removed.push(EntryChange { key: k.to_string(), name: o.name.clone(), from: Some(o.version_number.clone()), to: None });
        }
    }
    (added, removed, changed)
}

impl<'a> Resolver<'a> {
    fn curseforge(&self) -> Result<CurseForge> {
        self.cf.clone().map_or_else(|| CurseForge::new(self.ctx.http.clone(), &self.ctx.cfg()), Ok)
    }

    fn wants_update(&self, spec: &ModSpec) -> bool {
        self.policy.all || self.policy.only.iter().any(|i| spec.matches(i))
    }

    async fn top_level(&mut self, spec: &ModSpec) -> Result<()> {
        let fp = spec.resolution_fingerprint();
        // Reuse the previous pin when inputs are unchanged.
        if !self.wants_update(spec) && spec.source != Source::File {
            if let Some(old) = self.old {
                let v = spec.version_spec();
                let pinned = !v.is_empty() && v != "latest";
                if let Some(e) = old
                    .entries
                    .iter()
                    .find(|e| e.requested_by.contains(&fp))
                    .filter(|e| !pinned || e.source == Source::File || e.version_id == v || e.version_number == v)
                {
                    let key = self.slot(e.source, &e.project_id, &e.version_id, &e.key);
                    let mut e = e.clone();
                    e.key = key.clone();
                    self.adopt_old(e).await?;
                    self.mark_requested(&key, &fp);
                    return Ok(());
                }
            }
        }
        let key = match spec.source {
            Source::Modrinth | Source::Curseforge => {
                let id = spec.id.clone().unwrap_or_default();
                let mut rv = match spec.source {
                    Source::Modrinth => match self.exact_modrinth_file(spec) {
                        Some(rv) => rv,
                        None => {
                            self.mr
                                .resolve(&id, spec.version_spec(), spec.kind, spec.channel, &self.mc, self.loader, &mut self.warnings)
                                .await?
                        }
                    },
                    _ => {
                        let cf = self.curseforge()?;
                        let found = cf
                            .resolve(&id, spec.version_spec(), spec.kind, spec.channel, &self.mc, self.loader, &mut self.warnings)
                            .await;
                        match found {
                            // One file deleted from CurseForge must not make a whole imported modpack unusable.
                            Err(e) if spec.deps == Some(false) && spec.is_pinned() && is_gone(&e) => {
                                self.warnings.push(format!("file {} of CurseForge project {id} no longer exists; look for another version of it", spec.version_spec()));
                                gone_from_curseforge(spec)
                            }
                            r => r?,
                        }
                    }
                };
                if spec.deps == Some(false) {
                    rv.required.clear();
                    rv.optional.clear();
                }
                let plain = format!("{}:{}", rv.source.as_str(), rv.project_id);
                let key = self.slot(rv.source, &rv.project_id, &rv.version_id, &plain);
                let with_optional = spec.optional_deps.unwrap_or(false);
                self.insert_resolved(rv, key, with_optional).await?
            }
            Source::Url => self.url_entry(spec).await?,
            Source::File => self.file_entry(spec)?,
        };
        if let Some(e) = self.entries.get_mut(&key) {
            e.dir = spec.dir.clone();
            // The pack decides what its files are called: old Forge loads core mods in the order of the names.
            if let Some(name) = &spec.filename {
                e.filename = util::safe_filename(name);
            }
        }
        self.mark_requested(&key, &fp);
        Ok(())
    }

    /// The file an imported Modrinth pack names, without asking Modrinth about each one.
    fn exact_modrinth_file(&mut self, spec: &ModSpec) -> Option<ResolvedVersion> {
        let (sha1, url) = (spec.sha1.as_deref()?, spec.url.as_deref()?);
        let version = spec.version.as_deref().filter(|_| spec.is_pinned())?;
        if let Some((project, v)) = self.mr.prefetched(version) {
            let kind = spec.kind.or_else(|| modrinth::kind_from_project_type(&project.project_type)).unwrap_or_default();
            if let Some(rv) = modrinth::to_resolved_by_sha1(&project, kind, &v, sha1) {
                return Some(rv);
            }
        }
        // Deleted from Modrinth, or Modrinth does not answer: the pack itself says all that is needed.
        let id = spec.id.clone().unwrap_or_default();
        let filename = spec.filename.clone().unwrap_or_else(|| file_name_from_url(url, spec.kind));
        Some(ResolvedVersion {
            source: Source::Modrinth,
            slug: None,
            name: filename.clone(),
            kind: spec.kind.unwrap_or_default(),
            version_id: version.to_string(),
            version_number: version.to_string(),
            version_type: "release".into(),
            filename,
            url: Some(url.to_string()),
            page_url: Some(format!("https://modrinth.com/project/{id}")),
            project_id: id,
            sha1: Some(sha1.to_string()),
            sha512: None,
            size: None,
            required: vec![],
            optional: vec![],
            incompatible: vec![],
        })
    }

    /// The key for an entry that a spec asks for itself. A pack can contain two files of one
    /// project, and a profile another version than the rest; each is an entry of its own.
    fn slot(&mut self, source: Source, project: &str, version: &str, key: &str) -> String {
        if !matches!(source, Source::Modrinth | Source::Curseforge) {
            return key.to_string();
        }
        let plain = format!("{}:{project}", source.as_str());
        match self.entries.get(&plain).filter(|e| e.version_id != version) {
            None => plain,
            // Only here because another mod needs the project: the version asked for wins.
            Some(e) if e.requested_by.is_empty() => {
                self.entries.remove(&plain);
                plain
            }
            Some(_) => format!("{plain}#{version}"),
        }
    }

    fn mark_requested(&mut self, key: &str, fp: &str) {
        if let Some(e) = self.entries.get_mut(key) {
            if !e.requested_by.iter().any(|f| f == fp) {
                e.requested_by.push(fp.to_string());
            }
        }
    }

    /// Take over an entry of the old lock, and what it depends on.
    async fn adopt_old(&mut self, mut e: LockEntry) -> Result<()> {
        let Some(old) = self.old else { return Ok(()) };
        if self.entries.contains_key(&e.key) {
            return Ok(());
        }
        let mut queue = VecDeque::from(e.deps.clone());
        e.requested_by.clear();
        self.entries.insert(e.key.clone(), e);
        while let Some(k) = queue.pop_front() {
            if self.entries.contains_key(&k) {
                continue;
            }
            match old.get(&k).filter(|e| !self.policy.only.iter().any(|i| e.matches_ident(i))) {
                Some(e) => {
                    let mut e = e.clone();
                    e.requested_by.clear();
                    queue.extend(e.deps.iter().cloned());
                    self.entries.insert(k, e);
                }
                None => {
                    // Dep missing from old lock, or to be updated: resolve fresh.
                    let (src, pid) = k.split_once(':').unwrap_or(("modrinth", k.as_str()));
                    let dep = DepRef { project_id: Some(pid.to_string()), version_id: None };
                    let source = Source::parse(src).unwrap_or(Source::Modrinth);
                    let rv = self.fetch_dep(source, &dep).await?;
                    Box::pin(self.insert_resolved(rv, k, false)).await?;
                }
            }
        }
        Ok(())
    }

    async fn fetch_dep(&mut self, source: Source, dep: &DepRef) -> Result<ResolvedVersion> {
        if let Some(pid) = &dep.project_id {
            if let Some(v) = self.pins.get(&format!("{}:{pid}", source.as_str())).cloned() {
                return match source {
                    Source::Curseforge => {
                        let cf = self.curseforge()?;
                        cf.resolve(pid, &v, None, None, &self.mc, self.loader, &mut self.warnings).await
                    }
                    _ => self.mr.resolve(pid, &v, None, None, &self.mc, self.loader, &mut self.warnings).await,
                };
            }
        }
        match source {
            Source::Curseforge => {
                let cf = self.curseforge()?;
                cf.resolve_dep(dep, &self.mc, self.loader, &mut self.warnings).await
            }
            _ => self.mr.resolve_dep(dep, &self.mc, self.loader, &mut self.warnings).await,
        }
    }

    /// Insert a resolved version and walk its required (and optionally optional) dependencies.
    async fn insert_resolved(&mut self, rv: ResolvedVersion, root_key: String, with_optional: bool) -> Result<String> {
        let mut queue: VecDeque<(ResolvedVersion, bool)> = VecDeque::from([(rv, with_optional)]);
        let mut first = Some(root_key.clone());
        while let Some((rv, opt)) = queue.pop_front() {
            let key = first.take().unwrap_or_else(|| format!("{}:{}", rv.source.as_str(), rv.project_id));
            if self.entries.contains_key(&key) {
                continue;
            }
            let source = rv.source;
            let mut deps = rv.required.clone();
            if opt {
                deps.extend(rv.optional.iter().cloned());
            }
            let mut entry = to_entry(&rv);
            entry.key = key.clone();
            entry.incompatible = rv
                .incompatible
                .iter()
                .filter_map(|d| d.project_id.as_ref().map(|p| format!("{}:{p}", source.as_str())))
                .collect();
            self.entries.insert(key.clone(), entry);
            let mut dep_keys = Vec::new();
            for dep in deps {
                // Resolve project id for version-only deps.
                let dep_key = match &dep.project_id {
                    Some(p) => format!("{}:{p}", source.as_str()),
                    None => {
                        match self.fetch_dep(source, &dep).await {
                            Ok(d) => {
                                let k = format!("{}:{}", d.source.as_str(), d.project_id);
                                if !self.entries.contains_key(&k) {
                                    queue.push_back((d, false));
                                }
                                dep_keys.push(k);
                                continue;
                            }
                            Err(e) => {
                                self.dep_failed(source, format!("dependency of {}: {e}", rv.name));
                                continue;
                            }
                        }
                    }
                };
                dep_keys.push(dep_key.clone());
                if self.entries.contains_key(&dep_key) || queue.iter().any(|(q, _)| format!("{}:{}", q.source.as_str(), q.project_id) == dep_key) {
                    continue;
                }
                // Prefer the previous pin for deps unless they are to be updated.
                let keep = |e: &&LockEntry| !self.policy.all && !self.policy.only.iter().any(|i| e.matches_ident(i));
                if let Some(e) = self.old.and_then(|o| o.get(&dep_key)).filter(keep).cloned() {
                    Box::pin(self.adopt_old(e)).await?;
                    continue;
                }
                match self.fetch_dep(source, &dep).await {
                    Ok(d) => queue.push_back((d, false)),
                    Err(e) => {
                        dep_keys.retain(|k| k != &dep_key);
                        self.dep_failed(source, format!("required dependency {dep_key} of {}: {e}", rv.name));
                    }
                }
            }
            if let Some(e) = self.entries.get_mut(&key) {
                dep_keys.sort();
                dep_keys.dedup();
                e.deps = dep_keys;
            }
        }
        Ok(root_key)
    }

    /// A dependency that cannot be resolved. CurseForge lists dependencies per project, not
    /// per loader, so a Fabric file can name a Forge-only project: warn instead of failing.
    fn dep_failed(&mut self, source: Source, msg: String) {
        if source == Source::Curseforge {
            self.warnings.push(format!("{msg} (skipped: CurseForge dependency lists are not loader-specific)"));
        } else {
            self.errors.push(msg);
        }
    }

    /// CurseForge files whose authors disallow third-party downloads have no URL. Many are
    /// mirrored byte-for-byte on Modrinth, so look them up by SHA-1 and download from there;
    /// whatever is still missing must be downloaded manually.
    async fn fill_manual_from_modrinth(&mut self) {
        let hashes: Vec<String> = self
            .entries
            .values()
            .filter(|e| e.manual && e.source == Source::Curseforge)
            .filter_map(|e| e.sha1.clone())
            .collect();
        if !hashes.is_empty() {
            match self.mr.files_by_sha1(&hashes).await {
                Ok(found) => {
                    for e in self.entries.values_mut().filter(|e| e.manual && e.source == Source::Curseforge) {
                        if let Some(f) = e.sha1.as_ref().and_then(|h| found.get(&h.to_ascii_lowercase())) {
                            e.url = Some(f.url.clone());
                            e.size = e.size.or(f.size);
                            e.manual = false;
                            self.warnings.push(format!("{} ({}): CurseForge disallows API downloads; using the identical file from Modrinth", e.name, e.filename));
                        }
                    }
                }
                Err(err) => self.warnings.push(format!("Modrinth hash lookup for CurseForge-restricted files failed: {err}")),
            }
        }
        for e in self.entries.values().filter(|e| e.manual && e.source == Source::Curseforge && !e.filename.starts_with("curseforge-")) {
            self.warnings.push(format!(
                "{} ({}) can only be downloaded by hand, from {}; save it to your Downloads folder or <pack>/manual",
                e.name,
                e.filename,
                e.page_url.as_deref().unwrap_or("CurseForge")
            ));
        }
    }

    /// Some old files come without a SHA-1, which the file store and every later check need.
    /// Download those once and compute it.
    async fn learn_hashes(&mut self) -> Result<()> {
        let unknown: Vec<(String, String, String)> = self
            .entries
            .values()
            .filter(|e| e.sha1.is_none())
            .filter_map(|e| Some((e.key.clone(), e.url.clone()?, e.filename.clone())))
            .collect();
        let ctx = self.ctx;
        let found: Vec<(String, Result<(String, u64)>)> = stream::iter(unknown.into_iter().map(|(key, url, filename)| async move {
            let r = fetch_to_store(ctx, &url, &filename).await;
            (key, r)
        }))
        .buffer_unordered(8)
        .collect()
        .await;
        for (key, r) in found {
            let (sha1, size) = r?;
            if let Some(e) = self.entries.get_mut(&key) {
                e.sha1 = Some(sha1);
                e.size = Some(size);
            }
        }
        Ok(())
    }

    async fn url_entry(&mut self, spec: &ModSpec) -> Result<String> {
        let url = spec.url.clone().unwrap_or_default();
        let filename = spec.filename.as_deref().map(util::safe_filename).unwrap_or_else(|| file_name_from_url(&url, spec.kind));
        // Two files of the same name from different places are two entries.
        let mut key = format!("url:{filename}");
        let mut n = 2;
        while self.entries.get(&key).is_some_and(|e| e.url.as_deref() != Some(&url)) {
            key = format!("url:{filename}#{n}");
            n += 1;
        }
        // Reuse hash from old lock when URL unchanged.
        let old_sha = self
            .old
            .and_then(|o| o.get(&key))
            .filter(|e| e.url.as_deref() == Some(url.as_str()))
            .and_then(|e| e.sha1.clone());
        let sha1 = match spec.sha1.clone().or(old_sha) {
            Some(s) => s,
            None => fetch_to_store(self.ctx, &url, &filename).await?.0,
        };
        let size = std::fs::metadata(self.ctx.paths.stored_file(&sha1, &filename)).ok().map(|m| m.len());
        let entry = LockEntry {
            key: key.clone(),
            source: Source::Url,
            kind: spec.kind.unwrap_or_default(),
            project_id: key.strip_prefix("url:").unwrap_or(&key).to_string(),
            slug: None,
            name: filename.clone(),
            version_id: sha1.clone(),
            version_number: spec.version.clone().unwrap_or_else(|| "url".into()),
            filename,
            url: Some(url),
            sha1: Some(sha1),
            size,
            ..Default::default()
        };
        self.entries.insert(key.clone(), entry);
        Ok(key)
    }

    fn file_entry(&mut self, spec: &ModSpec) -> Result<String> {
        let rel = spec.path.clone().unwrap_or_default();
        let abs = util::resolve_rel(self.pack_dir, &rel);
        if !abs.exists() {
            self.warnings.push(format!("local file {} does not exist yet", abs.display()));
        }
        let filename = spec
            .filename
            .clone()
            .or_else(|| abs.file_name().map(|n| n.to_string_lossy().to_string()))
            .map(|n| util::safe_filename(&n))
            .unwrap_or_else(|| "local.jar".into());
        let key = format!("file:{rel}");
        let entry = LockEntry {
            key: key.clone(),
            source: Source::File,
            kind: spec.kind.unwrap_or_default(),
            project_id: rel.clone(),
            name: filename.clone(),
            version_number: "local".into(),
            filename,
            path: Some(rel),
            ..Default::default()
        };
        self.entries.insert(key.clone(), entry);
        Ok(key)
    }
}

/// Download a file whose hash nobody told us into the file store: its SHA-1 and size.
async fn fetch_to_store(ctx: &Ctx, url: &str, filename: &str) -> Result<(String, u64)> {
    let tmp = util::temp_sibling(&ctx.paths.cache().join("tmp").join(filename), "download");
    let r = async {
        let size = ctx.http.download(&DownloadItem { url: url.to_string(), dest: tmp.clone(), sha1: None, size: None }).await?;
        let sha = util::sha1_file(&tmp)?;
        let dest = ctx.paths.stored_file(&sha, filename);
        util::ensure_parent(&dest)?;
        util::replace_file(&tmp, &dest)?;
        Ok((sha, size))
    }
    .await;
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// The file name at the end of a URL. Without one (`/download?id=5`) at least the extension has to
/// be right, or the game ignores the file.
fn file_name_from_url(url: &str, kind: Option<ModKind>) -> String {
    let name = util::percent_decode(util::url_last_segment(url));
    let name = if name.trim().is_empty() { "download".to_string() } else { name };
    let has_ext = name.rsplit_once('.').is_some_and(|(stem, x)| !stem.is_empty() && matches!(x.to_ascii_lowercase().as_str(), "jar" | "zip" | "litemod"));
    util::safe_filename(&match (has_ext, kind.unwrap_or_default()) {
        (true, _) => name,
        (false, ModKind::Mod) => format!("{name}.jar"),
        (false, _) => format!("{name}.zip"),
    })
}

fn is_gone(e: &Error) -> bool {
    matches!(e, Error::NotFound(_) | Error::HttpStatus { status: 404, .. })
}

fn gone_from_curseforge(spec: &ModSpec) -> ResolvedVersion {
    let (project, file) = (spec.id.clone().unwrap_or_default(), spec.version_spec().to_string());
    ResolvedVersion {
        source: Source::Curseforge,
        slug: None,
        name: format!("CurseForge project {project}"),
        kind: spec.kind.unwrap_or_default(),
        filename: format!("curseforge-{project}-{file}.jar"),
        url: None,
        page_url: Some(format!("https://www.curseforge.com/projects/{project}")),
        project_id: project,
        version_number: file.clone(),
        version_id: file,
        version_type: "release".into(),
        sha1: None,
        sha512: None,
        size: None,
        required: vec![],
        optional: vec![],
        incompatible: vec![],
    }
}

fn to_entry(rv: &ResolvedVersion) -> LockEntry {
    LockEntry {
        key: format!("{}:{}", rv.source.as_str(), rv.project_id),
        source: rv.source,
        kind: rv.kind,
        project_id: rv.project_id.clone(),
        slug: rv.slug.clone(),
        name: rv.name.clone(),
        version_id: rv.version_id.clone(),
        version_number: rv.version_number.clone(),
        filename: util::safe_filename(&rv.filename),
        dir: None,
        url: rv.url.clone(),
        sha1: rv.sha1.clone(),
        sha512: rv.sha512.clone(),
        size: rv.size,
        path: None,
        page_url: rv.page_url.clone(),
        manual: rv.url.is_none(),
        deps: vec![],
        incompatible: vec![],
        requested_by: vec![],
    }
}

#[cfg(test)]
mod tests;
