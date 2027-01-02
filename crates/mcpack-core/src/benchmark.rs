//! How much each shader and resource pack costs: the same view of the same world with one after the other.
//!
//! It runs in a throw-away copy ([`crate::scratch`]) with the player's own settings, only without a limit for the
//! frame rate. The camera turns once around during a measurement, so that what lies in one direction does not
//! decide it. How long every single frame took comes from the game itself.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::launch::LaunchOptions;
use crate::pack::schema::ModKind;
use crate::pack::{Pack, DEFAULT_PROFILE};
use crate::scratch::{Job, Scratch, Setup, QUIET};
use crate::testing::{ReadyOutcome, WorldOptions};
use crate::worlds::blocking;
use crate::{check, launch, meta, paths, process, util, Launcher};

const JOB: &str = "benchmark";
const WORLD: &str = "mcpack-benchmark";
/// A river, hills and a forest around the spawn in most versions.
const SEED: i64 = 404;
/// Results that are kept of a pack.
const KEEP: usize = 20;
/// The first seconds after a change do not count.
const SETTLE: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BenchOptions {
    #[serde(default)]
    pub profile: Option<String>,
    /// Names in `shaderpacks/` and `resourcepacks/`; all of them when there is none.
    #[serde(default)]
    pub packs: Vec<String>,
    /// Of one measurement.
    #[serde(default)]
    pub seconds: Option<u64>,
    /// Measure in a copy of this world, where its player stands.
    #[serde(default)]
    pub world: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Row {
    /// Empty for the game without any of them.
    pub file: String,
    /// none | shaderpack | resourcepack
    pub kind: String,
    /// Frames per second, on average.
    #[serde(default)]
    pub fps: f64,
    /// Of the slowest hundredth of the frames: this is what stutter feels like.
    #[serde(default)]
    pub low: f64,
    /// Milliseconds of a frame: in the middle, and only one in a hundred takes longer than the second.
    #[serde(default)]
    pub median_ms: f64,
    #[serde(default)]
    pub p99_ms: f64,
    #[serde(default)]
    pub frames: usize,
    /// Of the whole graphics card, if it says so (NVIDIA). AMD only says how much is left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_mb: Option<i64>,
    /// Compared with the game without packs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more_vram_mb: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vram_free_mb: Option<i64>,
    /// -0.4: 40 % fewer frames than without.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Bench {
    pub at_ms: u64,
    pub profile: String,
    /// running | done | stopped | failed
    pub state: String,
    pub message: String,
    pub minecraft: String,
    pub loader: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<String>,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_distance: Option<String>,
    pub seconds: u64,
    pub rows: Vec<Row>,
    /// How far apart the game without packs was at the beginning and at the end: 0.05 is 5 %. A difference that
    /// is not bigger says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise: Option<f64>,
    /// How many there will be.
    pub planned: usize,
    #[serde(default)]
    pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid_started: Option<u64>,
}

/// What draws shader packs in this game.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shaders {
    /// Iris, Oculus: can switch while the game runs.
    Iris,
    /// Reads what to use when it starts.
    OptiFine,
    None,
}

/// Something to measure.
#[derive(Debug, Clone, PartialEq)]
struct Subject {
    file: String,
    kind: ModKind,
}

// ------------------------------------------------------------------ numbers

fn stats(frames_us: &[u64]) -> Option<Row> {
    let mut f: Vec<u64> = frames_us.iter().copied().filter(|t| *t > 0).collect();
    f.sort_unstable();
    let all: u64 = f.iter().sum();
    // Some shaders need a second for a frame on a slow computer. That is worth knowing as well.
    if f.len() < 3 {
        return None;
    }
    let slowest = &f[f.len() - (f.len() / 100).max(1)..];
    let round = |x: f64, by: f64| (x * by).round() / by;
    let per_second = |n: usize, us: u64| round(n as f64 * 1e6 / us as f64, 10.0);
    let ms = |i: usize| round(f[i.min(f.len() - 1)] as f64 / 1000.0, 100.0);
    Some(Row {
        fps: per_second(f.len(), all),
        low: per_second(slowest.len(), slowest.iter().sum()),
        median_ms: ms(f.len() / 2),
        p99_ms: ms(f.len() * 99 / 100),
        frames: f.len(),
        ..Default::default()
    })
}

fn row(v: &Value, file: &str, kind: &str, base: Option<&Row>) -> Result<Row> {
    let frames: Vec<u64> = v["frames_us"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
    let mut r = stats(&frames).ok_or_else(|| Error::Agent(format!("the game drew only {} frames", frames.len())))?;
    (r.file, r.kind) = (file.into(), kind.into());
    // Drawn by the processor: then there is no such memory, whatever it says.
    let drawn = v["gpu"].as_str().unwrap_or_default().to_lowercase();
    if !["llvmpipe", "softpipe", "swiftshader", "software"].iter().any(|s| drawn.contains(s)) {
        let mb = |k: &str| v[k].as_i64().filter(|n| *n > 0);
        (r.vram_mb, r.vram_free_mb) = (mb("vram_used_mb"), mb("vram_free_mb"));
    }
    if let Some(b) = base {
        r.change = change(r.fps, b.fps);
        // Less that is free is more that is used.
        r.more_vram_mb = r.vram_mb.zip(b.vram_mb).map(|(a, b)| a - b).or(r.vram_free_mb.zip(b.vram_free_mb).map(|(a, b)| b - a));
    }
    Ok(r)
}

fn change(fps: f64, base: f64) -> Option<f64> {
    (base > 0.0).then(|| ((fps / base - 1.0) * 1000.0).round() / 1000.0)
}

/// The game without packs was measured again at the end: compare with the middle of both, so that a computer
/// that gets warm or does something else meanwhile is not held against the packs.
fn compare_again(b: &mut Bench, again: f64) {
    let Some(first) = b.rows.first().map(|r| r.fps).filter(|f| *f > 0.0 && again > 0.0) else { return };
    let base = (first + again) / 2.0;
    b.noise = Some(((first - again).abs() / base * 1000.0).round() / 1000.0);
    for r in b.rows.iter_mut().skip(1).filter(|r| r.error.is_none()) {
        r.change = change(r.fps, base);
    }
}

/// Shader and resource packs in an instance: files and folders.
fn packs(instance: &Path) -> Vec<Subject> {
    let mut out = Vec::new();
    for (dir, kind) in [("shaderpacks", ModKind::Shaderpack), ("resourcepacks", ModKind::Resourcepack)] {
        let mut names: Vec<String> = Vec::new();
        for e in std::fs::read_dir(instance.join(dir)).into_iter().flatten().flatten() {
            let (p, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            let folder = match kind {
                ModKind::Shaderpack => p.join("shaders").is_dir(),
                _ => p.join("pack.mcmeta").is_file(),
            };
            if folder || (p.is_file() && name.to_lowercase().ends_with(".zip")) {
                names.push(name);
            }
        }
        names.sort_by_key(|n| n.to_lowercase());
        out.extend(names.into_iter().map(|file| Subject { file, kind }));
    }
    out
}

fn shader_mod(files: &[PathBuf], loader: crate::LoaderKind, minecraft: &str) -> Shaders {
    let old = check::is_old_forge(loader, minecraft);
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if files.iter().any(|f| name(f).to_lowercase().contains("optifine")) {
        return Shaders::OptiFine;
    }
    let iris = files.iter().filter(|f| ["iris", "oculus"].iter().any(|w| name(f).to_lowercase().contains(w)));
    match iris.filter_map(|f| check::mod_meta(f, &name(f), loader, old)).any(|m| ["iris", "oculus"].contains(&m.id.as_str())) {
        true => Shaders::Iris,
        false => Shaders::None,
    }
}

// ------------------------------------------------------------------ results

fn file(dir: &Path) -> PathBuf {
    dir.join(".mcpack/benchmarks.json")
}

fn load(dir: &Path) -> Vec<Bench> {
    std::fs::read(file(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(dir: &Path, b: &Bench) -> Result<()> {
    let mut all = load(dir);
    all.retain(|o| o.at_ms != b.at_ms);
    all.insert(0, b.clone());
    all.truncate(KEEP);
    util::write_atomic(&file(dir), &serde_json::to_vec(&all)?)
}

// ------------------------------------------------------------------ on the launcher

impl Launcher {
    /// The newest results first. One that is going on fills up row by row.
    pub fn benchmarks(&self, dir: &Path) -> Vec<Bench> {
        let dir = Self::norm(dir);
        let mut all = load(&dir);
        for b in all.iter_mut().filter(|b| b.state == "running") {
            if !(b.pid == std::process::id() && self.job_running(JOB, &dir)) && !(b.pid != std::process::id() && process::is_alive(Some(b.pid), b.pid_started)) {
                (b.state, b.message) = ("stopped".into(), "it was interrupted".into());
            }
        }
        all
    }

    pub fn benchmark_stop(&self, dir: &Path) -> bool {
        self.cancel_job(JOB, &Self::norm(dir))
    }

    pub async fn benchmark_start(&self, dir: &Path, o: BenchOptions, wait: bool) -> Result<Bench> {
        let dir = Self::norm(dir);
        let job = self.begin_job(JOB, &dir)?;
        let profile = o.profile.clone().unwrap_or_else(|| DEFAULT_PROFILE.into());
        let (setup, real) = {
            let _g = self.lock_pack(&dir).await?;
            let pack = Pack::load(&dir)?;
            let (lock, _) = self.ensure_lock(&pack).await?;
            let s = crate::instance::sync(&self.ctx, &pack, &lock, &profile, Some(true), false).await?;
            if let Some(e) = s.errors.first() {
                return Err(Error::Invalid(format!("the pack is not complete: {e}")));
            }
            (Setup { eff: pack.effective(&profile)?, loader: lock.loader, loader_version: lock.loader_version }, paths::instance_dir(&dir, &profile))
        };
        if let Some(w) = &o.world {
            launch::control::world_exists(&real, w)?;
        }
        let shaders = shader_mod(&check::mod_files(&real, setup.loader, &setup.eff.minecraft), setup.loader, &setup.eff.minecraft);
        let mut subjects = packs(&real);
        if !o.packs.is_empty() {
            if let Some(no) = o.packs.iter().find(|n| !subjects.iter().any(|s| s.file == **n)) {
                return Err(Error::NotFound(format!("'{no}' in shaderpacks or resourcepacks of this profile")));
            }
            subjects.retain(|s| o.packs.contains(&s.file));
        } else if shaders == Shaders::None {
            subjects.retain(|s| s.kind != ModKind::Shaderpack);
        }
        if shaders == Shaders::None && subjects.iter().any(|s| s.kind == ModKind::Shaderpack) {
            return Err(Error::Invalid("nothing in this profile can use shader packs: add Iris (Fabric, NeoForge), Oculus (Forge) or OptiFine".into()));
        }
        let seconds = o.seconds.unwrap_or(15).clamp(3, 120);
        let pid = std::process::id();
        let b = Bench {
            at_ms: util::now_millis(),
            profile,
            state: "running".into(),
            message: "starting the game".into(),
            minecraft: setup.eff.minecraft.clone(),
            loader: setup.loader.as_str().into(),
            width: o.width.or(setup.eff.jvm.width).unwrap_or(1280),
            height: o.height.or(setup.eff.jvm.height).unwrap_or(720),
            seconds,
            planned: subjects.len() + 1,
            pid,
            pid_started: process::start_time(pid),
            ..Default::default()
        };
        save(&dir, &b)?;
        let (this, first) = (self.clone(), b.clone());
        let work = Box::pin(async move { this.benchmark_run(dir, b, Plan { setup, real, shaders, subjects, world: o.world }, job).await });
        if wait {
            return work.await;
        }
        tokio::spawn(async move {
            if let Err(e) = work.await {
                tracing::warn!("benchmark: {e}");
            }
        });
        Ok(first)
    }

    async fn benchmark_run(&self, dir: PathBuf, mut b: Bench, plan: Plan, job: Job) -> Result<Bench> {
        let s = self.scratch(JOB, &dir);
        s.delete();
        let r = self.run_job(&job, "the benchmark", &s, self.benchmark_steps(&dir, &s, &mut b, &plan)).await;
        self.end_scratch(&s).await;
        s.delete();
        (b.state, b.message) = match &r {
            Ok(()) => ("done".into(), format!("{} measured", b.rows.iter().filter(|r| r.error.is_none()).count())),
            Err(e) if e.code() == "cancelled" => ("stopped".into(), "stopped".into()),
            Err(e) => ("failed".into(), e.to_string()),
        };
        save(&dir, &b)?;
        drop(job);
        self.ctx.events.progress_profile(Some(&dir.display().to_string()), Some(&b.profile), None, JOB, Some(1.0), b.message.clone());
        match r {
            Err(e) if e.code() != "cancelled" => Err(e),
            _ => Ok(b),
        }
    }

    async fn benchmark_steps(&self, dir: &Path, s: &Scratch, b: &mut Bench, plan: &Plan) -> Result<()> {
        {
            let (s, plan) = (s.clone(), plan.clone());
            let size = (b.width, b.height);
            b.render_distance = blocking(move || plan.build(&s, size)).await?;
        }
        let mut game: Option<String> = None;
        let all: Vec<Option<&Subject>> = std::iter::once(None).chain(plan.subjects.iter().map(Some)).collect();
        for (i, subject) in all.iter().enumerate() {
            let name = subject.map_or("the game without packs", |s| &s.file);
            b.message = format!("{name} ({} of {})", i + 1, all.len());
            save(dir, b)?;
            self.ctx.events.progress_profile(Some(&dir.display().to_string()), Some(&b.profile), None, JOB, Some(i as f64 / all.len() as f64), b.message.clone());
            let kind = subject.map_or("none", |s| s.kind.as_str());
            let base = b.rows.first().cloned();
            let row = match self.benchmark_one(s, b, plan, *subject, &mut game).await {
                Ok(v) => {
                    b.gpu = b.gpu.take().or_else(|| v["gpu"].as_str().map(str::to_string));
                    row(&v, subject.map_or("", |s| &s.file), kind, base.as_ref())
                }
                Err(e) => Err(e),
            };
            match row {
                Ok(r) => b.rows.push(r),
                // Without the game itself there is nothing to compare with.
                Err(e) if i == 0 => return Err(e),
                Err(e) => b.rows.push(Row { file: name.into(), kind: kind.into(), error: Some(e.to_string()), ..Default::default() }),
            }
        }
        // OptiFine would have to start the game once more for that.
        let switches = plan.shaders != Shaders::OptiFine || b.rows.last().is_some_and(|r| r.kind != "shaderpack");
        if b.rows.len() > 1 && switches && game.as_ref().is_some_and(|id| self.session_status(id).is_ok_and(|s| s.running)) {
            b.message = "the game without packs once more".into();
            save(dir, b)?;
            if let Ok(again) = self.benchmark_one(s, b, plan, None, &mut game).await.and_then(|v| row(&v, "", "none", None)) {
                compare_again(b, again.fps);
            }
        }
        Ok(())
    }

    async fn benchmark_one(&self, s: &Scratch, b: &Bench, plan: &Plan, subject: Option<&Subject>, game: &mut Option<String>) -> Result<Value> {
        let shader = subject.filter(|s| s.kind == ModKind::Shaderpack).map(|s| s.file.as_str());
        let textures = subject.filter(|s| s.kind == ModKind::Resourcepack).map(|s| s.file.as_str());
        // OptiFine reads its choice at the start, and a pack before this one may have brought the game down.
        let alive = |id: &String| self.session_status(id).is_ok_and(|s| s.running);
        if plan.shaders == Shaders::OptiFine && (shader.is_some() || b.rows.last().is_some_and(|r| r.kind == "shaderpack")) {
            self.end_scratch(s).await;
            let text = format!("shaderPack={}\n", shader.unwrap_or("OFF"));
            util::write_atomic(&s.instance().join("optionsshaders.txt"), text.as_bytes())?;
        }
        let fresh = !game.as_ref().is_some_and(alive);
        if fresh {
            *game = Some(self.benchmark_game(s, plan).await?);
        }
        let id = game.as_ref().expect("a game");
        let long = Duration::from_secs(600);
        let done = async {
            // Everything that is not the subject is off.
            if plan.shaders == Shaders::Iris {
                let r = self.agent_call(id, "shaders", json!({"pack": shader}), long).await?;
                if shader.is_some() && r["failed"].as_bool() == Some(true) {
                    return Err(Error::Agent(format!("the shader pack does not work here{}", r["error"].as_str().map(|e| format!(": {e}")).unwrap_or_default())));
                }
            }
            if fresh || textures.is_some() || b.rows.last().is_some_and(|r| r.kind == "resourcepack") {
                let enable: Vec<String> = textures.iter().map(|t| format!("file/{t}")).collect();
                let r = self.agent_call(id, "reload_resources", json!({"enable": enable, "only": true}), long).await?;
                let on = |t: &str| r["selected"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|s| s == t || s.strip_prefix("file/") == Some(t));
                if let Some(t) = textures.filter(|t| !on(t)) {
                    return Err(Error::Agent(format!("the game does not accept {t} as a resource pack")));
                }
            }
            if fresh {
                self.until_steady(id).await?;
            }
            tokio::time::sleep(SETTLE).await;
            self.agent_call(id, "measure", json!({"ms": b.seconds * 1000}), Duration::from_secs(b.seconds + 120)).await
        };
        match done.await {
            Err(_) if !alive(id) => {
                let d = self.diagnose_since(&s.dir, DEFAULT_PROFILE, Some(id), None, true).ok();
                Err(Error::Launch(format!("the game crashed with it{}", d.map(|d| format!(": {}", d.summary)).unwrap_or_default())))
            }
            r => r,
        }
    }

    /// The game in the world where it is measured, with nothing in the way.
    async fn benchmark_game(&self, s: &Scratch, plan: &Plan) -> Result<String> {
        let l = self.launch(&s.dir, LaunchOptions { agent: Some(true), allow_missing: true, ..Default::default() }).await?;
        let id = l.session.id;
        let r = self.wait_ready(&id, None, false).await?;
        if r.outcome != ReadyOutcome::Ready {
            let d = self.diagnose_since(&s.dir, DEFAULT_PROFILE, Some(&id), None, true).ok().map(|d| d.summary);
            return Err(Error::Launch(format!("the game does not come to its menu{}", r.detail.or(d).map(|d| format!(": {d}")).unwrap_or_default())));
        }
        let own = plan.world.is_some();
        let w = WorldOptions { name: Some(plan.world.clone().unwrap_or_else(|| WORLD.into())), seed: Some(SEED), ..Default::default() };
        self.world_enter(&id, w, Duration::from_secs(600)).await?;
        let new = meta::mc_at_least(&plan.setup.eff.minecraft, "1.13");
        let me = if new { "@s" } else { "@p" };
        let mut commands = vec![
            "time set 6000".to_string(),
            "weather clear 1000000".into(),
            "gamerule doDaylightCycle false".into(),
            "gamerule doWeatherCycle false".into(),
            "gamerule doMobSpawning false".into(),
            "gamerule sendCommandFeedback false".into(),
        ];
        if !own {
            commands.insert(0, if new { "gamemode spectator".into() } else { "gamemode 3".into() });
            commands.push(format!("tp {me} ~ ~30 ~ 0 20"));
        }
        for c in commands {
            // The names of rules change between versions; none of them is needed for a number.
            if let Err(e) = self.game_command(&id, &c).await {
                tracing::debug!("{c}: {e}");
            }
        }
        Ok(id)
    }

    /// Wait until the chunks around are there: until then the game has other things to do than to draw.
    async fn until_steady(&self, id: &str) -> Result<()> {
        let mut before = 0.0;
        for _ in 0..18 {
            let v = self.agent_call(id, "measure", json!({"ms": 5000}), Duration::from_secs(120)).await?;
            let now = row(&v, "", "", None).map_or(0.0, |r| r.fps);
            if before > 0.0 && (now / before - 1.0f64).abs() < 0.08 {
                break;
            }
            before = now;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Plan {
    setup: Setup,
    real: PathBuf,
    shaders: Shaders,
    subjects: Vec<Subject>,
    world: Option<String>,
}

impl Plan {
    /// Returns the render distance the player has.
    fn build(&self, s: &Scratch, (width, height): (u32, u32)) -> Result<Option<String>> {
        s.copy_instance(&self.real, &|_| false)?;
        if let Some(w) = &self.world {
            s.copy_world(&self.real.join("saves").join(w), w)?;
        }
        let mut setup = self.setup.clone();
        let fast = [("enableVsync", "false"), ("maxFps", "260"), ("tutorialStep", "none")];
        // Since 1.21.2 the game slows down when nobody touches it.
        let awake = meta::mc_at_least(&setup.eff.minecraft, "1.21.2").then_some(("inactivityFpsLimit", "\"minimized\""));
        for (k, v) in QUIET.iter().copied().chain(fast).chain(awake) {
            setup.eff.options.insert(k.into(), toml::Value::String(v.into()));
        }
        (setup.eff.jvm.width, setup.eff.jvm.height) = (Some(width), Some(height));
        s.write_pack(JOB, &setup)?;
        let distance = match setup.eff.options.get("renderDistance") {
            Some(v) => Some(crate::instance::configpatch::scalar_string(v)),
            None => crate::instance::options::read(&s.instance().join("options.txt")).into_iter().find(|(k, _)| k == "renderDistance").map(|(_, v)| v),
        };
        Ok(distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LoaderKind;

    #[test]
    fn numbers_from_frames() {
        // 990 frames of 10 ms and ten of 100 ms.
        let mut f = vec![10_000u64; 990];
        f.extend([100_000; 10]);
        let r = stats(&f).unwrap();
        assert_eq!((r.fps, r.low, r.median_ms, r.p99_ms, r.frames), (91.7, 10.0, 10.0, 100.0, 1000));
        assert!(stats(&[10_000; 2]).is_none() && stats(&[]).is_none() && stats(&[900_000; 5]).unwrap().fps == 1.1);
        let base = row(&json!({"frames_us": vec![5000; 100], "vram_used_mb": 1000}), "", "none", None).unwrap();
        let r = row(&json!({"frames_us": vec![10000; 100], "vram_used_mb": 2500}), "x.zip", "shaderpack", Some(&base)).unwrap();
        assert_eq!((r.change, r.more_vram_mb, base.change), (Some(-0.5), Some(1500), None));
        let free = |mb: i64| row(&json!({"frames_us": vec![5000; 100], "vram_free_mb": mb}), "", "none", None).unwrap();
        assert_eq!(row(&json!({"frames_us": vec![5000; 100], "vram_free_mb": 3000}), "", "", Some(&free(4000))).unwrap().more_vram_mb, Some(1000));
        let soft = row(&json!({"frames_us": vec![5000; 100], "vram_used_mb": 3000, "gpu": "llvmpipe (LLVM 20.1.2, 256 bits)"}), "", "", Some(&base)).unwrap();
        assert_eq!((soft.vram_mb, soft.more_vram_mb), (None, None));
    }

    #[test]
    fn a_computer_that_changes_its_speed() {
        let r = |kind: &str, fps: f64| Row { kind: kind.into(), fps, change: Some(0.0), ..Default::default() };
        let mut b = Bench { rows: vec![r("none", 100.0), r("shaderpack", 45.0), Row { error: Some("x".into()), change: None, ..r("shaderpack", 0.0) }], ..Default::default() };
        compare_again(&mut b, 80.0);
        assert_eq!((b.noise, b.rows[1].change, b.rows[2].change), (Some(0.222), Some(-0.5), None));
    }

    #[test]
    fn what_there_is_to_measure() {
        let t = tempfile::tempdir().unwrap();
        let put = |f: &str| util::write_atomic(&t.path().join(f), b"x").unwrap();
        ["shaderpacks/B.zip", "shaderpacks/a/shaders/final.fsh", "shaderpacks/B.zip.txt", "shaderpacks/notes/x.txt", "resourcepacks/r.zip", "resourcepacks/f/pack.mcmeta"].into_iter().for_each(put);
        let found: Vec<String> = packs(t.path()).into_iter().map(|s| format!("{}:{}", s.kind.as_str(), s.file)).collect();
        assert_eq!(found, ["shaderpack:a", "shaderpack:B.zip", "resourcepack:f", "resourcepack:r.zip"]);
        let of = |n: &str| shader_mod(&[PathBuf::from(n)], LoaderKind::Forge, "1.12.2");
        assert_eq!((of("x/OptiFine_1.12.2_HD_U_G5.jar"), of("x/jei.jar")), (Shaders::OptiFine, Shaders::None));
    }

    #[tokio::test]
    async fn nothing_can_draw_shaders() {
        let t = tempfile::tempdir().unwrap();
        let l = Launcher::with_home(t.path().join("home")).unwrap();
        let dir = t.path().join("pack");
        let put = |f: &str, text: &str| util::write_atomic(&dir.join(f), text.as_bytes()).unwrap();
        put("pack.toml", "[pack]\nname = \"t\"\nminecraft = \"1.20.1\"\n");
        put("run/default/shaderpacks/a.zip", "x");
        let pack = Pack::load(&dir).unwrap();
        let lock = crate::LockFile { lock_version: crate::pack::lock::LOCK_VERSION, inputs: pack.resolution_inputs(), minecraft: "1.20.1".into(), ..Default::default() };
        lock.save(&dir).unwrap();
        let start = |packs: &[&str]| l.benchmark_start(&dir, BenchOptions { packs: packs.iter().map(|p| p.to_string()).collect(), ..Default::default() }, true);
        assert!(start(&["a.zip"]).await.unwrap_err().to_string().contains("Iris"));
        assert_eq!(start(&["b.zip"]).await.unwrap_err().code(), "not_found");
        assert!(l.benchmarks(&dir).is_empty() && !l.benchmark_stop(&dir));
        // One that was going on when its process ended.
        save(&dir, &Bench { at_ms: 1, state: "running".into(), pid: u32::MAX - 5, ..Default::default() }).unwrap();
        assert_eq!(l.benchmarks(&dir)[0].state, "stopped");
    }
}
