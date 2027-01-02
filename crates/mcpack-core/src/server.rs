//! The dedicated server that goes with a pack: everything to run it, and keeping both the same afterwards.
//!
//! A bundle is a folder with a `docker-compose.yml`, start scripts for those without Docker, and `data/`, the
//! folder of the game: the mods without those only a player needs, and the settings. The same bundle can be
//! on another computer, reached with `ssh`; see [`remote`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::diagnose::{self, Diagnosis};
use crate::error::{Error, IoContext, Result};
use crate::http::DownloadItem;
use crate::launch::ExitInfo;
use crate::meta::loader::{self, LoaderKind};
use crate::pack::edit::{self, PackEditor};
use crate::pack::schema::ServerSettings;
use crate::pack::Pack;
use crate::source::modrinth::Modrinth;
use crate::worlds::blocking;
use crate::{graph, install, instance, meta, paths, process, util, Launcher};

pub(crate) mod remote;
pub mod side;
pub mod sync;

use remote::{Listing, Target};
use side::{Choice, Jar};
use sync::{Direction, Files, Plan, Prefer};

const DEFAULT_MEMORY: &str = "4G";
const PORT: u16 = 25565;

/// Where a bundle goes in the folder of its pack, if nobody says otherwise.
pub(crate) const FOLDER: &str = "server";

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ServerOptions {
    /// Where to write the bundle (default: `server/` in the pack's folder).
    #[serde(default)]
    pub out: Option<PathBuf>,
    #[serde(default)]
    pub memory: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    /// The person has read and accepts the Minecraft EULA. Nobody else can say that for them.
    #[serde(default)]
    pub accept_eula: bool,
    /// Take this singleplayer world as the server's world.
    #[serde(default)]
    pub world: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SyncOptions {
    /// Folder, `user@host:/folder` or `ssh://user@host:port/folder`. Default: the one used last.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub direction: Direction,
    #[serde(default)]
    pub prefer: Option<Prefer>,
    /// Only say what would happen.
    #[serde(default)]
    pub dry_run: bool,
    /// Put the whole bundle there when the folder is empty or missing.
    #[serde(default)]
    pub setup: bool,
    #[serde(default)]
    pub accept_eula: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncReport {
    pub target: String,
    pub dry_run: bool,
    #[serde(flatten)]
    pub plan: Plan,
    /// Files of the bundle itself that were written (compose file, scripts).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub written: Vec<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerReport {
    pub path: String,
    pub minecraft: String,
    pub loader: String,
    pub java: u32,
    pub mods: Vec<Choice>,
    /// Is `eula.txt` signed? Without that the server does not start.
    pub eula: bool,
    pub sync: SyncReport,
}

#[derive(Debug, Clone, Serialize)]
pub struct TestRound {
    pub ok: bool,
    pub detail: String,
    /// Mods that were left out because of this.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TestReport {
    pub ok: bool,
    pub message: String,
    pub rounds: Vec<TestRound>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<Diagnosis>,
    pub log_tail: Vec<String>,
    /// From the start until players could join.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_after_ms: Option<u64>,
}

/// A place the pack was synced with.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Known {
    pub profile: String,
    pub at_ms: u64,
    /// What both sides had then.
    pub files: Files,
    /// Files of the bundle as mcpack wrote them: one that looks different now belongs to the person.
    #[serde(default)]
    pub bundle: Files,
}

fn known_file(dir: &Path) -> PathBuf {
    dir.join(".mcpack/servers.json")
}

fn known(dir: &Path) -> BTreeMap<String, Known> {
    std::fs::read(known_file(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

// ------------------------------------------------------------------ the program

/// How the server of a version is set up and started.
#[derive(Debug, Clone, PartialEq)]
struct Program {
    /// Files to put into `data/`: name and where they are.
    files: Vec<(String, PathBuf)>,
    /// Arguments for Java that set it up, once.
    install: Vec<String>,
    /// Forge since 1.17 comes with a file of arguments, by system.
    args: Option<(String, String)>,
    /// The jar to start otherwise. `*` stands for anything.
    jar: String,
    flags: Vec<String>,
    java: u32,
}

/// Log4Shell: what Mojang says to do for servers. The names contain the SHA-1.
fn log4j(mc: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match () {
        _ if meta::mc_at_least(mc, "1.17") => None,
        _ if meta::mc_at_least(mc, "1.12") => Some(("log4j2_112-116.xml", "02937d122c86ce73319ef9975b58896fc1b491d1", "https://launcher.mojang.com/v1/objects/02937d122c86ce73319ef9975b58896fc1b491d1/log4j2_112-116.xml")),
        _ if meta::mc_at_least(mc, "1.7") => Some(("log4j2_17-111.xml", "4bb89a97a66f350bc9f73b3ca8509632682aea2e", "https://launcher.mojang.com/v1/objects/4bb89a97a66f350bc9f73b3ca8509632682aea2e/log4j2_17-111.xml")),
        _ => None,
    }
}

/// Java versions there is an image for, with room for those to come.
fn image_tag(java: u32) -> String {
    match [8, 11, 16, 17, 21, 25].into_iter().find(|t| *t >= java) {
        Some(t) => format!("java{t}"),
        None => format!("java{java}"),
    }
}

/// The version as the loader's own site writes it: old Forge builds end with the Minecraft version.
fn plain_version<'a>(loader_version: &'a str, mc: &str) -> &'a str {
    loader_version.strip_suffix(&format!("-{mc}")).unwrap_or(loader_version)
}

fn text(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

fn compose(cx: &Server, memory: &str, port: u16, eula: bool) -> String {
    let (kind, version) = match cx.loader {
        LoaderKind::Vanilla => ("VANILLA", None),
        LoaderKind::Fabric => ("FABRIC", Some("FABRIC_LOADER_VERSION")),
        LoaderKind::Quilt => ("QUILT", Some("QUILT_LOADER_VERSION")),
        LoaderKind::Forge => ("FORGE", Some("FORGE_VERSION")),
        LoaderKind::NeoForge => ("NEOFORGE", Some("NEOFORGE_VERSION")),
    };
    let mut env = vec![("TYPE", kind.to_string()), ("VERSION", cx.minecraft.clone())];
    env.extend(version.map(|v| (v, plain_version(&cx.loader_version, &cx.minecraft).to_string())));
    env.push(("MEMORY", memory.into()));
    let env: String = env.iter().map(|(k, v)| format!("      {k}: {}\n", text(v))).collect();
    let eula = match eula {
        true => "      EULA: \"TRUE\"\n",
        false => "      # Read https://aka.ms/MinecraftEULA and write \"TRUE\" here if you accept it.\n      EULA: \"FALSE\"\n",
    };
    format!(
        "# Server for the modpack {}, written by mcpack.\n\
         # Change what you like: mcpack then leaves this file alone.\n\
         # Start: docker compose up -d     Log: docker compose logs -f     Console: docker compose attach minecraft\n\
         services:\n  minecraft:\n    image: itzg/minecraft-server:{}\n    tty: true\n    stdin_open: true\n    restart: unless-stopped\n    \
         stop_grace_period: 2m\n    ports:\n      - \"{port}:25565\"\n    environment:\n{eula}{env}    volumes:\n      - ./data:/data\n",
        text(&cx.name),
        image_tag(cx.program.java)
    )
}

fn start_sh(p: &Program, memory: &str, version: &str) -> String {
    let words = |v: &[String]| v.iter().map(|a| format!(" '{}'", a.replace('\'', r"'\''"))).collect::<String>();
    let install = match p.install.is_empty() {
        true => String::new(),
        false => format!("if [ \"$(cat .mcpack-installed 2>/dev/null)\" != '{version}' ]; then\n  \"$JAVA\"{}\n  echo '{version}' > .mcpack-installed\nfi\n", words(&p.install)),
    };
    let start = match &p.args {
        Some((unix, _)) => format!("exec \"$JAVA\" \"-Xmx$MEMORY\"{} @{unix} nogui\n", words(&p.flags)),
        None => format!("for JAR in {}; do :; done\nexec \"$JAVA\" \"-Xmx$MEMORY\"{} -jar \"$JAR\" nogui\n", p.jar, words(&p.flags)),
    };
    format!(
        "#!/bin/sh\n# Starts the server without Docker. Needs Java {}. Set JAVA to another program, MEMORY to another size.\nset -e\ncd \"$(dirname \"$0\")/data\"\n\
         JAVA=\"${{JAVA:-java}}\"\nMEMORY=\"${{MEMORY:-{memory}}}\"\n\
         if ! grep -qi '^eula *= *true' eula.txt 2>/dev/null; then\n  echo 'Read https://aka.ms/MinecraftEULA and write eula=true into data/eula.txt if you accept it.'\n  exit 1\nfi\n{install}{start}",
        p.java
    )
}

fn start_bat(p: &Program, memory: &str, version: &str) -> String {
    let words = |v: &[String]| v.iter().map(|a| if a.contains(' ') { format!(" \"{a}\"") } else { format!(" {a}") }).collect::<String>();
    let install = match p.install.is_empty() {
        true => String::new(),
        false => format!(
            "set DONE=\nif exist .mcpack-installed set /p DONE=<.mcpack-installed\nif not \"%DONE%\"==\"{version}\" (\n  \"%JAVA%\"{}\n  if errorlevel 1 exit /b 1\n  >.mcpack-installed echo {version}\n)\n",
            words(&p.install)
        ),
    };
    let start = match &p.args {
        Some((_, windows)) => format!("\"%JAVA%\" -Xmx%MEMORY%{} @{windows} nogui\n", words(&p.flags)),
        None => format!("for %%j in ({}) do set JAR=%%j\n\"%JAVA%\" -Xmx%MEMORY%{} -jar \"%JAR%\" nogui\n", p.jar, words(&p.flags)),
    };
    let all = format!(
        "@echo off\nrem Starts the server without Docker. Needs Java {}. Set JAVA to another program, MEMORY to another size.\ncd /d \"%~dp0data\"\n\
         if \"%JAVA%\"==\"\" set JAVA=java\nif \"%MEMORY%\"==\"\" set MEMORY={memory}\n\
         findstr /r /i /c:\"^eula *= *true\" eula.txt >nul 2>nul\nif errorlevel 1 (\n  echo Read https://aka.ms/MinecraftEULA and write eula=true into data\\eula.txt if you accept it.\n  pause\n  exit /b 1\n)\n{install}{start}pause\n",
        p.java
    );
    all.replace('\n', "\r\n")
}

fn readme(cx: &Server, choices: &[Choice]) -> String {
    let list = |on: bool| -> String {
        let all: Vec<String> = choices.iter().filter(|c| c.on_server == on).map(|c| format!("- {}{}: {}\n", c.name, if c.unsure { " (not sure)" } else { "" }, c.why)).collect();
        if all.is_empty() { "- none\n".into() } else { all.concat() }
    };
    format!(
        "# Server for {}\n\nMinecraft {}{}, Java {}. Written by mcpack.\n\n## Start\n\n\
         1. Read <https://aka.ms/MinecraftEULA>. If you accept it, write `EULA: \"TRUE\"` into `docker-compose.yml`, or `eula=true` into `data/eula.txt`.\n\
         2. With Docker: `docker compose up -d`. Without: `./start.sh` or `start.bat`, with Java {}.\n\n\
         The first start takes some minutes. Players need the pack itself; the server only has what it needs.\n\n\
         ## Keep it up to date\n\n`mcpack call server_sync '{{\"pack\": \"…\", \"target\": \"user@host:/folder\"}}'` brings new mods over and settings in both directions. \
         Worlds, players and logs are never touched. Restart the server afterwards.\n\n\
         ## Mods that are not here\n\n{}\nIf one is missing, add it to `server.include` in `pack.toml`; `server.exclude` takes one out.\n\n## Mods on the server\n\n{}",
        cx.name,
        cx.minecraft,
        if cx.loader == LoaderKind::Vanilla { String::new() } else { format!(", {} {}", cx.loader.display(), plain_version(&cx.loader_version, &cx.minecraft)) },
        cx.program.java,
        cx.program.java,
        list(false),
        list(true)
    )
}

/// Java reads these files as Latin-1.
fn property(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).map(|c| if c.is_ascii() && c != '\\' { c.to_string() } else { c.encode_utf16(&mut [0; 2]).iter().map(|u| format!("\\u{u:04X}")).collect() }).collect()
}

// ------------------------------------------------------------------ what the pack has for a server

struct Server {
    name: String,
    dir: PathBuf,
    instance: PathBuf,
    minecraft: String,
    loader: LoaderKind,
    loader_version: String,
    settings: ServerSettings,
    program: Program,
    jars: Vec<Jar>,
    choices: Vec<Choice>,
    owners: Vec<(String, usize)>,
    /// Patched by pack.toml at every sync: other values do not last.
    patched: Vec<String>,
    warnings: Vec<String>,
}

impl Server {
    /// Everything that belongs on the server, with its SHA-1.
    fn files(&self) -> Result<Files> {
        let mut out: Files = self.jars.iter().zip(&self.choices).filter(|(_, c)| c.on_server).map(|(j, _)| (format!("mods/{}", j.file), j.sha1.clone())).collect();
        let mut settings = Vec::new();
        for d in remote::FOLDERS.iter().filter(|d| **d != "mods") {
            settings.extend(util::walk_files(&self.instance.join(d))?.into_iter().map(|f| format!("{d}/{f}")));
        }
        settings.retain(|f| self.shares(f));
        for (f, sha) in settings.iter().zip(util::in_parallel(&settings, |f| util::sha1_file(&self.instance.join(f)))) {
            out.insert(f.clone(), sha?);
        }
        Ok(out)
    }

    /// Is this a setting of both sides? Those of a mod that is not on the server are none.
    fn shares(&self, path: &str) -> bool {
        shared(path) && (!path.starts_with("config/") || graph::config_owner(path, &self.owners).is_none_or(|i| self.choices[i].on_server))
    }
}

/// Names a config file can have, and the jar they stand for.
fn owners(jars: &[Jar]) -> Vec<(String, usize)> {
    let of = |(i, j): (usize, &Jar)| j.meta.iter().flat_map(|m| std::iter::once(&m.id).chain(&m.name)).map(move |n| (graph::squash(n), i)).collect::<Vec<_>>();
    jars.iter().enumerate().flat_map(of).filter(|(k, _)| !k.is_empty()).collect()
}

/// Is this a setting that both sides have? Some are only about the screen and keys of one player.
fn shared(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    !name.ends_with("-client.toml") && !name.ends_with("-client.toml.bak") && !name.starts_with('.') && !path.starts_with("kubejs/client_scripts/") && !path.starts_with("config/jei/world/")
}

impl Launcher {
    async fn server_context(&self, dir: &Path, profile: &str) -> Result<Server> {
        let dir = Self::norm(dir);
        let _g = self.lock_pack(&dir).await?;
        let pack = Pack::load(&dir)?;
        let eff = pack.effective(profile)?;
        let (lock, _) = self.ensure_lock(&pack).await?;
        let running = self.running_session(&dir, profile).is_some();
        let synced = instance::sync(&self.ctx, &pack, &lock, profile, None, running).await?;
        if let Some(e) = synced.errors.first() {
            return Err(Error::Invalid(format!("the pack is not complete: {e}")));
        }
        let mut warnings: Vec<String> = synced.missing_manual.iter().map(|m| format!("{} has to be downloaded by hand and is missing", m.filename)).collect();
        let inst = paths::instance_dir(&dir, profile);
        let jars = {
            let (inst, loader, mc) = (inst.clone(), lock.loader, eff.minecraft.clone());
            blocking(move || Ok(side::read(&inst, loader, &mc))).await?
        };
        let hashes: Vec<String> = jars.iter().map(|j| j.sha1.clone()).collect();
        let modrinth = match hashes.is_empty() {
            true => Default::default(),
            false => Modrinth::new(self.ctx.http.clone(), &self.ctx.cfg()).server_sides(&hashes).await.unwrap_or_else(|e| {
                warnings.push(format!("Modrinth cannot be asked which mods work on servers: {e}"));
                Default::default()
            }),
        };
        let settings = pack.file.server.clone();
        let choices = side::choose(&jars, &lock.entries, &modrinth, &settings);
        let program = self.server_program(lock.loader, &eff.minecraft, &lock.loader_version).await?;
        Ok(Server {
            name: pack.file.pack.name.clone(),
            instance: inst,
            minecraft: eff.minecraft.clone(),
            loader: lock.loader,
            loader_version: lock.loader_version.clone(),
            settings,
            program,
            owners: owners(&jars),
            jars,
            choices,
            patched: eff.config.keys().map(|k| k.replace('\\', "/")).collect(),
            warnings,
            dir,
        })
    }

    async fn server_program(&self, kind: LoaderKind, mc: &str, lv: &str) -> Result<Program> {
        let ctx = &self.ctx;
        let store = ctx.paths.home.join("cache").join("servers");
        let version = install::version_json(ctx, mc, kind, lv).await?;
        let java = version.java_version.as_ref().map_or(8, |j| j.major_version);
        let mut flags = Vec::new();
        let mut files = Vec::new();
        if let Some((name, sha1, url)) = log4j(mc) {
            let dest = store.join(name);
            ctx.http.download(&DownloadItem { url: url.into(), dest: dest.clone(), sha1: Some(sha1.into()), size: None }).await?;
            files.push((name.to_string(), dest));
            flags.push(format!("-Dlog4j.configurationFile={name}"));
        } else if !meta::mc_at_least(mc, "1.18.1") {
            flags.push("-Dlog4j2.formatMsgNoLookups=true".into());
        }
        let mut p = Program { files, install: vec![], args: None, jar: String::new(), flags, java };
        match kind {
            LoaderKind::Vanilla => {
                let server = install::server_jar(ctx, mc).await?;
                let dest = store.join(mc).join("server.jar");
                ctx.http.download(&DownloadItem { url: server.url, dest: dest.clone(), sha1: server.sha1, size: server.size }).await?;
                p.files.push(("server.jar".into(), dest));
                p.jar = "server.jar".into();
            }
            LoaderKind::Fabric => {
                let base = kind.fabric_meta_base().unwrap_or_default();
                let installers: Vec<serde_json::Value> = ctx.http.json(&format!("{base}/versions/installer")).await?;
                let newest = installers.iter().find(|i| i["stable"] == true).or(installers.first()).and_then(|i| i["version"].as_str()).ok_or_else(|| Error::Other("Fabric lists no installer".into()))?;
                let dest = store.join(format!("fabric-{mc}-{lv}-{newest}.jar"));
                if !dest.exists() {
                    ctx.http.download(&DownloadItem { url: format!("{base}/versions/loader/{mc}/{lv}/{newest}/server/jar"), dest: dest.clone(), sha1: None, size: None }).await?;
                }
                p.files.push(("fabric-server-launch.jar".into(), dest));
                p.jar = "fabric-server-launch.jar".into();
            }
            LoaderKind::Quilt => {
                let dest = store.join("quilt-installer.jar");
                ctx.http.download(&DownloadItem { url: "https://quiltmc.org/api/v1/download-latest-installer/java-universal".into(), dest: dest.clone(), sha1: None, size: None }).await?;
                p.files.push(("quilt-installer.jar".into(), dest));
                p.install = ["-jar", "quilt-installer.jar", "install", "server", mc, lv, "--download-server", "--install-dir=."].map(String::from).to_vec();
                p.jar = "quilt-server-launch.jar".into();
            }
            LoaderKind::Forge | LoaderKind::NeoForge => {
                let (coord, repo) = loader::forge_artifact(kind, mc, lv)?;
                let rel = util::maven_path(&format!("{coord}:installer"))?;
                let dest = ctx.paths.libraries().join(&rel);
                if !dest.exists() {
                    ctx.http.download(&DownloadItem { url: format!("{repo}{rel}"), dest: dest.clone(), sha1: None, size: None }).await?;
                }
                p.files.push(("installer.jar".into(), dest));
                p.install = ["-jar", "installer.jar", "--installServer"].map(String::from).to_vec();
                if meta::mc_at_least(mc, "1.17") {
                    let folder = rel.rsplit_once('/').map_or("", |(d, _)| d);
                    p.args = Some((format!("libraries/{folder}/unix_args.txt"), format!("libraries/{folder}/win_args.txt")));
                }
                p.jar = "forge-*.jar".into();
            }
        }
        Ok(p)
    }

    /// Files of the bundle that are not the pack's own: path in the bundle and content.
    fn server_scaffold(&self, cx: &Server, o: &ServerOptions) -> Vec<(String, Vec<u8>)> {
        let memory = o.memory.clone().or(cx.settings.memory.clone()).unwrap_or_else(|| DEFAULT_MEMORY.into());
        let port = o.port.unwrap_or(PORT);
        let version = format!("{}-{}-{}", cx.loader.as_str(), cx.minecraft, cx.loader_version);
        let properties = format!("motd={}\nlevel-name=world\nallow-flight=true\nmax-tick-time=180000\nserver-port={PORT}\n", property(&cx.name));
        let mut out = vec![
            ("docker-compose.yml".to_string(), compose(cx, &memory, port, o.accept_eula)),
            ("start.sh".into(), start_sh(&cx.program, &memory, &version)),
            ("start.bat".into(), start_bat(&cx.program, &memory, &version)),
            ("README.md".into(), readme(cx, &cx.choices)),
            ("data/server.properties".into(), properties),
        ];
        if o.accept_eula {
            out.push(("data/eula.txt".into(), "# Accepted by the person who made this bundle: https://aka.ms/MinecraftEULA\neula=true\n".into()));
        }
        out.into_iter().map(|(n, t)| (n, t.into_bytes())).collect()
    }

    /// Write a server for the pack into a folder, or bring one up to date.
    pub async fn server_export(&self, dir: &Path, profile: &str, o: ServerOptions) -> Result<ServerReport> {
        let cx = self.server_context(dir, profile).await?;
        let out = o.out.as_ref().map_or_else(|| cx.dir.join(FOLDER), |p| Self::norm(p));
        if out == cx.dir || cx.instance.starts_with(&out) || out.starts_with(&cx.instance) {
            return Err(Error::Invalid("the server needs a folder of its own, not that of the pack".into()));
        }
        if let Some(w) = &o.world {
            crate::launch::control::world_exists(&cx.instance, w)?;
        }
        let target = Target::Folder(out.clone());
        let mut all = known(&cx.dir);
        let mut k = all.remove(&target.name()).unwrap_or_default();
        let (written, mut warnings) = self.server_bundle(&cx, &target, &o, &mut k).await?;
        if let Some(w) = &o.world {
            let (from, to) = (cx.instance.join("saves").join(w), out.join("data/world"));
            if to.exists() {
                warnings.push("data/world is there already and stays as it is".into());
            } else {
                blocking(move || util::walk_files(&from)?.into_iter().filter(|f| f != "session.lock").try_for_each(|f| util::replace_with_copy(&from.join(&f), &to.join(&f)))).await?;
            }
        }
        let mut sync = self.server_files(&cx, profile, &target, k, &SyncOptions { direction: Direction::Push, ..Default::default() }).await?;
        sync.written = written;
        sync.warnings.append(&mut warnings);
        let eula = std::fs::read_to_string(out.join("data/eula.txt")).is_ok_and(|t| t.lines().any(|l| l.replace(' ', "").eq_ignore_ascii_case("eula=true")));
        Ok(ServerReport { path: out.display().to_string(), minecraft: cx.minecraft, loader: cx.loader.as_str().into(), java: cx.program.java, mods: cx.choices, eula, sync })
    }

    /// Write the files around the game. What a person changed stays.
    async fn server_bundle(&self, cx: &Server, target: &Target, o: &ServerOptions, k: &mut Known) -> Result<(Vec<String>, Vec<String>)> {
        let Target::Folder(out) = target else {
            return Err(Error::Invalid("the bundle is written to a folder first".into()));
        };
        let (mut written, mut warnings) = (Vec::new(), Vec::new());
        for (rel, bytes) in self.server_scaffold(cx, o) {
            let to = out.join(&rel);
            let new = util::sha1_bytes(&bytes);
            let old = to.exists().then(|| util::sha1_file(&to)).transpose()?;
            // The game writes its own settings into these two.
            let once = rel.starts_with("data/");
            match old {
                Some(s) if s == new => {}
                Some(_) if once && !rel.ends_with("eula.txt") => {}
                Some(s) if !once && k.bundle.get(&rel) != Some(&s) => {
                    warnings.push(format!("{rel} was changed by you and stays as it is"));
                    continue;
                }
                _ => {
                    util::write_atomic(&to, &bytes)?;
                    #[cfg(unix)]
                    if rel.ends_with(".sh") {
                        use std::os::unix::fs::PermissionsExt;
                        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).ctx(&to)?;
                    }
                    written.push(rel.clone());
                }
            }
            k.bundle.insert(rel, new);
        }
        for (name, from) in &cx.program.files {
            let to = out.join("data").join(name);
            if !util::same_content(from, &to) {
                util::replace_with_copy(from, &to)?;
                written.push(format!("data/{name}"));
            }
        }
        Ok((written, warnings))
    }

    /// Make the pack and a server the same: new mods go there, changed settings go to whoever does not have them.
    pub async fn server_sync(&self, dir: &Path, profile: &str, o: SyncOptions) -> Result<SyncReport> {
        let cx = self.server_context(dir, profile).await?;
        let mut all = known(&cx.dir);
        let target = match &o.target {
            Some(t) => Target::parse(t)?,
            None => {
                let last = all.iter().max_by_key(|(_, k)| k.at_ms).map(|(t, _)| t.clone());
                Target::parse(&last.ok_or_else(|| Error::Invalid("give `target`: a folder, user@host:/folder or ssh://user@host:port/folder".into()))?)?
            }
        };
        let k = all.remove(&target.name()).unwrap_or_default();
        self.server_files(&cx, profile, &target, k, &o).await
    }

    /// Places this pack was synced with, and when.
    pub fn servers(&self, dir: &Path) -> Vec<(String, Known)> {
        let mut all: Vec<(String, Known)> = known(&Self::norm(dir)).into_iter().collect();
        all.sort_by_key(|(_, k)| std::cmp::Reverse(k.at_ms));
        all
    }

    async fn server_files(&self, cx: &Server, profile: &str, target: &Target, mut k: Known, o: &SyncOptions) -> Result<SyncReport> {
        let say = |f: f64, d: String| self.ctx.events.progress_profile(Some(&cx.dir.display().to_string()), Some(profile), None, "server", Some(f), d);
        let mut report = SyncReport { target: target.name(), dry_run: o.dry_run, warnings: cx.warnings.clone(), ..Default::default() };
        say(0.1, format!("looking at {}", target.name()));
        let mut there = target.list().await?;
        if matches!(target, Target::Ssh { .. }) && there.files.is_empty() {
            if !o.setup {
                return Err(Error::NotFound(format!(
                    "a server with mods or settings at {}{}; setup=true puts a new one there",
                    target.name(),
                    if there.exists { "" } else { " (the folder does not exist)" }
                )));
            }
            if !o.dry_run {
                report.written = self.server_setup(cx, target, o).await?;
                there = Listing { exists: true, data: true, files: Files::new() };
            }
            k = Known::default();
        }
        there.files.retain(|f, _| if sync::is_mod(f) { f.ends_with(".jar") || f.ends_with(".zip") } else { cx.shares(f) });
        let here = cx.files()?;
        let mut plan = sync::plan(&here, &there.files, &k.files, o.direction, o.prefer);
        // Player-only mods that were put there by hand are worth a word.
        for (j, c) in cx.jars.iter().zip(&cx.choices).filter(|(_, c)| !c.on_server) {
            if plan.extra_mods.contains(&format!("mods/{}", j.file)) {
                report.warnings.push(format!("{} is on the server, but {}", c.name, c.why));
            }
        }
        if !o.dry_run {
            if !plan.pull.is_empty() || !plan.delete_here.is_empty() {
                self.remember_state(&cx.dir, &format!("before taking settings from the server ({})", target.short())).await;
            }
            say(0.3, format!("sending {} files", plan.push.len()));
            let files: Vec<(String, PathBuf)> = plan.push.iter().map(|f| (f.clone(), cx.instance.join(f))).collect();
            target.put(files, there.data).await?;
            say(0.8, format!("fetching {} files", plan.pull.len()));
            let got = target.get(&plan.pull, there.data).await?;
            self.take_settings(cx, profile, &got, &plan.delete_here, &mut report.warnings)?;
            target.remove(&plan.delete_there, there.data).await?;
            // From now on, this is what both have.
            k.files.retain(|f, _| here.contains_key(f) || there.files.contains_key(f));
            k.files.extend(here.iter().filter(|(f, s)| there.files.get(*f) == Some(*s)).map(|(f, s)| (f.clone(), s.clone())));
            k.files.extend(plan.push.iter().filter_map(|f| Some((f.clone(), here.get(f)?.clone()))));
            k.files.extend(got.iter().map(|(f, b)| (f.clone(), util::sha1_bytes(b))));
            plan.delete_there.iter().chain(&plan.delete_here).for_each(|f| drop(k.files.remove(f)));
            (k.profile, k.at_ms) = (profile.into(), util::now_millis());
            let mut all = known(&cx.dir);
            all.insert(target.name(), k);
            util::write_atomic(&known_file(&cx.dir), &serde_json::to_vec_pretty(&all)?)?;
        }
        let n = |v: &Vec<String>, what: &str| (!v.is_empty()).then(|| format!("{} {what}", v.len()));
        let parts: Vec<String> = [
            n(&plan.push, if o.dry_run { "would go to the server" } else { "sent to the server" }),
            n(&plan.pull, if o.dry_run { "would come from the server" } else { "taken from the server" }),
            n(&plan.delete_there, if o.dry_run { "would be deleted there" } else { "deleted there" }),
            n(&plan.delete_here, if o.dry_run { "would be deleted here" } else { "deleted here" }),
            n(&plan.conflicts, "changed on both sides (say with `prefer` who is right)"),
            n(&plan.waiting, "changed on the other side and left alone this time"),
        ]
        .into_iter()
        .flatten()
        .collect();
        report.message = if parts.is_empty() { "everything is the same on both sides".into() } else { parts.join(", ") };
        if !o.dry_run && plan.push.len() + plan.delete_there.len() > 0 && matches!(target, Target::Ssh { .. }) && report.written.is_empty() {
            report.message += ". Restart the server to load it";
        }
        for l in [&mut plan.push, &mut plan.pull, &mut plan.waiting, &mut plan.conflicts] {
            l.sort();
        }
        say(1.0, report.message.clone());
        report.plan = plan;
        Ok(report)
    }

    /// Settings of the server come into the instance, and into the pack where it has a file of its own for them.
    fn take_settings(&self, cx: &Server, profile: &str, got: &BTreeMap<String, Vec<u8>>, gone: &[String], warnings: &mut Vec<String>) -> Result<()> {
        if got.is_empty() && gone.is_empty() {
            return Ok(());
        }
        let own = instance::override_files(&Pack::load(&cx.dir)?, profile)?;
        for (rel, bytes) in got {
            if let Some(p) = own.get(rel) {
                util::write_atomic(p, bytes)?;
            }
            util::write_atomic(&cx.instance.join(rel), bytes)?;
            if cx.patched.contains(rel) {
                warnings.push(format!("{rel}: pack.toml sets some values in this file, and they come back at the next launch"));
            }
        }
        for rel in gone {
            if let Some(p) = own.get(rel) {
                util::remove_if_exists(p)?;
            }
            util::remove_if_exists(&cx.instance.join(rel))?;
        }
        Ok(())
    }

    /// A whole new server in an empty place on another computer.
    async fn server_setup(&self, cx: &Server, target: &Target, o: &SyncOptions) -> Result<Vec<String>> {
        let tmp = self.ctx.paths.home.join("scratch").join(format!("bundle-{:08x}", rand::random::<u32>()));
        let options = ServerOptions { accept_eula: o.accept_eula, ..Default::default() };
        let done = async {
            let (written, _) = self.server_bundle(cx, &Target::Folder(tmp.clone()), &options, &mut Known::default()).await?;
            target.put(written.iter().map(|f| (f.clone(), tmp.join(f))).collect(), false).await?;
            Ok(written)
        }
        .await;
        let _ = std::fs::remove_dir_all(&tmp);
        done
    }
}

// ------------------------------------------------------------------ does it start?

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TestOptions {
    #[serde(default)]
    pub accept_eula: bool,
    #[serde(default)]
    pub memory: Option<String>,
    /// Leave out mods that turn out to be for players only, write that into pack.toml and try again.
    #[serde(default)]
    pub fix: bool,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// More would mean that something else is wrong.
const MAX_ROUNDS: usize = 12;

struct Run {
    ready_after: Option<Duration>,
    log: Vec<String>,
    exit: ExitInfo,
}

/// Somebody asks for a part of the game that only players have. The pack runs for players, so a class of
/// Minecraft that is missing here is one of those.
fn is_client_error(line: &str) -> bool {
    if line.contains("invalid dist DEDICATED_SERVER") || line.contains("in environment type SERVER") {
        return true;
    }
    let missing = ["NoClassDefFoundError: ", "ClassNotFoundException: ", "ClassMetadataNotFoundException: ", "TypeNotPresentException: Type "];
    missing.iter().filter_map(|m| line.split_once(m)).any(|(_, class)| {
        let class = class.replace('/', ".");
        ["net.minecraft.", "com.mojang.blaze3d.", "org.lwjgl."].iter().any(|p| class.starts_with(p))
    })
}

impl Launcher {
    /// Start the server once, in a throw-away folder, and see whether players could join.
    pub async fn server_test(&self, dir: &Path, profile: &str, o: TestOptions) -> Result<TestReport> {
        if !o.accept_eula {
            return Err(Error::Invalid("a server only starts when somebody accepts the Minecraft EULA (https://aka.ms/MinecraftEULA): accept_eula=true says that you do".into()));
        }
        let dir = Self::norm(dir);
        let job = self.begin_job("server", &dir)?;
        let s = self.scratch("server", &dir);
        let r = tokio::select! {
            biased;
            () = job.cancel.notified() => Err(Error::Cancelled("the test of the server")),
            r = Box::pin(self.server_rounds(&dir, profile, &o, &s.dir)) => r,
        };
        s.delete();
        r
    }

    pub fn server_test_stop(&self, dir: &Path) -> bool {
        self.cancel_job("server", &Self::norm(dir))
    }

    async fn server_rounds(&self, dir: &Path, profile: &str, o: &TestOptions, out: &Path) -> Result<TestReport> {
        let mut rounds: Vec<TestRound> = Vec::new();
        loop {
            let cx = self.server_context(dir, profile).await?;
            let target = Target::Folder(out.to_path_buf());
            let options = ServerOptions { accept_eula: true, memory: o.memory.clone(), ..Default::default() };
            self.server_bundle(&cx, &target, &options, &mut Known::default()).await?;
            self.test_files(&cx, out)?;
            let say = format!("starting the server with {} mods", cx.choices.iter().filter(|c| c.on_server).count());
            self.ctx.events.progress_profile(Some(&dir.display().to_string()), Some(profile), None, "server", None, say);
            let run = self.server_run(&cx, &out.join("data"), o).await?;
            let tail = run.log[run.log.len().saturating_sub(40)..].to_vec();
            if let Some(t) = run.ready_after {
                rounds.push(TestRound { ok: true, detail: format!("players could join after {} s", t.as_secs()), left_out: vec![] });
                let n: usize = rounds.iter().map(|r| r.left_out.len()).sum();
                let more = if n > 0 { format!("; {} that only players need {} left out (server.exclude in pack.toml)", graph::count(n, "mod", "mods"), if n == 1 { "was" } else { "were" }) } else { String::new() };
                return Ok(TestReport { ok: true, message: format!("the server starts{more}"), rounds, diagnosis: None, log_tail: tail, ready_after_ms: Some(t.as_millis() as u64) });
            }
            let data = out.join("data");
            let (d, client) = {
                let (log, exit) = (run.log.clone(), run.exit.clone());
                blocking(move || {
                    let crash = newest(&data.join("crash-reports"));
                    let report = crash.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
                    let client = log.iter().map(String::as_str).chain(report.lines()).any(is_client_error);
                    Ok((diagnose::of_run(&log, diagnose::Run { instance: Some(&data), crash: crash.as_deref(), exit: Some(&exit), failed: true }), client))
                })
                .await?
            };
            let guilty = if client { culprits(&cx, &d) } else { vec![] };
            let detail = d.summary.clone();
            if !o.fix || guilty.is_empty() || rounds.len() + 1 >= MAX_ROUNDS {
                let hint = match guilty.as_slice() {
                    [] => String::new(),
                    g => format!(". {} looks like a mod for players only: fix=true leaves it out", g.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")),
                };
                rounds.push(TestRound { ok: false, detail: detail.clone(), left_out: vec![] });
                return Ok(TestReport { ok: false, message: format!("the server does not start: {detail}{hint}"), rounds, diagnosis: Some(d), log_tail: tail, ready_after_ms: None });
            }
            self.leave_out(dir, &guilty).await?;
            rounds.push(TestRound { ok: false, detail, left_out: guilty.into_iter().map(|(n, _)| n).collect() });
        }
    }

    async fn leave_out(&self, dir: &Path, mods: &[(String, String)]) -> Result<()> {
        let _g = self.lock_pack(dir).await?;
        let mut all = Pack::load(dir)?.file.server.exclude;
        all.extend(mods.iter().map(|(_, ident)| ident.clone()));
        let mut ed = PackEditor::open(dir)?;
        ed.set(&edit::parse_path("server.exclude")?, &serde_json::json!(all))?;
        ed.save()?;
        Ok(())
    }

    /// The pack's files, linked; and settings that keep the test to this computer.
    fn test_files(&self, cx: &Server, out: &Path) -> Result<()> {
        let data = out.join("data");
        for d in remote::FOLDERS.iter().chain(&["world", "crash-reports", "logs"]) {
            let p = data.join(d);
            if p.exists() {
                std::fs::remove_dir_all(&p).ctx(&p)?;
            }
        }
        for rel in cx.files()?.keys() {
            match sync::is_mod(rel) {
                true => util::link_or_copy(&cx.instance.join(rel), &data.join(rel))?,
                false => util::replace_with_copy(&cx.instance.join(rel), &data.join(rel))?,
            }
        }
        let port = std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).unwrap_or(25599);
        let text = format!("server-ip=127.0.0.1\nserver-port={port}\nonline-mode=false\nlevel-seed=404\nview-distance=4\nmax-tick-time=-1\nallow-flight=true\nenable-status=true\n");
        util::write_atomic(&data.join("server.properties"), text.as_bytes())
    }

    async fn server_run(&self, cx: &Server, data: &Path, o: &TestOptions) -> Result<Run> {
        let quiet = |_: &str, _: Option<f64>, _: String| ();
        let (_, summary) = install::install(&self.ctx, &cx.minecraft, cx.loader, &cx.loader_version, None, false, &quiet).await?;
        let java = PathBuf::from(&summary.java);
        let p = &cx.program;
        let done = data.join(".mcpack-installed");
        let version = format!("{}-{}", cx.loader.as_str(), cx.loader_version);
        if !p.install.is_empty() && std::fs::read_to_string(&done).ok().as_deref() != Some(&version) {
            let out = process::background(&java).args(&p.install).current_dir(data).kill_on_drop(true).output().await.map_err(|e| Error::io(&java, e))?;
            if !out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).lines().rev().take(5).map(str::to_string).collect::<Vec<_>>();
                return Err(Error::Other(format!("the installer of {} did not work: {}", cx.loader.display(), text.join(" | "))));
            }
            std::fs::write(&done, &version).ctx(&done)?;
        }
        let memory = o.memory.clone().or(cx.settings.memory.clone()).unwrap_or_else(|| "3G".into());
        let mut c = process::background(&java);
        c.arg(format!("-Xmx{memory}")).args(&p.flags);
        match &p.args {
            Some((unix, windows)) => c.arg(format!("@{}", if cfg!(windows) { windows } else { unix })),
            None => c.arg("-jar").arg(jar_in(data, &p.jar)?),
        };
        let mut child = c
            .arg("nogui")
            .current_dir(data)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Error::io(&java, e))?;
        let started = Instant::now();
        let limit = Duration::from_secs(o.timeout_secs.unwrap_or(600).clamp(30, 3600));
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(1024);
        let (out, err) = (child.stdout.take().expect("stdout"), child.stderr.take().expect("stderr"));
        tokio::spawn(lines(BufReader::new(out), tx.clone()));
        tokio::spawn(lines(BufReader::new(err), tx));
        let mut log: Vec<String> = Vec::new();
        let mut ready_after = None;
        let mut ask = child.stdin.take();
        let mut end = started + limit;
        loop {
            match tokio::time::timeout_at(end.into(), rx.recv()).await {
                Ok(Some(l)) => {
                    // `Done (12.3s)! For help, type "help"`
                    if ready_after.is_none() && l.contains("Done (") && l.contains("For help") {
                        ready_after = Some(started.elapsed());
                        if let Some(mut i) = ask.take() {
                            let _ = i.write_all(b"stop\n").await;
                            let _ = i.flush().await;
                        }
                        end = Instant::now() + Duration::from_secs(90);
                    }
                    if log.len() < 100_000 {
                        log.push(l);
                    }
                }
                // All of its output has been read.
                Ok(None) => break,
                Err(_) => {
                    let _ = child.start_kill();
                    if ready_after.is_none() {
                        log.push(format!("[mcpack] the server was not ready after {} s", limit.as_secs()));
                    }
                    break;
                }
            }
        }
        let status = tokio::time::timeout(Duration::from_secs(20), child.wait()).await.ok().and_then(|s| s.ok());
        let exit = ExitInfo { code: status.and_then(|s| s.code()), at_ms: util::now_millis(), crashed: ready_after.is_none(), ..Default::default() };
        Ok(Run { ready_after, log, exit })
    }
}

async fn lines(mut r: impl tokio::io::AsyncBufRead + Unpin, tx: tokio::sync::mpsc::Sender<String>) {
    let mut b = Vec::new();
    while r.read_until(b'\n', &mut b).await.is_ok_and(|n| n > 0) {
        let l = util::text_of_line(&b);
        b.clear();
        if tx.send(l).await.is_err() {
            break;
        }
    }
}

fn newest(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_file()).max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// `forge-*.jar`: the one that is there.
fn jar_in(data: &Path, pattern: &str) -> Result<String> {
    let Some((start, end)) = pattern.split_once('*') else { return Ok(pattern.into()) };
    let names = std::fs::read_dir(data).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    let mut found: Vec<String> = names.filter(|n| n.starts_with(start) && n.ends_with(end)).collect();
    found.sort();
    found.pop().ok_or_else(|| Error::Other("the installer left no server behind".into()))
}

/// Name and how pack.toml can name them: the mods that asked for something only players have.
fn culprits(cx: &Server, d: &Diagnosis) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for p in d.problems.iter().filter(|p| p.severity == "error") {
        for (j, c) in cx.jars.iter().zip(&cx.choices).filter(|(_, c)| c.on_server) {
            let file = j.file.rsplit('/').next().unwrap_or(&j.file);
            let id = j.meta.as_ref().map(|m| m.id.as_str()).unwrap_or_default();
            let meant = p.files.iter().any(|f| f == file) || p.mods.iter().any(|m| !id.is_empty() && (m.eq_ignore_ascii_case(id) || m.eq_ignore_ascii_case(&c.name)));
            let ident = if id.is_empty() { file.to_string() } else { id.to_string() };
            if meant && !cx.settings.include.contains(&ident) && !out.iter().any(|(_, i)| *i == ident) {
                out.push((c.name.clone(), ident));
            }
        }
        // The first one that names somebody is the cause; the rest follows from it.
        if !out.is_empty() {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests;
