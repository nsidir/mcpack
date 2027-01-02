//! Turn logs and crash reports into structured, actionable problems.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;

use crate::graph::classfile::is_platform_class;
use crate::launch::ExitInfo;
use crate::{registry, util};

mod jars;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Problem {
    /// Stable kind: missing_dependency, wrong_dependency_version, incompatible_mods, duplicate_mod,
    /// wrong_loader, mixin_failure, mod_crash, suspected_mods, missing_class, class_not_loaded,
    /// version_mismatch, out_of_memory, system_memory, wrong_java, jvm_options, graphics_driver,
    /// native_crash, missing_library, no_display, damaged_file, disk_full, no_access, world_in_use, crash, ...
    pub kind: String,
    /// `error` | `warning`
    pub severity: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mods: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// Jar files involved (mods/ filenames), when known.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

impl Problem {
    pub fn error(kind: &str, message: impl Into<String>) -> Self {
        Self { kind: kind.into(), severity: "error".into(), message: message.into(), mods: vec![], suggestion: None, evidence: vec![], files: vec![] }
    }
    pub fn warning(kind: &str, message: impl Into<String>) -> Self {
        Self { severity: "warning".into(), ..Self::error(kind, message) }
    }
    pub fn mods(mut self, m: Vec<String>) -> Self {
        self.mods = m;
        self
    }
    pub fn suggest(mut self, s: impl Into<String>) -> Self {
        self.suggestion = Some(s.into());
        self
    }
    pub fn files(mut self, f: Vec<String>) -> Self {
        self.files = f;
        self
    }
    pub fn evidence(mut self, e: impl Into<String>) -> Self {
        self.evidence.push(e.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Diagnosis {
    pub summary: String,
    pub problems: Vec<Problem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crash_report: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crash_description: Option<String>,
    /// The mod loader's own suggested fixes ("Install X", "Replace Y").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub loader_suggestions: Vec<String>,
    /// Most relevant log/stack lines.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excerpt: Vec<String>,
}

/// What is known about the run of the game behind a log.
#[derive(Debug, Clone, Copy, Default)]
pub struct Run<'a> {
    /// The game's folder: with it, the jars tell which mod a class belongs to.
    pub instance: Option<&'a Path>,
    pub crash: Option<&'a Path>,
    pub exit: Option<&'a ExitInfo>,
    /// It did not come as far as it should have, although it may still be running.
    pub failed: bool,
}

/// Crash reports are small; the largest ones list thousands of entities.
const MAX_REPORT: u64 = 16 << 20;
/// More of a log than this tells nothing new.
const MAX_LOG: u64 = 48 << 20;
/// When no crash report says what ended the game, it is in the last lines of the log.
const LAST_LINES: usize = 400;
const MAX_PROBLEMS: usize = 40;

/// Explain a run of the game from its log, its crash report and the way it ended.
pub fn of_run(log: &[String], run: Run) -> Diagnosis {
    let text = run.crash.and_then(|p| registry::read_ends(p, MAX_REPORT).ok()).map(|b| b.split(|c| *c == b'\n').map(util::text_of_line).collect::<Vec<_>>());
    let mut f = scan(log, run.crash.zip(text.as_deref()), run.exit, run.failed);
    if let Some(instance) = run.instance {
        jars::explain(&mut f, instance);
    }
    f.finish()
}

/// The findings before they are put in order.
struct Findings {
    d: Diagnosis,
    failed: bool,
    how: Option<String>,
    /// Classes that were not found, by the message of their problem.
    missing: Vec<(String, String)>,
    /// Classes of mods in the stack trace of what ended the game, the innermost first.
    stack: Vec<String>,
    /// Forge up to 1.12 was starting coremods.
    starting_coremods: bool,
}

struct Patterns {
    requires: Regex,
    forge_dep: Regex,
    forge_requires: Regex,
    neoforge_missing: Regex,
    legacy_requires: Regex,
    wrong_loader: Regex,
    loader_version: Regex,
    incompatible: Regex,
    duplicate: Regex,
    duplicate_files: Regex,
    mod_crash: Vec<Regex>,
    mixin_mod: Regex,
    mixin_cfg: Regex,
    mixin_handler: Regex,
    class_version: Regex,
    java_too_new: Regex,
    missing_class: Regex,
    mismatch: Regex,
    jvm: Regex,
    library: Regex,
    jar: Regex,
    frame: Regex,
    native_frame: Regex,
    crash_desc: Regex,
    suspected: Regex,
    mod_id: Regex,
    solution: Regex,
    exception: Regex,
    colour: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    let re = |s: &str| Regex::new(s).expect("a pattern of the crash analysis");
    P.get_or_init(|| Patterns {
        // Forge 1.18+: "Mod ID: 'architectury', Requested by: 'ftblibrary', Expected range: '[9,)', Actual version: '[MISSING]'"
        forge_dep: re(r"Mod ID: '(?P<dep>[^']+)', Requested by: '(?P<id>[^']+)', Expected range: '(?P<range>[^']*)', Actual version: '(?P<actual>[^']*)'"),
        // Forge 1.13 – 1.17 / NeoForge: "Mod ftblibrary requires architectury 9.1.10 or above"
        forge_requires: re(r"\bMod (?P<id>[a-z0-9_.\-]+) (?:only )?requires (?P<dep>[a-z0-9_.\-]+) (?P<req>(?:any|above|below|between|[\[(]?\d)[^\n]*?)\s*$"),
        // NeoForge: "Currently, architectury is not installed"
        neoforge_missing: re(r"Currently, (?P<dep>[a-z0-9_.\-]+) is not installed"),
        // FML 1.7 – 1.12: "Mod jei (Just Enough Items) requires [forge@[14.23.5.2816,)]"
        legacy_requires: re(r"Mod (?P<id>\S+) \((?P<name>[^)]*)\) requires \[(?P<deps>[^\n]*)\]"),
        // NeoForge/Forge: "File sodium.jar is a Fabric mod and cannot be loaded"
        wrong_loader: re(r"(?:File|Mod file) (?P<file>.+?) is (?:a|an) (?P<loader>Fabric|Quilt|Forge|NeoForge|LiteLoader|Rift)(?: mod)?(?: and)? cannot be loaded"),
        // Forge/NeoForge: "Mod File create.jar needs language provider javafml:47 or above to load. We have found 43"
        loader_version: re(r"(?i)Mod File (?P<file>.+?) needs language provider (?P<lang>\w+):(?P<want>\S+)(?:.*?We have found (?P<have>[\w.]+))?"),
        // Fabric names a missing mod by its id alone, one that is there by its name.
        requires: re(
            r"Mod '(?P<name>.+?)' \((?P<id>[^)]+)\) (?P<ver>\S+) requires (?P<req>.+?) of (?:mod )?(?:'(?P<dep>[^']+)'(?: \((?P<depid>[^)]+)\))?|(?P<bare>[a-zA-Z][\w\-]+)),? (?P<rest>.*)$",
        ),
        incompatible: re(
            r"Mod '(?P<name>.+?)' \((?P<id>[^)]+)\) \S+ is incompatible with (?P<req>.+?) of (?:mod )?(?:'(?P<dep>[^']+)'(?: \((?P<depid>[^)]+)\))?|(?P<bare>[a-zA-Z][\w\-]+))",
        ),
        duplicate: re(r"(?i)(?:mod id '?([a-z0-9_\-]+)'? is (?:duplicated|provided by more than one)|duplicate mods? (?:found|for)[^']*'([a-z0-9_\-]+)')"),
        // FML up to 1.12: "Found a duplicate mod jei at [mods/a.jar, mods/b.jar]", later "Mod ID: 'jei' from mod files: a.jar, b.jar"
        duplicate_files: re(r"(?:Found a duplicate mod (?P<id>\S+) at|Mod ID: '(?P<id2>[^']+)' from mod files:) \[?(?P<files>[^\]\n]+)"),
        mod_crash: vec![
            re(r"Caught exception from (?P<name>.+?) \((?P<id>[\w\-.]+)\)"),
            re(r"(?P<name>[^\[\]:]+?) \((?P<id>[\w\-.]+)\) (?:has failed to load correctly|encountered an error during the )"),
            re(r"Could not execute entrypoint stage '[^']*' due to errors, provided by '(?P<id>[^']+)'"),
            re(r"Failed to create mod instance\. ModID: (?P<id>[\w\-.]+),"),
        ],
        mixin_mod: re(r"(?i)mixin apply for mod ([a-z0-9_\-]+) failed|from mod ([a-z0-9_\-]+)"),
        mixin_cfg: re(r"(?:mixins?\.)?([a-zA-Z0-9_\-]+)(?:\.[\w\-]+)*\.json:"),
        mixin_handler: re(r"\.[\w]+\$[a-z]{3}\d{3}\$([a-z][\w\-]*)\$"),
        class_version: re(r"class file version (\d+)\.\d+\), this version of the Java Runtime only recognizes class file versions up to (\d+)"),
        java_too_new: re(r"Unsupported class file major version (\d+)"),
        missing_class: re(r"(?:NoClassDefFoundError|ClassNotFoundException|TypeNotPresentException: Type):? ([A-Za-z_$][\w$./]*)"),
        mismatch: re(r"(NoSuchMethodError|NoSuchFieldError|AbstractMethodError|IncompatibleClassChangeError)(?:: (.+))?$"),
        jvm: re(
            r"^(?:\[[^\]]*\] )?(?:Error: )?(?P<why>(?:Invalid (?:maximum|initial|thread stack|minimum)|Unrecognized (?:VM )?option|Could not reserve enough space|Initial heap size set to a larger|Conflicting (?:collector|GC)|Improperly specified VM option|Too (?:small|large) (?:maximum|initial)|Unable to open debugger port|Error opening zip file or JAR manifest missing|agent library failed|VM option ').*)$",
        ),
        library: re(r"\b(lib[\w.+\-]+?\.so[.\d]*): cannot open shared object file"),
        jar: re(r#"([^\s/\\'"\[\]:,]+\.jar)\b"#),
        frame: re(r"^\s*(?:.*\]: )?\s*at (?:[^\s(]*/)?([\w$]+(?:\.[\w$]+)+)\.[\w$<>]+\("),
        native_frame: re(r"^#\s+(?:C|V)\s+\[([^\]+]+)\+0x"),
        crash_desc: re(r"^Description: (.+)$"),
        suspected: re(r"Suspected Mods?(?:\(s\))?: (.+)$"),
        mod_id: re(r"\(([A-Za-z0-9_\-.]+)\)"),
        solution: re(r"^\s*-\s*(Install|Replace|Remove|Upgrade|Downgrade) .+"),
        exception: re(r"^(?:Caused by: |Exception in thread .*? )?([a-zA-Z_$][\w$.]*(?:Exception|Error|Throwable))(?::|$)"),
        colour: re("§."),
    })
}

/// Map common API packages to the mod that provides them.
fn mod_for_class(class: &str) -> Option<&'static str> {
    const MAP: &[(&str, &str)] = &[
        ("net.fabricmc.fabric.", "fabric-api"),
        ("org.quiltmc.qsl.", "qsl"),
        ("me.shedaniel.clothconfig", "cloth-config"),
        ("me.shedaniel.autoconfig", "cloth-config"),
        ("dev.architectury.", "architectury-api"),
        ("com.terraformersmc.modmenu.", "modmenu"),
        ("software.bernie.geckolib", "geckolib"),
        ("dev.isxander.yacl", "yacl"),
        ("net.caffeinemc.mods.sodium", "sodium"),
        ("me.jellysquid.mods.sodium", "sodium"),
        ("net.irisshaders.", "iris"),
        ("org.ladysnake.cca", "cardinal-components-api"),
        ("dev.onyxstudios.cca", "cardinal-components-api"),
        ("fuzs.puzzleslib", "puzzles-lib"),
        ("com.teamresourceful.resourcefullib", "resourceful-lib"),
        ("snownee.kiwi", "kiwi"),
        ("vazkii.patchouli", "patchouli"),
        ("mod.azure.azurelib", "azurelib"),
        ("eu.midnightdust.lib", "midnightlib"),
        ("top.theillusivec4.curios", "curios"),
        ("mezz.jei", "jei"),
        ("com.github.alexthe666.citadel", "citadel"),
        ("net.blay09.mods.balm", "balm"),
        ("thedarkcolour.kotlinforforge", "kotlin-for-forge"),
        ("com.mrcrayfish.framework", "framework"),
        ("net.mehvahdjukaar.moonlight", "moonlight"),
        ("dev.ftb.mods.ftblibrary", "ftb-library-forge"),
        ("team.creative.creativecore", "creativecore"),
        ("com.creativemd.creativecore", "creativecore"),
        ("com.teamabnormals.blueprint", "blueprint"),
        ("vazkii.autoreglib", "autoreglib"),
        ("dev.latvian.mods.rhino", "rhino"),
        ("dev.latvian.mods.kubejs", "kubejs"),
        ("com.llamalad7.mixinextras", "mixinextras"),
        ("fuzs.forgeconfigapiport", "forge-config-api-port"),
        // Minecraft 1.12 and older.
        ("zone.rong.mixinbooter", "mixinbooter"),
        ("baubles.", "baubles"),
        ("codechicken.lib", "codechicken-lib-1-8"),
        ("slimeknights.mantle", "mantle"),
        ("net.shadowfacts.forgelin", "shadowfacts-forgelin"),
        ("com.cleanroommc.modularui", "modularui"),
        ("com.cleanroommc.groovyscript", "groovyscript"),
        ("crafttweaker.", "crafttweaker"),
        ("mcjty.lib", "mcjtylib"),
        ("com.gtnewhorizon.gtnhlib", "gtnhlib"),
        ("com.gtnewhorizons.angelica", "angelica"),
        ("com.gtnewhorizon.gtnhmixins", "gtnhmixins"),
        ("io.github.legacymoddingmc.unimixins", "unimixins"),
    ];
    MAP.iter().find(|(p, _)| class.starts_with(p)).map(|(_, m)| *m)
}

/// Loaders whose own classes are missing in a pack for another one.
fn loader_of_class(class: &str) -> Option<&'static str> {
    const MAP: &[(&str, &str)] =
        &[("net.minecraftforge.", "Forge"), ("net.neoforged.", "NeoForge"), ("net.fabricmc.loader.", "Fabric"), ("net.fabricmc.api.", "Fabric"), ("org.quiltmc.loader.", "Quilt")];
    MAP.iter().find(|(p, _)| class.starts_with(p)).map(|(_, l)| *l)
}

/// The package that has a library, on the distributions most people use.
fn package_for(lib: &str) -> String {
    const MAP: &[(&str, &str, &str, &str)] = &[
        ("libXtst", "libxtst6", "libXtst", "libxtst"),
        ("libXrender", "libxrender1", "libXrender", "libxrender"),
        ("libXi", "libxi6", "libXi", "libxi"),
        ("libXext", "libxext6", "libXext", "libxext"),
        ("libX11", "libx11-6", "libX11", "libx11"),
        ("libXrandr", "libxrandr2", "libXrandr", "libxrandr"),
        ("libXcursor", "libxcursor1", "libXcursor", "libxcursor"),
        ("libXinerama", "libxinerama1", "libXinerama", "libxinerama"),
        ("libXxf86vm", "libxxf86vm1", "libXxf86vm", "libxxf86vm"),
        ("libGLX", "libglx0", "libglvnd-glx", "libglvnd"),
        ("libGL", "libgl1", "libglvnd-glx", "libglvnd"),
        ("libEGL", "libegl1", "libglvnd-egl", "libglvnd"),
        ("libopenal", "libopenal1", "openal-soft", "openal"),
        ("libflite", "libflite1", "flite", "flite"),
        ("libfreetype", "libfreetype6", "freetype", "freetype2"),
        ("libfontconfig", "libfontconfig1", "fontconfig", "fontconfig"),
    ];
    match MAP.iter().find(|(l, ..)| lib.starts_with(l)) {
        Some((_, debian, fedora, arch)) => format!("install it: {debian} on Debian/Ubuntu, {fedora} on Fedora, {arch} on Arch"),
        None => "install the package of your Linux distribution that has it".into(),
    }
}

/// Parts of a graphics driver by the names of their files.
fn is_graphics_driver(lib: &str) -> bool {
    let l = lib.to_ascii_lowercase();
    const NAMES: &[&str] = &["nvoglv", "atio", "atig", "amdvlk", "aticfx", "libglx_", "libnvidia", "libgallium", "_dri.so", "swrast", "opengl32", "libgl.", "radeonsi", "libegl"];
    NAMES.iter().any(|n| l.contains(n)) || (l.starts_with("ig") && (l.contains("icd") || l.contains("umd")))
}

impl Findings {
    /// Add a problem once; the more serious of two equal ones stays.
    fn push(&mut self, p: Problem) {
        match self.d.problems.iter().position(|x| x.kind == p.kind && x.message == p.message) {
            Some(i) if p.severity == "error" => self.d.problems[i].severity = p.severity,
            Some(_) => {}
            None if self.d.problems.len() < MAX_PROBLEMS || p.severity == "error" => self.d.problems.push(p),
            None => {}
        }
    }

    fn finish(mut self) -> Diagnosis {
        // "a mixin failed" says nothing once it is known whose.
        if self.d.problems.iter().any(|p| p.kind == "mixin_failure" && !p.mods.is_empty()) {
            self.d.problems.retain(|p| p.kind != "mixin_failure" || !p.mods.is_empty());
        }
        let d = &mut self.d;
        d.problems.sort_by_key(|p| p.severity != "error");
        d.problems.truncate(MAX_PROBLEMS);
        if self.failed && !d.problems.iter().any(|p| p.severity == "error") {
            let why = d.crash_description.clone().or_else(|| d.excerpt.iter().find(|l| patterns().exception.is_match(l)).cloned());
            let msg = why.or_else(|| d.excerpt.first().cloned()).unwrap_or_else(|| match &self.how {
                Some(how) => format!("the game ended {how} and did not say why"),
                None => "the game did not start properly, and its log does not say why".into(),
            });
            d.problems.insert(0, Problem::error("crash", msg).suggest("look at `excerpt` and the crash report; take out the mods added last, half of them at a time"));
        }
        let errors: Vec<&Problem> = d.problems.iter().filter(|p| p.severity == "error").collect();
        d.summary = match (errors.as_slice(), d.problems.len()) {
            ([], 0) => "no problems detected".into(),
            ([], n) => format!("no errors; {n} warning(s): {}", d.problems[0].message),
            ([one], _) => one.message.clone(),
            ([first, rest @ ..], _) => format!("{} (and {} more)", first.message, rest.len()),
        };
        self.d
    }
}

/// Go through the log and the crash report.
fn scan(log: &[String], crash: Option<(&Path, &[String])>, exit: Option<&ExitInfo>, failed: bool) -> Findings {
    let p = patterns();
    let ended = exit.is_some_and(|e| e.crashed);
    let mut f = Findings {
        d: Diagnosis { crash_report: crash.map(|(path, _)| path.display().to_string()), ..Default::default() },
        failed: failed || ended || crash.is_some(),
        how: exit.map(ExitInfo::how),
        missing: vec![],
        stack: vec![],
        starting_coremods: false,
    };
    let report: &[String] = crash.map(|(_, t)| t).unwrap_or_default();
    // Logs are full of errors that somebody expected and dealt with. Only those near the end of a game
    // that failed are taken for its cause.
    let cause_from = match () {
        _ if crash.is_some() => log.len(),
        _ if ended => log.len().saturating_sub(LAST_LINES),
        _ if failed => 0,
        _ => usize::MAX,
    };
    for (i, line) in log.iter().chain(report).enumerate() {
        let soft: fn(&str, String) -> Problem = if i >= cause_from { Problem::error } else { Problem::warning };
        // Forge colours the names in its messages.
        let plain = if line.contains('§') { Cow::Owned(p.colour.replace_all(line, "").into_owned()) } else { Cow::Borrowed(line.as_str()) };
        scan_line(&mut f, p, &plain, soft);
    }
    read_report(&mut f, p, report);

    let lines: Vec<&str> = log.iter().chain(report).map(String::as_str).collect();
    f.d.excerpt = if report.is_empty() { from_log(p, &lines) } else { from_report(p, report) };
    if f.failed {
        f.stack = mods_in_stack(p, if report.is_empty() { &lines[lines.len().saturating_sub(LAST_LINES)..] } else { &lines[log.len()..] });
    }
    if let Some(e) = exit.filter(|e| e.crashed && !f.d.problems.iter().any(|p| p.severity == "error")) {
        match (e.signal, e.code.map(|c| c as u32)) {
            (Some(9), _) => f.push(
                Problem::error("system_memory", "the system ended the game (signal 9), almost always because the computer ran out of memory")
                    .suggest("close other programs, or give the game less (jvm.memory)"),
            ),
            (Some(11 | 7 | 6), _) | (_, Some(0xC000_0005 | 0xC000_001D | 0xC000_0409 | 0xC000_0374 | 0xC000_041D)) => f.push(
                Problem::error("native_crash", format!("the game crashed outside of Java ({})", e.how()))
                    .suggest("update the graphics driver; turn off overlays and recorders (Discord, MSI Afterburner, OBS); if it goes on, `repair` the pack"),
            ),
            _ => {}
        }
    }
    f
}

fn scan_line(f: &mut Findings, p: &Patterns, l: &str, soft: fn(&str, String) -> Problem) {
    let named = |c: &regex::Captures, names: &[&str]| names.iter().find_map(|n| c.name(n)).map(|m| m.as_str().to_string()).unwrap_or_default();
    let evidence = l.trim();
    f.starting_coremods |= l.contains("CoreModManager.loadCoreMod") || l.contains("CoreModManager.handleLaunch");

    // ---- what mod loaders say about mods that do not go together
    if let Some(c) = p.requires.captures(l) {
        let rest = &c["rest"];
        let (dep_name, dep) = (named(&c, &["dep", "bare"]), named(&c, &["depid", "bare", "dep"]));
        let modid = c["id"].to_string();
        let (kind, msg, sugg) = if rest.contains("missing") {
            (
                "missing_dependency",
                format!("{} ({modid}) requires {} of '{dep_name}', which is missing", &c["name"], &c["req"]),
                format!("add '{dep}' to the pack (pack_add id=\"{dep}\"; use search_mods if the id differs on Modrinth)"),
            )
        } else {
            (
                "wrong_dependency_version",
                format!("{} ({modid}) requires {} of '{dep_name}' — {}", &c["name"], &c["req"], rest.trim_end_matches('!')),
                if dep == "minecraft" {
                    format!("'{modid}' targets a different Minecraft version; pin a compatible version or remove it")
                } else {
                    format!("change the version of '{dep}' or '{modid}' (mod_versions lists candidates)")
                },
            )
        };
        f.push(Problem::error(kind, msg).mods(vec![modid, dep]).suggest(sugg).evidence(evidence));
    } else if let Some(c) = p.forge_dep.captures(l) {
        let (dep, modid, range, actual) = (c["dep"].to_string(), c["id"].to_string(), &c["range"], &c["actual"]);
        let pr = if actual.contains("MISSING") {
            Problem::error("missing_dependency", format!("{modid} requires {dep} {range}, which is missing"))
                .suggest(format!("add '{dep}' to the pack (pack_add id=\"{dep}\"; use search_mods if the id differs on Modrinth)"))
        } else {
            Problem::error("wrong_dependency_version", format!("{modid} requires {dep} {range} but {actual} is present")).suggest(
                if dep == "minecraft" {
                    format!("'{modid}' targets a different Minecraft version; pin a compatible version or remove it")
                } else {
                    format!("change the version of '{dep}' or '{modid}' (mod_versions lists candidates)")
                },
            )
        };
        f.push(pr.mods(vec![modid, dep]).evidence(evidence));
    } else if let Some(c) = p.legacy_requires.captures(l) {
        let modid = c["id"].to_string();
        for dep in c["deps"].split(", ") {
            let (dep_id, range) = dep.split_once('@').unwrap_or((dep, ""));
            f.push(
                Problem::error("missing_dependency", format!("{} ({modid}) requires {dep_id} {range}", &c["name"]))
                    .mods(vec![modid.clone(), dep_id.to_string()])
                    .suggest(format!("add or update '{dep_id}' (pack_add id=\"{dep_id}\")"))
                    .evidence(evidence),
            );
        }
    } else if let Some(c) = p.forge_requires.captures(l) {
        let (modid, dep) = (c["id"].to_string(), c["dep"].to_string());
        f.push(
            Problem::error("missing_dependency", format!("{modid} requires {dep} {}", c["req"].trim()))
                .mods(vec![modid, dep.clone()])
                .suggest(format!("add or update '{dep}' (pack_add id=\"{dep}\")"))
                .evidence(evidence),
        );
    } else if let Some(c) = p.neoforge_missing.captures(l) {
        let dep = c["dep"].to_string();
        f.push(
            Problem::error("missing_dependency", format!("'{dep}' is required but not installed"))
                .mods(vec![dep.clone()])
                .suggest(format!("add '{dep}' to the pack (pack_add id=\"{dep}\")"))
                .evidence(evidence),
        );
    } else if let Some(c) = p.wrong_loader.captures(l) {
        let file = c["file"].trim().to_string();
        f.push(
            Problem::error("wrong_loader", format!("{file} is a {} mod and cannot be loaded by this pack's loader", &c["loader"]))
                .files(vec![file])
                .suggest("replace it with the version of the mod for this pack's loader, or remove it")
                .evidence(evidence),
        );
    } else if let Some(c) = p.loader_version.captures(l) {
        let have = c.name("have").map(|h| format!("; this pack has {}", h.as_str())).unwrap_or_default();
        f.push(
            Problem::error("loader_version", format!("{} needs {} {}{have}", &c["file"], &c["lang"], &c["want"]))
                .files(vec![c["file"].to_string()])
                .suggest("set a newer loader version (pack_set path=\"pack.loader.version\" value=\"latest\"), or use the version of the mod for this Minecraft")
                .evidence(evidence),
        );
    } else if let Some(c) = p.incompatible.captures(l) {
        let modid = c["id"].to_string();
        let (dep_name, dep) = (named(&c, &["dep", "bare"]), named(&c, &["depid", "bare", "dep"]));
        f.push(
            Problem::error("incompatible_mods", format!("{} ({modid}) is incompatible with '{dep_name}'", &c["name"]))
                .mods(vec![modid.clone(), dep.clone()])
                .suggest(format!("remove '{modid}' or '{dep}' (or change versions)"))
                .evidence(evidence),
        );
    } else if let Some(c) = p.duplicate_files.captures(l) {
        let id = named(&c, &["id", "id2"]);
        let files: Vec<String> = c["files"].split(',').filter_map(|s| s.trim().rsplit(['/', '\\']).next()).map(str::to_string).collect();
        f.push(
            Problem::error("duplicate_mod", format!("mod '{id}' is there more than once: {}", files.join(", ")))
                .mods(vec![id])
                .files(files)
                .suggest("remove all but one of these files")
                .evidence(evidence),
        );
    } else if let Some(c) = p.duplicate.captures(l) {
        let id = c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()).unwrap_or_default();
        f.push(
            Problem::error("duplicate_mod", format!("mod '{id}' is present more than once"))
                .mods(vec![id])
                .suggest("remove the duplicate jar (check overrides/mods and manual files)")
                .evidence(evidence),
        );
    }
    if let Some(c) = p.mod_crash.iter().find_map(|r| r.captures(l)) {
        let id = c["id"].to_string();
        let name = c.name("name").map(|n| n.as_str().trim().trim_start_matches("Failure message: ").to_string()).filter(|n| !n.is_empty() && *n != id);
        let who = name.map_or_else(|| id.clone(), |n| format!("{n} ({id})"));
        f.push(
            soft("mod_crash", format!("{who} failed while it was loading"))
                .mods(vec![id])
                .suggest("update this mod, or remove it to see whether the rest works; `excerpt` has its error")
                .evidence(evidence),
        );
    }

    // ---- mixins
    if l.contains("Mixin apply") && l.contains("failed") || l.contains("MixinApplyError") || l.contains("InvalidMixinException") || l.contains("InjectionError") || l.contains("MixinTransformerError") {
        let m = p
            .mixin_mod
            .captures(l)
            .and_then(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()))
            .or_else(|| p.mixin_cfg.captures(l).map(|c| c[1].to_string()));
        let whose = m.as_ref().map(|m| format!(" (mod '{m}')")).unwrap_or_default();
        f.push(
            soft("mixin_failure", format!("mixin failed to apply{whose}"))
                .mods(m.into_iter().collect())
                .suggest("usually a mod conflict or wrong mod version for this Minecraft version; try removing/updating the named mod")
                .evidence(evidence),
        );
    }

    // ---- memory
    if l.contains("java.lang.OutOfMemoryError") {
        if l.contains("native thread") || l.contains("os::commit_memory") {
            f.push(out_of_system_memory(evidence));
        } else {
            f.push(
                Problem::error("out_of_memory", "the game ran out of memory")
                    .suggest("give it more: pack_set path=\"jvm.memory\" value=\"6G\" (or let `doctor` choose)")
                    .evidence(evidence),
            );
        }
    }
    if l.contains("insufficient memory for the Java Runtime") || l.contains("Could not reserve enough space") || l.contains("The paging file is too small") || l.contains("Cannot create GC thread. Out of system resources") {
        f.push(out_of_system_memory(evidence));
    } else if let Some(c) = p.jvm.captures(l) {
        f.push(
            Problem::error("jvm_options", format!("Java refuses its options: {}", c["why"].trim()))
                .suggest("correct or remove jvm.memory, jvm.min_memory and jvm.args of this pack (pack_unset path=\"jvm.args\")")
                .evidence(evidence),
        );
    }

    // ---- Java versions
    if l.contains("UnsupportedClassVersionError") || l.contains("compiled by a more recent version of the Java Runtime") {
        let java = |n: &str| n.parse::<u32>().map(|v| v.saturating_sub(44)).unwrap_or_default();
        let what = match p.class_version.captures(l) {
            Some(c) => format!("a class needs a newer Java (Java {}; the game runs with Java {})", java(&c[1]), java(&c[2])),
            None => "a class needs a newer Java".into(),
        };
        f.push(
            soft("wrong_java", what)
                .suggest("a mod is made for a newer Minecraft or Java: use an older version of it, or set jvm.java to a newer Java")
                .evidence(evidence),
        );
    } else if let Some(c) = p.java_too_new.captures(l) {
        let java = c[1].parse::<u32>().map(|v| v.saturating_sub(44)).unwrap_or_default();
        f.push(
            soft("wrong_java", format!("this version of the mod loader cannot read classes for Java {java}"))
                .suggest("if jvm.java or java_path names a newer Java, unset it: mcpack then uses the one made for this Minecraft version. Otherwise a mod is made for a newer Java")
                .evidence(evidence),
        );
    } else if l.contains("cannot be cast to") && l.contains("java.net.URLClassLoader") {
        f.push(
            soft("wrong_java", "this old version of Minecraft needs Java 8".into())
                .suggest("unset jvm.java (and java_path in the settings): mcpack then uses the right Java")
                .evidence(evidence),
        );
    }

    // ---- classes
    // "Error loading class: x (ClassNotFoundException: x)": Mixin looked for a class to patch in a
    // mod that is not installed, and moved on.
    if let Some(c) = p.missing_class.captures(l).filter(|_| !l.contains("Error loading class:")) {
        let class = c[1].replace('/', ".").trim_end_matches('.').to_string();
        if class.contains('.') {
            missing_class(f, &class, evidence, soft);
        }
    }
    if let Some(c) = p.mismatch.captures(l) {
        let what = c.get(2).map(|m| m.as_str().trim_matches(['\'', '"'])).unwrap_or_default();
        let what: String = what.chars().take(200).collect();
        f.push(
            soft("version_mismatch", format!("two mods do not fit together: {} {what}", &c[1]).trim_end().to_string())
                .suggest("one of them was built for another version of the other; `excerpt` shows which mod called what. Use versions that belong together")
                .evidence(evidence),
        );
    }

    // ---- the computer
    if l.contains("WGL: The driver does not appear to support OpenGL")
        || l.contains("GLFW error 65542")
        || l.contains("GLFW error 65543")
        || l.contains("Pixel format not accelerated")
        || l.contains("Couldn't set pixel format")
    {
        f.push(
            Problem::error("graphics_driver", "OpenGL is not available (graphics driver issue)")
                .suggest("update the graphics driver; on laptops make sure java uses the discrete graphics card")
                .evidence(evidence),
        );
    }
    if let Some(lib) = p.native_frame.captures(l).map(|c| c[1].to_string()) {
        f.d.crash_description.get_or_insert(format!("crash in {lib}"));
        f.push(match lib.as_str() {
            l if is_graphics_driver(l) => Problem::error("graphics_driver", format!("the graphics driver crashed ({lib})"))
                .suggest("update the graphics driver (from the maker of the graphics card, not from Windows), and take out shaders to see whether they cause it"),
            l if l.starts_with("jvm.") || l.starts_with("libjvm") => {
                Problem::error("native_crash", "Java itself crashed").suggest("remove unusual options from jvm.args; `repair` replaces damaged files of Java and the game")
            }
            _ => Problem::error("native_crash", format!("the game crashed in {lib}")).suggest("this file belongs to a mod, a driver or a program that hooks into the game (overlays, recorders)"),
        }
        .evidence(evidence));
    }
    if let Some(c) = p.library.captures(l) {
        f.push(soft("missing_library", format!("this computer lacks the library {}", &c[1])).suggest(package_for(&c[1])).evidence(evidence));
    }
    if l.contains("LinuxDisplay.getAvailableDisplayModes") || l.contains("Cannot run program \"xrandr\"") {
        f.push(
            soft("missing_library", "this old version of Minecraft needs the program xrandr, or a screen that xrandr knows".into())
                .suggest("install it: x11-xserver-utils on Debian/Ubuntu, xrandr on Fedora, xorg-xrandr on Arch")
                .evidence(evidence),
        );
    }
    if l.contains("Could not open X display connection")
        || l.contains("Can't connect to X11 window server")
        || l.contains("Failed to open display")
        || l.contains("Failed to detect any supported platform")
        || l.contains("No X11 DISPLAY variable was set")
    {
        f.push(soft("no_display", "the game found no screen to draw on".into()).suggest("start it from a desktop session").evidence(evidence));
    }
    if l.contains("No space left on device") || l.contains("There is not enough space on the disk") {
        f.push(Problem::error("disk_full", "the disk is full").suggest("free some space and start again").evidence(evidence));
    }
    if l.contains("zip END header not found")
        || l.contains("error in opening zip file")
        || l.contains("Truncated ZIP file")
        || l.contains("invalid LOC header")
        || l.contains("invalid END header")
        || l.contains("Unexpected end of ZLIB input stream")
        || l.contains("Could not find or load main class")
        || l.contains("Invalid or corrupt jarfile")
    {
        let file = p.jar.captures(l).map(|c| c[1].to_string());
        let what = file.as_ref().map_or_else(|| "a file of the game or a mod is damaged".to_string(), |n| format!("{n} is damaged"));
        f.push(soft("damaged_file", what).files(file.into_iter().collect()).suggest("`repair` reads all files again and replaces damaged ones").evidence(evidence));
    }
    if l.contains("AccessDeniedException") || l.contains("Read-only file system") || l.contains("(Access is denied)") || l.contains("(Permission denied)") {
        f.push(
            soft("no_access", "the game may not write one of its files".into())
                .suggest("the line in `evidence` names it: make it writable, and let no other program (antivirus, backup, sync) hold it")
                .evidence(evidence),
        );
    }
    if l.contains("session.lock: already locked") || l.contains("The save is being accessed from another location") {
        f.push(soft("world_in_use", "the world is open in another game".into()).suggest("close the other game first").evidence(evidence));
    }
    if p.solution.is_match(l) {
        let s = l.trim().trim_start_matches('-').trim().to_string();
        if !f.d.loader_suggestions.contains(&s) {
            f.d.loader_suggestions.push(s);
        }
    }
}

fn out_of_system_memory(evidence: &str) -> Problem {
    Problem::error("system_memory", "this computer does not have enough free memory for the game")
        .suggest("close other programs, or give the game less (jvm.memory); on Windows let the system manage the size of the page file")
        .evidence(evidence)
}

fn missing_class(f: &mut Findings, class: &str, evidence: &str, soft: fn(&str, String) -> Problem) {
    let message = format!("class {class} not found");
    let game = class.starts_with("net.minecraft.") || class.starts_with("com.mojang.");
    let (owner, loader) = (mod_for_class(class), loader_of_class(class));
    let suggestion = match (owner, loader) {
        (Some(o), _) => format!("probably missing dependency '{o}' — pack_add id=\"{o}\""),
        (_, Some(l)) => format!("a mod made for {l}, or for another version of it: use the version for this pack's loader"),
        _ if game => "a mod is made for another Minecraft version: this one has no such class".into(),
        _ => "a dependency is missing or a mod is built for another Minecraft version".into(),
    };
    f.push(soft("missing_class", message.clone()).mods(owner.map(|o| vec![o.to_string()]).unwrap_or_default()).suggest(suggestion).evidence(evidence));
    if !game && loader.is_none() && !f.missing.iter().any(|(m, _)| *m == message) {
        f.missing.push((message, class.to_string()));
    }
}

/// What only crash reports have.
fn read_report(f: &mut Findings, p: &Patterns, report: &[String]) {
    for l in report {
        if f.d.crash_description.is_none() {
            f.d.crash_description = p.crash_desc.captures(l).map(|c| c[1].trim().to_string());
        }
        if let Some(c) = p.suspected.captures(l) {
            // Format: "Suspected Mod(s): Name (modid), Version: x, Name2 (id2), Version: y"
            let mut mods: Vec<String> = p.mod_id.captures_iter(&c[1]).map(|m| m[1].to_string()).collect();
            mods.dedup();
            if !mods.is_empty() {
                f.push(
                    Problem::error("suspected_mods", format!("crash report suspects: {}", mods.join(", ")))
                        .mods(mods)
                        .suggest("try removing or updating the suspected mod(s), then smoke_test again")
                        .evidence(l.trim()),
                );
            }
        }
    }
}

/// The last errors of a log.
fn from_log(p: &Patterns, lines: &[&str]) -> Vec<String> {
    let wanted = |l: &&str| p.exception.is_match(l.trim()) || l.contains("/ERROR]") || l.contains("/FATAL]");
    let mut out: Vec<String> = lines.iter().rev().map(|l| l.trim()).filter(wanted).take(15).map(short).collect();
    out.reverse();
    out
}

/// The exception of a crash report, with the first steps of every cause.
fn from_report(p: &Patterns, report: &[String]) -> Vec<String> {
    let Some(start) = report.iter().position(|l| p.exception.is_match(l.trim_start_matches("// ").trim())) else {
        // A crash of Java itself: its first lines say what there is to say.
        return report.iter().map(|l| l.trim_start_matches('#').trim()).filter(|l| !l.is_empty()).take(12).map(short).collect();
    };
    let mut out = Vec::new();
    let mut steps = 0;
    for l in report[start..].iter().take_while(|l| !l.starts_with("A detailed walkthrough")).map(|l| l.trim()) {
        steps = if l.starts_with("at ") { steps + 1 } else { 0 };
        if !l.is_empty() && steps <= 5 && !l.starts_with("... ") {
            out.push(short(l));
        }
        if out.len() >= 40 {
            break;
        }
    }
    out
}

fn short(l: &str) -> String {
    match l.char_indices().nth(400) {
        Some((i, _)) => format!("{} …", &l[..i]),
        None => l.to_string(),
    }
}

/// Classes of mods in the last stack trace (with its causes), the cause first.
fn mods_in_stack(p: &Patterns, lines: &[&str]) -> Vec<String> {
    let end = lines.iter().position(|l| l.starts_with("A detailed walkthrough")).unwrap_or(lines.len());
    // One trace: its exception, "Caused by" lines and the steps between them.
    let mut traces: Vec<Vec<String>> = Vec::new();
    let mut inside = false;
    for l in &lines[..end] {
        let step = p.frame.captures(l);
        let header = step.is_none() && p.exception.is_match(l.trim());
        if header {
            let cause = l.trim_start().starts_with("Caused by:");
            if !(cause && inside) {
                traces.push(vec![]);
            }
            // What is inside of the last cause tells more than what is around it.
            if let (true, Some(t)) = (cause, traces.last_mut()) {
                t.push(String::new());
            }
            inside = true;
        } else if let Some(c) = step {
            // Some loggers write the exception into the line of the message.
            if !std::mem::replace(&mut inside, true) {
                traces.push(vec![]);
            }
            let t = traces.last_mut().expect("just made");
            t.extend(p.mixin_handler.captures(l).map(|h| format!("mixin:{}", &h[1])));
            t.extend(Some(c[1].to_string()).filter(|c| !is_platform_class(&c.replace('.', "/"))));
        } else if !l.trim_start().starts_with("... ") {
            inside = false;
        }
    }
    let Some(last) = traces.into_iter().rev().find(|t| t.iter().any(|c| !c.is_empty())) else { return vec![] };
    let mut seen = BTreeSet::new();
    last.split(|c| c.is_empty()).rev().flatten().filter(|c| seen.insert((*c).clone())).cloned().collect()
}

/// Newest crash report in the instance (optionally only those newer than `since_ms`).
pub fn newest_crash_report(instance: &Path, since_ms: Option<u64>) -> Option<PathBuf> {
    let mut best: Option<(u64, PathBuf)> = None;
    let dirs = [instance.join("crash-reports"), instance.to_path_buf()];
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let is_report = (dir.ends_with("crash-reports") && name.ends_with(".txt")) || (name.starts_with("hs_err_pid") && name.ends_with(".log"));
            if !is_report {
                continue;
            }
            let Some(modified) = util::modified_ms(&e.path()) else { continue };
            // Some file systems only know even seconds.
            if since_ms.is_some_and(|since| modified + 2000 < since) {
                continue;
            }
            if best.as_ref().is_none_or(|(t, _)| modified > *t) {
                best = Some((modified, e.path()));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// The crash report that belongs to `logs/latest.log`: not one of an earlier game.
pub fn crash_of_latest_log(instance: &Path) -> Option<PathBuf> {
    let log = util::modified_ms(&instance.join("logs").join("latest.log"));
    newest_crash_report(instance, log.map(|t| t.saturating_sub(60_000)))
}

/// Read `logs/latest.log` lines from an instance, whatever encoding mods wrote into it.
pub fn latest_log(instance: &Path) -> Vec<String> {
    let bytes = registry::read_ends(&instance.join("logs").join("latest.log"), MAX_LOG).unwrap_or_default();
    bytes.split(|b| *b == b'\n').map(util::text_of_line).collect()
}
