//! `repair`: read everything the game consists of again and replace what is damaged, for crashes that
//! no mod explains: a disk that was full, a virus scanner, a computer that was switched off.
//!
//! Nothing is thrown away first, so a repair without a network leaves the pack as it was.

use std::path::Path;

use serde::Serialize;

use crate::error::{Error, Result};
use crate::instance::SyncReport;
use crate::pack::lock::LockFile;
use crate::pack::Pack;
use crate::{install, instance, paths, util, Launcher};

#[derive(Debug, Clone, Default, Serialize)]
pub struct RepairReport {
    /// Nothing was damaged.
    pub ok: bool,
    /// Files of the game, its loader and its assets that were read.
    pub checked: usize,
    /// How many of them had to be downloaded again.
    pub replaced: usize,
    /// Damaged mods and other content that was replaced.
    pub content: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Launcher {
    pub async fn repair(&self, dir: &Path, profile: &str) -> Result<RepairReport> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let pack = Pack::load(&dir)?;
        let eff = pack.effective(profile)?;
        if let Some(s) = self.running_session(&dir, profile) {
            return Err(Error::Invalid(format!("the game is running (session {}); stop it first", s.id)));
        }
        let (lock, _) = self.ensure_lock(&pack).await?;
        let (ev, pack_s) = (self.ctx.events.clone(), dir.display().to_string());
        let prog = |phase: &str, f: Option<f64>, d: String| ev.progress_profile(Some(&pack_s), Some(profile), None, phase, f, d);

        prog("download", None, "reading the mods".into());
        let (content, sync) = self.repair_content(&pack, &lock, profile).await?;
        let (_, summary) = install::install(&self.ctx, &eff.minecraft, lock.loader, &lock.loader_version, eff.jvm.java.as_deref(), true, &prog).await?;
        let mut warnings = sync.warnings;
        warnings.extend(sync.errors);
        warnings.extend(summary.warnings);
        warnings.extend(sync.missing_manual.iter().map(|m| format!("{} ({}) is missing and can only be downloaded by hand", m.name, m.filename)));
        Ok(RepairReport {
            ok: content.is_empty() && summary.downloads.downloaded == 0,
            checked: summary.downloads.total,
            replaced: summary.downloads.downloaded,
            content,
            warnings,
        })
    }

    /// Mods and other content: in the store, and the copies in the instance. Returns the names of what
    /// was damaged.
    async fn repair_content(&self, pack: &Pack, lock: &LockFile, profile: &str) -> Result<(Vec<String>, SyncReport)> {
        let stored: Vec<_> = lock
            .closure(&pack.effective(profile)?.top_fingerprints())
            .into_iter()
            .filter_map(|e| Some((self.ctx.paths.find_stored(e.sha1.as_deref()?, &e.filename)?, e.sha1.clone()?, e.filename.clone())))
            .collect();
        let inst = paths::instance_dir(&pack.dir, profile);
        let damaged = tokio::task::spawn_blocking(move || {
            let mut damaged = Vec::new();
            for (path, sha1, name) in stored {
                if util::sha1_file(&path).ok().as_deref() != Some(sha1.as_str()) {
                    util::remove_if_exists(&path)?;
                    damaged.push(name);
                }
            }
            damaged.extend(instance::remove_damaged(&inst)?);
            damaged.sort();
            damaged.dedup();
            Ok::<_, Error>(damaged)
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))??;
        Ok((damaged, instance::sync(&self.ctx, pack, lock, profile, None, false).await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::schema::{ModSpec, Source};

    /// A mod that was damaged in the store and in the instance comes back; the player's own files stay.
    #[tokio::test]
    async fn damaged_content_is_replaced() {
        let server = crate::test_server::Server::start(|path, _| match path {
            "/a.jar" => (200, b"the mod".to_vec()),
            _ => (404, vec![]),
        });
        let home = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(home.path().join("home")).unwrap();
        let pack = home.path().join("pack");
        l.pack_init(&pack, "t", "1.12.2", crate::LoaderKind::Vanilla, None).unwrap();
        let spec = ModSpec { source: Source::Url, url: Some(server.url("/a.jar")), ..Default::default() };
        l.pack_add(&pack, None, spec, true).await.unwrap();
        l.sync(&pack, "default", None, false).await.unwrap();
        let inst = crate::paths::instance_dir(&pack, "default");
        std::fs::write(inst.join("mods/mine.jar"), "mine").unwrap();
        let sha1 = LockFile::load(&pack).unwrap().unwrap().entries[0].sha1.clone().unwrap();
        let stored = l.ctx.paths.find_stored(&sha1, "a.jar").unwrap();
        // Same size, other bytes: what a look at the size does not notice.
        std::fs::write(&stored, "the MOD").unwrap();
        std::fs::write(inst.join("mods/a.jar"), "the MOD").unwrap();

        let (p, lock) = (Pack::load(&pack).unwrap(), LockFile::load(&pack).unwrap().unwrap());
        let (names, _) = l.repair_content(&p, &lock, "default").await.unwrap();
        assert_eq!(names, ["a.jar"]);
        assert_eq!(std::fs::read(l.ctx.paths.find_stored(&sha1, "a.jar").unwrap()).unwrap(), b"the mod");
        assert_eq!(std::fs::read(inst.join("mods/a.jar")).unwrap(), b"the mod");
        assert_eq!(std::fs::read(inst.join("mods/mine.jar")).unwrap(), b"mine");
        assert!(l.repair_content(&p, &lock, "default").await.unwrap().0.is_empty());
    }
}
