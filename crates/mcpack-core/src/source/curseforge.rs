//! CurseForge API v1 client (requires an API key).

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

pub const API: &str = "https://api.curseforge.com/v1";
const MINECRAFT_GAME_ID: u32 = 432;

#[derive(Debug, Deserialize)]
struct Data<T> {
    data: T,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfMod {
    pub id: u64,
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub class_id: Option<u32>,
    #[serde(default)]
    pub download_count: f64,
    #[serde(default)]
    pub links: Option<CfLinks>,
    #[serde(default)]
    pub authors: Vec<CfAuthor>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfLinks {
    #[serde(default)]
    pub website_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CfAuthor {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfFile {
    pub id: u64,
    pub mod_id: u64,
    pub display_name: String,
    pub file_name: String,
    pub release_type: u32,
    #[serde(default)]
    pub file_date: String,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub hashes: Vec<CfHash>,
    #[serde(default)]
    pub file_length: Option<u64>,
    #[serde(default)]
    pub dependencies: Vec<CfDep>,
    #[serde(default)]
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub file_fingerprint: Option<u64>,
}

impl CfFile {
    pub fn sha1(&self) -> Option<String> {
        self.hashes.iter().find(|h| h.algo == 1).map(|h| h.value.to_ascii_lowercase()).filter(|h| h.len() == 40)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CfHash {
    pub value: String,
    pub algo: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfDep {
    pub mod_id: u64,
    pub relation_type: u32,
}

pub fn kind_from_class(class_id: Option<u32>) -> ModKind {
    match class_id {
        Some(12) => ModKind::Resourcepack,
        Some(6552) => ModKind::Shaderpack,
        Some(6945) => ModKind::Datapack,
        _ => ModKind::Mod,
    }
}

fn class_for_kind(k: ModKind) -> u32 {
    match k {
        ModKind::Mod => 6,
        ModKind::Resourcepack => 12,
        ModKind::Shaderpack => 6552,
        ModKind::Datapack => 6945,
    }
}

fn release_type_str(t: u32) -> &'static str {
    match t {
        1 => "release",
        2 => "beta",
        _ => "alpha",
    }
}

/// Key baked in at build time (`MCPACK_CURSEFORGE_API_KEY`), used when the user has not set one.
/// Release builds can ship the launcher's own CurseForge developer key this way so players can
/// install CurseForge packs without registering for a key.
pub const BUILTIN_KEY: Option<&str> = option_env!("MCPACK_CURSEFORGE_API_KEY");

/// The user's key if set, else the built-in one.
pub fn effective_key(user: Option<String>) -> Option<String> {
    user.filter(|k| !k.trim().is_empty())
        .or_else(|| BUILTIN_KEY.map(str::to_string).filter(|k| !k.trim().is_empty()))
}

/// How CurseForge recognizes a file: MurmurHash2 (seed 1) over everything that is no white space.
pub fn fingerprint(data: &[u8]) -> u32 {
    const M: u32 = 0x5bd1_e995;
    let bytes: Vec<u8> = data.iter().copied().filter(|b| !matches!(b, 9 | 10 | 13 | 32)).collect();
    let mut h = 1 ^ bytes.len() as u32;
    let mut chunks = bytes.chunks_exact(4);
    for c in &mut chunks {
        let mut k = u32::from_le_bytes([c[0], c[1], c[2], c[3]]).wrapping_mul(M);
        k ^= k >> 24;
        h = h.wrapping_mul(M) ^ k.wrapping_mul(M);
    }
    let rest = chunks.remainder();
    if !rest.is_empty() {
        for (i, b) in rest.iter().enumerate() {
            h ^= (*b as u32) << (8 * i);
        }
        h = h.wrapping_mul(M);
    }
    h = (h ^ (h >> 13)).wrapping_mul(M);
    h ^ (h >> 15)
}

/// Batch endpoints accept many ids per request; keep requests reasonably small.
const BATCH: usize = 200;

#[derive(Default)]
struct Cache {
    mods: HashMap<u64, CfMod>,
    files: HashMap<u64, CfFile>,
    /// Ids by slug, and file lists by what was asked.
    slugs: HashMap<String, u64>,
    lists: HashMap<String, Vec<CfFile>>,
}

#[derive(Clone)]
pub struct CurseForge {
    http: Http,
    api: String,
    key: String,
    cache: Arc<Mutex<Cache>>,
}

impl CurseForge {
    pub fn new(http: Http, cfg: &GlobalConfig) -> Result<Self> {
        let key = effective_key(cfg.curseforge_api_key.clone()).ok_or_else(|| {
            Error::Config(
                "CurseForge only answers launchers with an API key. Get a free one at https://console.curseforge.com and enter it in Settings (or: config_set key=curseforge_api_key value=<key>)".into(),
            )
        })?;
        let api = cfg.curseforge_api.as_deref().unwrap_or(API).trim_end_matches('/').to_string();
        Ok(Self { http, api, key, cache: Default::default() })
    }

    /// "HTTP 403" means that the key is wrong, and nothing else would tell the player so.
    fn explain(e: Error) -> Error {
        match e {
            Error::HttpStatus { status: 401 | 403, .. } => Error::Config(
                "CurseForge refused the API key. Check it in Settings against the one shown at https://console.curseforge.com (it starts with $2a$10$; in a terminal put it in single quotes)".into(),
            ),
            e => e,
        }
    }

    async fn post<T: serde::de::DeserializeOwned>(&self, path: &str, body: &serde_json::Value) -> Result<T> {
        let key = self.key.clone();
        let d: Data<T> = self
            .http
            .post_json_with(&format!("{}{path}", self.api), body, |r| r.header("x-api-key", &key).header("Accept", "application/json"))
            .await
            .map_err(Self::explain)?;
        Ok(d.data)
    }

    /// Fetch many pinned files and their projects in a few batched requests
    /// (`POST /mods/files`, `POST /mods`) so later `resolve` calls hit the cache.
    /// Used for modpack imports, where hundreds of exact file ids are known up front.
    pub async fn prefetch(&self, file_ids: &[u64]) -> Result<()> {
        let want: Vec<u64> = {
            let c = self.cache.lock().unwrap();
            file_ids.iter().copied().filter(|f| !c.files.contains_key(f)).collect()
        };
        let mut mod_ids = Vec::new();
        for chunk in want.chunks(BATCH) {
            let files: Vec<CfFile> = self.post("/mods/files", &serde_json::json!({ "fileIds": chunk })).await?;
            let mut c = self.cache.lock().unwrap();
            for f in files {
                if !c.mods.contains_key(&f.mod_id) {
                    mod_ids.push(f.mod_id);
                }
                c.files.insert(f.id, f);
            }
        }
        mod_ids.sort_unstable();
        mod_ids.dedup();
        for chunk in mod_ids.chunks(BATCH) {
            let mods: Vec<CfMod> = self.post("/mods", &serde_json::json!({ "modIds": chunk })).await?;
            let mut c = self.cache.lock().unwrap();
            for m in mods {
                c.mods.insert(m.id, m);
            }
        }
        Ok(())
    }

    /// Find files by their [`fingerprint`]; those CurseForge does not have are absent.
    pub async fn files_by_fingerprint(&self, prints: &[u32]) -> Result<HashMap<u32, CfFile>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Matches {
            #[serde(default)]
            exact_matches: Vec<Match>,
        }
        #[derive(Deserialize)]
        struct Match {
            file: CfFile,
        }
        let mut out = HashMap::new();
        for chunk in prints.chunks(BATCH) {
            let m: Matches = self.post(&format!("/fingerprints/{MINECRAFT_GAME_ID}"), &serde_json::json!({ "fingerprints": chunk })).await?;
            out.extend(m.exact_matches.into_iter().filter_map(|m| Some((m.file.file_fingerprint? as u32, m.file))));
        }
        Ok(out)
    }

    /// Ask for the file lists of many projects at the same time, for [`resolve`](Self::resolve) to
    /// find. What fails here is asked for again there, and reported then.
    pub async fn prefetch_latest(&self, specs: impl Iterator<Item = &ModSpec>, mc: &str, loader: LoaderKind) {
        let specs: Vec<(String, Option<ModKind>)> = specs.filter_map(|s| Some((s.id.clone()?, s.kind))).collect();
        if specs.len() < 2 {
            return;
        }
        let ids: Vec<u64> = specs.iter().filter_map(|(id, _)| id.parse().ok()).collect();
        for chunk in ids.chunks(BATCH) {
            let found: Result<Vec<CfMod>> = self.post("/mods", &serde_json::json!({ "modIds": chunk })).await;
            let mut c = self.cache.lock().unwrap();
            c.mods.extend(found.into_iter().flatten().map(|m| (m.id, m)));
        }
        let lists = specs.iter().map(|(id, kind)| async move {
            let m = self.get_mod(id).await?;
            self.candidate_files(&m, kind.unwrap_or_else(|| kind_from_class(m.class_id)), mc, loader).await
        });
        futures::stream::iter(lists.collect::<Vec<_>>()).buffer_unordered(8).collect::<Vec<_>>().await;
    }

    /// `GET /mods/{mod}/files/{file}/download-url`: sometimes yields a URL when the file
    /// metadata has none. `None` when CurseForge still refuses (author opted out).
    async fn download_url(&self, mod_id: u64, file_id: u64) -> Option<String> {
        self.get::<Option<String>>(&format!("/mods/{mod_id}/files/{file_id}/download-url"), &[])
            .await
            .ok()
            .flatten()
            .filter(|u| !u.trim().is_empty())
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str, q: &[(&str, String)]) -> Result<T> {
        let key = self.key.clone();
        let d: Data<T> = self
            .http
            .json_with(&format!("{}{path}", self.api), |r| r.header("x-api-key", &key).header("Accept", "application/json").query(q))
            .await
            .map_err(Self::explain)?;
        Ok(d.data)
    }

    pub async fn get_mod(&self, id_or_slug: &str) -> Result<CfMod> {
        if let Ok(id) = id_or_slug.parse::<u64>() {
            if let Some(m) = self.cache.lock().unwrap().mods.get(&id) {
                return Ok(m.clone());
            }
            let m: CfMod = self.get(&format!("/mods/{id}"), &[]).await.map_err(|e| match e {
                Error::HttpStatus { status: 404, .. } => Error::NotFound(format!("CurseForge mod {id}")),
                other => other,
            })?;
            self.cache.lock().unwrap().mods.insert(m.id, m.clone());
            return Ok(m);
        }
        {
            let c = self.cache.lock().unwrap();
            if let Some(m) = c.slugs.get(id_or_slug).and_then(|id| c.mods.get(id)) {
                return Ok(m.clone());
            }
        }
        let hits: Vec<CfMod> = self
            .get(
                "/mods/search",
                &[("gameId", MINECRAFT_GAME_ID.to_string()), ("slug", id_or_slug.to_string())],
            )
            .await?;
        // Prefer the mods class when a slug is shared across classes.
        let mut hits = hits;
        hits.sort_by_key(|m| if m.class_id == Some(6) { 0 } else { 1 });
        let m = hits.into_iter().next().ok_or_else(|| Error::NotFound(format!("CurseForge project with slug '{id_or_slug}'")))?;
        let mut c = self.cache.lock().unwrap();
        c.slugs.insert(id_or_slug.to_string(), m.id);
        c.mods.insert(m.id, m.clone());
        Ok(m)
    }

    async fn files(&self, mod_id: u64, mc: Option<&str>, loader_type: Option<u32>) -> Result<Vec<CfFile>> {
        let mut q = vec![("pageSize", "50".to_string())];
        if let Some(mc) = mc {
            q.push(("gameVersion", mc.to_string()));
        }
        if let Some(t) = loader_type {
            q.push(("modLoaderType", t.to_string()));
        }
        let key = format!("{mod_id} {q:?}");
        if let Some(f) = self.cache.lock().unwrap().lists.get(&key) {
            return Ok(f.clone());
        }
        let mut files: Vec<CfFile> = self.get(&format!("/mods/{mod_id}/files"), &q).await?;
        files.sort_by(|a, b| b.file_date.cmp(&a.file_date));
        self.cache.lock().unwrap().lists.insert(key, files.clone());
        Ok(files)
    }

    async fn file(&self, mod_id: u64, file_id: u64) -> Result<CfFile> {
        if let Some(f) = self.cache.lock().unwrap().files.get(&file_id).filter(|f| f.mod_id == mod_id) {
            return Ok(f.clone());
        }
        self.get(&format!("/mods/{mod_id}/files/{file_id}"), &[]).await.map_err(|e| match e {
            Error::HttpStatus { status: 404, .. } => Error::NotFound(format!("CurseForge file {file_id} of project {mod_id}")),
            other => other,
        })
    }

    async fn candidate_files(&self, m: &CfMod, kind: ModKind, mc: &str, loader: LoaderKind) -> Result<Vec<CfFile>> {
        if kind == ModKind::Mod {
            for t in loader.curseforge_types_for(mc) {
                let fs = self.files(m.id, Some(mc), Some(t)).await?;
                if !fs.is_empty() {
                    return Ok(fs);
                }
            }
            Ok(vec![])
        } else {
            self.files(m.id, Some(mc), None).await
        }
    }

    pub async fn search(&self, query: &str, f: &SearchFilters) -> Result<Vec<SearchHit>> {
        let kind = f.kind.unwrap_or(ModKind::Mod);
        let mut q = vec![
            ("gameId", MINECRAFT_GAME_ID.to_string()),
            ("searchFilter", query.to_string()),
            ("classId", class_for_kind(kind).to_string()),
            ("sortField", "2".to_string()),
            ("sortOrder", "desc".to_string()),
            ("pageSize", (if f.limit == 0 { 10 } else { f.limit.min(50) }).to_string()),
        ];
        if let Some(mc) = &f.minecraft {
            q.push(("gameVersion", mc.clone()));
        }
        // Loaders that also run another loader's mods (Quilt → Fabric, NeoForge 1.20.1 → Forge)
        // search each type and merge, most downloaded first.
        let types = match (f.loader, kind) {
            (Some(l), ModKind::Mod) => l.curseforge_types_for(f.minecraft.as_deref().unwrap_or("")),
            _ => vec![],
        };
        let mut mods: Vec<CfMod> = Vec::new();
        if types.is_empty() {
            mods = self.get("/mods/search", &q).await?;
        } else {
            for t in &types {
                let mut qt = q.clone();
                qt.push(("modLoaderType", t.to_string()));
                let found: Vec<CfMod> = self.get("/mods/search", &qt).await?;
                for m in found {
                    if !mods.iter().any(|x| x.id == m.id) {
                        mods.push(m);
                    }
                }
            }
            if types.len() > 1 {
                mods.sort_by(|a, b| b.download_count.partial_cmp(&a.download_count).unwrap_or(std::cmp::Ordering::Equal));
                mods.truncate(if f.limit == 0 { 10 } else { f.limit.min(50) as usize });
            }
        }
        Ok(mods
            .into_iter()
            .map(|m| SearchHit {
                source: Source::Curseforge,
                id: m.id.to_string(),
                slug: Some(m.slug.clone()),
                title: m.name.clone(),
                description: m.summary.clone(),
                kind: Some(kind_from_class(m.class_id)),
                downloads: m.download_count as u64,
                author: m.authors.first().map(|a| a.name.clone()),
                url: m.links.as_ref().and_then(|l| l.website_url.clone()),
            })
            .collect())
    }

    pub async fn list_versions(&self, id: &str, mc: Option<&str>, loader: Option<LoaderKind>) -> Result<Vec<VersionSummary>> {
        let m = self.get_mod(id).await?;
        let kind = kind_from_class(m.class_id);
        let lt = if kind == ModKind::Mod { loader.and_then(|l| l.curseforge_types_for(mc.unwrap_or("")).first().copied()) } else { None };
        let files = self.files(m.id, mc, lt).await?;
        Ok(files
            .into_iter()
            .map(|f| VersionSummary {
                id: f.id.to_string(),
                version_number: f.display_name.clone(),
                version_type: release_type_str(f.release_type).to_string(),
                game_versions: f.game_versions.clone(),
                loaders: vec![],
                date: f.file_date.clone(),
                filename: Some(f.file_name.clone()),
            })
            .collect())
    }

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
        let m = self.get_mod(id).await?;
        let kind = kind_hint.unwrap_or_else(|| kind_from_class(m.class_id));
        let mut file = if version_spec == "latest" || version_spec.is_empty() {
            let files = self.candidate_files(&m, kind, mc, loader).await?;
            let ch = channel.unwrap_or(Channel::Release);
            match files.iter().find(|f| ch.allows(release_type_str(f.release_type))) {
                Some(f) => f.clone(),
                None => {
                    let f = files.first().cloned().ok_or_else(|| {
                        Error::Resolve(format!("no CurseForge file of '{}' for Minecraft {mc} / {}", m.name, loader.as_str()))
                    })?;
                    warnings.push(format!(
                        "{}: no {:?} file; using {} ({})",
                        m.name,
                        ch,
                        f.display_name,
                        release_type_str(f.release_type)
                    ));
                    f
                }
            }
        } else if let Ok(fid) = version_spec.parse::<u64>() {
            self.file(m.id, fid).await?
        } else {
            let files = self.files(m.id, None, None).await?;
            files
                .into_iter()
                .find(|f| f.display_name == version_spec || f.file_name == version_spec || f.display_name.contains(version_spec))
                .ok_or_else(|| Error::Resolve(format!("'{}' has no file matching '{version_spec}'", m.name)))?
        };
        if file.download_url.is_none() {
            file.download_url = self.download_url(m.id, file.id).await;
        }
        Ok(self.to_resolved(&m, kind, &file))
    }

    pub async fn resolve_dep(&self, dep: &DepRef, mc: &str, loader: LoaderKind, warnings: &mut Vec<String>) -> Result<ResolvedVersion> {
        let pid = dep
            .project_id
            .as_deref()
            .ok_or_else(|| Error::Resolve("CurseForge dependency without mod id".into()))?;
        self.resolve(pid, "latest", None, None, mc, loader, warnings).await
    }

    fn to_resolved(&self, m: &CfMod, kind: ModKind, f: &CfFile) -> ResolvedVersion {
        let mut required = Vec::new();
        let mut optional = Vec::new();
        let mut incompatible = Vec::new();
        for d in &f.dependencies {
            let r = DepRef { project_id: Some(d.mod_id.to_string()), version_id: None };
            match d.relation_type {
                3 => required.push(r),
                2 => optional.push(r),
                5 => incompatible.push(r),
                _ => {}
            }
        }
        let page = m
            .links
            .as_ref()
            .and_then(|l| l.website_url.clone())
            // The page that starts the download of this file.
            .map(|u| format!("{}/download/{}", u.trim_end_matches('/'), f.id));
        ResolvedVersion {
            source: Source::Curseforge,
            project_id: m.id.to_string(),
            slug: Some(m.slug.clone()),
            name: m.name.clone(),
            kind,
            version_id: f.id.to_string(),
            version_number: f.display_name.clone(),
            version_type: release_type_str(f.release_type).to_string(),
            filename: f.file_name.clone(),
            url: f.download_url.clone(),
            page_url: page,
            sha1: f.sha1(),
            sha512: None,
            size: f.file_length,
            required,
            optional,
            incompatible,
        }
    }
}
