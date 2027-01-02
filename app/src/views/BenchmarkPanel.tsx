// What each shader and resource pack costs: measured in the same view of the same world.

import { Gauge, LoaderCircle, Square } from "lucide-react";
import { useEffect, useState } from "react";
import { backend, type Benchmark, type BenchmarkRow, type Pack, type World } from "../api";
import { slot } from "../components/charts";
import { Bar, Button, fmt, useNow } from "../components/ui";
import { followBenchmark, isActive, startBenchmark, useProfile, useStore } from "../store";

const mb = (v: number) => (v >= 1024 ? `${(v / 1024).toFixed(1)} GB` : `${v} MB`);
const KIND: Record<BenchmarkRow["kind"], string> = { none: "", shaderpack: "Shader", resourcepack: "Resource pack" };

function Change({ r, noise }: { r: BenchmarkRow; noise: number }) {
  if (r.change == null) return <span className="faint">—</span>;
  const pct = Math.round(r.change * 100);
  if (Math.abs(r.change) <= noise || pct === 0)
    return (
      <span className="faint" title="Not more than two measurements of the same game are apart">
        none
      </span>
    );
  return <span className={pct < -30 ? "tone-error" : pct < 0 ? "tone-warn" : "tone-ok"}>{pct > 0 ? `+${pct}` : `−${-pct}`} %</span>;
}

function Table({ b }: { b: Benchmark }) {
  const most = Math.max(...b.rows.map((r) => r.fps), 1);
  const vram = b.rows.some((r) => r.vram_mb != null || r.more_vram_mb != null);
  return (
    <div className="table-scroll">
      <table className="grid-table bench">
        <thead>
          <tr>
            <th>Pack</th>
            <th className="barcell">Average FPS</th>
            <th title="Average of the slowest hundredth of the frames: what stutter feels like">1 % low</th>
            <th title="Only one frame in a hundred takes longer">99 % of frames within</th>
            <th>Change</th>
            {vram && <th title="Of the whole graphics card">Graphics memory</th>}
          </tr>
        </thead>
        <tbody>
          {b.rows.map((r) => (
            <tr key={r.file || "none"}>
              <td>
                <div className="truncate selectable" title={r.file}>
                  {r.file.replace(/\.zip$/i, "") || "Without any"}
                </div>
                {KIND[r.kind] && <div className="faint small">{KIND[r.kind]}</div>}
              </td>
              {r.error ? (
                <td colSpan={vram ? 5 : 4} className="muted selectable" style={{ textAlign: "left" }}>
                  {r.error}
                </td>
              ) : (
                <>
                  <td className="barcell">
                    <div>
                      <i style={{ width: `${(r.fps / most) * 100}%`, background: slot(0) }} />
                      <b>{r.fps < 10 ? r.fps.toFixed(1) : Math.round(r.fps)}</b>
                    </div>
                  </td>
                  <td>{r.low < 10 ? r.low.toFixed(1) : Math.round(r.low)}</td>
                  <td>{r.p99_ms.toFixed(r.p99_ms < 100 ? 1 : 0)} ms</td>
                  <td>{r.kind === "none" ? <span className="faint">—</span> : <Change r={r} noise={b.noise ?? 0.03} />}</td>
                  {vram && (
                    <td>
                      {r.vram_mb != null ? mb(r.vram_mb) : ""}
                      {r.more_vram_mb != null && r.kind !== "none" && <span className="faint"> {r.more_vram_mb >= 0 ? "+" : "−"}{mb(Math.abs(r.more_vram_mb))}</span>}
                    </td>
                  )}
                </>
              )}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function BenchmarkPanel({ pack }: { pack: Pack }) {
  const list = useStore((s) => s.benchmarks[pack.id]);
  const active = useStore((s) => isActive(s.instances[pack.id]));
  const profile = useProfile(pack);
  const { run } = useStore.getState();
  const [at, setAt] = useState<number | null>(null);
  const [world, setWorld] = useState("");
  const [seconds, setSeconds] = useState(15);
  const [worlds, setWorlds] = useState<World[]>([]);
  const [starting, setStarting] = useState(false);
  const now = useNow(30_000);
  useEffect(() => {
    void followBenchmark(pack.id);
    void backend.worlds(pack.id, profile).then(setWorlds, () => {});
  }, [pack.id, profile]);
  const b = list?.find((x) => x.at_ms === at) ?? list?.[0];
  const running = list?.[0]?.state === "running";
  return (
    <section className="panel" aria-label="Shader and resource pack benchmark">
      <div className="panel-head">
        <h2>Shaders and resource packs</h2>
        <div className="row">
          {(list?.length ?? 0) > 1 && !running && (
            <select className="select" aria-label="Benchmark" value={b?.at_ms} onChange={(e) => setAt(Number(e.target.value))}>
              {list!.map((x) => (
                <option key={x.at_ms} value={x.at_ms}>
                  {fmt.ago(x.at_ms, now)}
                </option>
              ))}
            </select>
          )}
          {running ? (
            <Button size="sm" variant="danger" onClick={() => void run(backend.stopBenchmark(pack.id))}>
              <Square size={11} fill="currentColor" />
              Stop
            </Button>
          ) : (
            <>
              <select className="select" aria-label="Where to measure" value={world} onChange={(e) => setWorld(e.target.value)}>
                <option value="">In a new world</option>
                {worlds.map((w) => (
                  <option key={w.id} value={w.id}>
                    Where I stand in {w.name}
                  </option>
                ))}
              </select>
              <select className="select" aria-label="Seconds for each" value={seconds} onChange={(e) => setSeconds(Number(e.target.value))}>
                {[5, 15, 30, 60].map((n) => (
                  <option key={n} value={n}>
                    {n} s each
                  </option>
                ))}
              </select>
              <Button
                size="sm"
                disabled={starting || active}
                title={active ? "Close the game first: two at once measure nothing" : "Opens a game in a throw-away copy for a few minutes. Leave the computer alone meanwhile."}
                onClick={async () => {
                  setStarting(true);
                  setAt(null);
                  await startBenchmark(pack, { seconds, world: world || undefined });
                  setStarting(false);
                }}
              >
                {starting ? <LoaderCircle size={13} className="spin" /> : <Gauge size={13} />}
                Measure
              </Button>
            </>
          )}
        </div>
      </div>
      {!b ? (
        <p className="panel-body faint">How many frames does each pack cost? mcpack opens the game once, stands still in the same place, and measures with one pack after the other: average FPS, the slowest 1 %, and graphics memory.</p>
      ) : (
        <>
          {running && (
            <div className="panel-body" role="status">
              <p className="muted truncate">{b.message.charAt(0).toUpperCase() + b.message.slice(1)}…</p>
              <Bar value={b.rows.length ? b.rows.length / Math.max(1, b.planned) : undefined} />
            </div>
          )}
          {b.state === "failed" && <p className="panel-body tone-error selectable">{b.message}</p>}
          {b.rows.length > 0 && <Table b={b} />}
          {b.rows.length > 0 && (
            <div className="panel-note">
              {[b.gpu, `${b.width} × ${b.height}`, b.render_distance && `render distance ${b.render_distance}`, `${b.seconds} s each`, b.noise != null && `two measurements of the same were ${Math.round(b.noise * 100)} % apart`].filter(Boolean).join(" · ")}
            </div>
          )}
        </>
      )}
    </section>
  );
}
