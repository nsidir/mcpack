//! Modrinth API v2 client.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::stream::StreamExt;
use serde::Deserialize;

use super::{DepRef, ResolvedVersion, SearchFilters, SearchHit, VersionSummary};
use crate::config::GlobalConfig;
use crate::error::{Error, Result};
use crate::http::Http;
use crate::meta::loader::LoaderKind;
use crate::pack::schema::{Channel, ModKind, ModSpec, Source};

pub const API: &str = "https://api.modrinth.com/v2";

#[derive(Debug, Clone, Deserialize)]
pub struct Project {
    pub id: String,
    pub slug: Option<String>,
    pub title: String,
    pub project_type: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Version {
    pub id: String,
    pub project_id: String,
    pub version_number: String,
    pub version_type: String,
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub loaders: Vec<String>,
    #[serde(default)]
    pub date_published: String,
    pub files: Vec<VFile>,
    #[serde(default)]
    pub dependencies: Vec<VDep>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VFile {
    pub hashes: VHashes,
    pub url: String,
    pub filename: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VHashes {
    pub sha1: Option<String>,
    pub sha512: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VDep {
    pub version_id: Option<String>,
    pub project_id: Option<String>,
    pub dependency_type: String,
}

#[derive(Debug, Deserialize)]
struct SearchResp {
    hits: Vec<RawHit>,
}

#[derive(Debug, Deserialize)]
struct RawHit {
    project_id: String,
    slug: Option<String>,
    title: String,
    #[serde(default)]
    description: String,
    project_type: String,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    author: Option<String>,
}

pub fn kind_from_project_type(t: &str) -> Option<ModKind> {
    match t {
        "mod" => Some(ModKind::Mod),
        "resourcepack" => Some(ModKind::Resourcepack),
        "shader" => Some(ModKind::Shaderpack),
        "datapack" => Some(ModKind::Datapack),
        _ => None,
    }
}

fn project_type_facet(k: ModKind) -> &'static str {
    match k {
        ModKind::Mod => "mod",
        ModKind::Resourcepack => "resourcepack",
        ModKind::Shaderpack => "shader",
        ModKind::Datapack => "datapack",
    }
}

/// Loader filter values for a given content kind (best-first).
fn loader_filter(kind: ModKind, loader: LoaderKind, mc: &str) -> Vec<&'static str> {
    match kind {
        ModKind::Mod => loader.modrinth_loaders_for(mc),
        ModKind::Resourcepack => vec!["minecraft"],
        ModKind::Datapack => vec!["datapack"],
        ModKind::Shaderpack => vec![],
    }
}

#[derive(Default)]
struct Cache {
    /// By id and by slug.
    projects: HashMap<String, Project>,
    versions: HashMap<String, Version>,
    /// Answers of [`Modrinth::versions`] by what was asked.
    lists: HashMap<String, Vec<Version>>,
}

/// Ids per batch request. They travel in the URL, which may be about 8 KB long.
const BATCH: usize = 150;

#[derive(Clone)]
pub struct Modrinth {
    http: Http,
    api: String,
    cache: Arc<Mutex<Cache>>,
}

impl Modrinth {
    pub fn new(http: Http, cfg: &GlobalConfig) -> Self {
        let api = cfg.modrinth_api.as_deref().unwrap_or(API).trim_end_matches('/').to_string();
        Self { http, api, cache: Default::default() }
    }

    fn remember(&self, p: Project) {
        let mut c = self.cache.lock().expect("modrinth cache");
        if let Some(slug) = &p.slug {
            c.projects.insert(slug.clone(), p.clone());
        }
        c.projects.insert(p.id.clone(), p);
    }

    /// Fetch exact versions and their projects in a few requests, so that resolving them needs none.
    /// Modrinth answers 300 requests a minute; one by one, a large modpack takes more than that.
    pub async fn prefetch(&self, version_ids: &[String]) -> Result<()> {
        // Version numbers ("1.2.3") are no ids, and one of them makes Modrinth refuse the whole list.
        let ids: Vec<&String> = version_ids.iter().filter(|v| v.len() == 8 && v.bytes().all(|b| b.is_ascii_alphanumeric())).collect();
        let mut projects = Vec::new();
        for chunk in ids.chunks(BATCH) {
            let q = serde_json::to_string(chunk)?;
            let found: Vec<Version> = self.http.json_with(&format!("{}/versions", self.api), |r| r.query(&[("ids", &q)])).await?;
            let mut c = self.cache.lock().expect("modrinth cache");
            for v in found {
                projects.push(v.project_id.clone());
                c.versions.insert(v.id.clone(), v);
            }
        }
        projects.sort();
        projects.dedup();
        for chunk in projects.chunks(BATCH) {
            let q = serde_json::to_string(chunk)?;
            let found: Vec<Project> = self.http.json_with(&format!("{}/projects", self.api), |r| r.query(&[("ids", &q)])).await?;
            found.into_iter().for_each(|p| self.remember(p));
        }
        Ok(())
    }

    /// Ask for the version lists of many projects at the same time, for [`resolve`](Self::resolve) to
    /// find. What fails here is asked for again there, and reported then.
    pub async fn prefetch_latest(&self, specs: impl Iterator<Item = &ModSpec>, mc: &str, loader: LoaderKind) {
        let specs: Vec<(String, Option<ModKind>)> = specs.filter_map(|s| Some((s.id.clone()?, s.kind))).collect();
        if specs.len() < 2 {
            return;
        }
        for chunk in specs.chunks(BATCH) {
            let ids: Vec<&str> = chunk.iter().map(|(id, _)| id.as_str()).collect();
            let q = serde_json::to_string(&ids).unwrap_or_default();
            let found: Result<Vec<Project>> = self.http.json_with(&format!("{}/projects", self.api), |r| r.query(&[("ids", &q)])).await;
            found.into_iter().flatten().for_each(|p| self.remember(p));
        }
        let lists = specs.iter().filter_map(|(id, kind)| {
            let p = self.cache.lock().expect("modrinth cache").projects.get(id).cloned()?;
            let kind = kind.or_else(|| kind_from_project_type(&p.project_type))?;
            Some(async move { self.versions(&p.id, Some(mc), &loader_filter(kind, loader, mc)).await.map(drop) })
        });
        futures::stream::iter(lists.collect::<Vec<_>>()).buffer_unordered(8).collect::<Vec<_>>().await;
    }

    /// A version that [`prefetch`](Self::prefetch) found, and its project.
    pub fn prefetched(&self, version_id: &str) -> Option<(Project, Version)> {
        let c = self.cache.lock().expect("modrinth cache");
        let v = c.versions.get(version_id)?;
        Some((c.projects.get(&v.project_id)?.clone(), v.clone()))
    }

    pub async fn project(&self, id: &str) -> Result<Project> {
        if let Some(p) = self.cache.lock().expect("modrinth cache").projects.get(id) {
            return Ok(p.clone());
        }
        let p: Project = self.http.json(&format!("{}/project/{}", self.api, enc(id))).await.map_err(|e| match e {
            Error::HttpStatus { status: 404, .. } => Error::NotFound(format!("Modrinth project '{id}'")),
            other => other,
        })?;
        self.remember(p.clone());
        Ok(p)
    }

    pub async fn version(&self, id: &str) -> Result<Version> {
        if let Some(v) = self.cache.lock().expect("modrinth cache").versions.get(id) {
            return Ok(v.clone());
        }
        self.http.json(&format!("{}/version/{}", self.api, enc(id))).await.map_err(|e| match e {
            Error::HttpStatus { status: 404, .. } => Error::NotFound(format!("Modrinth version '{id}'")),
            other => other,
        })
    }

    /// What the authors say about the server side of these files: `required`, `optional`, `unsupported` or
    /// `unknown`, by SHA-1. Files Modrinth does not know are absent.
    pub async fn server_sides(&self, hashes: &[String]) -> Result<std::collections::HashMap<String, String>> {
        #[derive(Deserialize)]
        struct Of {
            project_id: String,
        }
        #[derive(Deserialize)]
        struct Side {
            id: String,
            server_side: String,
        }
        let mut projects: Vec<(String, String)> = Vec::new();
        for chunk in hashes.chunks(500) {
            let body = serde_json::json!({ "hashes": chunk, "algorithm": "sha1" });
            let found: std::collections::HashMap<String, Of> = self.http.post_json_with(&format!("{}/version_files", self.api), &body, |r| r).await?;
            projects.extend(found.into_iter().map(|(h, v)| (h.to_ascii_lowercase(), v.project_id)));
        }
        let mut ids: Vec<&String> = projects.iter().map(|(_, p)| p).collect();
        ids.sort();
        ids.dedup();
        let mut sides = std::collections::HashMap::new();
        for chunk in ids.chunks(100) {
            let list: Vec<Side> = self.http.json_with(&format!("{}/projects", self.api), |r| r.query(&[("ids", serde_json::to_string(chunk).unwrap_or_default())])).await?;
            sides.extend(list.into_iter().map(|s| (s.id, s.server_side)));
        }
        Ok(projects.into_iter().filter_map(|(h, p)| Some((h, sides.get(&p)?.clone()))).collect())
    }

    /// Look up versions by file SHA-1 (`POST /version_files`). Returns `sha1 -> download file`
    /// for every hash Modrinth knows; unknown hashes are simply absent.
    pub async fn files_by_sha1(&self, hashes: &[String]) -> Result<std::collections::HashMap<String, VFile>> {
        let mut out = std::collections::HashMap::new();
        for chunk in hashes.chunks(500) {
            let body = serde_json::json!({ "hashes": chunk, "algorithm": "sha1" });
            let map: std::collections::HashMap<String, Version> =
                self.http.post_json_with(&format!("{}/version_files", self.api), &body, |r| r).await?;
            for (hash, v) in map {
                if let Some(f) = v.files.into_iter().find(|f| f.hashes.sha1.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&hash))) {
                    out.insert(hash.to_ascii_lowercase(), f);
                }
            }
        }
        Ok(out)
    }

    pub async fn versions(
        &self,
        project: &str,
        mc: Option<&str>,
        loaders: &[&str],
    ) -> Result<Vec<Version>> {
        let mut q: Vec<(&str, String)> = Vec::new();
        if !loaders.is_empty() {
            q.push(("loaders", serde_json::to_string(loaders)?));
        }
        if let Some(mc) = mc {
            q.push(("game_versions", serde_json::to_string(&[mc])?));
        }
        let key = format!("{project} {q:?}");
        if let Some(v) = self.cache.lock().expect("modrinth cache").lists.get(&key) {
            return Ok(v.clone());
        }
        let list: Vec<Version> = self.http.json_with(&format!("{}/project/{}/version", self.api, enc(project)), |r| r.query(&q)).await?;
        self.cache.lock().expect("modrinth cache").lists.insert(key, list.clone());
        Ok(list)
    }

    pub async fn search(&self, query: &str, f: &SearchFilters) -> Result<Vec<SearchHit>> {
        let mut facets: Vec<Vec<String>> = Vec::new();
        let kind = f.kind.unwrap_or(ModKind::Mod);
        facets.push(vec![format!("project_type:{}", project_type_facet(kind))]);
        if let Some(mc) = &f.minecraft {
            facets.push(vec![format!("versions:{mc}")]);
        }
        if let Some(l) = f.loader {
            let ls = loader_filter(kind, l, f.minecraft.as_deref().unwrap_or(""));
            if !ls.is_empty() && kind == ModKind::Mod {
                facets.push(ls.iter().map(|l| format!("categories:{l}")).collect());
            }
        }
        let limit = if f.limit == 0 { 10 } else { f.limit.min(100) };
        let q = vec![
            ("query", query.to_string()),
            ("facets", serde_json::to_string(&facets)?),
            ("limit", limit.to_string()),
        ];
        let resp: SearchResp = self.http.json_with(&format!("{}/search", self.api), |r| r.query(&q)).await?;
        Ok(resp
            .hits
            .into_iter()
            .map(|h| SearchHit {
                source: Source::Modrinth,
                url: Some(format!(
                    "https://modrinth.com/{}/{}",
                    h.project_type,
                    h.slug.clone().unwrap_or_else(|| h.project_id.clone())
                )),
                kind: kind_from_project_type(&h.project_type),
                id: h.project_id,
                slug: h.slug,
                title: h.title,
                description: h.description,
                downloads: h.downloads,
                author: h.author,
            })
            .collect())
    }

    pub async fn list_versions(
        &self,
        id: &str,
        mc: Option<&str>,
        loader: Option<LoaderKind>,
    ) -> Result<Vec<VersionSummary>> {
        let project = self.project(id).await?;
        let kind = kind_from_project_type(&project.project_type).unwrap_or(ModKind::Mod);
        let loaders = loader.map(|l| loader_filter(kind, l, mc.unwrap_or(""))).unwrap_or_default();
        let vs = self.versions(&project.id, mc, &loaders).await?;
        Ok(vs
            .into_iter()
            .map(|v| VersionSummary {
                filename: primary_file(&v).map(|f| f.filename.clone()),
                id: v.id,
                version_number: v.version_number,
                version_type: v.version_type,
                game_versions: v.game_versions,
                loaders: v.loaders,
                date: v.date_published,
            })
            .collect())
    }

    /// Pick a version of `project` for (mc, loader). `version_spec` = latest | version number | version id.
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve(
        &self,
        id: &str,
        version_spec: &str,
        kind_hint: Option<ModKind>,
        channel: Option<Channel>,
        mc: &str,
        loader: LoaderKind,
        warnings: &mut Vec<String>,
    ) -> Result<ResolvedVersion> {
        let project = self.project(id).await?;
        let kind = kind_hint
            .or_else(|| kind_from_project_type(&project.project_type))
            .ok_or_else(|| {
                Error::Resolve(format!(
                    "'{}' is a {} project, which cannot be installed as content",
                    project.title, project.project_type
                ))
            })?;
        let pinned = self.cache.lock().expect("modrinth cache").versions.get(version_spec).filter(|v| v.project_id == project.id).cloned();
        if let Some(v) = pinned {
            warn_if_for_another_minecraft(&project, &v, mc, warnings);
            return Ok(to_resolved(&project, kind, &v));
        }
        let loaders = loader_filter(kind, loader, mc);
        let mut candidates = self.versions(&project.id, Some(mc), &loaders).await?;
        // With fallback loaders (Quilt → Fabric, NeoForge 1.20.1 → Forge), prefer builds for the
        // first loader that has any.
        if loaders.len() > 1 {
            if let Some(best) = loaders.iter().find(|l| candidates.iter().any(|v| v.loaders.iter().any(|x| x == *l))) {
                candidates.retain(|v| v.loaders.iter().any(|x| x == best));
            }
        }
        let chosen = if version_spec == "latest" || version_spec.is_empty() {
            pick_latest(&candidates, channel, warnings, &project.title).ok_or_else(|| {
                Error::Resolve(format!(
                    "no version of '{}' ({}) for Minecraft {mc} / {} ({})",
                    project.title,
                    project.slug.as_deref().unwrap_or(&project.id),
                    loader.as_str(),
                    kind.dir()
                ))
            })?
        } else if let Some(v) = candidates.iter().find(|v| v.version_number == version_spec || v.id == version_spec) {
            v.clone()
        } else {
            // Exact pin outside the filtered set: fetch it anyway, warn.
            let v = match self.version(version_spec).await {
                Ok(v) if v.project_id == project.id => v,
                _ => {
                    let all = self.versions(&project.id, None, &[]).await?;
                    all.into_iter()
                        .find(|v| v.version_number == version_spec)
                        .ok_or_else(|| Error::Resolve(format!("'{}' has no version '{version_spec}'", project.title)))?
                }
            };
            warn_if_for_another_minecraft(&project, &v, mc, warnings);
            v
        };
        Ok(to_resolved(&project, kind, &chosen))
    }

    /// Resolve a dependency reference (project and/or version id).
    pub async fn resolve_dep(
        &self,
        dep: &DepRef,
        mc: &str,
        loader: LoaderKind,
        warnings: &mut Vec<String>,
    ) -> Result<ResolvedVersion> {
        if let Some(vid) = &dep.version_id {
            let v = self.version(vid).await?;
            let project = self.project(&v.project_id).await?;
            let kind = kind_from_project_type(&project.project_type).unwrap_or(ModKind::Mod);
            if !v.game_versions.iter().any(|g| g == mc) {
                // Pinned dep version for another MC version: prefer latest compatible instead.
                if let Ok(r) = self.resolve(&project.id, "latest", Some(kind), None, mc, loader, warnings).await {
                    return Ok(r);
                }
            }
            return Ok(to_resolved(&project, kind, &v));
        }
        let pid = dep
            .project_id
            .as_deref()
            .ok_or_else(|| Error::Resolve("dependency without project or version id".into()))?;
        self.resolve(pid, "latest", None, None, mc, loader, warnings).await
    }
}

fn pick_latest(vs: &[Version], channel: Option<Channel>, warnings: &mut Vec<String>, title: &str) -> Option<Version> {
    let ch = channel.unwrap_or(Channel::Release);
    if let Some(v) = vs.iter().find(|v| ch.allows(&v.version_type)) {
        return Some(v.clone());
    }
    // Fallback: accept less stable channels, but say so.
    let v = vs.first()?.clone();
    warnings.push(format!(
        "{title}: no {:?} version available; using {} {} ({})",
        ch, title, v.version_number, v.version_type
    ));
    Some(v)
}

fn warn_if_for_another_minecraft(p: &Project, v: &Version, mc: &str, warnings: &mut Vec<String>) {
    // A short list: some projects support fifty versions.
    if !v.game_versions.iter().any(|g| g == mc) {
        let n = v.game_versions.len();
        let list = v.game_versions.iter().skip(n.saturating_sub(4)).cloned().collect::<Vec<_>>().join(", ");
        warnings.push(format!("{} {} is pinned but does not list Minecraft {mc} (it is for {}{list})", p.title, v.version_number, if n > 4 { "…, " } else { "" }));
    }
}

fn primary_file(v: &Version) -> Option<&VFile> {
    v.files.iter().find(|f| f.primary).or_else(|| v.files.first())
}

pub fn to_resolved(p: &Project, kind: ModKind, v: &Version) -> ResolvedVersion {
    resolved_file(p, kind, v, primary_file(v))
}

/// The file with this hash, for versions that have several.
pub fn to_resolved_by_sha1(p: &Project, kind: ModKind, v: &Version, sha1: &str) -> Option<ResolvedVersion> {
    let f = v.files.iter().find(|f| f.hashes.sha1.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(sha1)))?;
    Some(resolved_file(p, kind, v, Some(f)))
}

fn resolved_file(p: &Project, kind: ModKind, v: &Version, f: Option<&VFile>) -> ResolvedVersion {
    let mut required = Vec::new();
    let mut optional = Vec::new();
    let mut incompatible = Vec::new();
    for d in &v.dependencies {
        let r = DepRef { project_id: d.project_id.clone(), version_id: d.version_id.clone() };
        match d.dependency_type.as_str() {
            "required" => required.push(r),
            "optional" => optional.push(r),
            "incompatible" => incompatible.push(r),
            _ => {}
        }
    }
    ResolvedVersion {
        source: Source::Modrinth,
        project_id: p.id.clone(),
        slug: p.slug.clone(),
        name: p.title.clone(),
        kind,
        version_id: v.id.clone(),
        version_number: v.version_number.clone(),
        version_type: v.version_type.clone(),
        filename: f.map(|f| f.filename.clone()).unwrap_or_else(|| format!("{}.jar", v.id)),
        url: f.map(|f| f.url.clone()),
        page_url: Some(format!(
            "https://modrinth.com/project/{}/version/{}",
            p.slug.as_deref().unwrap_or(&p.id),
            v.id
        )),
        sha1: f.and_then(|f| f.hashes.sha1.clone()),
        sha512: f.and_then(|f| f.hashes.sha512.clone()),
        size: f.and_then(|f| f.size),
        required,
        optional,
        incompatible,
    }
}

fn enc(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') => c.to_string(),
            c => c.encode_utf8(&mut [0; 4]).bytes().map(|b| format!("%{b:02X}")).collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_encoding() {
        assert_eq!(enc("fabric-api_1.0"), "fabric-api_1.0");
        assert_eq!(enc("a b/ü"), "a%20b%2F%C3%BC");
    }

    #[test]
    fn a_version_can_have_several_files() {
        let v: Version = serde_json::from_value(serde_json::json!({
            "id": "abcdefgh", "project_id": "p", "version_number": "1", "version_type": "release", "game_versions": ["1.20.1"],
            "files": [
                {"hashes": {"sha1": "AA"}, "url": "https://x/a.jar", "filename": "a.jar", "primary": true},
                {"hashes": {"sha1": "bb"}, "url": "https://x/b.jar", "filename": "b.jar"},
            ],
        }))
        .unwrap();
        let p = Project { id: "p".into(), slug: None, title: "P".into(), project_type: "mod".into(), description: String::new() };
        assert_eq!(to_resolved(&p, ModKind::Mod, &v).filename, "a.jar");
        assert_eq!(to_resolved_by_sha1(&p, ModKind::Mod, &v, "BB").unwrap().filename, "b.jar");
        assert!(to_resolved_by_sha1(&p, ModKind::Mod, &v, "cc").is_none());
        let mut w = Vec::new();
        warn_if_for_another_minecraft(&p, &v, "1.20.1", &mut w);
        assert!(w.is_empty());
        warn_if_for_another_minecraft(&p, &v, "1.21", &mut w);
        assert!(w[0].contains("it is for 1.20.1"), "{}", w[0]);
    }
}
