//! Files on their way into an instance: the shared store, hashes, and downloads made by hand.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::SyncReport;
use crate::error::{IoContext, Result};
use crate::http::DownloadItem;
use crate::pack::lock::LockEntry;
use crate::pack::Pack;
use crate::util;
use crate::Ctx;

// ------------------------------------------------------------------ hashes

/// A hashed file, as long as its size and time stay the same.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Stamp {
    size: u64,
    /// Modification time in ns since 1970.
    time: u64,
    sha1: String,
}

/// SHA-1 of the pack's own files. Each is read once and again only after it changed: packs ship
/// hundreds of megabytes, and every launch, check and hot reload asks for all of them.
pub struct Hashes {
    base: PathBuf,
    known: BTreeMap<String, Stamp>,
    used: BTreeMap<String, Stamp>,
}

impl Hashes {
    pub fn new(base: &Path, known: BTreeMap<String, Stamp>) -> Self {
        Self { base: base.to_path_buf(), known, used: BTreeMap::new() }
    }

    pub fn sha1(&mut self, path: &Path) -> Result<String> {
        let meta = std::fs::metadata(path).ctx(path)?;
        let time = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
        let key = path.strip_prefix(&self.base).unwrap_or(path).to_string_lossy().replace('\\', "/");
        if let Some(s) = self.known.get(&key).filter(|s| s.size == meta.len() && s.time == time && time > 0) {
            self.used.insert(key, s.clone());
            return Ok(s.sha1.clone());
        }
        let sha1 = util::sha1_file(path)?;
        // A file that is still being written can change once more within the same tick of the clock.
        let settled = SystemTime::now().duration_since(UNIX_EPOCH).is_ok_and(|now| now.as_nanos() as u64 > time + 2_000_000_000);
        if settled && time > 0 {
            self.used.insert(key, Stamp { size: meta.len(), time, sha1: sha1.clone() });
        }
        Ok(sha1)
    }

    /// What to remember: the files asked for this time.
    pub fn into_known(self) -> BTreeMap<String, Stamp> {
        self.used
    }
}

pub fn same_size(a: &Path, b: &Path) -> bool {
    matches!((std::fs::metadata(a), std::fs::metadata(b)), (Ok(a), Ok(b)) if a.len() == b.len())
}

// ------------------------------------------------------------------ the shared store

/// Bring the files of `entries` into the store. `in_place`: hashes of files this instance already has.
pub async fn fetch(ctx: &Ctx, pack: &Pack, profile: &str, entries: &[&LockEntry], in_place: &BTreeSet<&str>) -> Result<()> {
    let mut downloads = Vec::new();
    for e in entries {
        let (Some(url), Some(sha)) = (&e.url, &e.sha1) else { continue };
        let dest = ctx.paths.stored_file(sha, &e.filename);
        if let Some(found) = ctx.paths.find_stored(sha, &e.filename) {
            // The store is shared by all packs. Before an instance uses a file for the first time,
            // make sure that it still is what it was.
            if in_place.contains(sha.as_str()) || util::sha1_file(&found)?.eq_ignore_ascii_case(sha) {
                if found != dest {
                    util::link_or_copy(&found, &dest)?;
                }
                continue;
            }
            tracing::warn!("{} is damaged; downloading it again", found.display());
            util::remove_if_exists(&found)?;
        }
        downloads.push(DownloadItem { url: url.clone(), dest, sha1: Some(sha.clone()), size: e.size });
    }
    if downloads.is_empty() {
        return Ok(());
    }
    tracing::info!(count = downloads.len(), "downloading pack content");
    let dir = pack.dir.display().to_string();
    ctx.http
        .download_all_with(downloads, None, &|done, total| {
            let f = done as f64 / total.max(1) as f64;
            ctx.events.progress_profile(Some(&dir), Some(profile), None, "download", Some(f), format!("mods {done}/{total}"));
        })
        .await?;
    Ok(())
}

// ------------------------------------------------------------------ downloads made by hand

/// Finds files the player downloaded, in the folders where they are likely to be.
pub struct ManualFiles {
    pack_dir: PathBuf,
    instance: PathBuf,
    downloads: Option<PathBuf>,
    listed: HashMap<PathBuf, Vec<(PathBuf, u64)>>,
}

impl ManualFiles {
    pub fn new(pack_dir: &Path, instance: &Path) -> Self {
        Self { pack_dir: pack_dir.to_path_buf(), instance: instance.to_path_buf(), downloads: dirs::download_dir(), listed: HashMap::new() }
    }

    fn list(&mut self, dir: PathBuf) -> &[(PathBuf, u64)] {
        self.listed.entry(dir).or_insert_with_key(|dir| {
            let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
            let mut v: Vec<(PathBuf, u64)> =
                files.filter_map(|f| Some((f.path(), std::fs::metadata(f.path()).ok().filter(|m| m.is_file())?.len()))).collect();
            v.sort();
            v
        })
    }

    /// By content when the hash is known, because browsers save a second download as `name (1).jar`.
    pub fn find(&mut self, e: &LockEntry, hashes: &mut Hashes, report: &mut SyncReport) -> Option<(PathBuf, String)> {
        let target = e.target_dir();
        let mut dirs = vec![self.pack_dir.join(crate::pack::MANUAL_DIR), self.pack_dir.join("overrides").join(target), self.instance.join(target)];
        dirs.extend(self.downloads.clone());
        let ext = |p: &Path| p.extension().map(|x| x.to_ascii_lowercase());
        let want_ext = ext(Path::new(&e.filename));
        for dir in dirs {
            for (path, size) in self.list(dir) {
                let named = path.file_name().is_some_and(|n| n.to_string_lossy() == e.filename);
                let candidate = match (&e.sha1, e.size) {
                    (Some(_), Some(s)) => *size == s,
                    (Some(_), None) => ext(path) == want_ext,
                    (None, _) => named,
                };
                if candidate {
                    let Ok(sha) = hashes.sha1(path) else { continue };
                    if e.sha1.as_deref().is_none_or(|s| s.eq_ignore_ascii_case(&sha)) {
                        return Some((path.clone(), sha));
                    }
                }
                if named {
                    report.warnings.push(format!("{} is another version of the file, or not complete; ignored", path.display()));
                }
            }
        }
        None
    }
}

/// The name for a file in the instance. Locks of older mcpack versions list `_x.jar` for `!x.jar`;
/// for files without a URL only the file itself can tell.
pub fn true_name(listed: &str, found: &Path) -> String {
    match found.file_name().and_then(|n| n.to_str()) {
        Some(n) if n != listed && util::safe_component(n) == listed => n.to_string(),
        _ => listed.to_string(),
    }
}
