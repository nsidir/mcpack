use std::collections::{BTreeMap, HashMap, HashSet};


use regex::Regex;
use serde::{Deserialize, Serialize};

use super::Platform;
use crate::error::Result;
use crate::util;

pub const VERSION_MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
pub const RESOURCES_URL: &str = "https://resources.download.minecraft.net";
pub const LIBRARIES_URL: &str = "https://libraries.minecraft.net/";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionManifest {
    pub latest: Latest,
    pub versions: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Latest {
    pub release: String,
    pub snapshot: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub release_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VersionJson {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherits_from: Option<String>,
    #[serde(default)]
    pub main_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Arguments>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minecraft_arguments: Option<String>,
    #[serde(default)]
    pub libraries: Vec<Library>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_index: Option<AssetIndexRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<VersionDownloads>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_version: Option<JavaVersionRef>,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Arguments {
    #[serde(default)]
    pub game: Vec<Arg>,
    #[serde(default)]
    pub jvm: Vec<Arg>,
    /// For players who did not choose Java arguments of their own (26.1 and newer).
    #[serde(default, rename = "default-user-jvm", skip_serializing_if = "Vec::is_empty")]
    pub default_user_jvm: Vec<Arg>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Arg {
    Plain(String),
    Ruled {
        #[serde(default)]
        rules: Vec<Rule>,
        value: ArgValue,
    },
}

impl Arg {
    pub fn values(&self) -> Vec<String> {
        match self {
            Arg::Plain(s) => vec![s.clone()],
            Arg::Ruled { value: ArgValue::One(s), .. } => vec![s.clone()],
            Arg::Ruled { value: ArgValue::Many(v), .. } => v.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgValue {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<OsRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<HashMap<String, bool>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsRule {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default, rename = "versionRange", skip_serializing_if = "Option::is_none")]
    pub version_range: Option<VersionRange>,
}

/// From `min` on, up to but without `max`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionRange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<String>,
}

impl VersionRange {
    /// An unknown version counts as a new one.
    fn contains(&self, version: Option<&str>) -> bool {
        let parts = |v: &str| -> Vec<u32> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
        let Some(v) = version.map(parts) else { return self.max.is_none() };
        self.min.as_deref().is_none_or(|m| v >= parts(m)) && self.max.as_deref().is_none_or(|m| v < parts(m))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Library {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<LibDownloads>,
    /// Maven repository base (Fabric/Quilt style libraries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<Rule>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub natives: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LibDownloads {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<Artifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifiers: Option<HashMap<String, Artifact>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetIndexRef {
    pub id: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionDownloads {
    pub client: Artifact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Artifact>,
    /// Mojang's ProGuard mappings for the client (1.14.4 – 1.21.11; later versions are not obfuscated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_mappings: Option<Artifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JavaVersionRef {
    pub component: String,
    pub major_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetIndex {
    pub objects: BTreeMap<String, AssetObject>,
    #[serde(default)]
    pub map_to_resources: bool,
    #[serde(default, rename = "virtual")]
    pub is_virtual: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetObject {
    pub hash: String,
    pub size: u64,
}

/// Feature flags evaluated in argument rules.
#[derive(Debug, Clone, Default)]
pub struct Features(pub HashSet<String>);

impl Features {
    pub fn with(mut self, f: &str, on: bool) -> Self {
        if on {
            self.0.insert(f.to_string());
        }
        self
    }
}

impl Rule {
    fn matches(&self, p: &Platform, features: &Features) -> bool {
        if let Some(os) = &self.os {
            if let Some(name) = &os.name {
                if name != p.os {
                    return false;
                }
            }
            if let Some(arch) = &os.arch {
                let ok = match arch.as_str() {
                    "x86" => p.arch == "x86",
                    "x86_64" | "x64" => p.arch == "x86_64",
                    "arm64" | "aarch64" => p.arch == "aarch64",
                    other => other == p.arch,
                };
                if !ok {
                    return false;
                }
            }
            if let Some(ver) = &os.version {
                // Only matters for ancient OS X / Windows 10 tricks; best-effort.
                if let (Ok(re), Some(v)) = (Regex::new(ver), crate::process::os_version()) {
                    if !re.is_match(&v) {
                        return false;
                    }
                }
            }
            if os.version_range.as_ref().is_some_and(|r| !r.contains(crate::process::os_version().as_deref())) {
                return false;
            }
        }
        if let Some(fs) = &self.features {
            for (k, v) in fs {
                if features.0.contains(k) != *v {
                    return false;
                }
            }
        }
        true
    }
}

/// Mojang rule semantics: start disallowed, last matching rule wins. No rules = allowed.
pub fn rules_allow(rules: Option<&[Rule]>, p: &Platform, features: &Features) -> bool {
    let rules = match rules {
        None | Some([]) => return true,
        Some(r) => r,
    };
    let mut allowed = false;
    for r in rules {
        if r.matches(p, features) {
            allowed = r.action == "allow";
        }
    }
    allowed
}

/// A resolved library file to download / put on the classpath.
#[derive(Debug, Clone)]
pub struct LibFile {
    pub name: String,
    pub path: String,
    pub url: String,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    /// Old-style natives jar that must be extracted.
    pub extract_natives: bool,
}

impl Library {
    /// Files this library contributes on the given platform (main artifact and/or natives).
    pub fn files(&self, p: &Platform) -> Result<Vec<LibFile>> {
        let mut out = Vec::new();
        if !rules_allow(self.rules.as_deref(), p, &Features::default()) {
            return Ok(out);
        }
        // Main artifact.
        let artifact = self.downloads.as_ref().and_then(|d| d.artifact.as_ref());
        match artifact {
            Some(a) => {
                let path = match &a.path {
                    Some(p) => p.clone(),
                    None => util::maven_path(&self.name)?,
                };
                // An empty URL means the file is produced locally (Forge installer output or
                // a jar bundled in the installer): classpath entry, nothing to download.
                out.push(LibFile {
                    name: self.name.clone(),
                    path,
                    url: a.url.clone(),
                    sha1: a.sha1.clone(),
                    size: a.size,
                    extract_natives: false,
                });
            }
            None if self.natives.is_none() => {
                let path = util::maven_path(&self.name)?;
                let base = self.url.clone().unwrap_or_else(|| LIBRARIES_URL.to_string());
                let base = if base.ends_with('/') { base } else { format!("{base}/") };
                out.push(LibFile {
                    name: self.name.clone(),
                    url: format!("{base}{path}"),
                    path,
                    sha1: self.sha1.clone(),
                    size: self.size,
                    extract_natives: false,
                });
            }
            None => {}
        }
        // Legacy natives classifier.
        if let Some(natives) = &self.natives {
            if let Some(classifier) = natives.get(p.os) {
                let classifier = classifier.replace("${arch}", if p.is_64bit() { "64" } else { "32" });
                let from_downloads = self
                    .downloads
                    .as_ref()
                    .and_then(|d| d.classifiers.as_ref())
                    .and_then(|c| c.get(&classifier));
                if from_downloads.is_none() && self.downloads.is_none() {
                    // Old-style profile: natives jar next to the artifact in a maven repo.
                    let path = util::maven_path(&format!("{}:{classifier}", self.name))?;
                    let base = self.url.clone().unwrap_or_else(|| LIBRARIES_URL.to_string());
                    let base = if base.ends_with('/') { base } else { format!("{base}/") };
                    out.push(LibFile {
                        name: format!("{}:{classifier}", self.name),
                        url: format!("{base}{path}"),
                        path,
                        sha1: None,
                        size: None,
                        extract_natives: true,
                    });
                }
                if let Some(a) = from_downloads {
                    let path = match &a.path {
                        Some(p) => p.clone(),
                        None => util::maven_path(&format!("{}:{classifier}", self.name))?,
                    };
                    out.push(LibFile {
                        name: format!("{}:{classifier}", self.name),
                        path,
                        url: a.url.clone(),
                        sha1: a.sha1.clone(),
                        size: a.size,
                        extract_natives: true,
                    });
                }
            }
        }
        Ok(out)
    }
}

/// Merge a child profile (e.g. Fabric) onto its parent vanilla version.
/// Child libraries win over parent libraries with the same `group:artifact[:classifier]`.
pub fn merge_versions(parent: &VersionJson, child: &VersionJson) -> VersionJson {
    // The child replaces parent libraries with the same group:artifact[:classifier]. The
    // parent's own entries are all kept: vanilla lists one artifact several times (plain and
    // natives entries, different versions per OS), and collapsing those loses natives.
    let child_keys: HashSet<String> = child.libraries.iter().map(|l| util::maven_key(&l.name)).collect();
    let mut libraries: Vec<Library> = Vec::new();
    for lib in &child.libraries {
        // Legacy Forge profiles repeat vanilla libraries without download info (natives
        // classifiers in particular); the vanilla entries of the same version are better.
        let same: Vec<&Library> = parent.libraries.iter().filter(|p| p.name == lib.name && p.downloads.is_some()).collect();
        if lib.downloads.is_none() && !same.is_empty() {
            libraries.extend(same.into_iter().cloned());
        } else {
            libraries.push(lib.clone());
        }
    }
    libraries.extend(parent.libraries.iter().filter(|l| !child_keys.contains(&util::maven_key(&l.name))).cloned());
    let arguments = match (&parent.arguments, &child.arguments) {
        (None, None) => None,
        (p, c) => {
            let mut a = p.clone().unwrap_or_default();
            if let Some(c) = c {
                a.game.extend(c.game.iter().cloned());
                a.jvm.extend(c.jvm.iter().cloned());
                if !c.default_user_jvm.is_empty() {
                    a.default_user_jvm = c.default_user_jvm.clone();
                }
            }
            Some(a)
        }
    };
    VersionJson {
        id: child.id.clone(),
        inherits_from: None,
        main_class: child.main_class.clone().or_else(|| parent.main_class.clone()),
        arguments,
        minecraft_arguments: child.minecraft_arguments.clone().or_else(|| parent.minecraft_arguments.clone()),
        libraries,
        asset_index: child.asset_index.clone().or_else(|| parent.asset_index.clone()),
        assets: child.assets.clone().or_else(|| parent.assets.clone()),
        downloads: child.downloads.clone().or_else(|| parent.downloads.clone()),
        java_version: child.java_version.clone().or_else(|| parent.java_version.clone()),
        kind: parent.kind.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        let p = Platform { os: "windows", arch: "x86_64" };
        let f = Features::default();
        let only_osx = vec![Rule {
            action: "allow".into(),
            os: Some(OsRule { name: Some("osx".into()), arch: None, version: None, version_range: None }),
            features: None,
        }];
        assert!(!rules_allow(Some(&only_osx), &p, &f));
        let all_but_osx = vec![
            Rule { action: "allow".into(), os: None, features: None },
            Rule {
                action: "disallow".into(),
                os: Some(OsRule { name: Some("osx".into()), arch: None, version: None, version_range: None }),
                features: None,
            },
        ];
        assert!(rules_allow(Some(&all_but_osx), &p, &f));
        let feat = vec![Rule {
            action: "allow".into(),
            os: None,
            features: Some(HashMap::from([("has_custom_resolution".to_string(), true)])),
        }];
        assert!(!rules_allow(Some(&feat), &p, &f));
        assert!(rules_allow(Some(&feat), &p, &Features::default().with("has_custom_resolution", true)));
    }

    fn lib(name: &str, natives: bool, with_downloads: bool) -> Library {
        Library {
            name: name.into(),
            natives: natives.then(|| HashMap::from([("windows".to_string(), "natives-windows".to_string())])),
            downloads: with_downloads.then(LibDownloads::default),
            rules: Some(vec![Rule { action: "allow".into(), os: None, features: None }]),
            ..Default::default()
        }
    }

    #[test]
    fn merge_keeps_parent_natives_and_child_overrides() {
        let parent = VersionJson {
            id: "1.16.5".into(),
            libraries: vec![
                lib("org.lwjgl:lwjgl:3.2.1", false, true),
                lib("org.lwjgl:lwjgl:3.2.2", false, true),
                lib("org.lwjgl:lwjgl:3.2.1", true, true),
                lib("org.lwjgl:lwjgl:3.2.2", true, true),
                lib("org.ow2.asm:asm:9.0", false, true),
            ],
            ..Default::default()
        };
        let child = VersionJson { id: "x".into(), libraries: vec![lib("org.ow2.asm:asm:9.6", false, false)], ..Default::default() };
        let m = merge_versions(&parent, &child);
        assert_eq!(m.libraries.len(), 5);
        assert_eq!(m.libraries.iter().filter(|l| l.name.starts_with("org.ow2.asm")).map(|l| l.name.as_str()).collect::<Vec<_>>(), ["org.ow2.asm:asm:9.6"]);
        assert_eq!(m.libraries.iter().filter(|l| l.natives.is_some()).count(), 2);
        // Legacy Forge: a child entry without downloads takes the vanilla entries of that version.
        let legacy_child = VersionJson { id: "f".into(), libraries: vec![lib("org.lwjgl:lwjgl:3.2.2", true, false)], ..Default::default() };
        let m = merge_versions(&parent, &legacy_child);
        assert_eq!(m.libraries.iter().filter(|l| l.name == "org.lwjgl:lwjgl:3.2.2").count(), 2);
        assert!(m.libraries.iter().all(|l| l.downloads.is_some()));
    }
}
