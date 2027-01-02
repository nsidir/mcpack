//! Modrinth `.mrpack` import / export.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, IoContext, Result};
use crate::export::ExportReport;
use crate::import::{self, Archive, Draft};
use crate::meta::loader::LoaderKind;
use crate::pack::schema::{LoaderSpec, ModKind, ModSpec, PackFile, PackMeta, Source};
use crate::source::modrinth::Modrinth;
use crate::util;
use crate::Launcher;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    format_version: u32,
    game: String,
    #[serde(default, deserialize_with = "util::null_default")]
    version_id: String,
    #[serde(default, deserialize_with = "util::null_default")]
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(default, deserialize_with = "util::null_default")]
    files: Vec<IndexFile>,
    dependencies: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexFile {
    path: String,
    #[serde(default, deserialize_with = "util::null_default")]
    hashes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    env: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "util::null_default")]
    downloads: Vec<String>,
    #[serde(default)]
    file_size: u64,
}

impl Launcher {
    /// Export a profile as a Modrinth `.mrpack`. Files from CurseForge cannot be listed in one, but most
    /// are on Modrinth as well; the others are reported.
    pub async fn export_mrpack(&self, dir: &Path, profile: &str, out: Option<&Path>) -> Result<ExportReport> {
        let mut b = self.bundle(dir, profile).await?;
        let downloads = b.downloads();
        let from_cf: Vec<String> = downloads.iter().filter(|(_, e)| e.source == Source::Curseforge).filter_map(|(_, e)| e.sha1.clone()).collect();
        let on_modrinth = if from_cf.is_empty() {
            Default::default()
        } else {
            Modrinth::new(self.ctx.http.clone(), &self.ctx.cfg()).files_by_sha1(&from_cf).await.unwrap_or_else(|e| {
                b.warnings.push(format!("could not look up the CurseForge files on Modrinth: {e}"));
                Default::default()
            })
        };
        let mut files = Vec::new();
        for (path, e) in downloads {
            let twin = e.sha1.as_ref().filter(|_| e.source == Source::Curseforge).and_then(|h| on_modrinth.get(&h.to_ascii_lowercase()));
            let url = if e.source == Source::Curseforge { twin.map(|f| f.url.clone()) } else { e.url.clone() };
            let stored = e.sha1.as_ref().and_then(|sha| self.ctx.paths.find_stored(sha, &e.filename));
            let (Some(url), Some(sha1), Some(stored)) = (url, e.sha1, stored) else {
                let why = if e.source == Source::Curseforge { "is only on CurseForge, which a .mrpack cannot link to" } else { "has no download address" };
                b.warnings.push(format!("{} ({}) is not included: it {why}", e.name, e.filename));
                continue;
            };
            let sha512 = match e.sha512.or_else(|| twin.and_then(|f| f.hashes.sha512.clone())) {
                Some(s) => s,
                None => util::sha512_file(&stored)?,
            };
            files.push(IndexFile {
                path,
                hashes: BTreeMap::from([("sha1".into(), sha1), ("sha512".into(), sha512)]),
                env: None,
                downloads: vec![url],
                file_size: std::fs::metadata(&stored).ctx(&stored)?.len(),
            });
        }
        let mut dependencies = BTreeMap::from([("minecraft".to_string(), b.eff.minecraft.clone())]);
        if let Some((name, _)) = MRPACK_LOADERS.iter().find(|(_, kind)| *kind == b.lock.loader) {
            dependencies.insert(name.to_string(), b.loader_version());
        }
        let meta = &b.pack.file.pack;
        let index = Index {
            format_version: 1,
            game: "minecraft".into(),
            version_id: meta.version.clone().unwrap_or_else(|| "1.0.0".into()),
            name: meta.name.clone(),
            summary: meta.description.clone(),
            files,
            dependencies,
        };
        let text = serde_json::to_string_pretty(&index)?;
        b.write(out, ".mrpack", ("modrinth.index.json", text), index.files.len()).await
    }
}

/// A `.mrpack`: files on Modrinth become exact Modrinth versions, all others plain links.
pub(crate) fn read(archive: &mut Archive) -> Result<Draft> {
    let index: Index = archive.json("modrinth.index.json")?;
    if index.format_version != 1 || index.game != "minecraft" {
        return Err(Error::Invalid(format!("unknown .mrpack format {} for the game '{}'", index.format_version, index.game)));
    }
    let minecraft = index.dependencies.get("minecraft").cloned().ok_or_else(|| Error::Invalid("mrpack has no minecraft dependency".into()))?;
    let (kind, version) = mrpack_loader(&index.dependencies);
    if let Some(other) = index.dependencies.keys().find(|k| *k != "minecraft" && !MRPACK_LOADERS.iter().any(|(l, _)| l == k)) {
        return Err(Error::Invalid(format!("this pack needs '{other}', which mcpack does not have (only Forge, NeoForge, Fabric and Quilt)")));
    }
    let cdn = regex::Regex::new(r"cdn\.modrinth\.com/data/([A-Za-z0-9]+)/versions/([A-Za-z0-9]+)/").expect("regex");
    let mut warnings = Vec::new();
    let mut mods = Vec::new();
    for f in &index.files {
        if f.env.as_ref().and_then(|e| e.get("client")).map(String::as_str) == Some("unsupported") {
            continue;
        }
        let path = util::archive_path(&f.path).ok_or_else(|| Error::Invalid(format!("'{}' leads out of the game folder", f.path)))?;
        let (folder, filename) = path.rsplit_once('/').unwrap_or(("", &path));
        let kind = path.split('/').rev().skip(1).find_map(ModKind::parse).unwrap_or_default();
        let Some(url) = f.downloads.iter().find(|u| !u.is_empty()) else {
            warnings.push(format!("{} has no download URL; skipped", f.path));
            continue;
        };
        let file = cdn.captures(url);
        mods.push(ModSpec {
            source: if file.is_some() { Source::Modrinth } else { Source::Url },
            id: file.as_ref().map(|c| c[1].to_string()),
            version: file.as_ref().map(|c| c[2].to_string()),
            kind: Some(kind),
            url: Some(url.clone()),
            sha1: f.hashes.get("sha1").map(|h| h.to_ascii_lowercase()),
            filename: Some(filename.to_string()),
            dir: Some(folder.to_string()).filter(|d| d != kind.dir()),
            // The pack lists all it needs. Adding what its author left out on purpose can break it.
            deps: Some(false),
            ..Default::default()
        });
    }
    let pack = PackMeta {
        name: import::pack_name(index.name),
        version: Some(index.version_id).filter(|v| !v.is_empty()),
        description: index.summary,
        minecraft,
        loader: LoaderSpec { kind, version },
    };
    Ok(Draft {
        file: PackFile { pack, mods, ..Default::default() },
        origin: "Imported from .mrpack by mcpack.",
        overrides: vec!["overrides".into(), "client-overrides".into()],
        warnings,
    })
}

const MRPACK_LOADERS: [(&str, LoaderKind); 4] = [
    ("fabric-loader", LoaderKind::Fabric),
    ("quilt-loader", LoaderKind::Quilt),
    ("neoforge", LoaderKind::NeoForge),
    ("forge", LoaderKind::Forge),
];

/// The loader of a `.mrpack` from its `dependencies` (`fabric-loader`, `quilt-loader`, `forge`, `neoforge`).
pub fn mrpack_loader(deps: &BTreeMap<String, String>) -> (LoaderKind, String) {
    for (key, kind) in MRPACK_LOADERS {
        if let Some(v) = deps.get(key) {
            return (kind, v.clone());
        }
    }
    (LoaderKind::Vanilla, "latest".into())
}

#[cfg(test)]
mod loader_tests {
    use super::*;

    #[test]
    fn mrpack_loaders() {
        let deps = |k: &str, v: &str| BTreeMap::from([("minecraft".to_string(), "1.20.1".to_string()), (k.to_string(), v.to_string())]);
        assert_eq!(mrpack_loader(&deps("forge", "47.3.0")), (LoaderKind::Forge, "47.3.0".into()));
        assert_eq!(mrpack_loader(&deps("neoforge", "21.1.77")), (LoaderKind::NeoForge, "21.1.77".into()));
        assert_eq!(mrpack_loader(&deps("quilt-loader", "0.26.0")), (LoaderKind::Quilt, "0.26.0".into()));
        assert_eq!(mrpack_loader(&BTreeMap::new()).0, LoaderKind::Vanilla);
    }
}
