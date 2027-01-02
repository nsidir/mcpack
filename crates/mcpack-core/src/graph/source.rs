//! Where a modpack is read from: an instance folder (any launcher's) or a zip of one.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::error::{Error, IoContext, Result};
use crate::meta::loader::LoaderKind;

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    /// Path inside the instance, with `/`.
    pub rel: String,
    pub size: u64,
}

/// Folders of an instance that say something about its mods. Everything else (worlds, assets,
/// logs, screenshots) is left alone.
const FOLDERS: &[&str] =
    &["mods", "config", "defaultconfigs", "kubejs", "scripts", "groovy", "datapacks", "openloader", "global_packs", "patchouli_books", "resources", "structures"];
const PROJECT_FILES: &[&str] =
    &["mmc-pack.json", "instance.json", "minecraftinstance.json", "manifest.json", "modrinth.index.json", "instance.cfg", "pack.toml"];

pub struct Source {
    pub path: PathBuf,
    pub kind: &'static str,
    pub name: String,
    /// Folder (or prefix inside the zip) that holds `mods/`.
    root: PathBuf,
    prefix: String,
    zip: bool,
    pub files: Vec<FileEntry>,
    pub minecraft: Option<String>,
    pub loader: Option<LoaderKind>,
    pub loader_version: Option<String>,
    /// Mods an export only lists for download (mrpack / CurseForge manifests).
    pub listed_only: usize,
}

type Zip = zip::ZipArchive<BufReader<File>>;

fn open_zip(p: &Path) -> Result<Zip> {
    zip::ZipArchive::new(BufReader::new(File::open(p).ctx(p)?)).map_err(|e| Error::Invalid(format!("{} is not a readable zip: {e}", p.display())))
}

/// One worker's handle for reading files (a zip needs its own reader per thread).
pub struct SourceReader<'a> {
    src: &'a Source,
    zip: Option<Zip>,
}

impl SourceReader<'_> {
    pub fn read(&mut self, rel: &str) -> Result<Vec<u8>> {
        match &mut self.zip {
            None => {
                let p = self.src.root.join(rel);
                std::fs::read(&p).ctx(&p)
            }
            Some(z) => {
                let name = format!("{}{rel}", self.src.prefix);
                let mut f = z.by_name(&name).map_err(|e| Error::NotFound(format!("{name}: {e}")))?;
                let mut v = Vec::new();
                f.read_to_end(&mut v).ctx(&self.src.path)?;
                Ok(v)
            }
        }
    }
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<FileEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        // Follow links to files (launchers link mods from a cache) but not to folders (loops).
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if depth < 12 {
                walk(root, &p, depth + 1, out);
            }
            continue;
        }
        let Ok(md) = std::fs::metadata(&p) else { continue };
        if md.is_file() {
            if let Ok(r) = p.strip_prefix(root) {
                out.push(FileEntry { rel: r.to_string_lossy().replace('\\', "/"), size: md.len() });
            }
        }
    }
}

fn wanted(rel: &str) -> bool {
    match rel.split_once('/') {
        None => PROJECT_FILES.contains(&rel),
        Some((top, rest)) => {
            FOLDERS.contains(&top) || (top == "saves" && rest.split('/').nth(1) == Some("datapacks"))
        }
    }
}

fn is_mod_jar(rel: &str) -> bool {
    rel.ends_with(".jar") || rel.ends_with(".litemod")
}

impl Source {
    /// An instance folder whose game versions are already known (a pack of this launcher).
    pub fn instance(dir: &Path, name: &str, minecraft: &str, loader: LoaderKind, loader_version: &str) -> Source {
        let mut s = Self::folder_at(dir, dir);
        s.kind = "pack";
        s.name = name.to_string();
        s.minecraft = Some(minecraft.to_string());
        s.loader = Some(loader);
        s.loader_version = Some(loader_version.to_string()).filter(|v| !v.is_empty());
        s
    }

    /// Any folder or archive the user points at.
    pub fn open(path: &Path) -> Result<Source> {
        let md = std::fs::metadata(path).ctx(path)?;
        let mut s = if md.is_dir() { Self::open_folder(path)? } else { Self::open_archive(path)? };
        s.detect()?;
        Ok(s)
    }

    fn folder_at(path: &Path, root: &Path) -> Source {
        let mut files = Vec::new();
        for f in FOLDERS {
            walk(root, &root.join(f), 0, &mut files);
        }
        for w in std::fs::read_dir(root.join("saves")).into_iter().flatten().flatten() {
            walk(root, &w.path().join("datapacks"), 0, &mut files);
        }
        for f in PROJECT_FILES {
            if let Ok(md) = std::fs::metadata(root.join(f)) {
                if md.is_file() {
                    files.push(FileEntry { rel: f.to_string(), size: md.len() });
                }
            }
        }
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        Source {
            path: path.to_path_buf(),
            kind: "folder",
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string()),
            root: root.to_path_buf(),
            prefix: String::new(),
            zip: false,
            files,
            minecraft: None,
            loader: None,
            loader_version: None,
            listed_only: 0,
        }
    }

    fn open_folder(path: &Path) -> Result<Source> {
        // The folder itself, the game folder inside it, or a `mods` folder picked directly.
        for sub in ["", ".minecraft", "minecraft", "overrides"] {
            let root = if sub.is_empty() { path.to_path_buf() } else { path.join(sub) };
            if root.join("mods").is_dir() {
                return Ok(Self::folder_at(path, &root));
            }
        }
        if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("mods")) {
            if let Some(parent) = path.parent() {
                return Ok(Self::folder_at(parent, parent));
            }
        }
        Err(Error::NotFound(format!("no mods folder in {} (pick the folder that contains `mods`)", path.display())))
    }

    fn open_archive(path: &Path) -> Result<Source> {
        let mut z = open_zip(path)?;
        let names: Vec<(String, u64)> = (0..z.len())
            .filter_map(|i| z.by_index_raw(i).ok().filter(|f| !f.is_dir()).map(|f| (f.name().replace('\\', "/"), f.size())))
            .collect();
        // The shallowest folder that holds `mods/*.jar`; else where a pack's files usually are.
        let prefix = names
            .iter()
            .filter(|(n, _)| is_mod_jar(n))
            .filter_map(|(n, _)| if n.starts_with("mods/") { Some(String::new()) } else { n.find("/mods/").map(|i| n[..=i].to_string()) })
            .min_by_key(|p| p.matches('/').count())
            .or_else(|| {
                ["", "overrides/", ".minecraft/", "minecraft/"]
                    .into_iter()
                    .find(|p| names.iter().any(|(n, _)| n.strip_prefix(p).is_some_and(|r| r.starts_with("config/") || r.starts_with("kubejs/"))))
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let mut files: Vec<FileEntry> = names
            .iter()
            .filter_map(|(n, size)| n.strip_prefix(&prefix).map(|r| (r, size)))
            .filter(|(r, _)| wanted(r))
            .map(|(r, size)| FileEntry { rel: r.to_string(), size: *size })
            .collect();
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(Source {
            path: path.to_path_buf(),
            kind: "archive",
            name: path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            root: PathBuf::new(),
            prefix,
            zip: true,
            files,
            minecraft: None,
            loader: None,
            loader_version: None,
            listed_only: 0,
        })
    }

    pub fn reader(&self) -> Result<SourceReader<'_>> {
        Ok(SourceReader { src: self, zip: if self.zip { Some(open_zip(&self.path)?) } else { None } })
    }

    /// Files the game loads as mods: `mods/`, and for old Forge zip files and `mods/<version>/` as well.
    /// Disabled files are not included.
    pub fn mod_jars(&self) -> Vec<&FileEntry> {
        let mc = self.minecraft.as_deref();
        // Without knowing the versions, rather one too many than one too few.
        let old = self.loader.zip(mc).is_none_or(|(l, mc)| crate::check::is_old_forge(l, mc));
        let loads = |rel: &str| match rel.split_once('/') {
            None => is_mod_jar(rel) || (old && mc.is_some() && rel.ends_with(".zip")),
            Some((dir, file)) => old && mc.is_none_or(|mc| mc == dir) && !file.contains('/') && is_mod_jar(file),
        };
        self.files.iter().filter(|f| f.rel.strip_prefix("mods/").is_some_and(loads)).collect()
    }

    /// Changes whenever a listed file is added, removed or resized.
    pub fn fingerprint(&self) -> String {
        let mut v: Vec<(String, u64, u64)> = Vec::with_capacity(self.files.len());
        for f in &self.files {
            let t = if self.zip {
                0
            } else {
                std::fs::metadata(self.root.join(&f.rel))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as u64)
            };
            v.push((f.rel.clone(), f.size, t));
        }
        crate::util::fingerprint(&(self.path.display().to_string(), &self.minecraft, v))
    }

    /// Find the game and loader versions in the launcher files next to `mods`.
    fn detect(&mut self) -> Result<()> {
        let read = |s: &Source, name: &str| -> Option<Value> {
            let bytes = if s.zip {
                // Launcher files sit beside the game folder or one level above it.
                let mut z = open_zip(&s.path).ok()?;
                let mut up = s.prefix.clone();
                loop {
                    let n = format!("{up}{name}");
                    if let Ok(mut f) = z.by_name(&n) {
                        let mut v = Vec::new();
                        f.read_to_end(&mut v).ok()?;
                        break v;
                    }
                    if up.is_empty() {
                        return None;
                    }
                    let t = up.trim_end_matches('/');
                    up = t.rfind('/').map(|i| t[..=i].to_string()).unwrap_or_default();
                }
            } else {
                std::fs::read(s.root.join(name)).or_else(|_| std::fs::read(s.path.join(name))).ok()?
            };
            serde_json::from_slice(&bytes).ok()
        };
        let text = |v: &Value, p: &str| v.pointer(p).and_then(|x| x.as_str()).map(str::to_string);
        // "forge-14.23.5.2860", "neoforge-21.1.1", "fabric-0.16.0-1.21.1"
        let loader_id = |s: &mut Source, id: &str| {
            if let Some((k, v)) = id.split_once('-') {
                if let Ok(k) = LoaderKind::parse(k) {
                    s.loader = Some(k);
                    s.loader_version = v.split('-').next().map(str::to_string);
                }
            }
        };
        if let Some(v) = read(self, "mmc-pack.json") {
            for c in v["components"].as_array().into_iter().flatten() {
                let ver = c["version"].as_str().map(str::to_string);
                let kind = match c["uid"].as_str().unwrap_or("") {
                    "net.minecraft" => {
                        self.minecraft = ver;
                        continue;
                    }
                    "net.minecraftforge" => LoaderKind::Forge,
                    "net.neoforged" => LoaderKind::NeoForge,
                    "net.fabricmc.fabric-loader" => LoaderKind::Fabric,
                    "org.quiltmc.quilt-loader" => LoaderKind::Quilt,
                    _ => continue,
                };
                self.loader = Some(kind);
                self.loader_version = ver;
            }
        } else if let Some(v) = read(self, "minecraftinstance.json") {
            self.minecraft = text(&v, "/baseModLoader/minecraftVersion").or_else(|| text(&v, "/gameVersion"));
            if let Some(n) = text(&v, "/baseModLoader/name") {
                loader_id(self, &n);
            }
        } else if let Some(v) = read(self, "instance.json") {
            // ATLauncher
            self.minecraft = text(&v, "/id").or_else(|| text(&v, "/launcher/minecraft"));
            if let Some(k) = text(&v, "/launcher/loaderVersion/type").and_then(|t| LoaderKind::parse(&t).ok()) {
                self.loader = Some(k);
                self.loader_version = text(&v, "/launcher/loaderVersion/version");
            }
            if let Some(n) = text(&v, "/launcher/name") {
                self.name = n;
            }
        }
        if let Some(v) = read(self, "modrinth.index.json") {
            self.minecraft = self.minecraft.take().or_else(|| text(&v, "/dependencies/minecraft"));
            for (k, kind) in [
                ("forge", LoaderKind::Forge),
                ("neoforge", LoaderKind::NeoForge),
                ("fabric-loader", LoaderKind::Fabric),
                ("quilt-loader", LoaderKind::Quilt),
            ] {
                if let Some(ver) = v["dependencies"][k].as_str() {
                    self.loader = Some(kind);
                    self.loader_version = Some(ver.to_string());
                }
            }
            self.listed_only += v["files"].as_array().map_or(0, |f| f.iter().filter(|f| f["path"].as_str().is_some_and(is_mod_jar)).count());
            if let Some(n) = text(&v, "/name") {
                self.name = n;
            }
        } else if let Some(v) = read(self, "manifest.json").filter(|v| v["manifestType"] == "minecraftModpack") {
            self.minecraft = self.minecraft.take().or_else(|| text(&v, "/minecraft/version"));
            if let Some(id) = text(&v, "/minecraft/modLoaders/0/id") {
                loader_id(self, &id);
            }
            self.listed_only += v["files"].as_array().map_or(0, Vec::len);
            if let Some(n) = text(&v, "/name") {
                self.name = n;
            }
        }
        Ok(())
    }
}
