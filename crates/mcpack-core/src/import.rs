//! Importing a modpack archive: reading it, unpacking it, and saying what is left to do.
//! What the formats look like is in [`crate::cfpack`] and [`crate::mrpack`].

use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cfpack::PackFormat;
use crate::error::{Error, IoContext, Result};
use crate::meta::loader::LoaderKind;
use crate::pack::schema::PackFile;
use crate::pack::{Pack, PACK_FILE};
use crate::resolve::ManualDownload;
use crate::util::{self, TextFile};
use crate::{instance, Launcher};

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub pack_dir: String,
    pub name: String,
    pub minecraft: String,
    pub loader: LoaderKind,
    pub mods: usize,
    pub overrides: usize,
    /// Everything is there: the pack can be launched.
    pub ready: bool,
    /// What to do before that, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub todo: Vec<String>,
    /// Files whose authors only allow downloads from the web page, and that were not found yet.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub manual_downloads: Vec<ManualDownload>,
    pub warnings: Vec<String>,
}

/// A modpack as its archive describes it.
pub(crate) struct Draft {
    pub file: PackFile,
    /// First line of pack.toml.
    pub origin: &'static str,
    /// Folders in the archive with files for the game folder. Later ones win.
    pub overrides: Vec<String>,
    pub warnings: Vec<String>,
}

/// The name of a modpack; some have none.
pub(crate) fn pack_name(given: String) -> String {
    if given.trim().is_empty() { "Imported pack".into() } else { given }
}

/// An opened `.zip` / `.mrpack`.
pub(crate) struct Archive {
    zip: zip::ZipArchive<BufReader<std::fs::File>>,
    path: PathBuf,
    /// Entry names with `/`, by index.
    names: Vec<String>,
    /// Folder that holds everything ("" or `name/`): people also zip the folder of a pack.
    root: String,
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        let f = std::fs::File::open(path).ctx(path)?;
        let mut zip = zip::ZipArchive::new(BufReader::new(f))
            .map_err(|e| Error::Invalid(format!("{} is no zip archive, or its download is not complete ({e})", path.display())))?;
        let mut names = Vec::with_capacity(zip.len());
        for i in 0..zip.len() {
            let e = zip.by_index_raw(i)?;
            // Many tools write UTF-8 without saying so, which the format then reads as an old DOS encoding.
            let name = std::str::from_utf8(e.name_raw()).map(str::to_string).unwrap_or_else(|_| e.name().to_string());
            names.push(name.replace('\\', "/"));
        }
        let index = |n: &str| matches!(n, "modrinth.index.json" | "manifest.json");
        let root = if names.iter().any(|n| index(n)) {
            String::new()
        } else {
            let inside = names.iter().filter_map(|n| n.split_once('/')).find(|(dir, n)| index(n) && *dir != "overrides");
            inside.map(|(dir, _)| format!("{dir}/")).unwrap_or_default()
        };
        Ok(Self { zip, path: path.to_path_buf(), names, root })
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n.strip_prefix(&self.root) == Some(name))
    }

    /// Read a JSON file of the archive.
    pub fn json<T: serde::de::DeserializeOwned>(&mut self, name: &str) -> Result<T> {
        let i = self.names.iter().position(|n| n.strip_prefix(&self.root) == Some(name));
        let i = i.ok_or_else(|| Error::NotFound(format!("{name} in {}", self.path.display())))?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut self.zip.by_index(i)?, &mut bytes).ctx(&self.path)?;
        serde_json::from_str(&TextFile::decode(bytes).text).map_err(|e| Error::Invalid(format!("{name} in {}: {e}", self.path.display())))
    }

    /// Unpack the files below `folder` to `dest`. Returns how many there were.
    fn unpack(&mut self, folder: &str, dest: &Path, progress: &dyn Fn(usize, usize)) -> Result<usize> {
        let prefix = format!("{}{}/", self.root, folder.trim_matches('/'));
        let files: Vec<(usize, String)> =
            self.names.iter().enumerate().filter_map(|(i, n)| Some((i, util::archive_path(n.strip_prefix(&prefix)?)?))).collect();
        for (n, (i, rel)) in files.iter().enumerate() {
            let target = dest.join(rel);
            util::ensure_parent(&target)?;
            let mut out = BufWriter::new(std::fs::File::create(&target).ctx(&target)?);
            let size = std::io::copy(&mut self.zip.by_index(*i)?, &mut out).ctx(&target)?;
            out.flush().ctx(&target)?;
            tracing::trace!("unpacked {rel} ({size} bytes)");
            progress(n + 1, files.len());
        }
        Ok(files.len())
    }
}

/// The given folder, or the first of `name_2`, `name_3` ... that does not exist yet.
pub fn free_dir(dir: &Path) -> PathBuf {
    let empty = |d: &Path| std::fs::read_dir(d).map_or(!d.exists(), |mut r| r.next().is_none());
    let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    std::iter::once(dir.to_path_buf()).chain((2..).map(|n| dir.with_file_name(format!("{name}_{n}")))).find(|d| empty(d)).expect("endless")
}

/// Unpack the archive into a pack folder. `pack.toml` comes last, so an interrupted import never
/// looks like a pack.
fn unpack_pack(file: &Path, dest: &Path, progress: &dyn Fn(usize, usize)) -> Result<(Draft, usize)> {
    let mut archive = Archive::open(file)?;
    let draft = match PackFormat::of(&archive) {
        Some(PackFormat::Mrpack) => crate::mrpack::read(&mut archive)?,
        Some(PackFormat::Curseforge) => crate::cfpack::read(&mut archive)?,
        None => return Err(PackFormat::unknown(file)),
    };
    let mut text = format!("# {}\n", draft.origin);
    text.push_str(&toml::to_string_pretty(&draft.file)?);
    // Better now than after hundreds of files.
    Pack { dir: dest.to_path_buf(), file: toml::from_str(&text)? }.validate()?;

    let created = !dest.exists();
    util::ensure_dir(dest)?;
    let staging = util::temp_sibling(&dest.join(".import"), "tmp");
    let done = (|| -> Result<usize> {
        util::ensure_dir(&staging)?;
        let mut n = 0;
        for folder in &draft.overrides {
            n += archive.unpack(folder, &staging, progress)?;
        }
        let overrides = dest.join("overrides");
        if std::fs::rename(&staging, &overrides).is_err() {
            // The folder was there already, with files in it.
            for rel in util::walk_files(&staging)? {
                util::ensure_parent(&overrides.join(&rel))?;
                util::replace_file(&staging.join(&rel), &overrides.join(&rel))?;
            }
        }
        if !dest.join(".gitignore").exists() {
            util::write_atomic(&dest.join(".gitignore"), b"run/\n")?;
        }
        util::write_atomic(&dest.join(PACK_FILE), text.as_bytes())?;
        Ok(n)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    if done.is_err() && created {
        // Only when there is nothing in it.
        let _ = std::fs::remove_dir(dest);
    }
    Ok((draft, done?))
}

impl Launcher {
    /// Import a modpack archive (.mrpack or CurseForge .zip, auto-detected) into a new pack.
    pub async fn import_pack(&self, file: &Path, dest: &Path, resolve: bool) -> Result<ImportReport> {
        let dest = Self::norm(dest);
        if dest.join(PACK_FILE).exists() {
            return Err(Error::Invalid(format!("{} already contains a pack", dest.display())));
        }
        let (draft, overrides) = {
            let (file, dest, events) = (file.to_path_buf(), dest.clone(), self.ctx.events.clone());
            tokio::task::spawn_blocking(move || {
                let id = dest.display().to_string();
                unpack_pack(&file, &dest, &|n, total| {
                    if n % 50 == 0 || n == total {
                        events.progress_profile(Some(&id), None, None, "import", Some(n as f64 / total as f64), format!("unpacking {n}/{total}"));
                    }
                })
            })
            .await
            .map_err(|e| Error::Other(e.to_string()))??
        };
        let mut warnings = draft.warnings;
        let (mut todo, mut manual_downloads) = (Vec::new(), Vec::new());
        if resolve {
            self.ctx.events.progress_profile(Some(&dest.display().to_string()), None, None, "resolve", None, "looking up the mods");
            match self.resolve(&dest, Default::default()).await {
                Ok(r) => {
                    warnings.extend(r.warnings);
                    manual_downloads = self.missing_files(&dest)?;
                    if !manual_downloads.is_empty() {
                        todo.push(Error::ManualDownload(manual_downloads.clone()).to_string());
                    }
                }
                Err(e) => {
                    let why = match e {
                        Error::Config(what) => what,
                        e => e.to_string(),
                    };
                    todo.push(format!("The mods are not installed yet: {why}. After that, launch the pack (or resolve it again)."));
                }
            }
        } else {
            todo.push("resolve the pack".into());
        }
        let p = draft.file.pack;
        Ok(ImportReport {
            pack_dir: dest.display().to_string(),
            name: p.name,
            minecraft: p.minecraft,
            loader: p.loader.kind,
            mods: draft.file.mods.len(),
            overrides,
            ready: todo.is_empty(),
            todo,
            manual_downloads,
            warnings,
        })
    }

    /// Files of a resolved pack that have to be downloaded by hand and were not found yet.
    pub fn missing_files(&self, dir: &Path) -> Result<Vec<ManualDownload>> {
        let dir = Self::norm(dir);
        let pack = Pack::load(&dir)?;
        Ok(crate::pack::lock::LockFile::load(&dir)?.map(|l| instance::missing_files(&self.ctx, &pack, &l)).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests;
