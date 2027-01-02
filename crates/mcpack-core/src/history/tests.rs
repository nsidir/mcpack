use super::*;
use crate::pack::lock::{LockEntry, LOCK_VERSION};
use crate::pack::schema::Source;

struct Rig {
    _tmp: tempfile::TempDir,
    l: Launcher,
    dir: PathBuf,
}

impl Rig {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (l, dir) = (Launcher::with_home(tmp.path().join("home")).unwrap(), tmp.path().join("pack"));
        std::fs::create_dir_all(&dir).unwrap();
        Self { _tmp: tmp, l, dir }
    }

    fn write(&self, rel: &str, text: &str) {
        util::write_atomic(&self.dir.join(rel), text.as_bytes()).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(rel)).ok()
    }

    /// Make the pack have these mods (name, version), as a resolve and a launch would.
    async fn mods(&self, mods: &[(&str, &str)]) {
        let specs: String = mods.iter().map(|(n, v)| format!("[[mods]]\nsource = \"url\"\nurl = \"http://127.0.0.1:1/{n}-{v}.jar\"\n")).collect();
        self.write("pack.toml", &format!("[pack]\nname = \"t\"\nminecraft = \"1.20.1\"\nloader = {{ kind = \"fabric\" }}\n{specs}"));
        let pack = Pack::load(&self.dir).unwrap();
        let fp = pack.effective("default").unwrap().top_fingerprints();
        let entries = mods.iter().enumerate().map(|(i, (n, v))| {
            let (text, filename) = (format!("{n} {v}"), format!("{n}-{v}.jar"));
            let sha1 = util::sha1_bytes(text.as_bytes());
            util::write_atomic(&self.l.ctx.paths.stored_file(&sha1, &filename), text.as_bytes()).unwrap();
            LockEntry {
                key: format!("url:{n}"),
                source: Source::Url,
                name: n.to_string(),
                slug: Some(n.to_string()),
                version_number: v.to_string(),
                url: Some(format!("http://127.0.0.1:1/{filename}")),
                size: Some(text.len() as u64),
                sha1: Some(sha1),
                filename,
                requested_by: vec![fp[i].clone()],
                ..Default::default()
            }
        });
        let lock = LockFile {
            lock_version: LOCK_VERSION,
            inputs: pack.resolution_inputs(),
            minecraft: "1.20.1".into(),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.0".into(),
            entries: entries.collect(),
        };
        lock.save(&self.dir).unwrap();
        let r = instance::sync(&self.l.ctx, &pack, &lock, "default", None, false).await.unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    }

    fn h(&self) -> History {
        History::open(&self.dir)
    }
}

#[tokio::test]
async fn there_and_back_again() {
    let r = Rig::new();
    r.mods(&[("sodium", "1.0"), ("lithium", "1.0")]).await;
    r.write("run/default/config/a.toml", "x = 1\ny = 2\n");
    r.write("run/default/options.txt", "key_key.jump:key.keyboard.space\n");
    r.write("run/default/mods/mine.jar", "by hand");
    let first = r.h().commit("launch", true, &[]).unwrap();
    assert_eq!(first.content.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["sodium", "lithium", "mine.jar"]);
    assert_eq!(r.read(".mcpack/.gitignore").unwrap(), "*\n");

    // Nothing happened: no new snapshot. A name makes it one that stays.
    assert_eq!(r.h().commit("launch", true, &[]).unwrap().id, first.id);
    let named = r.h().commit("before the big update", false, &[]).unwrap();
    assert_eq!((named.id == first.id, named.auto, r.h().list().len()), (true, false, 1));

    r.mods(&[("sodium", "2.0"), ("iris", "1.0")]).await;
    r.write("run/default/config/a.toml", "x = 1\ny = 3\n");
    r.write("run/default/config/new.json", "{}");
    std::fs::remove_file(r.dir.join("run/default/options.txt")).unwrap();
    let second = r.h().commit("launch", true, &[]).unwrap();
    assert_eq!(second.changes.added, ["iris"]);
    assert_eq!(second.changes.removed, ["lithium"]);
    assert_eq!(second.changes.updated, [Update { name: "sodium".into(), from: "1.0".into(), to: "2.0".into() }]);

    let d = r.h().diff(&first.id, "now", None).unwrap();
    assert_eq!((d.added.len(), d.removed.len(), d.updated.len()), (1, 1, 1));
    let of = |p: &str| d.files.iter().find(|f| f.path.ends_with(p)).unwrap_or_else(|| panic!("{p} in {:?}", d.files));
    assert_eq!(of("a.toml").keys, [diff::KeyChange { key: "y".into(), from: Some("2".into()), to: Some("3".into()) }]);
    assert_eq!((of("options.txt").status, of("new.json").status), ("removed", "added"));
    assert!(!d.files.iter().any(|f| f.path.ends_with(".jar") || f.path == LOCK_FILE), "{:?}", d.files);
    // Asked for one file, it shows what was in it.
    let d = r.h().diff(&first.id, "now", Some("options.txt")).unwrap();
    assert_eq!(d.files[0].hunks[0].lines, ["-key_key.jump:key.keyboard.space"]);

    // The store forgot the old version, as `cache_clean` does; the history has not.
    let old = r.l.ctx.paths.stored_file(&util::sha1_bytes(b"sodium 1.0"), "sodium-1.0.jar");
    std::fs::remove_file(&old).unwrap();
    let back = r.l.history_restore(&r.dir, &first.id, What::default()).await.unwrap();
    assert!(back.warnings.is_empty(), "{:?}", back.warnings);
    let mut jars = util::walk_files(&r.dir.join("run/default/mods")).unwrap();
    jars.sort();
    assert_eq!(jars, ["lithium-1.0.jar", "mine.jar", "sodium-1.0.jar"]);
    assert_eq!(r.read("run/default/config/a.toml").unwrap(), "x = 1\ny = 2\n");
    assert!(r.read("run/default/options.txt").unwrap().contains("key.keyboard.space"));
    assert!(r.read("run/default/config/new.json").is_none());

    // And that was not final either.
    r.l.history_restore(&r.dir, &back.undo, What::default()).await.unwrap();
    assert_eq!(r.read("run/default/config/a.toml").unwrap(), "x = 1\ny = 3\n");
    assert!(r.dir.join("run/default/mods/iris-1.0.jar").exists() && !r.dir.join("run/default/mods/lithium-1.0.jar").exists());
}

#[tokio::test]
async fn only_what_was_asked_for() {
    let r = Rig::new();
    r.mods(&[("sodium", "1.0")]).await;
    r.write("run/default/config/a.toml", "x = 1\n");
    r.write("run/default/config/b.toml", "x = 1\n");
    let s = r.h().commit("launch", true, &[]).unwrap();
    r.mods(&[("sodium", "2.0")]).await;
    r.write("run/default/config/a.toml", "x = 2\n");
    r.write("run/default/config/b.toml", "x = 2\n");
    let only = |p: &str| What { only: vec![p.into()], worlds: false };
    let done = r.l.history_restore(&r.dir, &s.id, only("run/default/config/a.toml")).await.unwrap();
    assert_eq!(done.written, ["run/default/config/a.toml"]);
    assert_eq!((r.read("run/default/config/a.toml").unwrap(), r.read("run/default/config/b.toml").unwrap()), ("x = 1\n".into(), "x = 2\n".into()));
    assert!(r.dir.join("run/default/mods/sodium-2.0.jar").exists());
    assert_eq!(r.l.history_restore(&r.dir, &s.id, only("run/default/config/c.toml")).await.unwrap_err().code(), "not_found");
    assert_eq!(r.l.history_restore(&r.dir, &s.id, What { worlds: true, ..Default::default() }).await.unwrap_err().code(), "invalid");
}

#[tokio::test]
async fn worlds_are_kept_when_asked_for() {
    let r = Rig::new();
    r.mods(&[]).await;
    r.write("run/default/saves/w/level.dat", "level");
    r.write("run/default/saves/w/region/r.0.0.mca", "chunks");
    r.write("run/default/saves/w/session.lock", "x");
    let s = r.l.history_save(&r.dir, "default", " my base ", &["w".into()]).await.unwrap();
    assert_eq!((s.reason.as_str(), s.auto, s.worlds.as_slice()), ("my base", false, ["default/w".to_string()].as_slice()));
    assert!(r.l.history_save(&r.dir, "default", "", &["nope".into()]).await.is_err());
    r.write("run/default/saves/w/region/r.0.0.mca", "ruined!");
    r.write("run/default/saves/w/region/r.1.0.mca", "new");
    // A way back in the settings leaves worlds alone.
    r.l.history_restore(&r.dir, &s.id, What::default()).await.unwrap();
    assert_eq!(r.read("run/default/saves/w/region/r.0.0.mca").unwrap(), "ruined!");
    let back = r.l.history_restore(&r.dir, &s.id, What { worlds: true, ..Default::default() }).await.unwrap();
    assert_eq!(r.read("run/default/saves/w/region/r.0.0.mca").unwrap(), "chunks");
    assert!(r.read("run/default/saves/w/region/r.1.0.mca").is_none());
    r.l.history_restore(&r.dir, &back.undo, What { worlds: true, ..Default::default() }).await.unwrap();
    assert_eq!(r.read("run/default/saves/w/region/r.0.0.mca").unwrap(), "ruined!");
}

#[tokio::test]
async fn old_ones_go_and_take_their_files_along() {
    let r = Rig::new();
    r.mods(&[]).await;
    let mut ids = Vec::new();
    for i in 0..6 {
        r.write("run/default/config/a.toml", &format!("x = {i}\n"));
        let s = r.h().commit("launch", true, &[]).unwrap();
        // The list is in the order of time.
        util::write_atomic(&r.h().file(&s.id), &serde_json::to_vec(&Snapshot { at_ms: i, ..s.clone() }).unwrap()).unwrap();
        ids.push(s.id);
    }
    let played = |outcome: &str| Played { at_ms: 1, profile: "default".into(), session: "s".into(), outcome: outcome.into() };
    r.h().played(&ids[0], played("ok")).unwrap();
    r.h().played(&ids[5], played("crashed")).unwrap();
    assert_eq!(r.h().get("good").unwrap().id, ids[0]);
    assert_eq!(r.h().prune(2).unwrap(), 3);
    assert_eq!(r.h().list().iter().map(|s| &s.id).collect::<Vec<_>>(), [&ids[5], &ids[4], &ids[0]]);
    let object = |i: u32| r.h().object(&util::sha1_bytes(format!("x = {i}\n").as_bytes()));
    assert!(object(0).exists() && object(5).exists() && !object(2).exists());
    assert!(r.h().get(&ids[2]).is_err());
}

/// Games write their settings in place. A snapshot that shared the file with them would change along.
#[tokio::test]
async fn a_game_cannot_change_the_past() {
    let r = Rig::new();
    r.mods(&[("sodium", "1.0")]).await;
    r.write("run/default/config/a.toml", "x = 1\n");
    let s = r.h().commit("launch", true, &[]).unwrap();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).open(r.dir.join("run/default/config/a.toml")).unwrap();
        f.write_all(b"x = 9\n").unwrap();
    }
    r.l.history_restore(&r.dir, &s.id, What::default()).await.unwrap();
    assert_eq!(r.read("run/default/config/a.toml").unwrap(), "x = 1\n");
    // A file of the history that got damaged is not put back.
    r.write("run/default/config/a.toml", "x = 2\n");
    std::fs::write(r.h().object(&util::sha1_bytes(b"x = 1\n")), "x = ?\n").unwrap();
    let back = r.l.history_restore(&r.dir, &s.id, What::default()).await.unwrap();
    assert_eq!((back.warnings.len(), r.read("run/default/config/a.toml").unwrap()), (1, "x = 2\n".into()));
}

#[tokio::test]
async fn edits_leave_a_way_back() {
    let r = Rig::new();
    r.mods(&[("sodium", "1.0"), ("lithium", "1.0")]).await;
    r.l.pack_remove(&r.dir, None, "lithium", false).await.unwrap();
    let all = r.l.history_list(&r.dir).await.unwrap();
    assert_eq!(all[0].reason, "before removing lithium");
    assert_eq!(all[0].content.len(), 2);
    r.l.config_set("history_limit", "0").unwrap();
    assert!(r.l.remember_state(&r.dir, "x").await.is_none());
}

#[tokio::test]
async fn a_new_date_is_no_new_state() {
    let r = Rig::new();
    r.mods(&[("alpha", "1.0")]).await;
    let iris = |date: &str, shaders: bool| r.write("run/default/config/iris.properties", &format!("#Iris\n#{date}\nenableShaders={shaders}\n"));
    iris("Sat Jan 02 05:33:20 CET 2027", true);
    r.write("run/default/saves/Home/level.dat", "world");
    let first = r.h().commit("launch", true, &["default/Home".into()]).unwrap();
    // The next game writes the date again. The world is in the history already, and nobody asked for it this time.
    iris("Sun Jan 03 11:00:00 CET 2027", true);
    assert_eq!(r.h().commit("launch", true, &[]).unwrap().id, first.id);
    assert!(r.h().diff(&first.id, "now", None).unwrap().files.is_empty());
    // With a real change next to it, only that one counts.
    r.write("run/default/config/a.json", "{}");
    let second = r.h().commit("launch", true, &[]).unwrap();
    assert_ne!(second.id, first.id);
    assert_eq!(second.changes.files, 1);
    iris("Mon Jan 04 11:00:00 CET 2027", false);
    let third = r.h().commit("launch", true, &[]).unwrap();
    assert_eq!((third.changes.files, r.h().list().len()), (1, 3));
    // Going back still works with the file that was not stored again.
    r.l.history_restore(&r.dir, &second.id, What::default()).await.unwrap();
    assert!(r.read("run/default/config/iris.properties").unwrap().contains("enableShaders=true"));
}

/// The world is kept by the launch that would convert it; the old version of the pack is one snapshot before.
#[tokio::test]
async fn back_to_the_old_version_with_its_world() {
    let r = Rig::new();
    r.mods(&[("alpha", "1.0")]).await;
    let old = r.h().commit("before changing pack.minecraft", true, &[]).unwrap();
    assert_eq!(r.l.history_restore(&r.dir, &old.id, What { worlds: true, ..Default::default() }).await.unwrap_err().code(), "invalid");
    r.write("run/default/saves/w/level.dat", "1.20.1");
    r.mods(&[("alpha", "2.0")]).await;
    let launch = r.h().commit("launch", true, &["default/w".into()]).unwrap();
    r.write("run/default/saves/w/level.dat", "converted");
    r.h().commit("launch", true, &["default/w".into()]).unwrap();
    r.write(".mcpack/worlds-told.json", r#"{"default/w": "is older"}"#);
    let back = r.l.history_restore(&r.dir, &old.id, What { worlds: true, ..Default::default() }).await.unwrap();
    assert_eq!(back.worlds_from, Some(launch.id));
    assert!(r.read(".mcpack/worlds-told.json").is_none());
    assert_eq!(r.read("run/default/saves/w/level.dat").unwrap(), "1.20.1");
    assert!(r.read("pack.toml").unwrap().contains("alpha-1.0.jar"));
}
