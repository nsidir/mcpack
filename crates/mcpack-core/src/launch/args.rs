//! Build the java command line from a version JSON.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::install::GameInstall;
use crate::meta::mojang::{rules_allow, Arg, Features, VersionJson};
use crate::meta::Platform;

#[derive(Debug, Clone)]
pub struct LaunchParams {
    pub username: String,
    pub uuid: String,
    pub game_dir: PathBuf,
    /// Largest heap in MB.
    pub heap_mb: u64,
    pub min_heap_mb: Option<u64>,
    pub extra_jvm: Vec<String>,
    pub extra_game: Vec<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub quick_play_world: Option<String>,
}

pub struct Command {
    pub java: PathBuf,
    pub args: Vec<String>,
    /// The classpath, when it does not fit on the command line.
    pub classpath_env: Option<String>,
}

/// Minecraft allows names of this length.
pub const MAX_NAME: usize = 16;

/// The name to play under. With a longer one, and since 1.18.2 with one that has spaces or letters
/// outside of ASCII, Minecraft lets a player into no world, not even into their own.
pub fn player_name(name: &str, minecraft: &str) -> String {
    let strict = crate::meta::mc_at_least(minecraft, "1.18.2");
    let mut out = String::new();
    for c in name.trim().chars().map(|c| if c.is_control() || (strict && !c.is_ascii_graphic()) { '_' } else { c }) {
        // Counted as Java does.
        if out.encode_utf16().count() + c.len_utf16() > MAX_NAME {
            break;
        }
        out.push(c);
    }
    if out.is_empty() { "Player".into() } else { out }
}

/// Java arguments as a list. A person may have pasted several into one entry; those are told apart when
/// every part is an option, so that paths with spaces stay whole.
pub fn split<'a>(args: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut out = Vec::new();
    for a in args.map(|a| a.trim()).filter(|a| !a.is_empty()) {
        match a.split_whitespace().all(|p| p.starts_with('-')) {
            true => out.extend(a.split_whitespace().map(String::from)),
            false => out.push(a.to_string()),
        }
    }
    out
}

/// Take `-Xmx4G` and the like out of Java arguments: the last one counts. What is no size stays, for
/// Java to complain about.
pub fn take_size(args: &mut Vec<String>, flag: &str) -> Option<u64> {
    let size = |a: &String| a.strip_prefix(flag).and_then(super::memory::parse_mb);
    let found = args.iter().rev().find_map(size);
    args.retain(|a| size(a).is_none());
    found
}

/// Can this version open a world by itself when it starts (1.20 and newer)?
pub fn has_quick_play(v: &VersionJson) -> bool {
    let game = v.arguments.iter().flat_map(|a| &a.game);
    game.flat_map(Arg::values).any(|s| s.contains("${quickPlaySingleplayer}"))
}

pub fn build(install: &GameInstall, params: &LaunchParams, p: &Platform) -> Command {
    let v = &install.version;
    let features = Features::default()
        .with("has_custom_resolution", params.width.is_some() && params.height.is_some())
        .with("is_quick_play_singleplayer", params.quick_play_world.is_some());

    let classpath = install
        .classpath
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(p.classpath_separator());

    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("auth_player_name", params.username.clone());
    vars.insert("version_name", v.id.clone());
    vars.insert("game_directory", params.game_dir.display().to_string());
    vars.insert("assets_root", install.assets_root.display().to_string());
    vars.insert(
        "game_assets",
        install.assets_root.join("virtual").join(&install.assets_index).display().to_string(),
    );
    vars.insert("assets_index_name", install.assets_index.clone());
    vars.insert("auth_uuid", params.uuid.clone());
    vars.insert("auth_access_token", "0".into());
    vars.insert("auth_session", "0".into());
    vars.insert("clientid", "0".into());
    vars.insert("auth_xuid", "0".into());
    vars.insert("user_type", "legacy".into());
    vars.insert("user_properties", "{}".into());
    vars.insert("version_type", v.kind.clone().unwrap_or_else(|| "release".into()));
    vars.insert("natives_directory", install.natives_dir.display().to_string());
    vars.insert("launcher_name", "mcpack".into());
    vars.insert("launcher_version", env!("CARGO_PKG_VERSION").into());
    vars.insert("classpath", classpath.clone());
    vars.insert("classpath_separator", p.classpath_separator().into());
    vars.insert("library_directory", install.libraries_dir.display().to_string());
    if let (Some(w), Some(h)) = (params.width, params.height) {
        vars.insert("resolution_width", w.to_string());
        vars.insert("resolution_height", h.to_string());
    }
    if let Some(world) = &params.quick_play_world {
        vars.insert("quickPlaySingleplayer", world.clone());
    }

    let subst = |s: &str| -> String {
        let mut out = s.to_string();
        let mut from = 0;
        while let Some(rel) = out[from..].find("${") {
            let start = from + rel;
            let Some(end_rel) = out[start..].find('}') else { break };
            let end = start + end_rel;
            let key = out[start + 2..end].to_string();
            let val = vars.get(key.as_str()).cloned().unwrap_or_default();
            out.replace_range(start..=end, &val);
            from = start + val.len();
        }
        out
    };

    let mut jvm = vec![format!("-Xmx{}M", params.heap_mb)];
    if let Some(m) = params.min_heap_mb {
        // The JVM does not start when it is more than the maximum.
        jvm.push(format!("-Xms{}M", m.min(params.heap_mb)));
    }
    if !chooses_collector(&params.extra_jvm) {
        jvm.extend(collector(v, install.java_major, p));
    }
    // Names of worlds, players and folders in any language; Windows would give them another way.
    jvm.extend(["stdout", "stderr"].iter().flat_map(|s| [format!("-Dsun.{s}.encoding=UTF-8"), format!("-D{s}.encoding=UTF-8")]));
    let mut game: Vec<String> = Vec::new();

    match &v.arguments {
        Some(args) => {
            for a in &args.jvm {
                push_arg(&mut jvm, a, p, &features, &subst);
            }
            for a in &args.game {
                push_arg(&mut game, a, p, &features, &subst);
            }
        }
        None => {
            jvm.push(subst("-Djava.library.path=${natives_directory}"));
            jvm.push("-cp".into());
            jvm.push(classpath.clone());
            if let Some(legacy) = &v.minecraft_arguments {
                for part in legacy.split_whitespace() {
                    game.push(subst(part));
                }
                // Versions before 1.13 do not list them, but 1.6 and newer understand them.
                if let (Some(w), Some(h), true) = (params.width, params.height, legacy.contains("--username")) {
                    game.extend(["--width".into(), w.to_string(), "--height".into(), h.to_string()]);
                }
            }
        }
    }
    // Drop flags whose placeholder values we left empty (quick play paths etc.).
    game = strip_unvalued(game);

    jvm.extend(params.extra_jvm.iter().cloned());
    let mut args = jvm;
    args.push(v.main_class.clone().unwrap_or_else(|| "net.minecraft.client.main.Main".into()));
    args.extend(game);
    args.extend(params.extra_game.iter().cloned());
    let classpath_env = if p.os == "windows" { shorten(&mut args) } else { None };
    Command { java: install.java.clone(), args, classpath_env }
}

/// Windows allows 32767 characters on a command line, which a long classpath can exceed. Java takes it
/// from the environment as well.
fn shorten(args: &mut Vec<String>) -> Option<String> {
    const MOST: usize = 32_000;
    // Each argument can get quotes and a space.
    if args.iter().map(|a| a.encode_utf16().count() + 3).sum::<usize>() < MOST {
        return None;
    }
    let i = args.iter().position(|a| a == "-cp" || a == "-classpath")?;
    let classpath = args.drain(i..i + 2).nth(1)?;
    Some(classpath)
}

fn chooses_collector(jvm: &[String]) -> bool {
    jvm.iter().any(|a| a.starts_with("-XX:+Use") && a.ends_with("GC"))
}

/// Garbage collector settings, without which the game stutters: those Mojang gives for the version,
/// else the ones its launcher uses for all others.
fn collector(v: &VersionJson, java_major: Option<u32>, p: &Platform) -> Vec<String> {
    let features = Features::default();
    let of_version = v.arguments.as_ref().map(|a| &a.default_user_jvm).filter(|d| !d.is_empty());
    let needed = v.java_version.as_ref().map(|j| j.major_version);
    match of_version {
        // Made for exactly this Java.
        Some(args) if java_major == needed => {
            let mut out = Vec::new();
            args.iter().for_each(|a| push_arg(&mut out, a, p, &features, &|s| s.to_string()));
            // The heap size is set already.
            out.retain(|a| !["-Xmx", "-Xms", "-XX:ErgoHeapSizeLimit", "-XX:MaxRAMPercentage"].iter().any(|x| a.starts_with(x)));
            out
        }
        // 32-bit Java has no G1 everywhere.
        _ if !p.is_64bit() => vec![],
        _ => ["-XX:+UnlockExperimentalVMOptions", "-XX:+UseG1GC", "-XX:G1NewSizePercent=20", "-XX:G1ReservePercent=20", "-XX:MaxGCPauseMillis=50", "-XX:G1HeapRegionSize=32M"]
            .map(String::from)
            .to_vec(),
    }
}

fn push_arg(out: &mut Vec<String>, a: &Arg, p: &Platform, features: &Features, subst: &dyn Fn(&str) -> String) {
    match a {
        Arg::Plain(s) => out.push(subst(s)),
        Arg::Ruled { rules, .. } => {
            if rules_allow(Some(rules), p, features) {
                out.extend(a.values().iter().map(|s| subst(s)));
            }
        }
    }
}

/// Remove `--flag` entries followed by an empty value (placeholders we did not fill).
fn strip_unvalued(game: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(game.len());
    let mut i = 0;
    while i < game.len() {
        let cur = &game[i];
        if cur.starts_with("--") {
            if let Some(next) = game.get(i + 1) {
                if next.is_empty() {
                    i += 2;
                    continue;
                }
            }
        }
        out.push(cur.clone());
        i += 1;
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::install::tests::fake_install;

    const WINDOWS: Platform = Platform { os: "windows", arch: "x86_64" };

    fn install(version: &str, java: u32) -> GameInstall {
        GameInstall { version: serde_json::from_str(version).unwrap(), java_major: Some(java), ..fake_install() }
    }

    pub(crate) fn params() -> LaunchParams {
        LaunchParams {
            username: "Player".into(),
            uuid: "0".into(),
            game_dir: "game".into(),
            heap_mb: 4096,
            min_heap_mb: None,
            extra_jvm: vec![],
            extra_game: vec![],
            width: None,
            height: None,
            quick_play_world: None,
        }
    }

    #[test]
    fn names_minecraft_accepts() {
        for (name, minecraft, used) in [
            ("Steve_123", "1.21.1", "Steve_123"),
            (" Jörg K ", "1.21.1", "J_rg_K"),
            (" Jörg K ", "1.18.1", "Jörg K"),
            ("Νίκος", "26.4.1", "_____"),
            ("a name that is far too long", "1.12.2", "a name that is f"),
            ("", "1.12.2", "Player"),
        ] {
            assert_eq!(player_name(name, minecraft), used);
        }
    }

    const OLD: &str = r#"{"id":"1.12.2","mainClass":"M","minecraftArguments":"--username ${auth_player_name} --version ${version_name}"}"#;
    const NEW: &str = r#"{"id":"26.4","mainClass":"M","javaVersion":{"component":"c","majorVersion":25},"arguments":{
        "default-user-jvm":[
            {"value":["-XX:ErgoHeapSizeLimit=4G","-XX:MaxRAMPercentage=25","-XX:+AlwaysPreTouch"]},
            {"rules":[{"action":"allow","os":{"name":"windows","versionRange":{"min":"10.0.17134"}}}],"value":["-XX:+UseZGC"]},
            {"rules":[{"action":"allow","os":{"name":"windows","versionRange":{"max":"10.0.17134"}}}],"value":["-XX:+UseG1GC"]}],
        "jvm":["-cp","${classpath}"],
        "game":["--username","${auth_player_name}",{"rules":[{"action":"allow","features":{"is_quick_play_singleplayer":true}}],"value":["--quickPlaySingleplayer","${quickPlaySingleplayer}"]}]}}"#;

    #[test]
    fn old_versions() {
        let (i, mut p) = (install(OLD, 8), params());
        (p.width, p.height, p.min_heap_mb) = (Some(1280), Some(720), Some(9000));
        let c = build(&i, &p, &WINDOWS);
        let line = c.args.join(" ");
        assert!(line.starts_with("-Xmx4096M -Xms4096M -XX:+UnlockExperimentalVMOptions -XX:+UseG1GC"), "{line}");
        assert!(line.ends_with("-cp a.jar;client.jar M --username Player --version 1.12.2 --width 1280 --height 720"), "{line}");
        assert!(c.classpath_env.is_none() && !has_quick_play(&i.version));
    }

    #[test]
    fn new_versions_bring_their_own_collector() {
        let (i, mut p) = (install(NEW, 25), params());
        p.quick_play_world = Some("w".into());
        let line = build(&i, &p, &WINDOWS).args.join(" ");
        assert!(line.contains("-XX:+AlwaysPreTouch -XX:+UseZGC") && !line.contains("G1GC") && !line.contains("MaxRAM"), "{line}");
        assert!(line.ends_with("--quickPlaySingleplayer w") && has_quick_play(&i.version));
        // Another Java may not know those options.
        assert!(build(&install(NEW, 26), &p, &WINDOWS).args.contains(&"-XX:+UseG1GC".to_string()));
    }

    #[test]
    fn the_players_collector_wins() {
        let mut p = params();
        // Not a collector.
        p.extra_jvm = vec!["-XX:-UseGCOverheadLimit".into(), "-XX:+UseStringDeduplication".into()];
        assert!(build(&install(OLD, 8), &p, &WINDOWS).args.contains(&"-XX:+UseG1GC".to_string()));
        // Two at once, and the JVM does not start.
        p.extra_jvm.push("-XX:+UseShenandoahGC".into());
        assert!(!build(&install(OLD, 8), &p, &WINDOWS).args.iter().any(|a| a.contains("G1")));
    }

    #[test]
    fn arguments_as_people_write_them() {
        let split = |a: &[&str]| split(a.iter().map(|s| s.to_string()).collect::<Vec<_>>().iter());
        assert_eq!(split(&["-Xmx4G -XX:+UseG1GC", " -Da=b ", "", "-Dp=C:\\My Games\\x"]), ["-Xmx4G", "-XX:+UseG1GC", "-Da=b", "-Dp=C:\\My Games\\x"]);
        let mut args = split(&["-Xmx2G -Xmx3072m -Xmxlots -Xmn1G"]);
        assert_eq!(take_size(&mut args, "-Xmx"), Some(3072));
        assert_eq!(args, ["-Xmxlots", "-Xmn1G"]);
        assert_eq!(take_size(&mut args, "-Xms"), None);
    }

    #[test]
    fn long_command_lines_on_windows() {
        let mut i = install(OLD, 8);
        i.classpath = (0..400).map(|n| PathBuf::from(format!("C:/Users/somebody/AppData/Roaming/mcpack/cache/libraries/some/group/{n}/library.jar"))).collect();
        let c = build(&i, &params(), &WINDOWS);
        assert!(c.classpath_env.is_some_and(|e| e.contains("/399/library.jar")) && !c.args.contains(&"-cp".to_string()));
        assert!(c.args.contains(&"M".to_string()) && !c.args.iter().any(|a| a.contains("library.jar")));
        let linux = Platform { os: "linux", arch: "x86_64" };
        assert!(build(&i, &params(), &linux).classpath_env.is_none());
    }

    #[test]
    fn strips_empty_flags() {
        let v = vec!["--a".into(), "1".into(), "--quickPlayPath".into(), "".into(), "--b".into(), "x".into()];
        assert_eq!(strip_unvalued(v), vec!["--a", "1", "--b", "x"]);
    }
}
