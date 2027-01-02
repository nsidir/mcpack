//! Mojang-provided Java runtimes (same ones the official launcher uses).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::Platform;
use crate::error::{Error, Result};
use crate::http::{DownloadItem, Http};
use crate::{process, util};

/// In the folder of a runtime that is complete.
pub(crate) const COMPLETE: &str = ".mcpack-complete";

pub const JAVA_ALL_URL: &str =
    "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

#[derive(Debug, Deserialize)]
struct RuntimeEntry {
    manifest: RuntimeManifestRef,
    version: RuntimeVersion,
}

#[derive(Debug, Deserialize)]
struct RuntimeManifestRef {
    url: String,
}

#[derive(Debug, Deserialize)]
struct RuntimeVersion {
    name: String,
}

#[derive(Debug, Deserialize)]
struct RuntimeManifest {
    files: BTreeMap<String, RuntimeFile>,
}

#[derive(Debug, Deserialize)]
struct RuntimeFile {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    executable: bool,
    #[serde(default)]
    downloads: Option<RuntimeDownloads>,
    #[serde(default)]
    target: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RuntimeDownloads {
    raw: RawDownload,
}

#[derive(Debug, Deserialize)]
struct RawDownload {
    sha1: String,
    size: u64,
    url: String,
}

/// Java executable path inside an installed runtime directory.
pub fn java_exe(runtime_dir: &Path, p: &Platform) -> PathBuf {
    match p.os {
        "windows" => runtime_dir.join("bin").join("java.exe"),
        "osx" => runtime_dir.join("jre.bundle/Contents/Home/bin/java"),
        _ => runtime_dir.join("bin").join("java"),
    }
}

/// Ensure Mojang runtime `component` (e.g. `java-runtime-delta`) is installed; returns java executable.
/// With `verify` the files of one that is there are read again, if Mojang's list can be had.
pub async fn ensure_runtime(http: &Http, java_root: &Path, component: &str, p: &Platform, verify: bool) -> Result<PathBuf> {
    let exe = java_exe(&java_root.join(component), p);
    let there = java_root.join(component).join(COMPLETE).exists() && exe.exists();
    if there && !verify {
        return Ok(exe);
    }
    match download_runtime(http, java_root, component, p).await {
        Err(e) if there => {
            tracing::warn!("cannot check the Java runtime {component}: {e}");
            Ok(exe)
        }
        done => done,
    }
}

async fn download_runtime(http: &Http, java_root: &Path, component: &str, p: &Platform) -> Result<PathBuf> {
    let dir = java_root.join(component);
    let marker = dir.join(COMPLETE);
    let exe = java_exe(&dir, p);
    let all: BTreeMap<String, BTreeMap<String, Vec<RuntimeEntry>>> = http.json(JAVA_ALL_URL).await?;
    let keys = p.java_runtime_keys();
    let entry = keys
        .iter()
        .find_map(|k| all.get(*k)?.get(component)?.first())
        .ok_or_else(|| Error::NotFound(format!("Mojang java runtime {component} for {} on {}", p.os, p.arch)))?;
    let manifest: RuntimeManifest = http.json(&entry.manifest.url).await?;
    let mut items = Vec::new();
    let mut executables = Vec::new();
    let mut links = Vec::new();
    for (path, f) in &manifest.files {
        let Some(path) = util::archive_path(path) else { continue };
        let dest = dir.join(path);
        match f.kind.as_str() {
            "directory" => util::ensure_dir(&dest)?,
            "file" => {
                if let Some(d) = &f.downloads {
                    items.push(DownloadItem {
                        url: d.raw.url.clone(),
                        dest: dest.clone(),
                        sha1: Some(d.raw.sha1.clone()),
                        size: Some(d.raw.size),
                    });
                    if f.executable {
                        executables.push(dest);
                    }
                }
            }
            "link" => {
                if let Some(t) = &f.target {
                    links.push((dest, t.clone()));
                }
            }
            _ => {}
        }
    }
    tracing::info!(component, files = items.len(), "installing java runtime");
    http.download_all(items).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for e in &executables {
            let _ = std::fs::set_permissions(e, std::fs::Permissions::from_mode(0o755));
        }
        for (dest, target) in &links {
            let _ = std::fs::remove_file(dest);
            let _ = std::os::unix::fs::symlink(target, dest);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (&executables, &links);
    }
    util::write_atomic(&marker, entry.version.name.as_bytes())?;
    Ok(exe)
}

/// Can a version that was made for Java `required` be given this one, when nobody asked for it in
/// particular? Mods and loaders from before Java 16 rely on insides of Java that are closed since.
pub fn fits(required: u32, major: u32) -> bool {
    major == required || (required >= 16 && major > required)
}

/// The java program that a person means by a path: the program, or the folder of a Java.
pub fn executable(text: &str) -> PathBuf {
    let text = text.trim().trim_matches(['"', '\'']);
    let path = match text.strip_prefix("~/").zip(dirs::home_dir()) {
        Some((rest, home)) => home.join(rest),
        None => PathBuf::from(text),
    };
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    if path.is_dir() {
        let inside = [path.join("bin").join(exe), path.join(exe), path.join("Contents/Home/bin").join(exe)];
        return inside.into_iter().find(|p| p.is_file()).unwrap_or(path);
    }
    // javaw.exe has no console to write its log to.
    let windowless = path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("javaw.exe") || n.eq_ignore_ascii_case("javaw"));
    Some(path.with_file_name(exe)).filter(|p| windowless && p.is_file()).unwrap_or(path)
}

/// The Javas that are installed on this computer, in the order programs look for them.
pub fn of_this_computer() -> Vec<PathBuf> {
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    let home = std::env::var_os("JAVA_HOME").map(|h| PathBuf::from(h).join("bin"));
    let on_path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    let installed = ["/usr/lib/jvm", "/Library/Java/JavaVirtualMachines", r"C:\Program Files\Java", r"C:\Program Files\Eclipse Adoptium"];
    let in_folders = installed.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten();
    let in_folders = in_folders.flat_map(|e| [e.path().join("bin"), e.path().join("Contents/Home/bin")]);
    let mut out: Vec<PathBuf> = Vec::new();
    for p in home.into_iter().chain(on_path).chain(in_folders).map(|d| d.join(exe)).filter(|p| p.is_file()) {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Best-effort detection of a Java executable's major version (`java -version`).
pub async fn detect_major(java: &Path) -> Option<u32> {
    let mut cmd = process::background(java);
    cmd.arg("-version").stdin(std::process::Stdio::null()).kill_on_drop(true);
    // Any other program could be behind the path, and wait for something.
    let out = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output()).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&out.stderr).to_string() + &String::from_utf8_lossy(&out.stdout);
    let re = regex::Regex::new(r#"version "(\d+)(?:\.(\d+))?"#).ok()?;
    let caps = re.captures(&text)?;
    let first: u32 = caps.get(1)?.as_str().parse().ok()?;
    if first == 1 {
        caps.get(2)?.as_str().parse().ok()
    } else {
        Some(first)
    }
}
