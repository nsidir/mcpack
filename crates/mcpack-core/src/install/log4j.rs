//! Log4Shell (CVE-2021-44228). Minecraft 1.7 to 1.18 writes its log with log4j versions that load and
//! run code from the internet when a text in the log asks for it, and everything that another player
//! writes in the chat is in the log. Mojang's own launcher gets around it with another log format,
//! which does not help where mods bring their own. Here the part that does the loading is taken out.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::check;
use crate::error::{Error, IoContext, Result};
use crate::util;

const PACKAGE: &str = "org/apache/logging/log4j/core";

/// The first version that is safe as it is.
fn is_safe(version: &str) -> bool {
    check::version_matches(check::Scheme::Maven, version, &[">=2.17".to_string()]) == Some(true)
}

/// The file to put on the class path for a library: itself, or for an unsafe log4j a copy of the same
/// name in `dir` without the dangerous part.
pub fn safe_library(library: &Path, dir: &Path) -> Result<PathBuf> {
    let Some(name) = library.file_name().and_then(|n| n.to_str()) else { return Ok(library.to_path_buf()) };
    match name.strip_prefix("log4j-core-").and_then(|n| n.strip_suffix(".jar")) {
        Some(version) if !is_safe(version) => {}
        _ => return Ok(library.to_path_buf()),
    }
    // Another library under the same name is another file.
    let patched = dir.join(util::sha1_file(library)?).join(name);
    if !patched.exists() {
        patch(library, &patched)?;
        tracing::info!("{name} lets other players run programs on this computer (Log4Shell); using a repaired copy");
    }
    Ok(patched)
}

fn patch(from: &Path, to: &Path) -> Result<()> {
    let bad = |e: zip::result::ZipError| Error::Launch(format!("{} cannot be read: {e}", from.display()));
    let lookup = format!("{PACKAGE}/lookup/JndiLookup.class");
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(std::fs::File::open(from).ctx(from)?)).map_err(bad)?;
    util::ensure_parent(to)?;
    let tmp = util::temp_sibling(to, "tmp");
    let written = (|| -> Result<()> {
        let mut out = zip::ZipWriter::new(std::fs::File::create(&tmp).ctx(&tmp)?);
        for i in 0..zip.len() {
            let f = zip.by_index_raw(i).map_err(bad)?;
            if f.name() != lookup {
                out.raw_copy_file(f).map_err(bad)?;
                continue;
            }
            // Old versions name this class in their code, so it has to be there.
            out.start_file(f.name(), zip::write::SimpleFileOptions::default()).map_err(bad)?;
            out.write_all(&harmless_lookup()).ctx(&tmp)?;
        }
        out.finish().map_err(bad)?.sync_all().ctx(&tmp)?;
        util::replace_file(&tmp, to)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// `public class JndiLookup implements StrLookup`, whose two methods find nothing.
fn harmless_lookup() -> Vec<u8> {
    let (this, interface) = (format!("{PACKAGE}/lookup/JndiLookup"), format!("{PACKAGE}/lookup/StrLookup"));
    let with_event = format!("(L{PACKAGE}/LogEvent;Ljava/lang/String;)Ljava/lang/String;");
    let mut pool: Vec<u8> = Vec::new();
    let mut entries: u16 = 0;
    let mut add = |tag: u8, body: &[u8]| {
        pool.push(tag);
        pool.extend(body);
        entries += 1;
        entries
    };
    let text = |s: &str| {
        let mut b = (s.len() as u16).to_be_bytes().to_vec();
        b.extend(s.as_bytes());
        b
    };
    let pair = |a: u16, b: u16| [a.to_be_bytes(), b.to_be_bytes()].concat();
    let (utf8, class, method, name_and_type) = (1, 7, 10, 12);
    let name = add(utf8, &text(&this));
    let this = add(class, &name.to_be_bytes());
    let name = add(utf8, &text("java/lang/Object"));
    let object = add(class, &name.to_be_bytes());
    let name = add(utf8, &text(&interface));
    let interface = add(class, &name.to_be_bytes());
    let init = add(utf8, &text("<init>"));
    let nothing = add(utf8, &text("()V"));
    let what = add(name_and_type, &pair(init, nothing));
    let super_init = add(method, &pair(object, what));
    let code = add(utf8, &text("Code"));
    let lookup = add(utf8, &text("lookup"));
    let plain = add(utf8, &text("(Ljava/lang/String;)Ljava/lang/String;"));
    let with_event = add(utf8, &text(&with_event));

    let mut out: Vec<u8> = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 49]; // Java 5, which every version can read
    out.extend((entries + 1).to_be_bytes());
    out.extend(pool);
    for v in [0x21, this, object, 1, interface, 0, 3] {
        out.extend(v.to_be_bytes()); // public class, one interface, no fields, three methods
    }
    let call = super_init.to_be_bytes();
    let methods: [(u16, u16, u16, Vec<u8>); 3] = [
        (init, nothing, 1, vec![0x2A, 0xB7, call[0], call[1], 0xB1]), // super(); return
        (lookup, plain, 2, vec![0x01, 0xB0]),                         // return null
        (lookup, with_event, 3, vec![0x01, 0xB0]),
    ];
    for (name, ty, locals, body) in methods {
        for v in [1, name, ty, 1, code] {
            out.extend(v.to_be_bytes());
        }
        out.extend((12 + body.len() as u32).to_be_bytes());
        out.extend([1, locals].map(u16::to_be_bytes).concat()); // stack, locals
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(body);
        out.extend([0; 4]); // no handlers, no attributes
    }
    out.extend([0; 2]);
    out
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;
    use crate::graph::classfile;

    #[test]
    fn only_unsafe_versions_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let lookup = format!("{PACKAGE}/lookup/JndiLookup.class");
        let make = |name: &str| {
            let p = dir.path().join("lib").join(name);
            util::ensure_parent(&p).unwrap();
            let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
            for (n, b) in [("META-INF/MANIFEST.MF", "Multi-Release: true\n"), (&lookup, "danger"), ("other/A.class", "a")] {
                z.start_file(n, zip::write::SimpleFileOptions::default()).unwrap();
                z.write_all(b.as_bytes()).unwrap();
            }
            z.finish().unwrap();
            p
        };
        let out = dir.path().join("patched");
        for safe in ["log4j-core-2.17.0.jar", "log4j-core-2.25.1.jar", "log4j-api-2.0-beta9.jar", "other.jar"] {
            let p = make(safe);
            assert_eq!(safe_library(&p, &out).unwrap(), p);
        }
        for bad in ["log4j-core-2.0-beta9.jar", "log4j-core-2.8.1.jar", "log4j-core-2.15.0.jar", "log4j-core-2.16.0.jar"] {
            let p = safe_library(&make(bad), &out).unwrap();
            assert!(p.starts_with(&out) && p.ends_with(bad), "{}", p.display());
            let mut z = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
            let names: Vec<String> = z.file_names().map(str::to_string).collect();
            assert_eq!(names, ["META-INF/MANIFEST.MF", &lookup, "other/A.class"]);
            let mut class = Vec::new();
            z.by_name(&lookup).unwrap().read_to_end(&mut class).unwrap();
            assert_eq!(classfile::supertypes(&class).unwrap(), ["java/lang/Object".to_string(), format!("{PACKAGE}/lookup/StrLookup")]);
            // Made once.
            assert_eq!(safe_library(&dir.path().join("lib").join(bad), &out).unwrap(), p);
        }
    }

    /// With a real Java: the original library asks the server named in the text, the repaired one does
    /// not, and still writes the log. Needs a JDK and a folder with `log4j-api-X.jar` and `log4j-core-X.jar`:
    /// `MCPACK_TEST_JDK=… MCPACK_TEST_LOG4J=… cargo test -p mcpack-core log4j -- --ignored`.
    #[test]
    #[ignore]
    fn texts_in_the_log_reach_nobody() {
        use std::time::Duration;
        let jdk = PathBuf::from(std::env::var("MCPACK_TEST_JDK").expect("set MCPACK_TEST_JDK"));
        let jars = PathBuf::from(std::env::var("MCPACK_TEST_LOG4J").expect("set MCPACK_TEST_LOG4J"));
        let dir = tempfile::tempdir().unwrap();
        let source = r#"import org.apache.logging.log4j.LogManager;
            public class Chat { public static void main(String[] a) { LogManager.getLogger("chat").error("said ${jndi:ldap://127.0.0.1:" + a[0] + "/x}"); } }"#;
        std::fs::write(dir.path().join("Chat.java"), source).unwrap();
        // With a configuration, like the game: the oldest version only looks into messages then.
        let config = r#"<Configuration><Appenders><Console name="C" target="SYSTEM_OUT"><PatternLayout pattern="%p %c - %m%n"/></Console></Appenders>
            <Loggers><Root level="info"><AppenderRef ref="C"/></Root></Loggers></Configuration>"#;
        std::fs::write(dir.path().join("log4j2.xml"), config).unwrap();
        let any_api = std::fs::read_dir(&jars).unwrap().flatten().map(|e| e.path()).find(|p| p.to_string_lossy().contains("log4j-api-")).unwrap();
        let javac = std::process::Command::new(jdk.join("bin/javac")).arg("-cp").arg(any_api).arg("Chat.java").current_dir(dir.path()).status().unwrap();
        assert!(javac.success());
        let mut seen = 0;
        for core in std::fs::read_dir(&jars).unwrap().flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().contains("log4j-core-")) {
            let api = jars.join(core.file_name().unwrap().to_str().unwrap().replace("-core-", "-api-"));
            let fixed = safe_library(&core, &dir.path().join("patched")).unwrap();
            for (jar, asks) in [(&core, true), (&fixed, false)] {
                let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let port = server.local_addr().unwrap().port().to_string();
                let path = std::env::join_paths([&api, jar, &dir.path().to_path_buf()]).unwrap();
                let (tx, asked) = std::sync::mpsc::channel();
                std::thread::spawn(move || tx.send(server.accept().is_ok()));
                // 2.16 only asks when told to; before that it does so by itself.
                let out = std::process::Command::new(jdk.join("bin/java")).args(["-Dlog4j2.enableJndiLookup=true", "-Dlog4j2.enableJndi=true", "-cp"]).arg(&path).args(["Chat", &port]).output().unwrap();
                let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                let asked = asked.recv_timeout(Duration::from_millis(500)).unwrap_or(false);
                println!("{}: asked {asked}; {}", jar.display(), log.trim());
                assert!(asked == asks || (asks && !is_open_by_default(&core)), "{}: {log}", jar.display());
                assert!(log.contains("said "), "{}: {log}", jar.display());
                seen += 1;
            }
        }
        assert!(seen > 0, "no log4j-core in {}", jars.display());
    }

    /// 2.15 no longer looks into messages, only into formats.
    fn is_open_by_default(core: &Path) -> bool {
        let name = core.file_name().unwrap().to_string_lossy().into_owned();
        !name.contains("-2.15") && !name.contains("-2.16")
    }
}
