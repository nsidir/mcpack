use super::*;

struct Rig {
    tmp: tempfile::TempDir,
    l: Launcher,
}

impl Rig {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(tmp.path().join("home")).unwrap();
        let r = Self { tmp, l };
        r.put("pack/pack.toml", "[pack]\nname = \"t\"\nminecraft = \"1.21.1\"\n");
        r
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }
    fn put(&self, rel: &str, text: &str) {
        util::write_atomic(&self.p(rel), text.as_bytes()).unwrap();
    }
    fn get(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.p(rel)).ok()
    }
    fn server(&self, loader: LoaderKind, loader_version: &str, mc: &str) -> Server {
        let instance = self.p("pack/run/default");
        let jars: Vec<Jar> = side::read(&instance, LoaderKind::Fabric, mc);
        let choices = side::choose(&jars, &[], &Default::default(), &ServerSettings { exclude: vec!["looks.jar".into()], ..Default::default() });
        Server {
            name: "My \"Pack\"".into(),
            dir: self.p("pack"),
            instance,
            minecraft: mc.into(),
            loader,
            loader_version: loader_version.into(),
            settings: ServerSettings::default(),
            program: Program { files: vec![], install: vec![], args: None, jar: "fabric-server-launch.jar".into(), flags: vec![], java: 21 },
            owners: owners(&jars),
            jars,
            choices,
            patched: vec!["config/patched.toml".into()],
            warnings: vec![],
        }
    }
    async fn sync(&self, o: SyncOptions) -> SyncReport {
        let cx = self.server(LoaderKind::Fabric, "0.16.9", "1.21.1");
        let t = Target::Folder(self.p("srv"));
        let k = known(&cx.dir).remove(&t.name()).unwrap_or_default();
        self.l.server_files(&cx, "default", &t, k, &o).await.unwrap()
    }
}

#[test]
fn files_of_the_bundle() {
    let r = Rig::new();
    let mut cx = r.server(LoaderKind::Forge, "10.13.4.1614-1.7.10", "1.7.10");
    cx.program.java = 8;
    let c = compose(&cx, "6G", 25570, false);
    for want in ["itzg/minecraft-server:java8\n", "TYPE: \"FORGE\"", "VERSION: \"1.7.10\"", "FORGE_VERSION: \"10.13.4.1614\"", "MEMORY: \"6G\"", "\"25570:25565\"", "EULA: \"FALSE\"", "./data:/data", "modpack \"My \\\"Pack\\\"\""] {
        assert!(c.contains(want), "{want} in\n{c}");
    }
    assert!(compose(&cx, "6G", 1, true).contains("EULA: \"TRUE\""));
    let cx = r.server(LoaderKind::Vanilla, "", "1.21.1");
    assert!(compose(&cx, "4G", 1, true).contains("TYPE: \"VANILLA\"") && image_tag(21) == "java21" && image_tag(12) == "java16" && image_tag(30) == "java30");
    // Nobody accepts the EULA for somebody else.
    let names = |eula| r.l.server_scaffold(&cx, &ServerOptions { accept_eula: eula, ..Default::default() }).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
    assert!(!names(false).contains(&"data/eula.txt".to_string()) && names(true).contains(&"data/eula.txt".to_string()));
    assert_eq!(property("Tür\n\\ 😀"), "T\\u00FCr\\u005C \\uD83D\\uDE00");

    let forge = Program { install: ["-jar", "installer.jar", "--installServer"].map(String::from).to_vec(), args: Some(("libraries/x/unix_args.txt".into(), "libraries/x/win_args.txt".into())), ..cx.program.clone() };
    let sh = start_sh(&forge, "4G", "forge-1");
    assert!(sh.contains("'-jar' 'installer.jar' '--installServer'") && sh.contains("\"-Xmx$MEMORY\" @libraries/x/unix_args.txt nogui") && !sh.contains('\r'), "{sh}");
    let bat = start_bat(&forge, "4G", "forge-1");
    assert!(bat.contains("@libraries/x/win_args.txt nogui\r\n") && !bat.replace("\r\n", "").contains('\n'), "{bat}");
    assert!(log4j("1.12.2").unwrap().0.contains("112") && log4j("1.7.10").unwrap().0.contains("17-111") && log4j("1.20.1").is_none());
}

/// The scripts are only run on other computers, so that they are valid is not seen here otherwise.
#[cfg(unix)]
#[test]
fn start_script_is_valid_and_wants_the_eula() {
    let r = Rig::new();
    let cx = r.server(LoaderKind::Fabric, "0.16.9", "1.21.1");
    r.put("b/start.sh", &start_sh(&cx.program, "1G", "fabric-1"));
    r.put("b/data/x", "");
    r.put("java", "#!/bin/sh\necho \"java $*\"\n");
    let run = || {
        let o = std::process::Command::new("sh").arg(r.p("b/start.sh")).env("JAVA", r.p("java.sh")).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    r.put("java.sh", "#!/bin/sh\necho \"java $*\"\n");
    std::fs::set_permissions(r.p("java.sh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let (ok, said) = run();
    assert!(!ok && said.contains("aka.ms/MinecraftEULA"), "{said}");
    r.put("b/data/eula.txt", "eula=true\n");
    assert_eq!(run(), (true, "java -Xmx1G -jar fabric-server-launch.jar nogui".into()));
}

#[tokio::test]
async fn a_server_in_a_folder() {
    let r = Rig::new();
    r.put("pack/run/default/mods/content.jar", "c1");
    r.put("pack/run/default/mods/looks.jar", "l");
    r.put("pack/run/default/config/a.toml", "x = 1\n");
    r.put("pack/run/default/config/b.toml", "x = 1\n");
    r.put("pack/run/default/config/screen-client.toml", "x = 1\n");
    r.put("pack/overrides/config/b.toml", "x = 1\n");
    r.put("srv/mods/chunky.jar", "put there by hand");
    r.put("srv/world/level.dat", "world");

    let dry = r.sync(SyncOptions { dry_run: true, ..Default::default() }).await;
    assert_eq!((dry.plan.push.len(), dry.plan.extra_mods.clone()), (3, vec!["mods/chunky.jar".to_string()]));
    assert!(r.get("srv/config/a.toml").is_none() && dry.message.contains("would go"), "{}", dry.message);
    let done = r.sync(SyncOptions::default()).await;
    assert_eq!(done.plan.push, ["config/a.toml", "config/b.toml", "mods/content.jar"]);
    assert!(r.get("srv/mods/looks.jar").is_none() && r.get("srv/config/screen-client.toml").is_none());
    assert!(r.sync(SyncOptions::default()).await.message.contains("the same on both sides"));

    // The admin changes one file, the author another one, and the mod gets a new version.
    r.put("srv/config/b.toml", "x = 2\n");
    r.put("pack/run/default/config/a.toml", "x = 3\n");
    std::fs::remove_file(r.p("pack/run/default/mods/content.jar")).unwrap();
    r.put("pack/run/default/mods/content-2.jar", "c2");
    let done = r.sync(SyncOptions::default()).await;
    assert_eq!((done.plan.push, done.plan.pull, done.plan.delete_there), (vec!["config/a.toml".to_string(), "mods/content-2.jar".into()], vec!["config/b.toml".to_string()], vec!["mods/content.jar".to_string()]));
    assert_eq!((r.get("srv/config/a.toml"), r.get("pack/run/default/config/b.toml")), (Some("x = 3\n".into()), Some("x = 2\n".into())));
    // The pack's own copy as well, or the next launch would undo it.
    assert_eq!(r.get("pack/overrides/config/b.toml").unwrap(), "x = 2\n");
    assert!(r.get("srv/mods/chunky.jar").is_some() && r.get("srv/mods/content.jar").is_none() && r.get("srv/world/level.dat").is_some());
    // And it is in the history what was there before.
    assert!(r.l.history_list(&r.p("pack")).await.unwrap()[0].reason.starts_with("before taking settings from the server"));

    // Both change the same file.
    r.put("srv/config/a.toml", "x = 4\n");
    r.put("pack/run/default/config/a.toml", "x = 5\n");
    let both = r.sync(SyncOptions::default()).await;
    assert_eq!(both.plan.conflicts, ["config/a.toml"]);
    assert_eq!(r.sync(SyncOptions::default()).await.plan.conflicts.len(), 1);
    r.sync(SyncOptions { prefer: Some(Prefer::Server), ..Default::default() }).await;
    assert_eq!(r.get("pack/run/default/config/a.toml").unwrap(), "x = 4\n");
    assert_eq!(r.l.servers(&r.p("pack")).len(), 1);
}

#[tokio::test]
async fn what_a_person_changed_stays() {
    let r = Rig::new();
    let cx = r.server(LoaderKind::Fabric, "0.16.9", "1.21.1");
    let t = Target::Folder(r.p("srv"));
    let mut k = Known::default();
    let o = |memory: &str| ServerOptions { memory: Some(memory.into()), ..Default::default() };
    let (written, warnings) = r.l.server_bundle(&cx, &t, &o("2G"), &mut k).await.unwrap();
    assert_eq!((written.len(), warnings.len()), (5, 0));
    r.put("srv/data/server.properties", "motd=mine\n");
    let (written, warnings) = r.l.server_bundle(&cx, &t, &o("3G"), &mut k).await.unwrap();
    assert!(written.contains(&"docker-compose.yml".to_string()) && warnings.is_empty(), "{written:?} {warnings:?}");
    assert_eq!(r.get("srv/data/server.properties").unwrap(), "motd=mine\n");
    r.put("srv/docker-compose.yml", "services: {}\n");
    let (written, warnings) = r.l.server_bundle(&cx, &t, &o("4G"), &mut k).await.unwrap();
    assert!(!written.contains(&"docker-compose.yml".to_string()) && warnings[0].contains("changed by you"), "{written:?} {warnings:?}");
}

#[test]
fn mods_that_ask_for_a_screen() {
    for l in [
        "java.lang.NoClassDefFoundError: net/minecraft/client/gui/GuiScreen",
        "Attempted to load class net/minecraft/client/Minecraft for invalid dist DEDICATED_SERVER",
        "java.lang.RuntimeException: Cannot load class net.minecraft.client.MinecraftClient in environment type SERVER",
        "Caused by: java.lang.ClassNotFoundException: org.lwjgl.input.Keyboard",
        "java.lang.NoClassDefFoundError: net/minecraft/class_310",
    ] {
        assert!(is_client_error(l), "{l}");
    }
    assert!(!is_client_error("java.lang.NoClassDefFoundError: Could not initialize class net.minecraft.world.level.block.Blocks"));
    assert!(!is_client_error("java.lang.NoClassDefFoundError: com/b/Api") && !is_client_error("loading net.minecraft.client.Minecraft"));
}

#[test]
fn settings_of_mods_that_are_not_there() {
    let r = Rig::new();
    let mut cx = r.server(LoaderKind::Fabric, "0.16.9", "1.21.1");
    let of = |id: &str, name: &str, on_server| {
        let meta = crate::check::ModMeta { id: id.into(), name: Some(name.into()), ..Default::default() };
        let c = Choice { id: id.into(), file: format!("{id}.jar"), name: name.into(), on_server, why: String::new(), unsure: false, set: false };
        (Jar { file: format!("{id}.jar"), sha1: String::new(), meta: Some(meta), client_only: false }, c)
    };
    (cx.jars, cx.choices) = [of("sodium", "Sodium", false), of("sodiumcore", "Sodium Core", true), of("lithium", "Lithium", true)].into_iter().unzip();
    cx.owners = owners(&cx.jars);
    for (f, want) in [("sodium-options.json", false), ("sodium/extra.json", false), ("sodiumcore.toml", true), ("lithium.properties", true), ("unknown.cfg", true), ("lithium-client.toml", false)] {
        assert_eq!(cx.shares(&format!("config/{f}")), want, "{f}");
    }
}
