//! CurseForge modpack `.zip` (manifest.json) import / export, plus format detection.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, IoContext, Result};
use crate::export::ExportReport;
use crate::import::{self, Archive, Draft};
use crate::meta::loader::LoaderKind;
use crate::pack::schema::{JvmSettings, LoaderSpec, ModSpec, PackFile, PackMeta, Source};
use crate::source::curseforge::{self, CurseForge};
use crate::util;
use crate::Launcher;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfManifest {
    minecraft: CfMinecraft,
    #[serde(default = "manifest_type")]
    manifest_type: String,
    #[serde(default = "one")]
    manifest_version: u32,
    #[serde(default, deserialize_with = "util::null_default")]
    name: String,
    #[serde(default, deserialize_with = "util::null_default")]
    version: String,
    #[serde(default, deserialize_with = "util::null_default")]
    author: String,
    #[serde(default, deserialize_with = "util::null_default")]
    files: Vec<CfFileRef>,
    #[serde(default, deserialize_with = "util::null_default")]
    overrides: String,
}

fn manifest_type() -> String {
    "minecraftModpack".into()
}
fn one() -> u32 {
    1
}
fn overrides_dir() -> String {
    "overrides".into()
}
fn yes() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfMinecraft {
    version: String,
    #[serde(default, deserialize_with = "util::null_default")]
    mod_loaders: Vec<CfLoader>,
    /// MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recommended_ram: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CfLoader {
    id: String,
    #[serde(default)]
    primary: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct CfFileRef {
    #[serde(rename = "projectID")]
    project_id: u64,
    #[serde(rename = "fileID")]
    file_id: u64,
    #[serde(default = "yes")]
    required: bool,
}

/// Modpack archive formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackFormat {
    Mrpack,
    Curseforge,
}

impl PackFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "mrpack" | "modrinth" => Some(Self::Mrpack),
            "curseforge" | "cf" | "zip" => Some(Self::Curseforge),
            _ => None,
        }
    }

    pub(crate) fn of(a: &Archive) -> Option<Self> {
        if a.has("modrinth.index.json") {
            Some(Self::Mrpack)
        } else if a.has("manifest.json") {
            Some(Self::Curseforge)
        } else {
            None
        }
    }

    pub(crate) fn unknown(file: &Path) -> Error {
        Error::Invalid(format!(
            "{} is neither a Modrinth .mrpack (modrinth.index.json) nor a CurseForge modpack zip (manifest.json)",
            file.display()
        ))
    }
}

/// A CurseForge modpack: its files become exact CurseForge versions (fetching them needs an API key).
pub(crate) fn read(archive: &mut Archive) -> Result<Draft> {
    let m: CfManifest = archive.json("manifest.json")?;
    let mut warnings = Vec::new();
    let loaders = &m.minecraft.mod_loaders;
    let id = loaders.iter().find(|l| l.primary).or(loaders.first()).map(|l| l.id.as_str()).unwrap_or_default();
    let (kind, version) = parse_cf_loader(id, &m.minecraft.version)
        .ok_or_else(|| Error::Invalid(format!("this pack needs the mod loader '{id}', which mcpack does not have (only Forge, NeoForge, Fabric and Quilt)")))?;
    let (wanted, optional): (Vec<&CfFileRef>, Vec<&CfFileRef>) = m.files.iter().partition(|f| f.required);
    if !optional.is_empty() {
        let list = optional.iter().map(|f| format!("{} (file {})", f.project_id, f.file_id)).collect::<Vec<_>>().join(", ");
        warnings.push(format!("{} optional files are left out. To add one: pack_add source=curseforge id=<project> version=<file>. Projects: {list}", optional.len()));
    }
    let mods = wanted
        .into_iter()
        .map(|f| ModSpec {
            source: Source::Curseforge,
            id: Some(f.project_id.to_string()),
            version: Some(f.file_id.to_string()),
            deps: Some(false),
            ..Default::default()
        })
        .collect();
    let pack = PackMeta {
        name: import::pack_name(m.name),
        version: Some(m.version).filter(|v| !v.is_empty()),
        description: (!m.author.is_empty()).then(|| format!("by {}", m.author)),
        minecraft: m.minecraft.version,
        loader: LoaderSpec { kind, version },
    };
    // Given in MB by some packs.
    let memory = m.minecraft.recommended_ram.filter(|mb| (512..=65_536).contains(mb)).map(|mb| format!("{mb}M"));
    let file = PackFile { pack, mods, jvm: JvmSettings { memory, ..Default::default() }, ..Default::default() };
    let folder = m.overrides.trim_matches('/');
    let overrides = vec![if folder.is_empty() { overrides_dir() } else { folder.to_string() }];
    Ok(Draft { file, origin: "Imported from a CurseForge modpack by mcpack.", overrides, warnings })
}

impl Launcher {
    /// Export a CurseForge modpack zip. Files from elsewhere cannot be listed in one, but most are on
    /// CurseForge as well (looking them up needs an API key); the others are reported.
    pub async fn export_cfzip(&self, dir: &Path, profile: &str, out: Option<&Path>) -> Result<ExportReport> {
        let mut b = self.bundle(dir, profile).await?;
        let mut files = Vec::new();
        // Fingerprint → entry.
        let mut elsewhere = BTreeMap::new();
        for (_, e) in b.downloads() {
            match (e.source, e.project_id.parse(), e.version_id.parse()) {
                (Source::Curseforge, Ok(project_id), Ok(file_id)) => files.push(CfFileRef { project_id, file_id, required: true }),
                _ => match e.sha1.as_ref().and_then(|sha| self.ctx.paths.find_stored(sha, &e.filename)) {
                    Some(p) => drop(elsewhere.insert(curseforge::fingerprint(&std::fs::read(&p).ctx(&p)?), e)),
                    None => b.warnings.push(format!("{} ({}) is not included: the file is missing", e.name, e.filename)),
                },
            }
        }
        if !elsewhere.is_empty() {
            let prints: Vec<u32> = elsewhere.keys().copied().collect();
            let found = match CurseForge::new(self.ctx.http.clone(), &self.ctx.cfg()) {
                Ok(cf) => cf.files_by_fingerprint(&prints).await,
                Err(e) => Err(e),
            };
            let found = found.unwrap_or_else(|e| {
                b.warnings.push(format!("could not look up the other files on CurseForge: {e}"));
                Default::default()
            });
            for (print, e) in elsewhere {
                match found.get(&print).filter(|f| f.sha1() == e.sha1) {
                    Some(f) => files.push(CfFileRef { project_id: f.mod_id, file_id: f.id, required: true }),
                    None => b.warnings.push(format!("{} ({}) is not included: it is not on CurseForge, and a CurseForge pack can link to nothing else", e.name, e.filename)),
                }
            }
        }
        let version = b.loader_version();
        let loader = match b.lock.loader {
            LoaderKind::Vanilla => None,
            LoaderKind::NeoForge if b.eff.minecraft == "1.20.1" => Some(format!("neoforge-1.20.1-{version}")),
            kind => Some(format!("{}-{version}", kind.as_str())),
        };
        let meta = &b.pack.file.pack;
        let manifest = CfManifest {
            minecraft: CfMinecraft {
                version: b.eff.minecraft.clone(),
                mod_loaders: loader.into_iter().map(|id| CfLoader { id, primary: true }).collect(),
                recommended_ram: b.eff.jvm.memory.as_deref().and_then(crate::launch::memory::parse_mb),
            },
            manifest_type: manifest_type(),
            manifest_version: 1,
            name: meta.name.clone(),
            version: meta.version.clone().unwrap_or_else(|| "1.0.0".into()),
            author: String::new(),
            files,
            overrides: overrides_dir(),
        };
        let text = serde_json::to_string_pretty(&manifest)?;
        b.write(out, "-curseforge.zip", ("manifest.json", text), manifest.files.len()).await
    }
}

/// A CurseForge `modLoaders[].id` ("fabric-0.16.14", "forge-47.3.0", "neoforge-21.1.77",
/// "neoforge-1.20.1-47.1.106") → loader and version. `None` for unknown loaders.
pub fn parse_cf_loader(loader_id: &str, mc: &str) -> Option<(LoaderKind, String)> {
    if loader_id.is_empty() {
        return Some((LoaderKind::Vanilla, "latest".to_string()));
    }
    let (name, v) = loader_id.split_once('-')?;
    let v = v.strip_prefix(&format!("{mc}-")).unwrap_or(v).to_string();
    let kind = match name {
        "fabric" => LoaderKind::Fabric,
        "quilt" => LoaderKind::Quilt,
        "forge" => LoaderKind::Forge,
        "neoforge" => LoaderKind::NeoForge,
        _ => return None,
    };
    Some((kind, v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaders() {
        assert_eq!(parse_cf_loader("forge-47.3.0", "1.20.1"), Some((LoaderKind::Forge, "47.3.0".into())));
        assert_eq!(parse_cf_loader("neoforge-1.20.1-47.1.106", "1.20.1"), Some((LoaderKind::NeoForge, "47.1.106".into())));
        assert_eq!(parse_cf_loader("neoforge-21.1.77", "1.21.1"), Some((LoaderKind::NeoForge, "21.1.77".into())));
        assert_eq!(parse_cf_loader("fabric-0.16.14", "1.21.1"), Some((LoaderKind::Fabric, "0.16.14".into())));
        assert_eq!(parse_cf_loader("", "1.21.1"), Some((LoaderKind::Vanilla, "latest".into())));
        assert_eq!(parse_cf_loader("liteloader-1.0", "1.12.2"), None);
    }

    #[test]
    fn manifest_roundtrip() {
        let m: CfManifest = serde_json::from_str(
            r#"{"minecraft":{"version":"1.20.1","modLoaders":[{"id":"fabric-0.16.14","primary":true}]},
                "manifestType":"minecraftModpack","manifestVersion":1,"name":"X","version":"1","author":"a",
                "files":[{"projectID":238222,"fileID":4712866,"required":true}],"overrides":"overrides"}"#,
        )
        .unwrap();
        assert_eq!(m.files[0].project_id, 238222);
        let s = serde_json::to_string(&m).unwrap();
        assert!(s.contains("\"projectID\":238222") && s.contains("\"modLoaders\""));
    }
}
