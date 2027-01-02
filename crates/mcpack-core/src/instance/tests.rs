use super::*;
use crate::meta::Platform;
use crate::pack::lock::LOCK_VERSION;
use crate::paths::Paths;
use crate::test_server::Server;
use crate::{config::GlobalConfig, events::EventBus, http::Http};

fn ctx(home: &Path) -> Ctx {
    Ctx {
        paths: Paths::with_home(home),
        config: std::sync::RwLock::new(GlobalConfig::default()),
        http: Http::new(4).unwrap(),
        platform: Platform::current(),
        events: EventBus::default(),
    }
}

struct Rig {
    _tmp: tempfile::TempDir,
    ctx: Ctx,
    dir: PathBuf,
    mc: String,
    /// Extra text for pack.toml.
    toml: String,
}

impl Rig {
    fn new(mc: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (ctx, dir) = (ctx(&tmp.path().join("home")), tmp.path().join("pack"));
        std::fs::create_dir_all(&dir).unwrap();
        Self { _tmp: tmp, ctx, dir, mc: mc.into(), toml: String::new() }
    }

    fn inst(&self, rel: &str) -> PathBuf {
        instance_dir(&self.dir, "default").join(rel)
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }

    async fn sync(&self, entries: &[LockEntry]) -> SyncReport {
        let text = format!("[pack]\nname = \"t\"\nminecraft = \"{}\"\n{}\n[[mods]]\nid = \"all\"\n", self.mc, self.toml);
        std::fs::write(self.dir.join("pack.toml"), text).unwrap();
        let pack = Pack::load(&self.dir).unwrap();
        let fp = pack.effective("default").unwrap().top_fingerprints();
        let entries = entries.iter().cloned().map(|mut e| {
            e.requested_by = fp.clone();
            e
        });
        let lock = LockFile { lock_version: LOCK_VERSION, minecraft: self.mc.clone(), entries: entries.collect(), ..Default::default() };
        let r = sync(&self.ctx, &pack, &lock, "default", None, false).await.unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        r
    }
}

fn entry(server: Option<&Server>, name: &str, content: &str) -> LockEntry {
    LockEntry {
        key: format!("curseforge:{name}"),
        source: Source::Curseforge,
        project_id: util::sha1_bytes(name.as_bytes())[..6].to_string(),
        name: name.into(),
        filename: name.into(),
        url: server.map(|s| s.url(&format!("/{content}"))),
        sha1: Some(util::sha1_bytes(content.as_bytes())),
        size: Some(content.len() as u64),
        manual: server.is_none(),
        ..Default::default()
    }
}

/// Answers every path with the path itself.
fn echo() -> Server {
    Server::start(|path, _| (200, path.trim_start_matches('/').as_bytes().to_vec()))
}

fn read(p: PathBuf) -> String {
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The cause of the crash of 50 Days Later: Forge 1.12.2 loads core mods by file name.
#[tokio::test]
async fn files_keep_the_names_their_authors_gave_them() {
    let (r, s) = (Rig::new("1.12.2"), echo());
    let names = ["!mixinbooter-11.17.jar", "`FermiumBooter.jar", "JRFTL[1.12.2].jar", "Flan's Mod (1).jar"];
    let rep = r.sync(&names.map(|n| entry(Some(&s), n, "x1"))).await;
    assert_eq!(rep.added.len(), 4);
    for n in names {
        assert_eq!(read(r.inst(&format!("mods/{n}"))), "x1");
    }
    assert!(!r.sync(&names.map(|n| entry(Some(&s), n, "x1"))).await.has_changes());
}

/// An instance made by mcpack 0.7.0 gets the real names without downloading anything again.
#[tokio::test]
async fn renamed_files_are_replaced_from_the_store() {
    let (r, s) = (Rig::new("1.12.2"), echo());
    r.sync(&[entry(Some(&s), "_mixinbooter.jar", "boot")]).await;
    let rep = r.sync(&[entry(Some(&s), "!mixinbooter.jar", "boot")]).await;
    assert_eq!((rep.added.len(), rep.removed.len()), (1, 1));
    assert!(r.inst("mods/!mixinbooter.jar").exists() && !r.inst("mods/_mixinbooter.jar").exists());
    assert_eq!(s.requests().len(), 1);
}

#[tokio::test]
async fn files_closed_to_launchers() {
    let r = Rig::new("1.20.1");
    let e = entry(None, "closed.jar", "by hand");
    let rep = r.sync(std::slice::from_ref(&e)).await;
    assert_eq!(rep.missing_manual, [ManualDownload::from(&e)]);
    // A wrong file is not taken, whatever its name.
    r.write("manual/closed.jar", "another");
    let rep = r.sync(std::slice::from_ref(&e)).await;
    assert_eq!(rep.missing_manual.len(), 1);
    assert!(rep.warnings[0].contains("another version"), "{:?}", rep.warnings);
    // The browser renamed it.
    r.write("manual/closed (1).jar", "by hand");
    let rep = r.sync(std::slice::from_ref(&e)).await;
    assert!(rep.missing_manual.is_empty());
    assert_eq!(read(r.inst("mods/closed.jar")), "by hand");
    // Once found it is not needed there any more.
    std::fs::remove_dir_all(r.dir.join("manual")).unwrap();
    assert!(r.sync(&[e]).await.missing_manual.is_empty());
}

/// Locks of 0.7.0 have `_x.jar` for `!x.jar`, and for files without a link only the file knows better.
#[tokio::test]
async fn files_by_hand_keep_their_real_name_too() {
    let r = Rig::new("1.12.2");
    r.write("manual/!closed.jar", "by hand");
    r.sync(&[entry(None, "_closed.jar", "by hand")]).await;
    assert!(r.inst("mods/!closed.jar").exists() && !r.inst("mods/_closed.jar").exists());
}

#[tokio::test]
async fn two_mods_with_one_file_name() {
    let (r, s) = (Rig::new("1.20.1"), echo());
    let (a, mut b) = (entry(Some(&s), "core.jar", "one"), entry(Some(&s), "Core.jar", "two"));
    b.project_id = "p2".into();
    let rep = r.sync(&[a, b]).await;
    assert_eq!(read(r.inst("mods/core.jar")), "one");
    assert_eq!(read(r.inst("mods/Core-p2.jar")), "two");
    assert_eq!(rep.warnings.len(), 1);
}

/// The store is hard-linked into instances, so whatever replaces a file there must not write into it.
#[tokio::test]
async fn overrides_do_not_change_the_store() {
    let (r, s) = (Rig::new("1.20.1"), echo());
    let e = entry(Some(&s), "a.jar", "original");
    r.sync(std::slice::from_ref(&e)).await;
    r.write("overrides/mods/a.jar", "patched!");
    let rep = r.sync(std::slice::from_ref(&e)).await;
    assert_eq!(read(r.inst("mods/a.jar")), "patched!");
    assert_eq!(rep.overrides_changed, ["mods/a.jar"]);
    let stored = r.ctx.paths.find_stored(e.sha1.as_deref().unwrap(), "a.jar").unwrap();
    assert_eq!(read(stored), "original");
    // And back.
    std::fs::remove_file(r.dir.join("overrides/mods/a.jar")).unwrap();
    r.sync(&[e]).await;
    assert_eq!(read(r.inst("mods/a.jar")), "original");
}

#[tokio::test]
async fn a_damaged_store_and_cut_files_are_repaired() {
    let (r, s) = (Rig::new("1.20.1"), echo());
    let e = entry(Some(&s), "a.jar", "original");
    r.sync(std::slice::from_ref(&e)).await;
    let stored = r.ctx.paths.find_stored(e.sha1.as_deref().unwrap(), "a.jar").unwrap();
    // Cut short in the instance (not through the hard link).
    std::fs::remove_file(r.inst("mods/a.jar")).unwrap();
    std::fs::write(r.inst("mods/a.jar"), "ori").unwrap();
    r.sync(std::slice::from_ref(&e)).await;
    assert_eq!(read(r.inst("mods/a.jar")), "original");
    // Same size, other content, and no instance that has it: downloaded again.
    std::fs::remove_dir_all(r.inst("")).unwrap();
    std::fs::write(&stored, "0riginal").unwrap();
    r.sync(&[e]).await;
    assert_eq!(read(r.inst("mods/a.jar")), "original");
    assert_eq!(s.requests().len(), 2);
}

#[tokio::test]
async fn resource_packs_are_switched_on_in_the_right_form() {
    for (mc, want) in [("1.12.2", "[\"a.zip\"]"), ("1.20.1", "[\"vanilla\",\"file/a.zip\"]")] {
        let (r, s) = (Rig::new(mc), echo());
        let mut e = entry(Some(&s), "a.zip", "no-real-zip");
        e.kind = ModKind::Resourcepack;
        r.sync(&[e]).await;
        let list = options::read(&r.inst("options.txt")).into_iter().find(|(k, _)| k == "resourcePacks");
        assert_eq!(list.map(|l| l.1).as_deref(), Some(want), "{mc}");
    }
}

/// Mods such as Default Options only act when there is no options.txt, and mcpack writes one.
#[tokio::test]
async fn default_options_of_the_author() {
    let (r, s) = (Rig::new("1.20.1"), echo());
    r.write("overrides/config/defaultoptions/options.txt", "guiScale:3\nresourcePacks:[\"vanilla\"]\n");
    let mut e = entry(Some(&s), "a.zip", "no-real-zip");
    e.kind = ModKind::Resourcepack;
    r.sync(&[e]).await;
    let text = read(r.inst("options.txt"));
    assert!(text.contains("guiScale:3\nresourcePacks:[\"vanilla\"]\n"), "{text}");
}

#[tokio::test]
async fn files_in_folders_of_their_own() {
    let (r, s) = (Rig::new("1.20.1"), echo());
    let mut e = entry(Some(&s), "data.zip", "x");
    e.dir = Some("config/paxi/datapacks".into());
    let rep = r.sync(std::slice::from_ref(&e)).await;
    assert!(rep.restart_required && r.inst("config/paxi/datapacks/data.zip").exists() && !r.inst("mods/data.zip").exists());
    assert!(!r.sync(&[]).await.removed.is_empty());
    assert!(!r.inst("config/paxi/datapacks/data.zip").exists());
}

/// What the game itself writes is no change of the pack, and the player's own settings stay.
#[tokio::test]
async fn a_second_sync_finds_nothing_to_do() {
    let (mut r, s) = (Rig::new("1.20.1"), echo());
    r.toml = "[options]\nrenderDistance = 12\n[config.\"config/a.cfg\"]\n\"general.b\" = 2\n".into();
    r.write("overrides/config/b.txt", "shipped");
    let e = [entry(Some(&s), "a.jar", "1")];
    r.sync(&e).await;
    std::fs::write(r.inst("options.txt"), "renderDistance:12\r\nfov:0.5\r\n").unwrap();
    std::fs::write(r.inst("config/a.cfg"), "general {\r\n    I:b=2\r\n}\r\n").unwrap();
    std::fs::write(r.inst("config/b.txt"), "by the player").unwrap();
    let rep = r.sync(&e).await;
    assert!(!rep.has_changes() && !rep.restart_required, "{rep:?}");
    assert_eq!(read(r.inst("config/b.txt")), "by the player");
    // The pack's file changed: the pack wins.
    r.write("overrides/config/b.txt", "shipped 2");
    assert_eq!(r.sync(&e).await.overrides_changed, ["config/b.txt"]);
    assert_eq!(read(r.inst("config/b.txt")), "shipped 2");
}
