use std::io::Read;
use std::path::{Path, PathBuf};

use sha1::{Digest, Sha1};

use crate::error::{Error, IoContext, Result};

pub fn sha1_bytes(data: &[u8]) -> String {
    hex::encode(Sha1::digest(data))
}

pub fn is_sha1(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn sha1_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).ctx(path)?;
    let mut h = Sha1::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).ctx(path)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

pub fn sha512_file(path: &Path) -> Result<String> {
    use sha2::Sha512;
    let mut f = std::fs::File::open(path).ctx(path)?;
    let mut h = Sha512::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).ctx(path)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// For `deserialize_with`: `null` is the same as nothing.
pub fn null_default<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de> + Default>(d: D) -> std::result::Result<T, D::Error> {
    Ok(<Option<T> as serde::Deserialize>::deserialize(d)?.unwrap_or_default())
}

/// Stable short hash of any serializable value (used for change detection fingerprints).
pub fn fingerprint<T: serde::Serialize>(v: &T) -> String {
    let s = serde_json::to_string(v).unwrap_or_default();
    sha1_bytes(s.as_bytes())[..16].to_string()
}

pub fn ensure_dir(p: &Path) -> Result<()> {
    std::fs::create_dir_all(p).ctx(p)
}

pub fn ensure_parent(p: &Path) -> Result<()> {
    if let Some(parent) = p.parent() {
        ensure_dir(parent)?;
    }
    Ok(())
}

/// A name next to `path` that no other write uses, in this process or another one.
pub fn temp_sibling(path: &Path, ext: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Names near the limit of 255 bytes must still fit with the suffix.
    let short: String = name.chars().take(40).collect();
    path.with_file_name(format!("{short}.{}-{n}.{ext}", std::process::id()))
}

/// Write a file so that it always holds either the old or the new content (temp + rename).
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    write_atomic_with(path, data, false)
}

/// Like [`write_atomic`], for what other users of the computer should not read.
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    write_atomic_with(path, data, true)
}

fn write_atomic_with(path: &Path, data: &[u8], private: bool) -> Result<()> {
    use std::io::Write;
    ensure_parent(path)?;
    let tmp = temp_sibling(path, "tmp");
    let mut how = std::fs::File::options();
    how.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    }
    // On Windows, the folders of a user are private already.
    #[cfg(not(unix))]
    let _ = private;
    let done = how.open(&tmp).and_then(|mut f| f.write_all(data)).ctx(&tmp).and_then(|_| replace_file(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// Move `from` over `to`.
pub fn replace_file(from: &Path, to: &Path) -> Result<()> {
    // Replaces an existing file in one step on every system. Deleting it first would lose it if
    // the rename then failed.
    let Err(first) = std::fs::rename(from, to) else { return Ok(()) };
    if remove_if_exists(to).is_ok() && std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    Err(Error::io(to, first))
}

/// Delete a file (or link); that there is none is fine.
pub fn remove_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::io(path, e)),
        _ => Ok(()),
    }
}

/// Put a file at `to` (hard link when possible, falls back to copy).
pub fn link_or_copy(from: &Path, to: &Path) -> Result<()> {
    ensure_parent(to)?;
    remove_if_exists(to)?;
    if std::fs::hard_link(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to).ctx(to)?;
    Ok(())
}

/// Replace `to` with an independent copy of `from`. The old file is removed, never written to: it can
/// be a hard link into the shared file store, and writing would change it for every pack.
/// Is the same in both files? A missing one is never the same.
pub fn same_content(a: &Path, b: &Path) -> bool {
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    size(a).is_some() && size(a) == size(b) && matches!((sha1_file(a), sha1_file(b)), (Ok(a), Ok(b)) if a == b)
}

pub fn replace_with_copy(from: &Path, to: &Path) -> Result<()> {
    ensure_parent(to)?;
    remove_if_exists(to)?;
    std::fs::copy(from, to).ctx(to)?;
    Ok(())
}

/// A text file of a game or mod, to be changed without touching what is not meant to change: its
/// line ends (`\r\n` from anything that ran on Windows), byte order mark and encoding stay.
pub struct TextFile {
    /// With `\n` line ends and without the mark.
    pub text: String,
    crlf: bool,
    bom: bool,
    /// Not UTF-8: one byte per character. Old versions wrote in the encoding of the system.
    latin1: bool,
}

impl TextFile {
    pub fn read(path: &Path) -> Result<Self> {
        Ok(Self::decode(std::fs::read(path).ctx(path)?))
    }

    /// `None` when there is no such file.
    pub fn read_if_exists(path: &Path) -> Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(b) => Ok(Some(Self::decode(b))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    pub fn decode(bytes: Vec<u8>) -> Self {
        let (text, latin1) = match String::from_utf8(bytes) {
            Ok(s) => (s, false),
            Err(e) => (e.as_bytes().iter().map(|b| *b as char).collect(), true),
        };
        let (text, bom) = match text.strip_prefix('\u{feff}') {
            Some(rest) => (rest.to_string(), true),
            None => (text, false),
        };
        let crlf = text.contains("\r\n");
        Self { text: if crlf { text.replace("\r\n", "\n") } else { text }, crlf, bom, latin1 }
    }

    /// `text` in the form of this file.
    pub fn encode(&self, text: &str) -> Vec<u8> {
        let text = if self.crlf { text.replace('\n', "\r\n") } else { text.to_string() };
        if self.latin1 && text.chars().all(|c| (c as u32) < 256) {
            return text.chars().map(|c| c as u8).collect();
        }
        let mark = if self.bom { "\u{feff}" } else { "" };
        format!("{mark}{text}").into_bytes()
    }
}

/// A line of program output as text. What is no UTF-8 is taken for Latin-1: wrong letters are easier to
/// read than none.
pub fn text_of_line(line: &[u8]) -> String {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    match std::str::from_utf8(line) {
        Ok(s) => s.to_string(),
        Err(_) => line.iter().map(|b| *b as char).collect(),
    }
}

/// When a file was last changed, in ms since 1970.
pub fn modified_ms(p: &Path) -> Option<u64> {
    let t = std::fs::metadata(p).and_then(|m| m.modified()).ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64)
}

/// Do two absolute paths mean the same file? Windows and macOS do not look at upper and lower case.
pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b || (cfg!(any(windows, target_os = "macos")) && path_key(a) == path_key(b))
}

/// What stands for a path in a map, so that the same one written another way is found.
pub fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    match cfg!(any(windows, target_os = "macos")) {
        true => s.replace('/', std::path::MAIN_SEPARATOR_STR).to_lowercase(),
        false => s.into_owned(),
    }
}

/// Maven coordinate `group:artifact:version[:classifier][@ext]` → relative path.
pub fn maven_path(name: &str) -> Result<String> {
    let (coord, ext) = match name.split_once('@') {
        Some((c, e)) => (c, e),
        None => (name, "jar"),
    };
    let parts: Vec<&str> = coord.split(':').collect();
    if parts.len() < 3 {
        return Err(Error::Invalid(format!("bad maven coordinate: {name}")));
    }
    let group = parts[0].replace('.', "/");
    let artifact = parts[1];
    let version = parts[2];
    let file = match parts.get(3) {
        Some(classifier) => format!("{artifact}-{version}-{classifier}.{ext}"),
        None => format!("{artifact}-{version}.{ext}"),
    };
    Ok(format!("{group}/{artifact}/{version}/{file}"))
}

/// Version part of a maven coordinate.
pub fn maven_version(name: &str) -> Option<&str> {
    name.split('@').next().unwrap_or(name).split(':').nth(2)
}

/// `group:artifact[:classifier]` – identity of a library ignoring version.
pub fn maven_key(name: &str) -> String {
    let coord = name.split('@').next().unwrap_or(name);
    let parts: Vec<&str> = coord.split(':').collect();
    match parts.len() {
        0..=2 => coord.to_string(),
        3 => format!("{}:{}", parts[0], parts[1]),
        _ => format!("{}:{}:{}", parts[0], parts[1], parts[3]),
    }
}

/// Offline-mode UUID (same algorithm as vanilla: UUID v3 of "OfflinePlayer:<name>").
pub fn offline_uuid(name: &str) -> String {
    use md5::{Digest as _, Md5};
    let mut b: [u8; 16] = Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    hex::encode(b)
}

/// Threads for work of the processor: leave a core for the rest of the computer.
pub fn workers(jobs: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    cores.saturating_sub(1).clamp(1, 12).min(jobs.max(1))
}

/// Do `f` for all items on several threads; the results come in the order of the items.
pub fn in_parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..workers(items.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(x) = items.get(i) else { break };
                let r = f(x);
                done.lock().unwrap_or_else(|e| e.into_inner()).push((i, r));
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(|e| e.into_inner());
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}

/// Could one of these names be a mistyped other?
pub fn similar(a: &str, b: &str) -> bool {
    let plain = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<Vec<char>>();
    let (a, b) = (plain(a), plain(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b || (a.len().min(b.len()) >= 3 && (a.starts_with(&b) || b.starts_with(&a))) {
        return true;
    }
    // Letters to change, add or leave out to get from one to the other.
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut before = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let change = before + usize::from(x != y);
            before = row[j + 1];
            row[j + 1] = change.min(row[j] + 1).min(before + 1);
        }
    }
    row[b.len()] <= (a.len().max(b.len()) / 3).min(2)
}

pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The author's own file name, changing only what cannot be a file name on every system.
///
/// The name is not decoration: Forge up to 1.12.2 loads core mods in file name order, so
/// `!mixinbooter.jar` has to keep its `!` to come first. Other mods look for files by name.
pub fn safe_filename(name: &str) -> String {
    /// Most file systems allow 255 bytes; leaves room for temporary suffixes.
    const MAX: usize = 240;
    let mut s: String = name
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    // Windows silently drops dots and spaces at the end.
    s.truncate(s.trim_end_matches(['.', ' ']).len());
    if s.len() > MAX {
        let ext = s.rfind('.').filter(|i| s.len() - i <= 16).map(|i| s[i..].to_string()).unwrap_or_default();
        let mut end = MAX - ext.len();
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str(&ext);
    }
    // Device names on Windows, with or without an extension.
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
    if s.is_empty() || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT") {
        s.insert(0, '_');
    }
    s
}

/// `%21` → `!`. Escapes that are no valid UTF-8 are left alone.
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let pair = b.get(i + 1..i + 3).filter(|h| b[i] == b'%' && h.iter().all(u8::is_ascii_hexdigit));
        match pair.and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()) {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// The raw last path segment of a URL, without query and fragment ("" if it has none).
pub fn url_last_segment(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let path = path.split_once("://").map_or(path, |(_, rest)| rest);
    path.rsplit_once('/').map_or("", |(_, last)| last)
}

/// Where an archive entry goes inside the folder it is unpacked to, with `/` separators.
/// `None` for folders and for entries that would end up somewhere else.
pub fn archive_path(name: &str) -> Option<String> {
    // Some Windows tools write `overrides\config\x.cfg`.
    let name = name.replace('\\', "/");
    if name.ends_with('/') || name.contains('\0') {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    for c in name.split('/') {
        match c {
            "" | "." => {}
            ".." => return None,
            // `C:` is a drive and `x:y` a hidden stream there.
            c if cfg!(windows) => parts.push(safe_filename(c)),
            c => parts.push(c.to_string()),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Sanitize to a plain-ASCII path component, for folders mcpack names itself. Not for content files:
/// those keep their name ([`safe_filename`]).
pub fn safe_component(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+') { c } else { '_' })
        .collect();
    let out = out.trim_matches('.').to_string();
    if out.is_empty() {
        "_".into()
    } else {
        out
    }
}

/// Resolve `p` relative to `base` unless absolute.
pub fn resolve_rel(base: &Path, p: &str) -> PathBuf {
    let pb = PathBuf::from(p);
    if pb.is_absolute() {
        pb
    } else {
        base.join(pb)
    }
}

/// Walk all files under `root`, returning paths relative to root with `/` separators.
pub fn walk_files(root: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    if !root.exists() {
        return Ok(out);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ctx(&dir)? {
            let entry = entry.ctx(&dir)?;
            let p = entry.path();
            let ft = entry.file_type().ctx(&p)?;
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() || (ft.is_symlink() && p.is_file()) {
                if let Ok(rel) = p.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mistyped_names() {
        for (a, b) in [("profile", "profil"), ("timeout_secs", "timeout"), ("allow_missing", "allow-missing"), ("minecraft", "minecarft"), ("pack", "pak")] {
            assert!(similar(a, b), "{a} {b}");
        }
        for (a, b) in [("profile", "pack"), ("id", "url"), ("world", "wait"), ("", "x")] {
            assert!(!similar(a, b), "{a} {b}");
        }
    }

    #[test]
    fn maven_paths() {
        assert_eq!(
            maven_path("net.fabricmc:fabric-loader:0.16.14").unwrap(),
            "net/fabricmc/fabric-loader/0.16.14/fabric-loader-0.16.14.jar"
        );
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.3.3:natives-windows").unwrap(),
            "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-windows.jar"
        );
        assert_eq!(maven_key("org.lwjgl:lwjgl:3.3.3:natives-windows"), "org.lwjgl:lwjgl:natives-windows");
        assert_eq!(maven_key("org.ow2.asm:asm:9.6"), "org.ow2.asm:asm");
    }

    #[test]
    fn file_names_stay_what_the_author_chose() {
        for name in [
            "!mixinbooter-11.17.jar",
            "`FermiumBooter-1.6.3.jar",
            "JRFTL[1.12.2]-1.1.jar",
            "Flan's Mod-1.12.2-Chap-Fixed.v.1.7.6.jar",
            "Mouse Tweaks (1.12) #2 & co, v1+b=3 ~$%.jar",
            "机械动力.jar",
            " first.jar",
            ".hidden.jar",
            "console.jar",
            "COM10.jar",
        ] {
            assert_eq!(safe_filename(name), name);
        }
    }

    #[test]
    fn unsafe_file_names_are_repaired() {
        assert_eq!(safe_filename("../../evil.jar"), ".._.._evil.jar");
        assert_eq!(safe_filename("..\\..\\evil.jar"), ".._.._evil.jar");
        assert_eq!(safe_filename("C:evil?.jar"), "C_evil_.jar");
        assert_eq!(safe_filename("a\u{0}b\n.jar"), "a_b_.jar");
        assert_eq!(safe_filename("mod.jar. ."), "mod.jar");
        for bad in ["", ".", "..", "   "] {
            assert_eq!(safe_filename(bad), "_", "{bad:?}");
        }
        assert_eq!(safe_filename("nul"), "_nul");
        assert_eq!(safe_filename("Com1.jar"), "_Com1.jar");
        let long = safe_filename(&format!("{}.jar", "ä".repeat(300)));
        assert!(long.len() <= 240 && long.ends_with("ä.jar"), "{long}");
    }

    #[test]
    fn names_in_urls() {
        assert_eq!(percent_decode("%21mixinbooter-11.17.jar"), "!mixinbooter-11.17.jar");
        assert_eq!(percent_decode("Flan%27s%20Mod.jar"), "Flan's Mod.jar");
        assert_eq!(percent_decode("100%.jar %zz %E6%9C%BA"), "100%.jar %zz 机");
        // Latin-1 escapes are no UTF-8: keep them readable instead of losing them.
        assert_eq!(percent_decode("caf%E9.jar"), "caf%E9.jar");
        assert_eq!(url_last_segment("https://x.y/a/b%20c.jar?d=1/2#f/g"), "b%20c.jar");
        assert_eq!(url_last_segment("https://x.y"), "");
        assert_eq!(url_last_segment("https://x.y/"), "");
    }

    #[test]
    fn archive_entries_stay_inside_their_folder() {
        assert_eq!(archive_path("config/a..b/x.cfg").as_deref(), Some("config/a..b/x.cfg"));
        assert_eq!(archive_path("config\\x.cfg").as_deref(), Some("config/x.cfg"));
        assert_eq!(archive_path("/etc/./x").as_deref(), Some("etc/x"));
        for bad in ["../x", "a/../../x", "a\\..\\..\\x", "dir/", "dir\\", "", "/"] {
            assert_eq!(archive_path(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn replacing_a_linked_file_leaves_the_other_link_alone() {
        let d = tempfile::tempdir().unwrap();
        let (store, inst, new) = (d.path().join("store.jar"), d.path().join("i/mods/a.jar"), d.path().join("new.jar"));
        std::fs::write(&store, "stored").unwrap();
        std::fs::write(&new, "override").unwrap();
        link_or_copy(&store, &inst).unwrap();
        replace_with_copy(&new, &inst).unwrap();
        assert_eq!(std::fs::read_to_string(&inst).unwrap(), "override");
        assert_eq!(std::fs::read_to_string(&store).unwrap(), "stored");
        write_atomic(&inst, b"again").unwrap();
        assert_eq!(std::fs::read_to_string(&inst).unwrap(), "again");
        // Nothing temporary is left behind, also when writing fails.
        assert!(write_atomic(d.path(), b"x").is_err());
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 3);
    }

    #[test]
    fn offline_uuid_matches_vanilla() {
        // Known value for "Notch" offline: b50ad385-829d-3141-a216-7e7d7539ba7f
        assert_eq!(offline_uuid("Notch"), "b50ad385829d3141a2167e7d7539ba7f");
    }
}
