//! Exporting a profile as a modpack archive: gathering its files and writing them.
//! How each format lists downloads is in [`crate::cfpack`] and [`crate::mrpack`].

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cfpack::PackFormat;
use crate::error::{Error, IoContext, Result};
use crate::pack::lock::{LockEntry, LockFile};
use crate::pack::schema::Source;
use crate::pack::{EffectiveProfile, Pack};
use crate::util::{self, TextFile};
use crate::{instance, paths, Launcher};

#[derive(Debug, Clone, Serialize)]
pub struct ExportReport {
    pub path: String,
    /// Downloads the archive lists.
    pub files: usize,
    /// Files in the archive itself.
    pub overrides: usize,
    pub warnings: Vec<String>,
}

enum Content {
    File(PathBuf),
    Bytes(Vec<u8>),
}

/// A profile ready to be written to an archive.
pub(crate) struct Bundle {
    pub dir: PathBuf,
    pub pack: Pack,
    pub lock: LockFile,
    pub eff: EffectiveProfile,
    pub warnings: Vec<String>,
    /// Files that go into the archive itself, by path in the game folder.
    included: BTreeMap<String, Content>,
}

impl Bundle {
    /// What others have to download: path in the game folder and lock entry.
    pub fn downloads(&self) -> Vec<(String, LockEntry)> {
        let all = self.lock.closure(&self.eff.top_fingerprints()).into_iter().filter(|e| e.source != Source::File);
        all.map(|e| (format!("{}/{}", e.target_dir(), e.filename), e.clone())).filter(|(rel, _)| !self.included.contains_key(rel)).collect()
    }

    /// The loader version without the Minecraft version old Forge builds end with ("10.13.4.1614-1.7.10").
    pub fn loader_version(&self) -> String {
        let v = &self.lock.loader_version;
        v.strip_suffix(&format!("-{}", self.eff.minecraft)).unwrap_or(v).to_string()
    }

    /// Write the archive: the index, and the included files below `overrides/`.
    pub async fn write(self, out: Option<&Path>, suffix: &str, index: (&'static str, String), files: usize) -> Result<ExportReport> {
        let name = format!("{}-{}{suffix}", util::safe_component(&self.pack.file.pack.name), util::safe_component(&self.eff.name));
        let out = match out {
            Some(p) if p.is_dir() => p.join(name),
            Some(p) => p.to_path_buf(),
            None => self.dir.join(name),
        };
        let report = ExportReport { path: out.display().to_string(), files, overrides: self.included.len(), warnings: self.warnings };
        let included = self.included;
        tokio::task::spawn_blocking(move || {
            util::ensure_parent(&out)?;
            // An archive that is only half written must not look like a finished one.
            let tmp = util::temp_sibling(&out, "tmp");
            let done = write_zip(&tmp, index, &included).and_then(|_| util::replace_file(&tmp, &out));
            if done.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            done
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))??;
        Ok(report)
    }
}

fn write_zip(path: &Path, index: (&str, String), included: &BTreeMap<String, Content>) -> Result<()> {
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(path).ctx(path)?));
    let opts = |name: &str, size: u64| {
        // These are compressed already.
        let packed = [".jar", ".zip", ".png", ".ogg", ".jpg", ".mp3", ".gz"].iter().any(|x| name.to_ascii_lowercase().ends_with(x));
        let method = if packed { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
        zip::write::SimpleFileOptions::default().compression_method(method).large_file(size >= u32::MAX as u64)
    };
    zip.start_file(index.0, opts(index.0, 0))?;
    zip.write_all(index.1.as_bytes()).ctx(path)?;
    for (rel, content) in included {
        let name = format!("overrides/{rel}");
        match content {
            Content::Bytes(b) => {
                zip.start_file(&name, opts(&name, b.len() as u64))?;
                zip.write_all(b).ctx(path)?;
            }
            Content::File(p) => {
                let mut f = std::fs::File::open(p).ctx(p)?;
                zip.start_file(&name, opts(&name, f.metadata().ctx(p)?.len()))?;
                std::io::copy(&mut f, &mut zip).ctx(p)?;
            }
        }
    }
    zip.finish()?.flush().ctx(path)
}

impl Launcher {
    /// Export a profile as `.mrpack` or a CurseForge modpack `.zip`.
    pub async fn export_pack(&self, dir: &Path, profile: &str, format: PackFormat, out: Option<&Path>) -> Result<ExportReport> {
        match format {
            PackFormat::Mrpack => self.export_mrpack(dir, profile, out).await,
            PackFormat::Curseforge => self.export_cfzip(dir, profile, out).await,
        }
    }

    pub(crate) async fn bundle(&self, dir: &Path, profile: &str) -> Result<Bundle> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let pack = Pack::load(&dir)?;
        let (lock, _) = self.ensure_lock(&pack).await?;
        let eff = pack.effective(profile)?;
        // Patched configs are taken from the instance, and hashes from the downloaded files.
        let sync = instance::sync(&self.ctx, &pack, &lock, profile, None, self.running_session(&dir, profile).is_some()).await?;
        let inst = paths::instance_dir(&dir, profile);
        let mut included = BTreeMap::new();
        for e in lock.closure(&eff.top_fingerprints()).into_iter().filter(|e| e.source == Source::File) {
            let p = util::resolve_rel(&dir, e.path.as_deref().unwrap_or_default());
            if p.is_file() {
                included.insert(format!("{}/{}", e.target_dir(), e.filename), Content::File(p));
            }
        }
        for (rel, p) in instance::override_files(&pack, profile)? {
            included.insert(rel, Content::File(p));
        }
        for file in eff.config.keys() {
            let p = inst.join(file);
            if p.is_file() {
                included.insert(file.replace('\\', "/"), Content::File(p));
            }
        }
        if !eff.options.is_empty() {
            if let Some(f) = TextFile::read_if_exists(&inst.join("options.txt"))? {
                // The address of the server the author played on last is nobody else's business.
                let keep: String = f.text.lines().filter(|l| !l.starts_with("lastServer:")).map(|l| format!("{l}\n")).collect();
                included.insert("options.txt".into(), Content::Bytes(f.encode(&keep)));
            }
        }
        Ok(Bundle { dir, pack, lock, eff, warnings: sync.errors, included })
    }
}

#[cfg(test)]
mod tests;
