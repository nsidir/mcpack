import { Activity, Camera, ChevronRight, CircleAlert, CircleCheck, Copy, FileText, LoaderCircle, MemoryStick, Play, RefreshCw, ScanSearch, Stethoscope, Wrench } from "lucide-react";
import { type ReactNode, useEffect, useMemo, useState } from "react";
import { backend, type DoctorReport, type Hot, type LeakReport, type ModReport, type Pack, type PhaseReport, type Problem, type RuntimeReport, RUNTIME_EXPORTS, type ThreadReport } from "../api";
import { grey, LineChart, PartBar, slot, Stats } from "../components/charts";
import { Badge, Bar, Button, copy, Empty, fmt, IconButton, Segmented, useNow } from "../components/ui";
import { examine, type Health, isActive, launch, openFolder, plural, useProfile, useStore } from "../store";
import { BenchmarkPanel } from "./BenchmarkPanel";
import { BisectPanel } from "./BisectPanel";
import { ProblemRow } from "./GraphTab";

const PHASE: Record<PhaseReport["name"], string> = { startup: "Starting", menu: "Menu", world: "In a world", sample: "Sample" };
const TREND: Record<RuntimeReport["memory"]["trend"], { label: string; tone?: "ok" | "warn" | "error" }> = {
  steady: { label: "Steady", tone: "ok" },
  growing: { label: "Growing", tone: "warn" },
  tight: { label: "Nearly full", tone: "error" },
  unknown: { label: "Too short to tell" },
};
/** Not a mod the user installed: shown in greys, never blamed. */
const PLATFORM = new Set(["minecraft", "loader", "java", "library", "graphics"]);
const mb = (v: number) => (v >= 1024 ? `${(v / 1024).toFixed(1)} GB` : `${v.toFixed(v < 10 ? 1 : 0)} MB`);
const pct = (v: number) => `${v < 10 ? v.toFixed(1) : Math.round(v)} %`;
const secs = (ms: number) => (ms < 100 ? `${ms.toFixed(0)} ms` : fmt.duration(Math.round(ms)));

// ------------------------------------------------------------------ health

const EXAMS: { id: NonNullable<Health["busy"]>; label: string; busy: string; icon: ReactNode; hint: string }[] = [
  { id: "check", label: "Check mods", busy: "Looking at the mods", icon: <ScanSearch size={13} />, hint: "Look for missing, doubled and conflicting mods, without starting the game" },
  { id: "doctor", label: "Find and fix", busy: "Looking for problems and fixing them", icon: <Stethoscope size={13} />, hint: "The same, also with what the last crash says, and do what can be done about it: add missing mods, update broken ones" },
  { id: "repair", label: "Repair files", busy: "Reading all files of the game", icon: <Wrench size={13} />, hint: "Read the whole game again and replace damaged files. Worlds and settings stay as they are." },
];

const FIXED: Record<string, (target: string) => string> = {
  add_dependency: (t) => `Added ${t}`,
  update_mod: (t) => `Updated ${t}`,
  update_all: () => "Updated all content",
  raise_memory: (t) => `More memory for the game: ${t.split("=").pop()!.trim()}`,
  rename_file: (t) => `Renamed ${t}, so that it loads first`,
};

const Good = ({ children }: { children: ReactNode }) => (
  <p className="panel-body row">
    <CircleCheck size={15} className="tone-ok" />
    {children}
  </p>
);

function Problems({ list }: { list: Problem[] }) {
  return (
    <ul className="problems in-panel">
      {list.map((p, i) => (
        <ProblemRow key={i} p={p} />
      ))}
    </ul>
  );
}

function DoctorResult({ r }: { r: DoctorReport }) {
  return (
    <>
      {r.actions.length > 0 && (
        <ul className="problems in-panel">
          {r.actions.map((a, i) => (
            <li key={i}>
              {a.applied ? <CircleCheck size={15} className="tone-ok" /> : <CircleAlert size={15} className="tone-warn" />}
              <div className="grow">
                <div className="selectable">{a.applied ? (FIXED[a.kind]?.(a.target) ?? `${a.kind}: ${a.target}`) : `Could not fix: ${a.target}`}</div>
                <div className="muted small selectable">{a.error ?? a.reason}</div>
              </div>
            </li>
          ))}
        </ul>
      )}
      {r.remaining.length > 0 && <Problems list={r.remaining} />}
      {r.ok && (
        <Good>
          {r.after_crash ? "Done what the crash called for. Launch the game to see whether it helped." : r.actions.length ? "No errors are left." : "Nothing to fix."}
        </Good>
      )}
    </>
  );
}

/** Is the pack sound? Buttons to look, fix and repair, and what came of it. */
function HealthPanel({ pack }: { pack: Pack }) {
  const health = useStore((s) => s.health[pack.id]);
  const work = useStore((s) => s.work[pack.id]);
  const active = useStore((s) => isActive(s.instances[pack.id]));
  const crashed = useStore((s) => s.instances[pack.id]?.status === "crashed");
  const { check, doctor, repair, busy } = health ?? {};
  const exam = EXAMS.find((e) => e.id === busy);
  return (
    <section className="panel" aria-label="Pack health">
      <div className="panel-head">
        <h2>Pack health</h2>
        <div className="row">
          {EXAMS.map((e) => (
            <Button key={e.id} size="sm" title={e.id === "repair" && active ? "Close the game first" : e.hint} disabled={!!busy || (e.id === "repair" && active)} onClick={() => void examine(pack, e.id)}>
              {busy === e.id ? <LoaderCircle size={13} className="spin" /> : e.icon}
              {e.label}
            </Button>
          ))}
        </div>
      </div>
      {exam ? (
        <div className="panel-body" role="status">
          <p className="muted truncate">{work?.detail || `${exam.busy}…`}</p>
          <Bar value={work?.progress} />
        </div>
      ) : check ? (
        <>
          {check.problems.length > 0 && <Problems list={check.problems} />}
          {check.ok && <Good>{plural(check.mods_scanned, "mod")} looked at, {check.problems.length ? "no errors" : "no problems"}.</Good>}
        </>
      ) : doctor ? (
        <DoctorResult r={doctor} />
      ) : repair ? (
        <>
          {(repair.warnings?.length ?? 0) > 0 && <Problems list={repair.warnings!.map((message) => ({ kind: "repair", severity: "warning", message }))} />}
          <Good>
            {repair.ok
              ? `${repair.checked.toLocaleString("en")} files of the game and all mods are in order.`
              : `Replaced ${[repair.replaced > 0 && plural(repair.replaced, "file") + " of the game", repair.content.length > 0 && repair.content.join(", ")].filter(Boolean).join(" and ")}.`}
          </Good>
        </>
      ) : (
        <p className="panel-body faint">
          {crashed ? "The last game crashed. “Find and fix” reads what it left behind, and does what can be done about it." : "Does a mod miss something, or does the game not start? Look here first."}
        </p>
      )}
    </section>
  );
}

// ------------------------------------------------------------- the last game

export function DiagnosticsTab({ pack }: { pack: Pack }) {
  const instance = useStore((s) => s.instances[pack.id]);
  const profile = useProfile(pack);
  const running = instance?.status === "running";
  const source = useMemo(() => ({ pack: pack.id, profile }), [pack.id, profile]);
  const { run, toast, showInGraph, setTab } = useStore.getState();
  const [rep, setRep] = useState<RuntimeReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [leak, setLeak] = useState<LeakReport | null>(null);
  const [busy, setBusy] = useState<null | "load" | "sample" | "memory">("load");
  const [phase, setPhase] = useState<PhaseReport["name"] | null>(null);
  const [by, setBy] = useState<"threads" | "mods">("threads");
  const now = useNow(15_000);

  const load = async (file?: string, quiet = false) => {
    if (!quiet) setBusy("load");
    try {
      setRep(await backend.runtime(source, file));
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
    if (!quiet) setBusy(null);
  };
  useEffect(() => {
    setRep(null);
    setLeak(null);
    void load();
  }, [source]);
  // A game that ends has more to say.
  const ended = instance?.status === "stopped" || instance?.status === "crashed";
  useEffect(() => {
    if (ended && rep) void load(undefined, true);
  }, [ended]);
  // The recording of a running game is saved every 20 s; follow it while the latest is shown.
  const latest = rep?.recordings.filter((r) => r.kind === "session").at(-1)?.file;
  const following = running && (!rep || rep.kind === "log" || rep.file === latest);
  useEffect(() => {
    if (!following) return;
    const t = setInterval(() => void load(undefined, true), 20_000);
    return () => clearInterval(t);
  }, [following, source]);

  const sample = async () => {
    setBusy("sample");
    const r = await run(backend.runtimeSample(pack.id, profile, 10));
    if (r) {
      setRep(r);
      setPhase(null);
    }
    setBusy(null);
  };
  const memory = async () => {
    setBusy("memory");
    const r = await run(backend.memoryCheck(pack.id, profile));
    if (r) setLeak(r);
    setBusy(null);
  };
  const save = async (ext: string) => {
    const f = RUNTIME_EXPORTS.find((x) => x.ext === ext)!;
    const out = await run(backend.pickSave("Save the diagnostics", `${pack.name}-diagnostics`, ext, f.label));
    if (out && (await run(backend.exportRuntime(pack.id, profile, rep!.file, out).then(() => true)))) toast("ok", `Saved ${out.split(/[\\/]/).pop()}`);
  };

  if (!rep)
    return (
      <div className="page-body">
        <div className="stack">
          <HealthPanel pack={pack} />
          {error ? (
            <Empty icon={<Activity size={28} strokeWidth={1.5} />} title="Could not read the last game" action={<Button onClick={() => void load()}>Try again</Button>}>
              <span className="selectable">{error}</span>
            </Empty>
          ) : (
            <Empty icon={<LoaderCircle size={28} strokeWidth={1.5} className="spin" />} title="Reading the last game" />
          )}
          {error && <BisectPanel pack={pack} />}
          {error && <BenchmarkPanel pack={pack} />}
        </div>
      </div>
    );

  const phases = rep.phases;
  // Playing says more than loading, once there is some of it.
  const cur = phases.find((p) => p.name === phase) ?? phases.find((p) => p.name === "world" && p.ms > 15_000) ?? phases.at(-1);
  // What a crash was about comes before what is merely slow.
  const problems = [...(rep.log?.problems ?? []), ...rep.findings];
  const crash = rep.log?.crash_report;
  const names = new Map(phases.flatMap((p) => p.mods.filter((m) => !PLATFORM.has(m.id)).map((m) => [m.id, m.name] as const)));
  const recordings = [...rep.recordings].reverse();
  const t = rep.timeline;

  return (
    <div className="page-body flush">
      <div className="toolbar">
        {recordings.length > 0 && (
          <select className="select" aria-label="Recording" value={rep.file} onChange={(e) => void load(e.target.value)}>
            {recordings.map((r) => (
              <option key={r.file} value={r.file}>
                {r.kind === "sample" ? "Sample" : r.file === latest && running ? "This game" : "Game"} · {fmt.ago(r.started_ms, now)}
              </option>
            ))}
          </select>
        )}
        {following && rep.kind === "session" && (
          <span className="faint row small">
            <i className="dot ok pulse" /> updates every 20 s
          </span>
        )}
        <span className="grow" />
        <Button disabled={!running || !!busy} onClick={() => void sample()} title="Watch the running game closely for 10 seconds. Best while it lags.">
          {busy === "sample" ? <LoaderCircle size={13} className="spin" /> : <Camera size={13} />}
          {busy === "sample" ? "Sampling, 10 s…" : "Sample now"}
        </Button>
        <Button disabled={!running || !!busy} onClick={() => void memory()} title="Count every live object and compare with the last count. The game pauses for a moment.">
          {busy === "memory" ? <LoaderCircle size={13} className="spin" /> : <MemoryStick size={13} />}
          {leak ? "Check memory again" : "Check memory"}
        </Button>
        {rep.kind !== "log" && (
          <>
            <select className="select action" aria-label="Save" value="" onChange={(e) => e.target.value && void save(e.target.value)}>
              <option value="">Save…</option>
              {RUNTIME_EXPORTS.map((f) => (
                <option key={f.ext} value={f.ext}>
                  {f.label}
                </option>
              ))}
            </select>
            <IconButton label="Copy a text summary" onClick={async () => (await copy(rep.text)) && toast("ok", "Summary copied")}>
              <Copy size={14} />
            </IconButton>
          </>
        )}
        <IconButton label="Read again" disabled={!!busy} onClick={() => void load(rep.kind === "log" ? undefined : rep.file)}>
          <RefreshCw size={14} className={busy === "load" ? "spin" : ""} />
        </IconButton>
      </div>
      <div className="page-body">
        <div className="stack">
          <HealthPanel pack={pack} />
          {(problems.length > 0 || crash) && (
            <section className="panel" aria-label="Findings">
              <div className="panel-head">
                <h2>{crash ? "The last game crashed" : "Findings in the last game"}</h2>
                {crash && (
                  <Button size="sm" title={crash} onClick={() => openFolder(pack)}>
                    <FileText size={13} />
                    Open its folder
                  </Button>
                )}
              </div>
              {crash && (
                <p className="panel-body selectable">
                  {rep.log?.crash_description && <span style={{ fontWeight: 500 }}>{rep.log.crash_description}</span>} <span className="faint mono wrap">{crash.split(/[\\/]/).slice(-2).join("/")}</span>
                </p>
              )}
              <ul className="problems in-panel">
                {problems.map((p, i) => (
                  <ProblemRow key={i} p={p} known={names} onShow={showInGraph} />
                ))}
              </ul>
            </section>
          )}
          <BisectPanel pack={pack} />

          {rep.kind === "log" ? (
            <Empty
              icon={<Activity size={28} strokeWidth={1.5} />}
              title="No recorded game yet"
              action={
                !running && (
                  <Button variant="primary" onClick={() => void launch(pack)}>
                    <Play size={13} fill="currentColor" />
                    Launch
                  </Button>
                )
              }
            >
              Every game launched from here records which threads and mods use the CPU and how memory develops. Play once, then come back.
            </Empty>
          ) : (
            <Stats
              items={[
                { label: "Recorded", value: fmt.duration(rep.length_ms), note: rep.closed ? undefined : running && rep.file === latest ? "still running" : "ended without a clean exit" },
                { label: "Processor", value: cur ? `${cur.cores.toFixed(1)} of ${rep.cores} cores` : "–", note: cur && `${PHASE[cur.name]} · +${cur.jvm_cores.toFixed(1)} outside Java` },
                { label: "Busiest thread", value: cur?.threads[0] ? `${pct(cur.threads[0].core_pct)} of a core` : "–", note: cur?.threads[0]?.name },
                { label: "Memory", value: <Badge tone={TREND[rep.memory.trend].tone}>{TREND[rep.memory.trend].label}</Badge>, note: `${mb(rep.memory.heap_used_mb)} of ${mb(rep.memory.heap_max_mb)}` },
                { label: "Garbage collection", value: pct(rep.memory.gc_pct), note: `${rep.memory.gc_count} times, ${secs(rep.memory.gc_ms)}` },
              ]}
            />
          )}

          {leak && <Leaks leak={leak} known={names} onShow={showInGraph} />}

          {cur && (
            <section className="panel">
              <div className="panel-head">
                <h2>Processor time</h2>
                {phases.length > 1 && <Segmented label="Part of the game" value={cur.name} onChange={setPhase} options={phases.map((p) => ({ value: p.name, label: `${PHASE[p.name]} ${fmt.duration(p.ms)}` }))} />}
                <Segmented label="Group by" value={by} onChange={setBy} options={[{ value: "threads", label: "Threads" }, { value: "mods", label: "Mods" }]} />
              </div>
              {by === "threads" ? <Threads p={cur} /> : <Mods p={cur} onShow={showInGraph} />}
              <p className="panel-note">
                Measured {cur.samples.toLocaleString("en")} times; small shares are rough. Minecraft code called by a mod counts for that mod only in “caused”. Outside Java means garbage collection, the compiler and the graphics driver. Recording itself took {pct(cur.recorder_pct)} of a core, not included.
              </p>
            </section>
          )}

          {t.t_ms.length > 1 && (
            <div className="cols even">
              <section className="panel">
                <div className="panel-head">
                  <h2>Memory (MB)</h2>
                </div>
                <div className="panel-body">
                  <LineChart
                    label="Heap memory over time"
                    unit="MB"
                    x={t.t_ms}
                    marks={t.marks.map(([ms, p]) => [ms, PHASE[p as PhaseReport["name"]] ?? p])}
                    limit={{ value: rep.memory.heap_max_mb, label: `limit ${mb(rep.memory.heap_max_mb)}` }}
                    series={[
                      { name: "In use", values: t.heap_mb, color: slot(0), area: true },
                      { name: "Left after cleaning", values: t.floor_mb, color: slot(1) },
                    ]}
                  />
                  <p className="muted small">{rep.memory.detail}</p>
                </div>
              </section>
              <section className="panel">
                <div className="panel-head">
                  <h2>Busiest threads (% of a core)</h2>
                </div>
                <div className="panel-body">
                  <LineChart
                    label="CPU per thread over time"
                    unit="%"
                    x={t.t_ms}
                    marks={t.marks.map(([ms, p]) => [ms, PHASE[p as PhaseReport["name"]] ?? p])}
                    series={t.threads.slice(0, 4).map(([name, values], i) => ({ name, values: values.map((v) => v * 100), color: slot(i) }))}
                  />
                  <p className="muted small">Above 100 % a group of threads uses more than one core.</p>
                </div>
              </section>
            </div>
          )}
          <BenchmarkPanel pack={pack} />
          <p className="faint small">
            {rep.java && `Java ${rep.java} · `}
            {rep.memory.gc.length > 0 && `${rep.memory.gc.join(", ")} · `}
            {rep.memory.loaded_classes > 0 && `${rep.memory.loaded_classes.toLocaleString("en")} classes · `}
            <button type="button" className="link" onClick={() => setTab("console")}>
              Log
            </button>
          </p>
        </div>
      </div>
    </div>
  );
}

/** Mods keep one colour in all bars of a phase; Minecraft and Java are greys. */
function useModColors(p: PhaseReport) {
  return useMemo(() => {
    const ids = p.mods.filter((m) => !PLATFORM.has(m.id)).map((m) => m.id);
    return (id: string) => {
      if (id === "minecraft") return "light-dark(#c3c9d0, #4c545d)";
      if (PLATFORM.has(id)) return "light-dark(#dde1e5, #343a41)";
      const i = ids.indexOf(id);
      return i >= 0 && i < 6 ? slot(i) : grey;
    };
  }, [p]);
}

function ModLegend({ p, color }: { p: PhaseReport; color: (id: string) => string }) {
  const mods = p.mods.filter((m) => !PLATFORM.has(m.id));
  return (
    <div className="legend pad">
      {mods.slice(0, 6).map((m) => (
        <span key={m.id}>
          <i className="round" style={{ background: color(m.id) }} />
          {m.name}
        </span>
      ))}
      {mods.length > 6 && (
        <span>
          <i className="round" style={{ background: grey }} />
          Other mods
        </span>
      )}
      <span>
        <i className="round" style={{ background: color("minecraft") }} />
        Minecraft
      </span>
      <span>
        <i className="round" style={{ background: color("java") }} />
        Java, loader, graphics
      </span>
    </div>
  );
}

function Threads({ p }: { p: PhaseReport }) {
  const color = useModColors(p);
  const [open, setOpen] = useState<string | null>(null);
  const [all, setAll] = useState(false);
  const list = all ? p.threads : p.threads.slice(0, 10);
  const scale = Math.max(100, ...p.threads.map((t) => t.core_pct));
  return (
    <>
      <ModLegend p={p} color={color} />
      <div className="usage">
        {list.map((t) => (
          <div key={t.name} className={open === t.name ? "open" : ""}>
            <button type="button" className="urow" aria-expanded={open === t.name} onClick={() => setOpen(open === t.name ? null : t.name)}>
              <ChevronRight size={13} />
              <span className="who">
                <b className="truncate">
                  {t.name}
                  {t.count > 1 && <em> ×{t.count}</em>}
                </b>
                <small className="truncate">{t.role || (t.owner ? `started by ${t.owner}` : "")}</small>
              </span>
              <PartBar scale={scale} parts={parts(t, color)} />
              <span className="num">{pct(t.core_pct)}</span>
              <span className="top truncate">{topMod(t)}</span>
            </button>
            {open === t.name && (
              <div className="udetail">
                <HotList hot={t.hot} />
                <div>
                  <h4>Behind it</h4>
                  <Shares list={t.mods} />
                  {!!t.waits?.length && (
                    <>
                      <h4>Waiting {pct(t.waiting_pct ?? 0)} of the time</h4>
                      {t.waits.map((w) => (
                        <p key={w.on} className="share">
                          <span className="grow">{w.on}</span>
                          <em>{pct(w.pct)}</em>
                        </p>
                      ))}
                    </>
                  )}
                  <h4>Created objects</h4>
                  <p>{mb(t.alloc_mb)}</p>
                </div>
              </div>
            )}
          </div>
        ))}
      </div>
      {p.threads.length > 10 && (
        <button type="button" className="link pad" onClick={() => setAll(!all)}>
          {all ? "Show fewer" : `Show all ${p.threads.length}`}
        </button>
      )}
    </>
  );
}

/** The parts of a thread's bar worth seeing: small ones are one grey rest. */
function parts(t: ThreadReport, color: (id: string) => string) {
  const width = (ms: number) => (ms / Math.max(1, t.cpu_ms)) * t.core_pct;
  const big = t.mods.filter((m) => m.pct >= 2);
  const rest = t.mods.filter((m) => m.pct < 2).reduce((s, m) => s + m.ms, 0);
  return [
    ...big.map((m) => ({ name: m.name, value: width(m.ms), color: color(m.id), note: pct(m.pct) })),
    { name: "Others", value: width(rest), color: grey, note: pct((100 * rest) / Math.max(1, t.cpu_ms)) },
  ];
}

/** The mod doing most on a thread, if any mod does a notable part. */
function topMod(t: ThreadReport) {
  const m = t.mods.find((x) => !PLATFORM.has(x.id));
  return m && m.pct >= 1 ? `${m.name} ${pct(m.pct)}` : t.owner && !PLATFORM.has(t.owner) ? t.owner : "";
}

function Mods({ p, onShow }: { p: PhaseReport; onShow(id: string): void }) {
  const [open, setOpen] = useState<string | null>(null);
  const [platform, setPlatform] = useState(false);
  const list = p.mods.filter((m) => platform || !PLATFORM.has(m.id)).slice(0, 40);
  const scale = Math.max(1, ...list.map((m) => m.ms));
  if (!list.length) return <p className="panel-body faint">No mod used a measurable amount of CPU time.</p>;
  return (
    <>
      <div className="legend pad">
        <span>
          <i className="round" style={{ background: slot(0) }} />
          Own code
        </span>
        <span>
          <i className="round" style={{ background: slot(1) }} />
          Minecraft and library code it caused
        </span>
        <span className="grow" />
        <button type="button" className="link" onClick={() => setPlatform(!platform)}>
          {platform ? "Hide" : "Show"} Minecraft and Java
        </button>
      </div>
      <div className="usage">
        {list.map((m) => (
          <div key={m.id} className={open === m.id ? "open" : ""}>
            <button type="button" className="urow" aria-expanded={open === m.id} onClick={() => setOpen(open === m.id ? null : m.id)}>
              <ChevronRight size={13} />
              <span className="who">
                <b className="truncate">{m.name}</b>
                <small className="truncate">{m.threads[0] ? `mostly on ${m.threads[0].name}` : ""}</small>
              </span>
              <PartBar scale={scale} parts={[{ name: "Own code", value: m.own_ms, color: slot(0), note: secs(m.own_ms) }, { name: "Caused", value: m.called_ms, color: slot(1), note: secs(m.called_ms) }]} />
              <span className="num">{pct(m.pct)}</span>
              <span className="top">{secs(m.ms)}</span>
            </button>
            {open === m.id && <ModDetail m={m} onShow={onShow} />}
          </div>
        ))}
      </div>
    </>
  );
}

function ModDetail({ m, onShow }: { m: ModReport; onShow(id: string): void }) {
  return (
    <div className="udetail">
      <HotList hot={m.hot} />
      <div>
        <h4>On these threads</h4>
        <Shares list={m.threads} />
        <h4>Created objects</h4>
        <p>{mb(m.alloc_mb)}</p>
        {!PLATFORM.has(m.id) && (
          <button type="button" className="link" onClick={() => onShow(m.id)}>
            Show in the mod graph
          </button>
        )}
      </div>
    </div>
  );
}

const Shares = ({ list }: { list: { id: string; name: string; pct: number }[] }) => (
  <>
    {list.slice(0, 8).map((s) => (
      <p key={s.id + s.name} className="share">
        <span className="grow truncate">{s.name}</span>
        <em>{pct(s.pct)}</em>
      </p>
    ))}
  </>
);

function HotList({ hot }: { hot: Hot[] }) {
  return (
    <div>
      <h4>Where the time goes</h4>
      {!hot.length && <p className="faint">Too little to say.</p>}
      {hot.slice(0, 10).map((h) => (
        <p key={h.method} className="share" title={h.method}>
          <span className="grow mono selectable wrap">{h.method}</span>
          <span className="faint">{h.mod_name}</span>
          <em>{pct(h.pct)}</em>
        </p>
      ))}
    </div>
  );
}

function Leaks({ leak, known, onShow }: { leak: LeakReport; known: Map<string, string>; onShow(id: string): void }) {
  const first = leak.seconds === 0;
  const mods = leak.mods.filter((m) => !PLATFORM.has(m.id)).slice(0, 8);
  const rows = first ? leak.largest : leak.grew;
  const signed = (v: number, f: (n: number) => string) => Math.abs(v) < 0.05 ? "0" : `${v >= 0 ? "+" : "−"}${f(Math.abs(v))}`;
  return (
    <section className="panel">
      <div className="panel-head">
        <h2>Live objects</h2>
        <span className="faint small">
          {mb(leak.live_mb)} alive{!first && `, ${signed(leak.more_mb, mb)} in ${fmt.duration(leak.seconds * 1000)}`}
        </span>
      </div>
      <ul className="problems in-panel">
        {leak.findings.map((p, i) => (
          <ProblemRow key={i} p={p} known={known} onShow={onShow} />
        ))}
      </ul>
      <div className="leak-cols">
        <table className="grid-table">
          <thead>
            <tr>
              <th>{first ? "Largest kinds" : "Grew most"}</th>
              <th>From</th>
              <th>Count</th>
              <th>{first ? "Size" : "Change"}</th>
            </tr>
          </thead>
          <tbody>
            {rows.slice(0, 12).map((r) => (
              <tr key={r.class}>
                <td className="mono wrap selectable">{r.class}</td>
                <td>{r.mod_name}</td>
                <td>{first ? r.instances.toLocaleString("en") : signed(r.more_instances, (n) => n.toLocaleString("en"))}</td>
                <td>{first ? mb(r.kb / 1024) : signed(r.more_kb / 1024, mb)}</td>
              </tr>
            ))}
            {!rows.length && (
              <tr>
                <td colSpan={4} className="faint">
                  Nothing grew noticeably.
                </td>
              </tr>
            )}
          </tbody>
        </table>
        <table className="grid-table">
          <thead>
            <tr>
              <th>Mod</th>
              <th>Own objects</th>
              {!first && <th>Change</th>}
            </tr>
          </thead>
          <tbody>
            {mods.map((m) => (
              <tr key={m.id}>
                <td>{m.name}</td>
                <td>{mb(m.mb)}</td>
                {!first && <td>{signed(m.more_mb, mb)}</td>}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="panel-note">Lists and maps are plain Java objects, so what a mod stores in them shows up under Java.</p>
    </section>
  );
}
