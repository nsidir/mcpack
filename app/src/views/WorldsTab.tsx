// The worlds of a profile: what each was played with, what would vanish from it with the mods as they
// are now, and copies of it in the history.

import { CircleAlert, CircleCheck, Globe, LoaderCircle, RefreshCw, Save, ScanSearch, TriangleAlert } from "lucide-react";
import { Fragment, type ReactNode, useEffect, useState } from "react";
import { backend, type Loss, type Pack, type Snapshot, type World, type WorldReport } from "../api";
import { Badge, Button, Empty, fmt, useNow } from "../components/ui";
import { isActive, plural, useProfile, useStore } from "../store";

const MODE = { survival: "Survival", creative: "Creative", adventure: "Adventure", spectator: "Spectator" } as const;
const num = (n: number) => n.toLocaleString("en");

const ICON: Record<WorldReport["verdict"], ReactNode> = {
  safe: <CircleCheck size={15} className="tone-ok" />,
  upgrade: <TriangleAlert size={15} className="tone-warn" />,
  loses: <CircleAlert size={15} className="tone-error" />,
  newer: <CircleAlert size={15} className="tone-error" />,
};

/** What of one mod would vanish, the most frequent things first. */
export function LossRow({ l }: { l: Loss }) {
  const parts = [
    l.total_blocks > 0 && plural(l.total_blocks, "block").replace(/^\d+/, num(l.total_blocks)),
    l.total_items > 0 && plural(l.total_items, "item").replace(/^\d+/, num(l.total_items)),
    l.total_entities > 0 && (l.total_entities === 1 ? "1 entity" : `${num(l.total_entities)} entities`),
    l.dimensions.length > 0 && plural(l.dimensions.length, "dimension"),
  ].filter(Boolean);
  const things = [...l.dimensions.map((d) => ({ id: d, count: 0, what: "dimension" })), ...l.blocks.map((c) => ({ ...c, what: "block" })), ...l.items.map((c) => ({ ...c, what: "item" })), ...l.entities.map((c) => ({ ...c, what: "entity" }))];
  return (
    <details className="loss">
      <summary>
        <b>{l.name ?? l.namespace}</b>
        {l.version && <span className="mono faint"> {l.version}</span>}
        <span className="muted"> {parts.join(", ")}</span>
      </summary>
      <table className="grid-table selectable">
        <tbody>
          {things.map((t) => (
            <tr key={`${t.what} ${t.id}`}>
              <td className="mono">{t.id}</td>
              <td className="faint">{t.what}</td>
              <td>{t.count ? num(t.count) : ""}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </details>
  );
}

export function WorldResult({ r }: { r: WorldReport }) {
  return (
    <div className="world-result">
      <div className="row">
        {ICON[r.verdict]}
        <span className="selectable">{r.message.charAt(0).toUpperCase() + r.message.slice(1)}.</span>
      </div>
      {r.losses.map((l) => (
        <LossRow key={l.namespace} l={l} />
      ))}
      {!!r.doubtful?.length && (
        <details className="loss">
          <summary>
            <span className="muted">{plural(r.doubtful.length, "block")} that the installed mods do not seem to have any more</span>
          </summary>
          <table className="grid-table selectable">
            <tbody>
              {r.doubtful.map((t) => (
                <tr key={t.id}>
                  <td className="mono">{t.id}</td>
                  <td>{num(t.count)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </details>
      )}
      <p className="faint small">
        {plural(r.chunks, "chunk").replace(/^\d+/, num(r.chunks))} looked through in {fmt.duration(r.ms)}
        {r.unreadable > 0 && `; ${r.unreadable} could not be read`}. Nothing was changed.
      </p>
    </div>
  );
}

export function WorldsTab({ pack }: { pack: Pack }) {
  const profile = useProfile(pack);
  const active = useStore((s) => isActive(s.instances[pack.id]));
  const content = useStore((s) => s.content[pack.id]);
  const { run, showSnapshot } = useStore.getState();
  const [worlds, setWorlds] = useState<World[] | null>(null);
  const [snaps, setSnaps] = useState<Snapshot[]>([]);
  const [reports, setReports] = useState<Record<string, WorldReport | undefined>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const now = useNow(30_000);

  const load = async () => {
    const list = await run(backend.worlds(pack.id, profile));
    setWorlds(list ?? []);
    setSnaps((await backend.snapshots(pack.id).catch(() => ({ snapshots: [] }))).snapshots);
  };
  useEffect(() => {
    // With other mods, what a world loses is something else.
    setReports({});
    void load();
  }, [pack.id, profile, content, active]);

  const check = async (w?: World) => {
    setBusy(w ? `check ${w.id}` : "check");
    const list = await run(backend.checkWorlds(pack.id, profile, w?.id));
    setBusy(null);
    if (list) setReports((r) => ({ ...r, ...Object.fromEntries(list.map((x) => [x.world.id, x])) }));
  };
  const keep = async (w: World) => {
    setBusy(`keep ${w.id}`);
    const s = await run(backend.saveSnapshot(pack.id, profile, `${w.name}, by hand`, [w.id]), `Kept ${w.name} in the history`);
    setBusy(null);
    if (s) void load();
  };

  if (!worlds) return <div className="page-body" />;
  if (!worlds.length)
    return (
      <div className="page-body flush">
        <Empty icon={<Globe size={28} strokeWidth={1.5} />} title="No worlds yet">
          {"Worlds you make in the game show up here. mcpack can look through them block by block, and tells what would vanish before you remove a mod or change the version."}
        </Empty>
      </div>
    );

  return (
    <div className="page-body flush">
      <div className="toolbar">
        <span className="faint">{plural(worlds.length, "world")} in profile {profile}</span>
        <span className="grow" />
        <Button disabled={busy !== null} onClick={() => void check()} title="Look through every chunk, chest and inventory for things whose mod is not installed. Nothing is changed.">
          {busy === "check" ? <LoaderCircle size={14} className="spin" /> : <ScanSearch size={14} />}
          {busy === "check" ? "Looking…" : "Check all"}
        </Button>
        <Button variant="ghost" icon aria-label="Look again" title="Look again" onClick={() => void load()}>
          <RefreshCw size={14} />
        </Button>
      </div>
      <div className="list" role="table" aria-label="Worlds">
        <div className="trow head world-grid" role="row">
          <span role="columnheader">World</span>
          <span role="columnheader">Last played</span>
          <span role="columnheader">Version</span>
          <span role="columnheader">Size</span>
          <span role="columnheader">In the history</span>
          <span />
        </div>
        {worlds.map((w) => {
          const kept = snaps.find((s) => s.worlds?.includes(`${profile}/${w.id}`));
          const r = reports[w.id];
          return (
            <Fragment key={w.id}>
              <div className={`trow world-grid ${r || w.risk || w.error ? "more" : ""}`} role="row">
                <div role="cell" style={{ minWidth: 0 }}>
                  <div className="row">
                    <span className="truncate" style={{ fontWeight: 500 }}>
                      {w.name}
                    </span>
                    {w.hardcore && <Badge tone="error">Hardcore</Badge>}
                    {w.game_mode && !w.hardcore && <span className="faint small">{MODE[w.game_mode]}</span>}
                  </div>
                  <div className="mono faint truncate small selectable">saves/{w.id}</div>
                </div>
                <span className="muted" role="cell" title={w.last_played ? new Date(w.last_played).toLocaleString() : undefined}>
                  {w.last_played ? fmt.ago(w.last_played, now) : "—"}
                </span>
                <span role="cell" className="row">
                  {w.minecraft ?? "—"}
                  {w.version !== "same" && <Badge tone="warn">{w.version === "older" ? "older" : "newer"}</Badge>}
                </span>
                <span className="muted" role="cell" style={{ fontVariantNumeric: "tabular-nums" }}>
                  {fmt.bytes(w.size)}
                </span>
                <span role="cell">
                  {kept ? (
                    <button type="button" className="link" onClick={() => showSnapshot(kept.id)} title="Show the snapshot; from there the world can be brought back">
                      {fmt.ago(kept.at_ms, now)}
                    </button>
                  ) : (
                    <span className="faint">no</span>
                  )}
                </span>
                <div className="row" role="cell" style={{ justifyContent: "flex-end" }}>
                  <Button size="sm" disabled={busy !== null} onClick={() => void check(w)}>
                    {busy === `check ${w.id}` ? <LoaderCircle size={13} className="spin" /> : <ScanSearch size={13} />}
                    Check
                  </Button>
                  <Button size="sm" disabled={busy !== null || active} aria-label="Keep a copy" title={active ? "Close the game first: it is writing the world" : "Keep a copy in the history; only what has changed is stored again"} onClick={() => void keep(w)}>
                    {busy === `keep ${w.id}` ? <LoaderCircle size={13} className="spin" /> : <Save size={13} />}
                    <span className="wide">Keep a copy</span>
                  </Button>
                </div>
              </div>
              {(r || w.risk || w.error) && (
                <div className="world-more">
                  {w.error ? <p className="tone-error selectable">{w.error}</p> : !r && <p className="row tone-warn"><TriangleAlert size={14} /><span className="selectable">“{w.name}” {w.risk}.</span></p>}
                  {r && <WorldResult r={r} />}
                </div>
              )}
            </Fragment>
          );
        })}
      </div>
    </div>
  );
}
