//! Install a Minecraft version (+ loader): version JSON, client jar, libraries, assets, natives, Java.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::error::{Error, IoContext, Result};
use crate::http::{DownloadItem, DownloadStats};
use crate::meta::java;
use crate::meta::loader::{self, LoaderKind};
use crate::meta::mojang::{self, AssetIndex, AssetObject, VersionJson, VersionManifest};
use crate::meta::Platform;
use crate::process::FileLock;
use crate::util;
use crate::Ctx;

pub mod forge;
mod log4j;

/// Everything needed to build a launch command.
#[derive(Debug, Clone)]
pub struct GameInstall {
    pub version: VersionJson,
    pub client_jar: PathBuf,
    pub libraries_dir: PathBuf,
    pub classpath: Vec<PathBuf>,
    pub natives_dir: PathBuf,
    pub assets_root: PathBuf,
    pub assets_index: String,
    pub java: PathBuf,
    pub java_major: Option<u32>,
    pub minecraft: String,
    pub loader: LoaderKind,
    pub loader_version: String,
    /// Pre-1.6 versions read sounds and other assets from `<game dir>/resources`: this is the
    /// asset tree to mirror there at launch.
    pub legacy_resources: Option<PathBuf>,
    /// Files to place in the game directory at launch: (cached file, path relative to the game dir).
    pub game_dir_files: Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallSummary {
    pub version_id: String,
    pub minecraft: String,
    pub loader: LoaderKind,
    pub loader_version: String,
    pub java: String,
    pub java_major: Option<u32>,
    pub libraries: usize,
    pub downloads: DownloadStats,
    /// Settings that could not be followed, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// What an installed version needs to start, kept to check only what changed since.
const VERIFIED: &str = ".mcpack-verified";
const EXTRACTED: &str = ".mcpack-extracted";
/// How long to wait for another mcpack process that installs the same version.
const INSTALL_PATIENCE: Duration = Duration::from_secs(1800);

async fn version_manifest(ctx: &Ctx, refresh: bool) -> Result<VersionManifest> {
    let path = ctx.paths.meta().join("version_manifest_v2.json");
    let cached = || serde_json::from_slice::<VersionManifest>(&std::fs::read(&path).ok()?).ok();
    let fresh = util::modified_ms(&path).is_some_and(|t| util::now_millis().abs_diff(t) < 6 * 3_600_000);
    if let Some(m) = cached().filter(|_| fresh && !refresh) {
        return Ok(m);
    }
    let answer = async {
        let bytes = ctx.http.bytes(mojang::VERSION_MANIFEST_URL).await?;
        // Only a list that can be read takes the place of the last good one.
        let m: VersionManifest = serde_json::from_slice(&bytes)?;
        util::write_atomic(&path, &bytes)?;
        Ok(m)
    };
    answer.await.or_else(|e: Error| {
        let m = cached().ok_or(e)?;
        tracing::warn!("Mojang's list of versions cannot be read now; using the last one");
        Ok(m)
    })
}

/// List Minecraft versions (`release` only unless `include_snapshots`).
pub async fn list_minecraft_versions(ctx: &Ctx, include_snapshots: bool) -> Result<Vec<String>> {
    let m = version_manifest(ctx, false).await?;
    Ok(m.versions
        .into_iter()
        .filter(|v| include_snapshots || v.kind == "release")
        .map(|v| v.id)
        .collect())
}

async fn vanilla_json(ctx: &Ctx, mc: &str) -> Result<VersionJson> {
    let path = ctx.paths.versions().join(mc).join(format!("{mc}.json"));
    if path.exists() {
        let text = std::fs::read_to_string(&path).ctx(&path)?;
        if let Ok(v) = serde_json::from_str(&text) {
            return Ok(v);
        }
    }
    let mut manifest = version_manifest(ctx, false).await?;
    if !manifest.versions.iter().any(|v| v.id == mc) {
        manifest = version_manifest(ctx, true).await?;
    }
    let entry = manifest
        .versions
        .iter()
        .find(|v| v.id == mc)
        .ok_or_else(|| Error::NotFound(format!("Minecraft version {mc}")))?;
    ctx.http
        .download(&DownloadItem { url: entry.url.clone(), dest: path.clone(), sha1: entry.sha1.clone(), size: None })
        .await?;
    let text = std::fs::read_to_string(&path).ctx(&path)?;
    Ok(serde_json::from_str(&text)?)
}

/// The program of a dedicated server.
pub(crate) async fn server_jar(ctx: &Ctx, mc: &str) -> Result<mojang::Artifact> {
    let v = vanilla_json(ctx, mc).await?;
    v.downloads.and_then(|d| d.server).ok_or_else(|| Error::NotFound(format!("a server for Minecraft {mc}")))
}

/// Mojang changes version files now and then (newer libraries for old versions), and a damaged one may
/// still be readable: when theirs is another one, it is downloaded again the next time it is needed.
async fn refresh_vanilla_json(ctx: &Ctx, mc: &str) {
    let path = ctx.paths.versions().join(mc).join(format!("{mc}.json"));
    let Ok(manifest) = version_manifest(ctx, true).await else { return };
    let Some(entry) = manifest.versions.iter().find(|v| v.id == mc) else { return };
    if entry.sha1.is_none() || util::sha1_file(&path).ok() == entry.sha1 {
        return;
    }
    let (new, url) = (util::temp_sibling(&path, "new"), entry.url.clone());
    let got = ctx.http.download(&DownloadItem { url, dest: new.clone(), sha1: entry.sha1.clone(), size: None }).await;
    if let Err(e) = got.and_then(|_| util::replace_file(&new, &path)) {
        tracing::warn!("cannot renew {}: {e}", path.display());
        let _ = std::fs::remove_file(new);
    }
}

async fn loader_json(ctx: &Ctx, kind: LoaderKind, mc: &str, loader_version: &str) -> Result<VersionJson> {
    if kind.is_forge_like() {
        return forge::loader_json(ctx, kind, mc, loader_version).await;
    }
    let id = format!("{}-{}-{}", kind.as_str(), loader_version, mc);
    let path = ctx.paths.versions().join(&id).join(format!("{id}.json"));
    if path.exists() {
        let text = std::fs::read_to_string(&path).ctx(&path)?;
        if let Ok(v) = serde_json::from_str(&text) {
            return Ok(v);
        }
    }
    let v = loader::profile_json(&ctx.http, kind, mc, loader_version).await?;
    util::write_atomic(&path, serde_json::to_string_pretty(&v)?.as_bytes())?;
    Ok(v)
}

/// Resolve the merged version JSON for (mc, loader).
pub async fn version_json(ctx: &Ctx, mc: &str, kind: LoaderKind, loader_version: &str) -> Result<VersionJson> {
    let vanilla = vanilla_json(ctx, mc).await?;
    if kind == LoaderKind::Vanilla {
        return Ok(vanilla);
    }
    let child = loader_json(ctx, kind, mc, loader_version).await?;
    Ok(mojang::merge_versions(&vanilla, &child))
}

/// Download everything and return launch inputs. `verify`: read all files again, instead of trusting
/// those that were good before.
pub async fn install(
    ctx: &Ctx,
    mc: &str,
    kind: LoaderKind,
    loader_version: &str,
    java_of_pack: Option<&str>,
    verify: bool,
    progress: &(dyn Fn(&str, Option<f64>, String) + Sync),
) -> Result<(GameInstall, InstallSummary)> {
    progress("download", Some(0.0), format!("Minecraft {mc} metadata"));
    if verify {
        refresh_vanilla_json(ctx, mc).await;
    }
    let version = version_json(ctx, mc, kind, loader_version).await?;
    let p = &ctx.platform;
    let mut items = Vec::new();

    // Client jar.
    let client = version
        .downloads
        .as_ref()
        .map(|d| d.client.clone())
        .ok_or_else(|| Error::Launch(format!("version {mc} has no client download")))?;
    let vanilla_jar = ctx.paths.versions().join(mc).join(format!("{mc}.jar"));
    items.push(DownloadItem { url: client.url.clone(), dest: vanilla_jar.clone(), sha1: client.sha1.clone(), size: client.size });
    // Forge 1.17+ / NeoForge leave `${version_name}.jar` off their module path (it is the
    // unpatched game), so the classpath copy must carry that name.
    let client_jar = if kind.is_forge_like() {
        ctx.paths.versions().join(forge::version_id(kind, mc, loader_version)).join(format!("{}.jar", version.id))
    } else {
        vanilla_jar.clone()
    };

    // Libraries.
    let mut classpath = Vec::new();
    let mut natives_jars = Vec::new();
    let mut local_only = Vec::new();
    for lib in &version.libraries {
        for f in lib.files(p)? {
            let dest = ctx.paths.libraries().join(&f.path);
            if f.url.is_empty() {
                local_only.push(dest.clone());
            } else {
                items.push(DownloadItem { url: f.url.clone(), dest: dest.clone(), sha1: f.sha1.clone(), size: f.size });
            }
            if f.extract_natives {
                natives_jars.push(dest);
            } else {
                if f.name.contains(":natives-") {
                    natives_jars.push(dest.clone());
                }
                if !classpath.contains(&dest) {
                    classpath.push(dest);
                }
            }
        }
    }
    classpath.push(client_jar.clone());
    // Tools the Forge/NeoForge installer runs (only until they have run once).
    if kind.is_forge_like() {
        for lib in forge::processor_libraries(ctx, kind, mc, loader_version, verify)? {
            for f in lib.files(p)? {
                if !f.url.is_empty() {
                    items.push(DownloadItem { url: f.url, dest: ctx.paths.libraries().join(&f.path), sha1: f.sha1, size: f.size });
                }
            }
        }
    }

    // Asset index.
    let idx_ref = version
        .asset_index
        .clone()
        .ok_or_else(|| Error::Launch(format!("version {mc} has no asset index")))?;
    let idx_path = ctx.paths.assets().join("indexes").join(format!("{}.json", idx_ref.id));
    ctx.http
        .download(&DownloadItem { url: idx_ref.url.clone(), dest: idx_path.clone(), sha1: idx_ref.sha1.clone(), size: idx_ref.size })
        .await?;
    let idx_text = std::fs::read_to_string(&idx_path).ctx(&idx_path)?;
    let index: AssetIndex = serde_json::from_str(&idx_text)?;
    let stored = |obj: &AssetObject| ctx.paths.assets().join("objects").join(&obj.hash[..2]).join(&obj.hash);
    for (name, obj) in &index.objects {
        if !util::is_sha1(&obj.hash) {
            return Err(Error::Launch(format!("the list of game assets is damaged ({name} has the hash '{}'); `repair` the pack", obj.hash)));
        }
        items.push(DownloadItem {
            url: format!("{}/{}/{}", mojang::RESOURCES_URL, &obj.hash[..2], obj.hash),
            dest: stored(obj),
            sha1: Some(obj.hash.clone()),
            size: Some(obj.size),
        });
    }

    tracing::info!(files = items.len(), "checking game files");
    let step = (items.len() / 100).max(1);
    // Hashing thousands of files at every launch takes longer than anything else in it. Once all of
    // them were good, only files that changed since are read again.
    let marker = ctx.paths.versions().join(&version.id).join(VERIFIED);
    let started = std::time::SystemTime::now();
    let wanted = util::fingerprint(&items.iter().map(|i| (i.dest.display().to_string(), &i.sha1, i.size)).collect::<Vec<_>>());
    let trusted_since = (!verify && std::fs::read_to_string(&marker).ok().as_deref() == Some(wanted.as_str()))
        .then(|| std::fs::metadata(&marker).and_then(|m| m.modified()).ok())
        .flatten();
    let stats = ctx
        .http
        .download_all_with(items, trusted_since, &|done, total| {
            if done % step == 0 || done == total {
                progress("download", Some(done as f64 / total.max(1) as f64), format!("game files {done}/{total}"));
            }
        })
        .await?;
    util::write_atomic(&marker, wanted.as_bytes())?;
    // Files that change while we look at them count as changed since.
    let _ = std::fs::File::options().write(true).open(&marker).and_then(|f| f.set_modified(started));

    // Legacy virtual assets.
    let mut legacy_resources = None;
    if index.is_virtual || index.map_to_resources {
        let vroot = ctx.paths.assets().join("virtual").join(&idx_ref.id);
        for (name, obj) in &index.objects {
            let Some(name) = util::archive_path(name) else { continue };
            let dest = vroot.join(name);
            if !dest.exists() {
                util::link_or_copy(&stored(obj), &dest)?;
            }
        }
        if index.map_to_resources {
            legacy_resources = Some(vroot);
        }
    }

    if client_jar != vanilla_jar {
        let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
        let fresh = !verify && size(&client_jar) == size(&vanilla_jar);
        if !fresh {
            let _ = std::fs::remove_file(&client_jar);
            util::link_or_copy(&vanilla_jar, &client_jar)?;
        }
    }

    // From here on, a second mcpack process that installs the same version would get in the way.
    let lock = ctx.paths.home.join("locks").join(format!("install-{}.lock", util::safe_component(&version.id)));
    let _lock = FileLock::wait(&lock, INSTALL_PATIENCE, || progress("install", None, "waiting for another mcpack program that installs this version".into()))
        .await
        .map_err(|e| Error::io(&lock, e))?;

    for lib in &mut classpath {
        *lib = log4j::safe_library(lib, &ctx.paths.cache().join("patched"))?;
    }

    // Natives.
    let natives_dir = ctx.paths.natives().join(&version.id);
    extract_natives(&natives_jars, &natives_dir, p, verify)?;

    // Java.
    progress("java", None, "preparing Java runtime".into());
    let mut warnings = Vec::new();
    let (java, java_major) = select_java(ctx, &version, java_of_pack, verify, &mut warnings).await?;
    progress("java", Some(1.0), format!("Java {}", java_major.map(|m| m.to_string()).unwrap_or_else(|| "?".into())));

    let game_dir_files = Vec::new();
    if kind.is_forge_like() {
        forge::run_processors(ctx, kind, mc, loader_version, &java, &vanilla_jar, verify, progress).await?;
    }
    if let Some(missing) = local_only.iter().find(|p| !p.exists()) {
        return Err(Error::Launch(format!(
            "{} {loader_version} install is incomplete: {} is missing",
            kind.display(),
            missing.display()
        )));
    }

    let summary = InstallSummary {
        version_id: version.id.clone(),
        minecraft: mc.to_string(),
        loader: kind,
        loader_version: loader_version.to_string(),
        java: java.display().to_string(),
        java_major,
        libraries: classpath.len(),
        downloads: stats,
        warnings,
    };
    Ok((
        GameInstall {
            version,
            client_jar,
            libraries_dir: ctx.paths.libraries(),
            classpath,
            natives_dir,
            assets_root: ctx.paths.assets(),
            assets_index: idx_ref.id,
            java,
            java_major,
            minecraft: mc.to_string(),
            loader: kind,
            loader_version: loader_version.to_string(),
            legacy_resources,
            game_dir_files,
        },
        summary,
    ))
}

/// The Java to run a version with: the one this pack or the settings name, if it can be used, else the
/// one Mojang made for it, else one of this computer.
async fn select_java(ctx: &Ctx, version: &VersionJson, of_pack: Option<&str>, verify: bool, warnings: &mut Vec<String>) -> Result<(PathBuf, Option<u32>)> {
    // Versions that do not say what they need are older than Java 9.
    let required = version.java_version.as_ref().map_or(8, |j| j.major_version);
    if let Some(j) = of_pack.filter(|j| !j.trim().is_empty()) {
        // Asked for by this pack (some old versions run on a new Java with the right mods), so it is
        // this one or none.
        let path = java::executable(j);
        let Some(major) = java::detect_major(&path).await else {
            return Err(Error::Launch(format!("jvm.java of this pack is {j}, which is not a working Java; give the java program itself (…/bin/java), or remove the setting")));
        };
        if major < required {
            return Err(Error::Launch(format!("jvm.java of this pack is {j}, which is Java {major}; this version of Minecraft needs Java {required}")));
        }
        return Ok((path, Some(major)));
    }
    if let Some(j) = ctx.cfg().java_path.filter(|j| !j.trim().is_empty()) {
        // Meant for all packs, but no Java fits them all.
        let path = java::executable(&j);
        match java::detect_major(&path).await {
            Some(m) if java::fits(required, m) => return Ok((path, Some(m))),
            Some(m) => warnings.push(format!("java_path in the settings is Java {m}, but this version of Minecraft needs Java {required}; Mojang's Java {required} is used instead")),
            None => warnings.push(format!("java_path in the settings ({j}) is not a working Java; Mojang's Java {required} is used instead")),
        }
    }
    let component = version.java_version.as_ref().map_or("jre-legacy", |j| j.component.as_str());
    let e = match java::ensure_runtime(&ctx.http, &ctx.paths.java(), component, &ctx.platform, verify).await {
        Ok(exe) => return Ok((exe, Some(required))),
        Err(e) => e,
    };
    tracing::warn!("Mojang's Java runtime {component} cannot be installed: {e}");
    for path in java::of_this_computer() {
        if let Some(major) = java::detect_major(&path).await.filter(|m| java::fits(required, *m)) {
            warnings.push(format!("Mojang's Java {required} cannot be installed ({e}); using {} (Java {major})", path.display()));
            return Ok((path, Some(major)));
        }
    }
    Err(Error::Launch(format!("no Java {required}, which this version of Minecraft needs: Mojang's cannot be installed ({e}), and this computer has none. Try again, or install Java {required} and name it in jvm.java")))
}

fn extract_natives(jars: &[PathBuf], dir: &Path, p: &Platform, verify: bool) -> Result<()> {
    let marker = dir.join(EXTRACTED);
    let sig = util::fingerprint(&jars.iter().map(|p| p.display().to_string()).collect::<Vec<_>>());
    if !verify && std::fs::read_to_string(&marker).ok().as_deref() == Some(sig.as_str()) {
        return Ok(());
    }
    util::ensure_dir(dir)?;
    for jar in jars {
        let f = std::fs::File::open(jar).ctx(jar)?;
        let mut zip = zip::ZipArchive::new(f)?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.name().to_string();
            if entry.is_dir() || name.starts_with("META-INF") || !is_native(&name, p) {
                continue;
            }
            let dest = dir.join(Path::new(&name).file_name().unwrap_or_default());
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).ctx(jar)?;
            // A running game has its libraries open, which is fine as long as they are the same.
            if let Err(e) = std::fs::write(&dest, &buf) {
                if std::fs::read(&dest).ok().as_deref() != Some(buf.as_slice()) {
                    return Err(Error::io(&dest, e));
                }
            }
        }
    }
    util::write_atomic(&marker, sig.as_bytes())
}

/// A library for this computer. Those for other processors have the same names, in other folders
/// (`windows/arm64/org/lwjgl/lwjgl.dll`).
fn is_native(name: &str, p: &Platform) -> bool {
    const PROCESSORS: &[&str] = &["x64", "x86", "arm64", "arm32", "aarch64", "riscv64", "ppc64le"];
    let ours: &[&str] = match p.arch {
        "aarch64" => &["arm64", "aarch64"],
        "x86" => &["x86"],
        _ => &["x64"],
    };
    let lower = name.to_ascii_lowercase();
    let library = [".dll", ".so", ".dylib", ".jnilib"].iter().any(|e| lower.ends_with(e));
    library && !lower.split('/').any(|dir| PROCESSORS.contains(&dir) && !ours.contains(&dir))
}

/// Mirror pre-1.6 assets into `<game dir>/resources` (hard links; only missing files).
pub fn link_legacy_resources(inst: &GameInstall, game_dir: &Path) -> Result<()> {
    for (src, rel) in &inst.game_dir_files {
        let dest = game_dir.join(rel);
        if !dest.exists() {
            util::link_or_copy(src, &dest)?;
        }
    }
    let Some(root) = &inst.legacy_resources else { return Ok(()) };
    let target = game_dir.join("resources");
    for rel in util::walk_files(root)? {
        let dest = target.join(&rel);
        if !dest.exists() {
            util::link_or_copy(&root.join(&rel), &dest)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// An installed 1.12.2 that exists only on paper.
    pub(crate) fn fake_install() -> GameInstall {
        let version: VersionJson = serde_json::from_value(serde_json::json!({
            "id": "1.12.2", "type": "release", "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name} --version ${version_name} --gameDir ${game_directory} --assetsDir ${assets_root} --assetIndex ${assets_index_name} --uuid ${auth_uuid} --accessToken ${auth_access_token} --userType ${user_type} --versionType ${version_type}",
        }))
        .unwrap();
        GameInstall {
            version,
            client_jar: "client.jar".into(),
            libraries_dir: "libraries".into(),
            classpath: vec!["a.jar".into(), "client.jar".into()],
            natives_dir: "natives".into(),
            assets_root: "assets".into(),
            assets_index: "1.12".into(),
            java: "java".into(),
            java_major: Some(8),
            minecraft: "1.12.2".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
            legacy_resources: None,
            game_dir_files: vec![],
        }
    }

    #[test]
    fn natives_of_this_processor() {
        let tmp = tempfile::tempdir().unwrap();
        let jar = tmp.path().join("n.jar");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&jar).unwrap());
        for (name, body) in [
            ("windows/x64/org/lwjgl/lwjgl.dll", "x64"),
            ("windows/arm64/org/lwjgl/lwjgl.dll", "arm64"),
            ("windows/x86/org/lwjgl/lwjgl.dll", "x86"),
            ("OpenAL64.dll", "old"),
            ("META-INF/evil.dll", "no"),
            ("readme.txt", "no"),
        ] {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        for (arch, want) in [("x86_64", "x64"), ("aarch64", "arm64"), ("x86", "x86")] {
            let dir = tmp.path().join(arch);
            let p = Platform { os: "windows", arch };
            extract_natives(std::slice::from_ref(&jar), &dir, &p, false).unwrap();
            assert_eq!(std::fs::read_to_string(dir.join("lwjgl.dll")).unwrap(), want);
            assert_eq!(std::fs::read_to_string(dir.join("OpenAL64.dll")).unwrap(), "old");
            assert!(!dir.join("evil.dll").exists() && !dir.join("readme.txt").exists());
        }
        // Nothing is marked as done when a file could not be written.
        let dir = tmp.path().join("blocked");
        std::fs::create_dir_all(dir.join("lwjgl.dll")).unwrap();
        assert!(extract_natives(&[jar], &dir, &Platform { os: "windows", arch: "x86_64" }, false).is_err());
        assert!(!dir.join(EXTRACTED).exists());
    }

    /// A stand-in for a Java that says which version it is.
    #[cfg(unix)]
    fn fake_java(dir: &Path, name: &str, version: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join(name).join("bin").join("java");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, format!("#!/bin/sh\necho 'openjdk version \"{version}\"' >&2\n")).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        exe.display().to_string()
    }

    /// A Java in the settings is for all packs: one that does not fit must not break the others.
    #[cfg(unix)]
    #[tokio::test]
    async fn which_java() {
        let tmp = tempfile::tempdir().unwrap();
        let l = crate::Launcher::with_home(tmp.path().join("home")).unwrap();
        let ctx = l.ctx();
        let (j8, j21) = (fake_java(tmp.path(), "8", "1.8.0_402"), fake_java(tmp.path(), "21", "21.0.3"));
        // Mojang's Java 8 is there.
        let mojang = java::java_exe(&ctx.paths.java().join("jre-legacy"), &ctx.platform);
        std::fs::create_dir_all(mojang.parent().unwrap()).unwrap();
        std::fs::write(&mojang, "").unwrap();
        std::fs::write(ctx.paths.java().join("jre-legacy").join(java::COMPLETE), "8").unwrap();
        let mut version = fake_install().version;
        version.java_version = Some(crate::meta::mojang::JavaVersionRef { component: "jre-legacy".into(), major_version: 8 });

        let pick = |version: VersionJson, of_pack: Option<String>| async move {
            let mut w = vec![];
            select_java(ctx, &version, of_pack.as_deref(), false, &mut w).await.map(|(p, m)| (p.display().to_string(), m, w))
        };
        let set = |java: &str| ctx.config.write().unwrap().java_path = Some(java.into());
        let ours = mojang.display().to_string();
        assert_eq!(pick(version.clone(), None).await.unwrap(), (ours.clone(), Some(8), vec![]));
        set(&j21);
        let (path, _, w) = pick(version.clone(), None).await.unwrap();
        assert!(path == ours && w[0].contains("Java 21"), "{path} {w:?}");
        set("/nowhere/java");
        let (path, _, w) = pick(version.clone(), None).await.unwrap();
        assert!(path == ours && w[0].contains("not a working Java"), "{path} {w:?}");
        set(&j8);
        assert_eq!(pick(version.clone(), None).await.unwrap(), (j8.clone(), Some(8), vec![]));
        // What the pack itself says is followed, or explained.
        let folder = tmp.path().join("21").display().to_string();
        assert_eq!(pick(version.clone(), Some(format!("\"{folder}\""))).await.unwrap(), (j21.clone(), Some(21), vec![]));
        assert!(pick(version.clone(), Some("/nowhere/java".into())).await.unwrap_err().to_string().contains("jvm.java"));
        version.java_version = Some(crate::meta::mojang::JavaVersionRef { component: "java-runtime-gamma".into(), major_version: 17 });
        assert!(pick(version, Some(j8)).await.unwrap_err().to_string().contains("needs Java 17"));
    }
}
