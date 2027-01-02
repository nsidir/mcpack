use std::io::Read;

use serde_json::{json, Value};

use super::*;
use crate::config::GlobalConfig;
use crate::pack::lock::LOCK_VERSION;
use crate::source::curseforge;
use crate::test_server::Server;
use crate::LoaderKind;

fn sha(text: &str) -> String {
    util::sha1_bytes(text.as_bytes())
}

/// A pack with everything that can be in one: a file from each place, one that overrides replace, settings.
struct Rig {
    tmp: tempfile::TempDir,
    l: Launcher,
    dir: PathBuf,
    _server: Server,
}

/// Both sites know the files "on both" and "replaced"; "cf only" is only on CurseForge and "elsewhere" on neither.
fn rig() -> Rig {
    let server = Server::start(|path, body| match path {
        "/mr/version_files" => {
            let asked: Value = serde_json::from_str(body).unwrap();
            let asked: Vec<&str> = asked["hashes"].as_array().unwrap().iter().filter_map(|h| h.as_str()).collect();
            let known = sha("on both");
            let file = json!({"id": "v", "project_id": "P", "name": "n", "version_number": "1", "version_type": "release", "files": [
                {"hashes": {"sha1": known, "sha512": "512"}, "url": "https://cdn.modrinth.com/data/P/versions/v/b.jar", "filename": "b.jar", "primary": true, "size": 7}]});
            let found: serde_json::Map<String, Value> = asked.iter().filter(|h| **h == known).map(|h| (h.to_string(), file.clone())).collect();
            (200, Value::Object(found).to_string().into_bytes())
        }
        "/cf/fingerprints/432" => {
            let print = curseforge::fingerprint(b"modrinth");
            assert!(body.contains(&print.to_string()), "{body}");
            let file = json!({"id": 77, "modId": 7, "displayName": "m", "fileName": "m.jar", "releaseType": 1, "fileFingerprint": print, "hashes": [{"value": sha("modrinth"), "algo": 1}]});
            (200, json!({"data": {"exactMatches": [{"id": 7, "file": file}]}}).to_string().into_bytes())
        }
        // The files themselves: the content is the last part of the address.
        path => (200, util::percent_decode(util::url_last_segment(path)).into_bytes()),
    });
    let tmp = tempfile::tempdir().unwrap();
    let (home, dir) = (tmp.path().join("home"), tmp.path().join("pack"));
    std::fs::create_dir_all(&home).unwrap();
    let cfg = GlobalConfig { curseforge_api_key: Some("key".into()), curseforge_api: Some(server.url("/cf")), modrinth_api: Some(server.url("/mr")), ..Default::default() };
    std::fs::write(home.join("config.toml"), toml::to_string(&cfg).unwrap()).unwrap();

    let write = |rel: &str, text: &str| {
        util::ensure_parent(&dir.join(rel)).unwrap();
        std::fs::write(dir.join(rel), text).unwrap();
    };
    write(
        "pack.toml",
        r#"
[pack]
name = "My Pack"
version = "3"
minecraft = "1.20.1"
loader = { kind = "forge", version = "47.3.0" }
[jvm]
memory = "5G"
[options]
renderDistance = 8
[config."config/x.json"]
a = 2
[[mods]]
id = "all"
"#,
    );
    write("dev/mine.jar", "mine");
    write("overrides/mods/replaced.jar", "my own version");
    write("overrides/config/x.json", r#"{"a": 1, "b": 1}"#);
    write("run/default/options.txt", "lastServer:secret.example.com\nrenderDistance:12\n");
    let pack = Pack::load(&dir).unwrap();
    let asked = pack.effective("default").unwrap().top_fingerprints();
    let entry = |source: Source, project: &str, version: &str, filename: &str, content: &str| LockEntry {
        key: format!("{}:{project}", source.as_str()),
        source,
        project_id: project.into(),
        version_id: version.into(),
        name: filename.into(),
        filename: filename.into(),
        url: Some(server.url(&format!("/{}", content.replace(' ', "%20")))),
        sha1: Some(sha(content)),
        size: Some(content.len() as u64),
        requested_by: asked.clone(),
        ..Default::default()
    };
    let entries = vec![
        entry(Source::Modrinth, "AAbb", "v1", "m.jar", "modrinth"),
        entry(Source::Curseforge, "1", "11", "!b.jar", "on both"),
        entry(Source::Curseforge, "2", "22", "c.jar", "cf only"),
        entry(Source::Url, "u.jar", "", "u.jar", "elsewhere"),
        entry(Source::Modrinth, "CCdd", "v2", "replaced.jar", "replaced"),
        LockEntry { url: None, sha1: None, size: None, path: Some("dev/mine.jar".into()), ..entry(Source::File, "dev/mine.jar", "", "mine.jar", "mine") },
    ];
    let lock = LockFile {
        lock_version: LOCK_VERSION,
        inputs: pack.resolution_inputs(),
        minecraft: "1.20.1".into(),
        loader: LoaderKind::Forge,
        loader_version: "47.3.0".into(),
        entries,
    };
    lock.save(&dir).unwrap();
    Rig { l: Launcher::with_home(&home).unwrap(), dir, tmp, _server: server }
}

/// The index of an archive, and its other files with their content.
fn open(path: &str, index: &str) -> (Value, BTreeMap<String, String>) {
    let mut z = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut files = BTreeMap::new();
    for i in 0..z.len() {
        let mut f = z.by_index(i).unwrap();
        let mut text = String::new();
        f.read_to_string(&mut text).unwrap();
        files.insert(f.name().to_string(), text);
    }
    (serde_json::from_str(&files.remove(index).unwrap()).unwrap(), files)
}

fn check_overrides(files: &BTreeMap<String, String>) {
    let names: Vec<&str> = files.keys().map(|n| n.strip_prefix("overrides/").unwrap()).collect();
    assert_eq!(names, ["config/x.json", "mods/mine.jar", "mods/replaced.jar", "options.txt"]);
    // As the game gets them: the config with the pack's changes, the file that replaces a download.
    assert_eq!(serde_json::from_str::<Value>(&files["overrides/config/x.json"]).unwrap(), json!({"a": 2, "b": 1}));
    assert_eq!(files["overrides/mods/replaced.jar"], "my own version");
    // Where the author plays is nobody's business.
    assert!(files["overrides/options.txt"].contains("renderDistance:8") && !files["overrides/options.txt"].contains("secret"), "{:?}", files["overrides/options.txt"]);
}

#[tokio::test]
async fn mrpack() {
    let r = rig();
    let report = r.l.export_pack(&r.dir, "default", PackFormat::Mrpack, Some(r.tmp.path())).await.unwrap();
    assert!(report.path.ends_with("My_Pack-default.mrpack"), "{}", report.path);
    let (index, files) = open(&report.path, "modrinth.index.json");
    check_overrides(&files);
    assert_eq!(index["dependencies"], json!({"minecraft": "1.20.1", "forge": "47.3.0"}));
    let listed: BTreeMap<&str, &str> = index["files"].as_array().unwrap().iter().map(|f| (f["path"].as_str().unwrap(), f["downloads"][0].as_str().unwrap())).collect();
    assert_eq!(listed.keys().copied().collect::<Vec<_>>(), ["mods/!b.jar", "mods/m.jar", "mods/u.jar"]);
    // The same file as on CurseForge, but from Modrinth.
    assert_eq!(listed["mods/!b.jar"], "https://cdn.modrinth.com/data/P/versions/v/b.jar");
    assert!(index["files"].as_array().unwrap().iter().all(|f| f["hashes"]["sha1"].is_string() && f["hashes"]["sha512"].is_string() && f["fileSize"].as_u64() > Some(0)));
    assert!(report.warnings.len() == 1 && report.warnings[0].contains("c.jar"), "{:?}", report.warnings);

    // What was exported can be imported again.
    let back = r.l.import_pack(Path::new(&report.path), &r.tmp.path().join("back"), false).await.unwrap();
    assert_eq!((back.name.as_str(), back.mods, back.overrides), ("My Pack", 3, 4));
}

#[tokio::test]
async fn curseforge_zip() {
    let r = rig();
    let out = r.tmp.path().join("out/x.zip");
    let report = r.l.export_pack(&r.dir, "default", PackFormat::Curseforge, Some(&out)).await.unwrap();
    assert_eq!(report.path, out.display().to_string());
    let (manifest, files) = open(&report.path, "manifest.json");
    check_overrides(&files);
    assert_eq!(manifest["minecraft"], json!({"version": "1.20.1", "modLoaders": [{"id": "forge-47.3.0", "primary": true}], "recommendedRam": 5120}));
    let mut listed: Vec<(u64, u64)> = manifest["files"].as_array().unwrap().iter().map(|f| (f["projectID"].as_u64().unwrap(), f["fileID"].as_u64().unwrap())).collect();
    listed.sort();
    // 7/77 is the file from Modrinth, which CurseForge knows by its fingerprint.
    assert_eq!(listed, [(1, 11), (2, 22), (7, 77)]);
    assert!(report.warnings.len() == 1 && report.warnings[0].contains("u.jar"), "{:?}", report.warnings);
}
