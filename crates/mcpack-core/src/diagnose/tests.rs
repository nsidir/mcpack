use super::*;
use std::io::Write;

fn lines(t: &str) -> Vec<String> {
    t.lines().map(str::to_string).collect()
}

fn ended(code: i32) -> ExitInfo {
    ExitInfo { code: Some(code), crashed: code != 0, ..Default::default() }
}

/// The problems of a game that ended with an error.
fn crashed(log: &str) -> Diagnosis {
    of_run(&lines(log), Run { exit: Some(&ended(1)), ..Default::default() })
}

fn kinds(d: &Diagnosis) -> Vec<&str> {
    d.problems.iter().map(|p| p.kind.as_str()).collect()
}

fn jar(path: &Path, files: &[(&str, &[u8])]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, body) in files {
        z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(body).unwrap();
    }
    z.finish().unwrap();
}

/// From the real start of "50 Days Later" with a renamed file: what Forge 1.12 says when a coremod
/// comes before the one it needs.
const COREMOD_ORDER: &str = "[22:10:18] [main/ERROR] [LaunchWrapper]: Unable to launch
java.lang.RuntimeException: An error occurred trying to configure the Minecraft home at /x for Forge Mod Loader
\tat net.minecraftforge.fml.relauncher.FMLLaunchHandler.setupHome(FMLLaunchHandler.java:111) ~[forge-1.12.2-14.23.5.2860.jar:?]
\tat net.minecraft.launchwrapper.Launch.main(Launch.java:28) [launchwrapper-1.12.jar:?]
Caused by: java.lang.NoClassDefFoundError: zone/rong/mixinbooter/IEarlyMixinLoader
\tat java.lang.ClassLoader.defineClass1(Native Method) ~[?:1.8.0_202]
\tat net.minecraftforge.fml.relauncher.CoreModManager.loadCoreMod(CoreModManager.java:527) ~[forge-1.12.2-14.23.5.2860.jar:?]
\t... 5 more
Caused by: java.lang.ClassNotFoundException: zone.rong.mixinbooter.IEarlyMixinLoader
\tat net.minecraft.launchwrapper.LaunchClassLoader.findClass(LaunchClassLoader.java:191) ~[launchwrapper-1.12.jar:?]
\t... 5 more
Caused by: java.lang.NullPointerException
[22:10:18] [main/INFO] [STDERR]: [java.lang.ThreadGroup:uncaughtException:1052]: net.minecraftforge.fml.relauncher.FMLSecurityManager$ExitTrappedException
[22:10:18] [main/INFO] [STDERR]: [java.lang.ThreadGroup:uncaughtException:1052]: \tat net.minecraft.launchwrapper.Launch.main(Launch.java:28)";

#[test]
fn a_coremod_that_came_too_early() {
    let log = lines(COREMOD_ORDER);
    let exit = ended(1);
    // Without the mods at hand it is one missing class, not two, with the mod that has it.
    let d = of_run(&log, Run { exit: Some(&exit), ..Default::default() });
    assert_eq!((kinds(&d), d.problems[0].mods.clone()), (vec!["missing_class"], vec!["mixinbooter".to_string()]));
    let inst = tempfile::tempdir().unwrap();
    jar(&inst.path().join("mods/_mixinbooter-11.17.jar"), &[("zone/rong/mixinbooter/IEarlyMixinLoader.class", b"")]);
    let d = of_run(&log, Run { instance: Some(inst.path()), exit: Some(&exit), ..Default::default() });
    assert_eq!(kinds(&d), ["class_not_loaded"]);
    assert!(d.summary.contains("_mixinbooter-11.17.jar") && d.summary.contains("before that file was loaded"), "{}", d.summary);
    // It is there, so `doctor` must not add it once more.
    assert!(d.problems[0].mods.is_empty());
}

#[test]
fn whose_code_crashed() {
    let inst = tempfile::tempdir().unwrap();
    jar(&inst.path().join("mods/good-1.0.jar"), &[("org/good/Good.class", b"")]);
    jar(&inst.path().join("mods/1.12.2/bad-2.0.jar"), &[("com/bad/Thing.class", b""), ("com/bad/Thing$1.class", b"")]);
    let report = "---- Minecraft Crash Report ----
// Hi. I'm Minecraft, and I'm a crashaholic.

Time: 1/1/27 10:22 PM
Description: Ticking entity

java.lang.NullPointerException: Ticking entity
\tat net.minecraft.world.World.func_72866_a(World.java:1992)
\tat org.good.Good.tick(Good.java:10)
\tat net.minecraft.server.MinecraftServer.run(MinecraftServer.java:526)
Caused by: java.lang.IllegalStateException: no
\tat com.bad.Thing$1.run(Thing.java:5)
\tat com.bad.Thing.update(Thing.java:50)

A detailed walkthrough of the error, its code path and all known details is as follows:
---------------------------------------------------------------------------------------
\tat org.other.Other.x(Other.java:1)";
    let crash = inst.path().join("crash-reports/crash-2027-01-01_22.22.22-server.txt");
    std::fs::create_dir_all(crash.parent().unwrap()).unwrap();
    std::fs::write(&crash, report).unwrap();
    // A log full of things that went wrong and were dealt with.
    let log = lines("[main/WARN]: java.lang.ClassNotFoundException: some.optional.Integration\n[main/ERROR] [x]: java.lang.NoSuchMethodError: a.b.C.d()V");
    let d = of_run(&log, Run { instance: Some(inst.path()), crash: Some(&crash), ..Default::default() });
    let p = &d.problems[0];
    assert_eq!((p.kind.as_str(), &p.files), ("suspected_mods", &vec!["bad-2.0.jar".to_string(), "good-1.0.jar".to_string()]));
    assert!(d.problems[1..].iter().all(|p| p.severity == "warning"), "{:?}", d.problems);
    assert_eq!(d.crash_description.as_deref(), Some("Ticking entity"));
    assert_eq!(d.excerpt[0], "java.lang.NullPointerException: Ticking entity");
    assert!(d.excerpt.iter().any(|l| l.starts_with("Caused by:")) && !d.excerpt.iter().any(|l| l.contains("org.other")));
    // The same lines in the log of a game that went on are no errors.
    let d = of_run(&log, Run::default());
    assert!(d.problems.iter().all(|p| p.severity == "warning") && d.summary.starts_with("no errors"), "{}", d.summary);
}

#[test]
fn absent_mixin_targets_are_not_problems() {
    let harmless = "[10:06:09] [main/WARN] [mixin/]: Error loading class: mekanism/client/Suit (java.lang.ClassNotFoundException: mekanism.client.Suit)";
    assert!(of_run(&lines(harmless), Run::default()).problems.is_empty());
    assert_eq!(kinds(&crashed("java.lang.ClassNotFoundException: mekanism.client.Suit")), ["missing_class"]);
}

#[test]
fn forge_missing_deps() {
    let d = crashed(
        "Missing or unsupported mandatory dependencies:
\tMod ID: 'architectury', Requested by: 'ftblibrary', Expected range: '[9.1.10,)', Actual version: '[MISSING]'
\tMod ID: 'minecraft', Requested by: 'jei', Expected range: '[1.20,1.21)', Actual version: '1.21.1'",
    );
    assert!(d.problems.iter().any(|p| p.kind == "missing_dependency" && p.mods == vec!["ftblibrary", "architectury"]));
    assert!(d.problems.iter().any(|p| p.kind == "wrong_dependency_version" && p.mods.contains(&"jei".to_string())));
    let d = crashed(
        "Mod §eftblibrary§r requires §6architectury§r §o9.1.10 or above§r
Currently, §6architectury§r is not installed
File sodium-fabric-0.6.0.jar is a Fabric mod and cannot be loaded
Mod File create-1.20.1.jar needs language provider javafml:47 or above to load. We have found 43.3.0
Mod foo requires a good night's sleep",
    );
    assert!(d.problems.iter().any(|p| p.kind == "missing_dependency" && p.mods == vec!["ftblibrary", "architectury"]));
    assert!(d.problems.iter().any(|p| p.kind == "wrong_loader"));
    assert!(d.problems.iter().any(|p| p.kind == "loader_version" && p.message.contains("this pack has 43.3.0")), "{:?}", d.problems);
    assert!(!d.problems.iter().any(|p| p.mods.contains(&"foo".to_string())));
    let d = crashed("net.minecraftforge.fml.common.MissingModsException: Mod jeresources (Just Enough Resources) requires [jei@[4.15,)]");
    assert!(d.problems.iter().any(|p| p.kind == "missing_dependency" && p.mods == vec!["jeresources", "jei"]));
    let d = crashed("[main/ERROR] [FML]: Found a duplicate mod jei at [mods/jei_1.12.2-4.15.jar, mods/jei_1.12.2-4.16.jar]");
    assert_eq!((kinds(&d), d.problems[0].files.len()), (vec!["duplicate_mod"], 2));
    let d = crashed("net.minecraftforge.fml.common.LoaderExceptionModCrash: Caught exception from Tinkers' Disassembler (tcondis)\nCaused by: java.lang.NoClassDefFoundError: slimeknights/tconstruct/TConstruct");
    assert_eq!(d.problems[0].message, "Tinkers' Disassembler (tcondis) failed while it was loading");
    assert!(kinds(&d).contains(&"missing_class"));
}

#[test]
fn fabric_missing_dep() {
    let d = crashed(
        "net.fabricmc.loader.impl.FormattedException: Mod resolution encountered an incompatible mod set!
A potential solution has been determined:
\t - Install fabric-api, any version.
Unmet dependency listing:
\t - Mod 'Sodium Extra' (sodium-extra) 0.5.4 requires any version of mod 'fabric-api', which is missing!
\t - Mod 'Reese's Sodium Options' (reeses-sodium-options) 1.5.0 requires version 0.4.9 or later of sodium, which is missing!
\t - Mod 'Iris' (iris) 1.7.0 requires version 1.21.1 of 'Minecraft' (minecraft), but only the wrong version is present: 1.20.1!
\t - Mod 'A' (a) 1.0 is incompatible with any version of mod 'B' (b), but a matching version is present: 2.0!",
    );
    assert!(d.problems.iter().any(|p| p.kind == "missing_dependency" && p.mods.contains(&"fabric-api".to_string())));
    assert!(d.problems.iter().any(|p| p.kind == "missing_dependency" && p.mods == vec!["reeses-sodium-options", "sodium"]), "{:?}", d.problems);
    assert!(d.problems.iter().any(|p| p.kind == "wrong_dependency_version" && p.mods == vec!["iris", "minecraft"]));
    assert!(d.problems.iter().any(|p| p.kind == "incompatible_mods" && p.mods == vec!["a", "b"]));
    assert_eq!(d.loader_suggestions, vec!["Install fabric-api, any version."]);
    assert!(d.summary.ends_with("(and 3 more)"), "{}", d.summary);
}

#[test]
fn crash_report_and_classes() {
    let tmp = tempfile::tempdir().unwrap();
    let crash = tmp.path().join("crash.txt");
    std::fs::write(&crash, "---- Minecraft Crash Report ----\nDescription: Initializing game\n\njava.lang.NoClassDefFoundError: me/shedaniel/clothconfig2/api/ConfigBuilder\nSuspected Mods: Cool Mod (coolmod), Version: 1.0\n").unwrap();
    let d = of_run(&[], Run { crash: Some(&crash), exit: Some(&ended(-1)), ..Default::default() });
    assert_eq!(d.crash_description.as_deref(), Some("Initializing game"));
    assert!(d.problems.iter().any(|p| p.kind == "missing_class" && p.mods == vec!["cloth-config"]));
    assert!(d.problems.iter().any(|p| p.kind == "suspected_mods" && p.mods == vec!["coolmod"]));
}

#[test]
fn mixins() {
    let d = crashed(
        "[main/ERROR] (mixin) Mixin apply for mod sodium failed sodium.mixins.json:core.MixinX from mod sodium -> net.minecraft.class_310
org.spongepowered.asm.mixin.transformer.throwables.MixinTransformerError: An unexpected critical error was encountered
Caused by: org.spongepowered.asm.mixin.injection.throwables.InjectionError: Critical injection failure: @Inject [foo.client.mixins.json:MixinBar -> Prepare]",
    );
    let mods: Vec<&String> = d.problems.iter().filter(|p| p.kind == "mixin_failure").flat_map(|p| &p.mods).collect();
    assert_eq!(mods, ["sodium", "foo"], "{:?}", d.problems);
}

#[test]
fn java_and_the_computer() {
    let one = |log: &str| {
        let d = crashed(log);
        (d.problems[0].kind.clone(), d.summary.clone())
    };
    for (log, kind, says) in [
        ("Error: Could not create the Java Virtual Machine.\nInvalid maximum heap size: -Xmx\"2G\"", "jvm_options", "Invalid maximum heap size"),
        ("[stderr] Unrecognized VM option 'UseMagicGC'", "jvm_options", "UseMagicGC"),
        ("Error occurred during initialization of VM\nCould not reserve enough space for 12582912KB object heap", "system_memory", "not have enough"),
        ("# There is insufficient memory for the Java Runtime Environment to continue.", "system_memory", "not have enough"),
        ("java.lang.OutOfMemoryError: Java heap space", "out_of_memory", "ran out of memory"),
        ("java.lang.OutOfMemoryError: unable to create new native thread", "system_memory", "not have enough"),
        (
            "java.lang.UnsupportedClassVersionError: a/B has been compiled by a more recent version of the Java Runtime (class file version 65.0), this version of the Java Runtime only recognizes class file versions up to 61.0",
            "wrong_java",
            "Java 21; the game runs with Java 17",
        ),
        ("java.lang.IllegalArgumentException: Unsupported class file major version 65", "wrong_java", "Java 21"),
        (
            "java.lang.ClassCastException: class jdk.internal.loader.ClassLoaders$AppClassLoader cannot be cast to class java.net.URLClassLoader (x)",
            "wrong_java",
            "needs Java 8",
        ),
        ("java.lang.UnsatisfiedLinkError: /x/libjawt.so: libXtst.so.6: cannot open shared object file: No such file or directory", "missing_library", "libXtst.so.6"),
        ("# Problematic frame:\n# C  [nvoglv64.dll+0xabcdef]", "graphics_driver", "nvoglv64.dll"),
        ("# C  [ig9icd64.dll+0x1]", "graphics_driver", "ig9icd64.dll"),
        ("# V  [jvm.dll+0x1]", "native_crash", "Java itself"),
        ("# C  [RTSSHooks64.dll+0x1]", "native_crash", "RTSSHooks64.dll"),
        ("java.util.zip.ZipException: zip END header not found: mods/big.jar", "damaged_file", "big.jar is damaged"),
        ("java.io.IOException: No space left on device", "disk_full", "disk is full"),
        ("java.nio.file.AccessDeniedException: C:\\Games\\options.txt", "no_access", "may not write"),
        ("java.lang.NoSuchMethodError: 'void a.b.C.d(int)'", "version_mismatch", "a.b.C.d(int)"),
    ] {
        let (k, s) = one(log);
        assert!(k == kind && s.contains(says), "{log}: {k}, {s}");
    }
}

/// When nothing is in the log, the way the game ended still tells something.
#[test]
fn the_way_it_ended() {
    let end = |e: ExitInfo| of_run(&lines("all is well"), Run { exit: Some(&e), ..Default::default() });
    let killed = ExitInfo { signal: Some(9), crashed: true, ..Default::default() };
    assert_eq!(kinds(&end(killed)), ["system_memory"]);
    assert_eq!(kinds(&end(ended(-1_073_741_819))), ["native_crash"]);
    let d = end(ended(1));
    assert_eq!((kinds(&d), d.summary.as_str()), (vec!["crash"], "the game ended with code 1 and did not say why"));
    assert!(end(ended(0)).problems.is_empty());
    // Still running, but stuck at an error.
    let d = of_run(&lines("java.lang.ClassNotFoundException: a.b.C"), Run { failed: true, ..Default::default() });
    assert_eq!((kinds(&d), d.problems[0].severity.as_str()), (vec!["missing_class"], "error"));
}

#[test]
fn clean_log_has_no_problems() {
    let d = of_run(&lines("[Render thread/INFO]: Sound engine started"), Run { exit: Some(&ended(0)), ..Default::default() });
    assert!(d.problems.is_empty());
    assert_eq!(d.summary, "no problems detected");
}

/// Logs of other languages and broken ones must not be taken for empty ones.
#[test]
fn logs_in_any_encoding_and_old_crash_reports() {
    let inst = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(inst.path().join("logs")).unwrap();
    std::fs::create_dir_all(inst.path().join("crash-reports")).unwrap();
    let old = inst.path().join("crash-reports/crash-old.txt");
    std::fs::write(&old, "x").unwrap();
    let week_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 86400);
    std::fs::File::options().write(true).open(&old).unwrap().set_modified(week_ago).unwrap();
    std::fs::write(inst.path().join("logs/latest.log"), b"Spieler M\xfcller\njava.lang.OutOfMemoryError: Java heap space\n").unwrap();
    let log = latest_log(inst.path());
    assert!(log[0].starts_with("Spieler M") && log[1].contains("OutOfMemoryError"), "{log:?}");
    assert_eq!(crash_of_latest_log(inst.path()), None);
    std::fs::write(inst.path().join("crash-reports/crash-new.txt"), "x").unwrap();
    assert!(crash_of_latest_log(inst.path()).unwrap().ends_with("crash-new.txt"));
}
