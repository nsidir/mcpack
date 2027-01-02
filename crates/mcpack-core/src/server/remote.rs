//! Where a server is: a folder, or a folder on another computer that is reached with `ssh`.
//!
//! Only programs that every Unix system has are used over there (`sh`, `find`, `tar`, `sha1sum` or `shasum`),
//! and the `ssh` of this computer with its keys and settings. mcpack never sees a password.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::error::{Error, IoContext, Result};
use crate::{process, util};

/// Folders that are looked at. Nothing else on a server is any business of mcpack: no worlds, no players, no logs.
pub(crate) const FOLDERS: &[&str] = &["mods", "config", "defaultconfigs", "kubejs", "scripts", "groovy", "openloader", "configureddefaults"];
const COMPOSE: &[&str] = &["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"];
/// Files wait here until all of them have arrived.
const STAGE: &str = ".mcpack-sync";

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Target {
    Folder(PathBuf),
    Ssh { host: String, port: Option<u16>, path: String },
}

/// What is there.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Listing {
    /// Anything at all.
    pub exists: bool,
    /// The game's own folder is `data/`, next to a compose file.
    pub data: bool,
    /// Path in the game's folder → SHA-1.
    pub files: BTreeMap<String, String>,
}

/// For `sh`.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

impl Target {
    /// `/srv/mc`, `user@host:/srv/mc` or `ssh://user@host:2222/srv/mc`.
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let wrong = |why: &str| Error::Invalid(format!("'{s}' is no place for a server: {why}"));
        if s.is_empty() || s.contains(['\n', '\r', '\0']) {
            return Err(wrong("give a folder, user@host:/folder or ssh://user@host:port/folder"));
        }
        let (host, port, path) = if let Some(rest) = s.strip_prefix("ssh://") {
            let (at, path) = rest.split_once('/').ok_or_else(|| wrong("the folder is missing"))?;
            let (host, port) = match at.rsplit_once(':') {
                Some((h, p)) => (h, Some(p.parse().map_err(|_| wrong("the port is no number"))?)),
                None => (at, None),
            };
            (host, port, format!("/{path}"))
        } else {
            match s.split_once(':') {
                // `C:\servers` is a drive, and a folder can have a colon in its name.
                Some((h, p)) if h.len() > 1 && !h.contains(['/', '\\']) => (h, None, p.to_string()),
                _ => return Ok(Target::Folder(crate::Launcher::norm(Path::new(s)))),
            }
        };
        // ssh would take it for an option.
        if host.is_empty() || host.starts_with('-') || host.contains(char::is_whitespace) {
            return Err(wrong("the name of the computer is not valid"));
        }
        if path.trim_matches('/').is_empty() {
            return Err(wrong("the folder is missing"));
        }
        Ok(Target::Ssh { host: host.into(), port, path: path.trim_end_matches('/').into() })
    }

    /// The way it is written down, so that the same place is recognized.
    pub fn name(&self) -> String {
        match self {
            Target::Folder(p) => p.display().to_string(),
            Target::Ssh { host, port: None, path } => format!("{host}:{path}"),
            Target::Ssh { host, port: Some(p), path } => format!("ssh://{host}:{p}{path}"),
        }
    }

    /// The way people talk about it.
    pub fn short(&self) -> String {
        match self {
            Target::Folder(p) => p.display().to_string(),
            Target::Ssh { host, .. } => host.clone(),
        }
    }

    /// Run a script over there with something to read.
    async fn sh(&self, script: &str, input: Input) -> Result<Vec<u8>> {
        let Target::Ssh { host, port, .. } = self else { return Err(Error::Invalid("this server is a folder".into())) };
        let program = std::env::var_os("MCPACK_SSH").unwrap_or_else(|| "ssh".into());
        let mut c = process::background(&program);
        // Nobody is there to type a password or to say yes to an unknown computer.
        c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=15"]);
        if let Some(p) = port {
            c.arg("-p").arg(p.to_string());
        }
        // Whatever the login shell is, the script is for sh.
        c.arg(host).arg(format!("sh -c {}", quote(script)));
        c.stdin(match &input {
            Input::File(p) => Stdio::from(std::fs::File::open(p).ctx(p)?),
            Input::Bytes(_) => Stdio::piped(),
        });
        let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| {
            Error::Other(match e.kind() {
                std::io::ErrorKind::NotFound => "there is no `ssh` on this computer (Windows: Settings → Optional features → OpenSSH Client)".to_string(),
                _ => format!("cannot start ssh: {e}"),
            })
        })?;
        let (stdin, mut out, mut err) = (child.stdin.take(), child.stdout.take().expect("stdout"), child.stderr.take().expect("stderr"));
        let write = async {
            if let (Some(mut i), Input::Bytes(b)) = (stdin, &input) {
                // It may end early; then its own message says why.
                let _ = i.write_all(b).await;
                let _ = i.shutdown().await;
            }
        };
        let (mut output, mut said) = (Vec::new(), Vec::new());
        let work = async {
            let (_, a, b, status) = tokio::join!(write, out.read_to_end(&mut output), err.read_to_end(&mut said), child.wait());
            a.and(b).and(status)
        };
        let status = tokio::time::timeout(Duration::from_secs(1800), work).await.map_err(|_| Error::Other(format!("{host} does not answer any more")))?.map_err(|e| Error::Other(format!("ssh: {e}")))?;
        if status.success() {
            return Ok(output);
        }
        let said = String::from_utf8_lossy(&said);
        let last: Vec<&str> = said.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let last = last[last.len().saturating_sub(3)..].join("; ");
        let last = last.trim_end_matches('.');
        Err(Error::Other(match status.code() {
            Some(255) => format!("cannot connect to {host}: {last}. mcpack uses your ssh with its keys: `ssh {host}` has to work without a question"),
            _ => format!("{host}: {last}"),
        }))
    }

    pub async fn list(&self) -> Result<Listing> {
        let Target::Ssh { path, .. } = self else {
            let Target::Folder(p) = self else { unreachable!() };
            let p = p.clone();
            return crate::worlds::blocking(move || list_folder(&p)).await;
        };
        let compose = COMPOSE.iter().map(|c| format!("[ -f {c} ]")).collect::<Vec<_>>().join(" || ");
        let script = format!(
            "cd {} 2>/dev/null || {{ echo '!none'; exit 0; }}\n\
             echo '!there'\n\
             if [ -d data ] && {{ {compose}; }}; then cd data && echo '!data'; fi\n\
             S=sha1sum; command -v sha1sum >/dev/null 2>&1 || S='shasum -a 1'\n\
             for d in {}; do if [ -d \"$d\" ]; then find -L \"$d\" -type f -exec $S {{}} + || exit 1; fi; done\n\
             echo '!end'",
            quote(path),
            FOLDERS.join(" ")
        );
        let out = self.sh(&script, Input::Bytes(vec![])).await?;
        read_listing(&String::from_utf8_lossy(&out)).ok_or_else(|| Error::Other(format!("{} did not say everything that is there", self.name())))
    }

    /// Put files there, by their path in the game's folder (or beside it, for the whole bundle).
    pub async fn put(&self, files: Vec<(String, PathBuf)>, data: bool) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        match self {
            Target::Folder(p) => {
                let root = if data { p.join("data") } else { p.clone() };
                crate::worlds::blocking(move || {
                    for (rel, from) in &files {
                        let to = root.join(rel);
                        util::ensure_parent(&to)?;
                        let tmp = util::temp_sibling(&to, "tmp");
                        std::fs::copy(from, &tmp).ctx(from)?;
                        util::replace_file(&tmp, &to)?;
                    }
                    Ok(())
                })
                .await
            }
            Target::Ssh { path, .. } => {
                let tar = tempfile_path("push");
                let t = tar.clone();
                let packed = crate::worlds::blocking(move || pack(&t, &files)).await;
                let root = quote(&if data { format!("{path}/data") } else { path.clone() });
                // Root can write anywhere, but the server has to be able to change its settings: the files get the owner
                // of the folder they are in.
                let script = format!(
                    "mkdir -p {root} && cd {root} && rm -rf {STAGE} && mkdir {STAGE} && tar -xf - -C {STAGE} || exit 1\n\
                     O=; if [ \"$(id -u)\" = 0 ]; then O=$(ls -nd . | awk '{{print $3\":\"$4}}'); chown -R \"$O\" {STAGE}; fi; export O\n\
                     cd {STAGE} && \
                     find . -type d -exec sh -c 'for d; do [ -d \"../$d\" ] && continue; mkdir \"../$d\" || exit 1; [ -z \"$O\" ] || chown \"$O\" \"../$d\"; done' sh {{}} + && \
                     find . -type f -exec sh -c 'for f; do mv -f \"$f\" \"../$f\" || exit 1; done' sh {{}} + && \
                     cd .. && rm -rf {STAGE} && echo '!end'"
                );
                let done = match packed {
                    Ok(()) => self.sh(&script, Input::File(tar.clone())).await,
                    Err(e) => Err(e),
                };
                let _ = std::fs::remove_file(&tar);
                finished(done?, &self.name())
            }
        }
    }

    /// Fetch files. Those that are gone by now are left out.
    pub async fn get(&self, files: &[String], data: bool) -> Result<BTreeMap<String, Vec<u8>>> {
        if files.is_empty() {
            return Ok(BTreeMap::new());
        }
        match self {
            Target::Folder(p) => {
                let root = if data { p.join("data") } else { p.clone() };
                Ok(files.iter().filter_map(|f| Some((f.clone(), std::fs::read(root.join(f)).ok()?))).collect())
            }
            Target::Ssh { path, .. } => {
                let root = quote(&if data { format!("{path}/data") } else { path.clone() });
                let names: String = files.iter().map(|f| format!("{f}\n")).collect();
                let out = self.sh(&format!("cd {root} && tar -cf - -T -"), Input::Bytes(names.into_bytes())).await?;
                unpack(&out, files)
            }
        }
    }

    pub async fn remove(&self, files: &[String], data: bool) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        match self {
            Target::Folder(p) => {
                let root = if data { p.join("data") } else { p.clone() };
                files.iter().try_for_each(|f| util::remove_if_exists(&root.join(f)))
            }
            Target::Ssh { path, .. } => {
                let root = quote(&if data { format!("{path}/data") } else { path.clone() });
                let names: String = files.iter().map(|f| format!("{f}\n")).collect();
                let script = format!("cd {root} && while IFS= read -r f; do rm -f -- \"$f\" || exit 1; done && echo '!end'");
                finished(self.sh(&script, Input::Bytes(names.into_bytes())).await?, &self.name())
            }
        }
    }
}

enum Input {
    Bytes(Vec<u8>),
    File(PathBuf),
}

fn finished(out: Vec<u8>, name: &str) -> Result<()> {
    match String::from_utf8_lossy(&out).lines().any(|l| l.trim() == "!end") {
        true => Ok(()),
        false => Err(Error::Other(format!("{name} did not finish; sync again"))),
    }
}

fn tempfile_path(what: &str) -> PathBuf {
    std::env::temp_dir().join(format!("mcpack-{what}-{}-{:08x}.tar", std::process::id(), rand::random::<u32>()))
}

/// Names a script or a list with one in each line cannot carry are left alone.
fn plain(name: &str) -> bool {
    !name.contains(['\n', '\r', '\\', '\0']) && !name.split('/').any(|p| p.is_empty() || p == "." || p == "..")
}

fn list_folder(root: &Path) -> Result<Listing> {
    let mut out = Listing { exists: root.is_dir(), ..Default::default() };
    out.data = root.join("data").is_dir() && COMPOSE.iter().any(|c| root.join(c).is_file());
    let game = if out.data { root.join("data") } else { root.to_path_buf() };
    let mut files = Vec::new();
    for d in FOLDERS {
        files.extend(util::walk_files(&game.join(d))?.into_iter().map(|f| format!("{d}/{f}")));
    }
    files.retain(|f| plain(f));
    for (f, sha) in files.iter().zip(util::in_parallel(&files, |f| util::sha1_file(&game.join(f)))) {
        out.files.insert(f.clone(), sha?);
    }
    Ok(out)
}

/// What a login shell prints on its own comes before the first mark.
fn read_listing(text: &str) -> Option<Listing> {
    let mut lines = text.lines().skip_while(|l| !matches!(*l, "!none" | "!there"));
    let mut out = Listing { exists: lines.next()? == "!there", ..Default::default() };
    if !out.exists {
        return Some(out);
    }
    for l in lines {
        match l {
            "!data" => out.data = true,
            "!end" => return Some(out),
            l => {
                // `sha1  name`, or `\sha1  name` for names with odd characters.
                let (sha, name) = l.split_at_checked(40)?;
                let name = name.trim_start_matches([' ', '*']);
                if util::is_sha1(sha) && plain(name) {
                    out.files.insert(name.into(), sha.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

fn pack(to: &Path, files: &[(String, PathBuf)]) -> Result<()> {
    let mut t = tar::Builder::new(std::io::BufWriter::new(std::fs::File::create(to).ctx(to)?));
    for (rel, from) in files {
        let mut f = std::fs::File::open(from).ctx(from)?;
        let mut h = tar::Header::new_gnu();
        h.set_size(f.metadata().ctx(from)?.len());
        h.set_mode(if rel.ends_with(".sh") { 0o755 } else { 0o644 });
        h.set_mtime(util::now_millis() / 1000);
        t.append_data(&mut h, rel, &mut f).ctx(from)?;
    }
    t.into_inner().and_then(|mut w| std::io::Write::flush(&mut w)).ctx(to)
}

/// Only what was asked for: the other side does not decide where anything goes.
fn unpack(bytes: &[u8], wanted: &[String]) -> Result<BTreeMap<String, Vec<u8>>> {
    let broken = |e: std::io::Error| Error::Other(format!("what the server sent cannot be read: {e}"));
    let mut out = BTreeMap::new();
    for e in tar::Archive::new(bytes).entries().map_err(broken)? {
        let mut e = e.map_err(broken)?;
        let name = e.path().map_err(broken)?.to_string_lossy().replace('\\', "/");
        let name = name.trim_start_matches("./").to_string();
        if e.header().entry_type().is_file() && wanted.contains(&name) {
            let mut b = Vec::new();
            e.read_to_end(&mut b).map_err(broken)?;
            out.insert(name, b);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places() {
        let ssh = |host: &str, port, path: &str| Target::Ssh { host: host.into(), port, path: path.into() };
        assert_eq!(Target::parse("me@host:/srv/mc/").unwrap(), ssh("me@host", None, "/srv/mc"));
        assert_eq!(Target::parse("host:mc").unwrap(), ssh("host", None, "mc"));
        assert_eq!(Target::parse("ssh://me@host:2222/srv/my server").unwrap(), ssh("me@host", Some(2222), "/srv/my server"));
        assert_eq!(Target::parse("ssh://me@host:2222/srv/mc").unwrap().name(), "ssh://me@host:2222/srv/mc");
        assert!(matches!(Target::parse("/srv/a:b").unwrap(), Target::Folder(_)) && matches!(Target::parse("C:\\mc").unwrap(), Target::Folder(_)));
        for bad in ["", "-oProxyCommand=x:/a", "ssh://-oProxyCommand=x/a", "host:/", "host:", "ssh://host", "ssh://h:x/a", "a b:/c", "a:/b\nc"] {
            assert!(Target::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(quote("it's $HOME"), r"'it'\''s $HOME'");
    }

    #[test]
    fn listings() {
        let sha = "a".repeat(40);
        let l = read_listing(&format!("Welcome!\n!there\n!data\n{sha}  config/a b.toml\n{sha} *mods/x.jar\n\\{sha}  config/odd\\nname\n{sha}  config/../../etc/passwd\n!end\n")).unwrap();
        assert!(l.exists && l.data);
        assert_eq!(l.files.keys().collect::<Vec<_>>(), ["config/a b.toml", "mods/x.jar"]);
        assert!(!read_listing("!none\n").unwrap().exists);
        // The connection broke down in the middle: half a list would look like deleted files.
        assert!(read_listing(&format!("!there\n{sha}  config/a.toml\n")).is_none() && read_listing("").is_none());
    }

    #[test]
    fn archives() {
        let t = tempfile::tempdir().unwrap();
        let long = format!("config/{}/{}.toml", "d".repeat(90), "f".repeat(120));
        std::fs::write(t.path().join("x"), "hello").unwrap();
        let files = vec![("config/a.toml".to_string(), t.path().join("x")), (long.clone(), t.path().join("x"))];
        pack(&t.path().join("t.tar"), &files).unwrap();
        let bytes = std::fs::read(t.path().join("t.tar")).unwrap();
        let out = unpack(&bytes, &["config/a.toml".into(), long.clone()]).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[&long], b"hello");
        assert!(unpack(&bytes, &["config/b.toml".into()]).unwrap().is_empty());
        assert!(unpack(&bytes[..700], &["config/a.toml".into(), long]).is_err());
    }
}
