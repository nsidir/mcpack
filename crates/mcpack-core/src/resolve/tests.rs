use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use super::*;
use crate::config::GlobalConfig;
use crate::test_server::Server;
use crate::Launcher;

/// A Modrinth with resource packs (they need no mod loader, so no other server is asked for anything).
/// Each of its projects has the versions 1 and 2, and "top" needs "base". `newer`: version 2 is out.
struct Rig {
    _tmp: tempfile::TempDir,
    l: Launcher,
    dir: PathBuf,
    newer: Arc<AtomicBool>,
    server: Server,
}

const PROJECTS: [(&str, &str); 3] = [("TopTop01", "top"), ("BaseBa01", "base"), ("OtherO01", "other")];

fn version(project: &str, n: u32) -> Value {
    let needs: Vec<Value> = (project == "TopTop01").then(|| json!({"project_id": "BaseBa01", "version_id": null, "dependency_type": "required"})).into_iter().collect();
    let id = format!("{}{n:03}", &project[..5]);
    json!({"id": id, "project_id": project, "version_number": format!("{n}.0"), "version_type": "release", "game_versions": ["1.20.1"], "loaders": ["minecraft"],
        "date_published": format!("2024-01-0{n}T00:00:00Z"), "dependencies": needs,
        "files": [{"hashes": {"sha1": util::sha1_bytes(id.as_bytes())}, "url": format!("https://example.com/{id}.zip"), "filename": format!("{project}-{n}.zip"), "primary": true, "size": 1}]})
}

fn rig(mods: &str) -> Rig {
    let newer = Arc::new(AtomicBool::new(false));
    let out = newer.clone();
    let server = Server::start(move |path, _| {
        let path = util::percent_decode(path);
        let project = |(id, slug): &(&str, &str)| json!({"id": id, "slug": slug, "title": slug.to_uppercase(), "project_type": "resourcepack"});
        let asked = |p: &&(&str, &str)| path.contains(&format!("\"{}\"", p.0)) || path.contains(&format!("\"{}\"", p.1));
        let parts: Vec<&str> = path.split(['/', '?']).collect();
        let found = match parts[2] {
            "projects" => Some(PROJECTS.iter().filter(asked).map(project).collect()),
            "versions" => Some(Value::Array(PROJECTS.iter().flat_map(|p| [version(p.0, 1), version(p.0, 2)]).filter(|v| path.contains(v["id"].as_str().unwrap())).collect())),
            "project" => PROJECTS.iter().find(|p| p.0 == parts[3] || p.1 == parts[3]).map(|p| match parts.get(4) {
                Some(&"version") => (1..=if out.load(Ordering::SeqCst) { 2 } else { 1 }).rev().map(|n| version(p.0, n)).collect(),
                _ => project(p),
            }),
            _ => None,
        };
        found.map_or((404, vec![]), |v| (200, v.to_string().into_bytes()))
    });
    let tmp = tempfile::tempdir().unwrap();
    let (home, dir) = (tmp.path().join("home"), tmp.path().join("pack"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = GlobalConfig { modrinth_api: Some(server.url("/mr")), ..Default::default() };
    std::fs::write(home.join("config.toml"), toml::to_string(&cfg).unwrap()).unwrap();
    std::fs::write(dir.join("pack.toml"), format!("[pack]\nname = \"t\"\nminecraft = \"1.20.1\"\nloader = {{ kind = \"vanilla\" }}\n{mods}")).unwrap();
    Rig { l: Launcher::with_home(&home).unwrap(), _tmp: tmp, dir, newer, server }
}

impl Rig {
    /// Key and version of every entry of the lock.
    fn lock(&self) -> Vec<(String, String)> {
        LockFile::load(&self.dir).unwrap().unwrap().entries.into_iter().map(|e| (e.key, e.version_number)).collect()
    }
    fn profile(&self, name: &str) -> Vec<String> {
        let pack = Pack::load(&self.dir).unwrap();
        let lock = LockFile::load(&self.dir).unwrap().unwrap();
        lock.closure(&pack.effective(name).unwrap().top_fingerprints()).into_iter().map(|e| e.filename.clone()).collect()
    }
}

fn is(lock: &[(String, String)], want: &[(&str, &str)]) {
    assert_eq!(lock.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>(), want);
}

#[tokio::test]
async fn versions_stay_until_an_update_is_asked_for() {
    let r = rig("[[mods]]\nid = \"top\"\n");
    r.l.resolve(&r.dir, Default::default()).await.unwrap();
    is(&r.lock(), &[("modrinth:BaseBa01", "1.0"), ("modrinth:TopTop01", "1.0")]);
    r.newer.store(true, Ordering::SeqCst);
    assert_eq!(r.l.resolve(&r.dir, Default::default()).await.unwrap().changed.len(), 0);
    assert_eq!(r.l.check_updates(&r.dir).await.unwrap().len(), 2);

    // A dependency alone, by the name from the address of its page.
    r.l.update(&r.dir, vec!["base".into()]).await.unwrap();
    is(&r.lock(), &[("modrinth:BaseBa01", "2.0"), ("modrinth:TopTop01", "1.0")]);
    r.l.update(&r.dir, vec![]).await.unwrap();
    is(&r.lock(), &[("modrinth:BaseBa01", "2.0"), ("modrinth:TopTop01", "2.0")]);
    assert_eq!(r.l.update(&r.dir, vec!["nothing".into()]).await.unwrap_err().code(), "not_found");

    // A dependency goes with the last one that needs it.
    r.l.pack_remove(&r.dir, None, "TopTop01", true).await.unwrap();
    is(&r.lock(), &[]);
}

/// Somebody who names two things to update means both, also if one needs the other.
#[tokio::test]
async fn a_mod_and_its_dependency_are_updated_together() {
    let r = rig("[[mods]]\nid = \"top\"\n\n[[mods]]\nid = \"other\"\n");
    r.l.resolve(&r.dir, Default::default()).await.unwrap();
    r.newer.store(true, Ordering::SeqCst);
    r.l.update(&r.dir, vec!["top".into()]).await.unwrap();
    is(&r.lock(), &[("modrinth:BaseBa01", "1.0"), ("modrinth:OtherO01", "1.0"), ("modrinth:TopTop01", "2.0")]);

    let r = rig("[[mods]]\nid = \"top\"\n");
    r.l.resolve(&r.dir, Default::default()).await.unwrap();
    r.newer.store(true, Ordering::SeqCst);
    r.l.update(&r.dir, vec!["top".into(), "base".into()]).await.unwrap();
    is(&r.lock(), &[("modrinth:BaseBa01", "2.0"), ("modrinth:TopTop01", "2.0")]);
}

/// Modpacks can hold two files of one project, and a profile another version than the rest.
#[tokio::test]
async fn one_project_in_two_versions() {
    let r = rig("[[mods]]\nid = \"other\"\nversion = \"OtherO001\"\n\n[[mods]]\nid = \"OtherO01\"\nversion = \"2.0\"\n".replace("OtherO001", "Other001").as_str());
    r.newer.store(true, Ordering::SeqCst);
    r.l.resolve(&r.dir, Default::default()).await.unwrap();
    is(&r.lock(), &[("modrinth:OtherO01", "1.0"), ("modrinth:OtherO01#Other002", "2.0")]);

    let r = rig("[[mods]]\nid = \"top\"\n\n[[mods]]\nid = \"base\"\n\n[[profiles.old.mods]]\nid = \"base\"\nversion = \"1.0\"\n");
    r.newer.store(true, Ordering::SeqCst);
    r.l.resolve(&r.dir, Default::default()).await.unwrap();
    assert_eq!(r.profile("default"), ["BaseBa01-2.zip", "TopTop01-2.zip"]);
    assert_eq!(r.profile("old"), ["BaseBa01-1.zip", "TopTop01-2.zip"]);
}

/// Old Forge loads core mods by file name, so a pack can say what a file is called.
#[tokio::test]
async fn a_file_name_of_the_packs_own() {
    let r = rig("[[mods]]\nid = \"other\"\nfilename = \"!first.zip\"\n");
    r.l.resolve(&r.dir, Default::default()).await.unwrap();
    assert_eq!(r.profile("default"), ["!first.zip"]);
}

/// What cannot be resolved changes nothing, and everything that is wrong is said at once.
#[tokio::test]
async fn a_failed_change_is_taken_back() {
    let r = rig("[[mods]]\nid = \"other\"\n");
    r.l.resolve(&r.dir, Default::default()).await.unwrap();
    let before = (std::fs::read(r.dir.join("pack.toml")).unwrap(), r.lock());
    let spec = ModSpec { id: Some("does-not-exist".into()), ..Default::default() };
    let err = r.l.pack_add(&r.dir, None, spec, true).await.unwrap_err();
    assert!(err.code() == "resolve" && err.to_string().contains("does-not-exist"), "{err}");
    assert_eq!((std::fs::read(r.dir.join("pack.toml")).unwrap(), r.lock()), before);

    let r = rig("[[mods]]\nid = \"wrong-one\"\n\n[[mods]]\nid = \"wrong-two\"\n");
    let err = r.l.resolve(&r.dir, Default::default()).await.unwrap_err().to_string();
    assert!(err.contains("wrong-one") && err.contains("wrong-two"), "{err}");
}

/// Modrinth answers 300 requests a minute, and a modpack can have more files than that.
#[tokio::test]
async fn exact_versions_are_fetched_together() {
    let r = rig("[[mods]]\nid = \"top\"\nversion = \"TopTo001\"\ndeps = false\n\n[[mods]]\nid = \"base\"\nversion = \"BaseB001\"\n\n[[mods]]\nid = \"other\"\nversion = \"Other001\"\n");
    r.l.resolve(&r.dir, Default::default()).await.unwrap();
    assert_eq!(r.lock().len(), 3);
    assert_eq!(r.server.requests().len(), 2, "{:?}", r.server.requests());
}

/// Everything that stays is locked, and the loader has an exact version: nobody needs to be asked, and no key.
#[tokio::test]
async fn a_mod_can_be_removed_without_a_network() {
    let r = rig("");
    let id = |n: u32| format!("[[mods]]\nsource = \"curseforge\"\nid = \"{n}\"\nversion = \"{n}00\"\n\n");
    let text = format!("[pack]\nname = \"t\"\nminecraft = \"1.12.2\"\nloader = {{ kind = \"forge\", version = \"14.23.5.2860\" }}\n{}{}", id(1), id(2));
    std::fs::write(r.dir.join("pack.toml"), text).unwrap();
    let pack = Pack::load(&r.dir).unwrap();
    let entries = pack.all_specs().into_iter().map(|s| {
        let (project_id, version_id) = (s.id.clone().unwrap(), s.version_spec().to_string());
        let (key, sha1) = (format!("curseforge:{project_id}"), Some(util::sha1_bytes(project_id.as_bytes())));
        LockEntry { key, source: Source::Curseforge, filename: format!("{project_id}.jar"), project_id, version_id, sha1, requested_by: vec![s.resolution_fingerprint()], ..Default::default() }
    });
    let lock = LockFile { lock_version: LOCK_VERSION, inputs: pack.resolution_inputs(), minecraft: "1.12.2".into(), loader: LoaderKind::Forge, loader_version: "14.23.5.2860".into(), entries: entries.collect() };
    lock.save(&r.dir).unwrap();
    r.l.pack_remove(&r.dir, None, "1", true).await.unwrap();
    assert_eq!(r.lock().iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["curseforge:2"]);
    assert!(r.server.requests().is_empty());
}
