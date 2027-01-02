use std::io::Write;

use super::*;
use crate::config::GlobalConfig;
use crate::pack::schema::{ModKind, Source};
use crate::pack::MANUAL_DIR;
use crate::test_server::Server;

/// An archive; names are written as they are.
fn zip(dir: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
    let path = dir.join(name);
    let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, content) in files {
        z.start_file(*name, stored).unwrap();
        z.write_all(content.as_bytes()).unwrap();
    }
    z.finish().unwrap();
    path
}

/// Take back the note that names are in UTF-8, which many tools never write.
fn without_utf8_flag(path: &Path) {
    let mut b = std::fs::read(path).unwrap();
    for i in 0..b.len() - 10 {
        match &b[i..i + 4] {
            b"PK\x03\x04" => b[i + 7] &= !8,
            b"PK\x01\x02" => b[i + 9] &= !8,
            _ => {}
        }
    }
    std::fs::write(path, b).unwrap();
}

fn launcher(home: &Path, api: Option<&Server>) -> Launcher {
    std::fs::create_dir_all(home).unwrap();
    let cfg = GlobalConfig {
        curseforge_api_key: Some("key".into()),
        curseforge_api: api.map(|s| s.url("/cf")),
        modrinth_api: api.map(|s| s.url("/mr")),
        ..Default::default()
    };
    std::fs::write(home.join("config.toml"), toml::to_string(&cfg).unwrap()).unwrap();
    Launcher::with_home(home).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut v = util::walk_files(dir).unwrap();
    v.sort();
    v
}

const MANIFEST: &str = r#"{"minecraft": {"version": "1.12.2", "modLoaders": [{"id": "forge-14.23.5.2860", "primary": true}], "recommendedRam": 6144},
    "manifestType": "minecraftModpack", "manifestVersion": 1, "name": "Test", "version": null, "author": null, "overrides": "stuff/",
    "files": [{"projectID": 1, "fileID": 11, "required": true}, {"projectID": 2, "fileID": 22, "required": false}]}"#;

/// Packs come from many tools: a folder around everything, a byte order mark, `null` where a text
/// should be, names without a note on their encoding, and now and then a path that leads out of it.
#[tokio::test]
async fn a_curseforge_pack_as_people_zip_them() {
    let tmp = tempfile::tempdir().unwrap();
    let l = launcher(&tmp.path().join("home"), None);
    let file = zip(
        tmp.path(),
        "pack.zip",
        &[
            ("My Pack/manifest.json", &format!("\u{feff}{MANIFEST}")),
            ("My Pack/modlist.html", "<ul></ul>"),
            ("My Pack/stuff/mods/!first [x].jar", "jar"),
            ("My Pack/stuff/config/日本.txt", "text"),
            ("My Pack/stuff\\config\\windows.cfg", "a=1"),
            ("My Pack/stuff/../../evil.txt", "evil"),
        ],
    );
    without_utf8_flag(&file);
    let dest = tmp.path().join("packs/test");
    let r = l.import_pack(&file, &dest, false).await.unwrap();
    assert_eq!((r.name.as_str(), r.minecraft.as_str(), r.loader, r.mods, r.overrides), ("Test", "1.12.2", LoaderKind::Forge, 1, 3));
    assert!(!r.ready && r.todo == ["resolve the pack"], "{r:?}");
    assert!(r.warnings.len() == 1 && r.warnings[0].contains("2 (file 22)"), "{:?}", r.warnings);

    assert_eq!(names(&dest), [".gitignore", "overrides/config/windows.cfg", "overrides/config/日本.txt", "overrides/mods/!first [x].jar", "pack.toml"]);
    assert!(!tmp.path().join("packs/evil.txt").exists() && !tmp.path().join("evil.txt").exists());
    let pack = Pack::load(&dest).unwrap().file;
    assert_eq!(pack.jvm.memory.as_deref(), Some("6144M"));
    assert_eq!((pack.pack.loader.version.as_str(), &pack.pack.version, &pack.pack.description), ("14.23.5.2860", &None, &None));
    let m = &pack.mods[0];
    assert_eq!((m.source, m.id.as_deref(), m.version.as_deref(), m.deps), (Source::Curseforge, Some("1"), Some("11"), Some(false)));

    // A second time it would overwrite what the player changed.
    assert_eq!(l.import_pack(&file, &dest, false).await.unwrap_err().code(), "invalid");
}

#[tokio::test]
async fn a_failed_import_leaves_nothing_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let l = launcher(&tmp.path().join("home"), None);
    let index = |deps: &str, files: &str| format!(r#"{{"formatVersion": 1, "game": "minecraft", "versionId": "1", "name": "x", "files": [{files}], "dependencies": {{"minecraft": "1.20.1"{deps}}}}}"#);
    let out = r#"{"path": "../../start.bat", "hashes": {"sha1": "da39a3ee5e6b4b0d3255bfef95601890afd80709"}, "downloads": ["https://example.com/start.bat"], "fileSize": 0}"#;
    let whole = zip(tmp.path(), "whole.zip", &[("manifest.json", MANIFEST)]);
    let half = tmp.path().join("half.zip");
    std::fs::write(&half, &std::fs::read(&whole).unwrap()[..300]).unwrap();
    for (file, why) in [
        (half, "its download is not complete"),
        (zip(tmp.path(), "other.zip", &[("readme.txt", "hi")]), "is neither a Modrinth .mrpack"),
        (zip(tmp.path(), "lite.zip", &[("manifest.json", &MANIFEST.replace("forge-14", "liteloader-14"))]), "needs the mod loader 'liteloader"),
        (zip(tmp.path(), "rift.mrpack", &[("modrinth.index.json", &index(r#", "rift": "1""#, ""))]), "needs 'rift'"),
        (zip(tmp.path(), "out.mrpack", &[("modrinth.index.json", &index("", out))]), "leads out of the game folder"),
    ] {
        let dest = tmp.path().join("packs/x");
        let err = l.import_pack(&file, &dest, false).await.unwrap_err();
        assert!(err.code() == "invalid" && err.to_string().contains(why), "{}: {err}", file.display());
        assert!(!dest.exists(), "{}", file.display());
    }
}

#[tokio::test]
async fn a_modrinth_pack() {
    let tmp = tempfile::tempdir().unwrap();
    let l = launcher(&tmp.path().join("home"), None);
    let sha = "da39a3ee5e6b4b0d3255bfef95601890afd80709";
    let file = |path: &str, url: &str, env: &str| format!(r#"{{"path": "{path}", "hashes": {{"sha1": "{sha}", "sha512": "x"}}{env}, "downloads": [{url}], "fileSize": 0}}"#);
    let files = [
        file("mods/sodium.jar", r#""https://cdn.modrinth.com/data/AANobbMI/versions/abc123/sodium.jar""#, ""),
        file("mods/server.jar", r#""https://cdn.modrinth.com/data/Server00/versions/s1/server.jar""#, r#", "env": {"client": "unsupported", "server": "required"}"#),
        file("resourcepacks/x.zip", r#""https://example.com/x.zip""#, ""),
        file("config/paxi/datapacks/y.zip", r#""https://cdn.modrinth.com/data/YYYYYYYY/versions/y1/y.zip""#, ""),
        file("mods/gone.jar", "", ""),
    ];
    let index = format!(r#"{{"formatVersion": 1, "game": "minecraft", "versionId": "1", "name": "", "files": [{}], "dependencies": {{"minecraft": "1.20.1", "fabric-loader": "0.16.14"}}}}"#, files.join(", "));
    let archive = zip(
        tmp.path(),
        "x.mrpack",
        &[("modrinth.index.json", &index), ("client-overrides/options.txt", "client"), ("overrides/options.txt", "both"), ("server-overrides/server.properties", "x")],
    );
    let dest = tmp.path().join("packs/x");
    let r = l.import_pack(&archive, &dest, false).await.unwrap();
    assert!(r.warnings.len() == 1 && r.warnings[0].starts_with("mods/gone.jar"), "{:?}", r.warnings);
    assert_eq!(r.name, "Imported pack");
    assert_eq!(names(&dest), [".gitignore", "overrides/options.txt", "pack.toml"]);
    assert_eq!(std::fs::read_to_string(dest.join("overrides/options.txt")).unwrap(), "client");
    let mods = Pack::load(&dest).unwrap().file.mods;
    let what: Vec<_> = mods.iter().map(|m| (m.source, m.id.as_deref(), m.kind.unwrap(), m.filename.as_deref().unwrap(), m.dir.as_deref())).collect();
    assert_eq!(
        what,
        [
            (Source::Modrinth, Some("AANobbMI"), ModKind::Mod, "sodium.jar", None),
            (Source::Url, None, ModKind::Resourcepack, "x.zip", None),
            (Source::Modrinth, Some("YYYYYYYY"), ModKind::Datapack, "y.zip", Some("config/paxi/datapacks")),
        ]
    );
}

/// A file whose author does not allow other programs to download it is named right after the import,
/// with its page, and found by itself once the player has it.
#[tokio::test]
async fn files_to_download_by_hand() {
    let tmp = tempfile::tempdir().unwrap();
    let sha = util::sha1_bytes(b"by hand");
    let answer = format!(
        r#"{{"data": [{{"id": 11, "modId": 1, "displayName": "M 1", "fileName": "M-1.jar", "releaseType": 1, "downloadUrl": null, "fileLength": 7, "hashes": [{{"value": "{sha}", "algo": 1}}]}}]}}"#
    );
    let s = Server::start(move |path, _| match path {
        "/cf/mods/files" => (200, answer.clone().into_bytes()),
        "/cf/mods" => (200, br#"{"data": [{"id": 1, "name": "The Mod", "slug": "the-mod", "classId": 6, "links": {"websiteUrl": "https://www.curseforge.com/minecraft/mc-mods/the-mod"}}]}"#.to_vec()),
        "/mr/version_files" => (200, b"{}".to_vec()),
        _ => (404, vec![]),
    });
    let l = launcher(&tmp.path().join("home"), Some(&s));
    let file = zip(tmp.path(), "pack.zip", &[("manifest.json", MANIFEST)]);
    let dest = tmp.path().join("packs/x");
    let r = l.import_pack(&file, &dest, true).await.unwrap();
    assert!(!r.ready && r.todo.len() == 1, "{r:?}");
    let m = &r.manual_downloads[0];
    assert_eq!((m.name.as_str(), m.filename.as_str(), m.page_url.as_deref()), ("The Mod", "M-1.jar", Some("https://www.curseforge.com/minecraft/mc-mods/the-mod/download/11")));
    assert!(r.todo[0].contains("M-1.jar"), "{}", r.todo[0]);

    // Another file of this name does not count, the right one does whatever its name is.
    let by_hand = dest.join(MANUAL_DIR);
    std::fs::create_dir_all(&by_hand).unwrap();
    std::fs::write(by_hand.join("M-1.jar"), "another").unwrap();
    assert_eq!(l.missing_files(&dest).unwrap().len(), 1);
    std::fs::write(by_hand.join("M-1 (1).jar"), "by hand").unwrap();
    assert_eq!(l.missing_files(&dest).unwrap(), []);
}

/// The pack is there even if its mods cannot be looked up, and what is wrong is said once.
#[tokio::test]
async fn curseforge_refuses_the_key() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Server::start(|_, _| (403, vec![]));
    let l = launcher(&tmp.path().join("home"), Some(&s));
    let file = zip(tmp.path(), "pack.zip", &[("manifest.json", MANIFEST)]);
    let dest = tmp.path().join("packs/x");
    let r = l.import_pack(&file, &dest, true).await.unwrap();
    assert!(!r.ready && r.todo.len() == 1 && r.todo[0].contains("key"), "{r:?}");
    // Only about the optional file.
    assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    assert!(Pack::load(&dest).is_ok());
}
