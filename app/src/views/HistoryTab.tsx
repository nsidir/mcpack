// The history of a pack: what it was like at every launch and before every change, what has changed
// since, down to the setting, and the way back.

import { CircleAlert, CircleCheck, Globe, History, LoaderCircle, RotateCcw, Save, ScanSearch, Trash2 } from "lucide-react";
import { type FormEvent, type ReactNode, useEffect, useMemo, useState } from "react";
import { backend, type FileChange, type HistoryDiff, type KeyChange, LOADER_LABEL, type Pack, type Snapshot, type World } from "../api";
import { Badge, Button, Empty, fmt, IconButton, Modal, Segmented, useNow } from "../components/ui";
import { isActive, plural, profileOf, useProfile, useStore } from "../store";

const STATUS = { added: "New", removed: "Gone", changed: "Changed" } as const;

/** What a snapshot brought, in a few words. */
function brief(s: Snapshot): string {
  const { added = [], removed = [], updated = [], files } = s.changes;
  const out = [];
  if (added.length) out.push(added.length > 2 ? `+${plural(added.length, "entry")}` : added.map((a) => `+${a}`).join(", "));
  if (removed.length) out.push(removed.length > 2 ? `−${plural(removed.length, "entry")}` : removed.map((r) => `−${r}`).join(", "));
  if (updated.length) out.push(updated.length > 1 ? `${updated.length} updated` : `${updated[0].name} ${updated[0].to}`);
  if (files) out.push(plural(files, "file"));
  return out.join(" · ") || "nothing changed";
}

function Played({ s }: { s: Snapshot }) {
  if (s.played?.outcome === "crashed") return <Badge tone="error" title="The game crashed with exactly this state">crashed</Badge>;
  if (s.played?.outcome === "failed") return <Badge tone="error" title="The game showed an error instead of its menu">did not start</Badge>;
  return s.worked ? <Badge tone="ok" title="The game came to its menu with exactly this state">worked</Badge> : null;
}

const when = (ms: number) => new Date(ms).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });

// -------------------------------------------------------------------- diff

function Lines({ f }: { f: FileChange }) {
  return (
    <pre className="code difflines">
      {f.hunks!.map((h, i) => (
        <span key={i}>
          <span className="at">{`line ${h.new}\n`}</span>
          {h.lines.map((l, j) => (
            <span key={j} className={l[0] === "+" ? "plus" : l[0] === "-" ? "minus" : undefined}>
              {`${l}\n`}
            </span>
          ))}
        </span>
      ))}
    </pre>
  );
}

function Keys({ list }: { list: KeyChange[] }) {
  return list.map((k) => (
    <div key={k.key}>
      <dt className="mono">{k.key}</dt>
      <dd className="mono">
        {k.from == null ? <span className="plus">{k.to}</span> : k.to == null ? <span className="minus">{k.from}</span> : (
          <>
            <span className="minus">{k.from}</span> → <span className="plus">{k.to}</span>
          </>
        )}
      </dd>
    </div>
  ));
}

/** Settings that came or went, shown at once. A game that writes its options for the first time adds hundreds. */
const FEW = 6;

function FileRow({ f, action }: { f: FileChange; action?: ReactNode }) {
  const [open, setOpen] = useState(false);
  const keys = f.keys ?? [];
  const more = f.more != null && keys.length > 0 ? f.more - keys.length : 0;
  // What is different comes first; the rest waits behind a line of its own if it is much.
  const other = keys.filter((k) => k.from != null && k.to != null);
  const rest = keys.slice(other.length);
  const fold = f.status === "changed" && rest.length > 0 && rest.length + more > FEW;
  const kind = rest.every((k) => k.from == null) ? "new setting" : more === 0 && rest.every((k) => k.to == null) ? "removed setting" : "new or removed setting";
  return (
    <li className="filediff">
      <div className="row">
        <span className={`state ${f.status}`}>{STATUS[f.status]}</span>
        <span className="mono truncate grow selectable" title={f.path}>
          {f.path}
        </span>
        {f.same_settings && <span className="faint small">only order or comments</span>}
        {!!f.hunks?.length && (
          <button type="button" className="link small" aria-expanded={open} onClick={() => setOpen(!open)}>
            {open ? "Hide lines" : "Lines"}
          </button>
        )}
        {action}
      </div>
      {(fold ? other.length : keys.length) > 0 && (
        <dl className="keys selectable">
          <Keys list={fold ? other : keys} />
          {!fold && more > 0 && <div className="faint small">and {more} more</div>}
        </dl>
      )}
      {fold && (
        <details className="newkeys">
          <summary>{plural(rest.length + more, kind)}</summary>
          <dl className="keys selectable">
            <Keys list={rest} />
            {more > 0 && <div className="faint small">and {more} more</div>}
          </dl>
        </details>
      )}
      {open && <Lines f={f} />}
    </li>
  );
}

/** What is different, mods first. `onRestore`: put one file back. */
export function Diff({ d, onRestore, busy }: { d: HistoryDiff; onRestore?(path: string): void; busy?: string | null }) {
  const mods = d.added.length + d.removed.length + d.updated.length;
  if (!mods && !d.files.length) return <p className="panel-body muted">Nothing is different.</p>;
  return (
    <>
      {mods > 0 && (
        <ul className="difflist selectable">
          {d.added.map((m) => (
            <li key={`+${m.key}`}>
              <span className="state added">Added</span>
              <span className="truncate">{m.name}</span>
              <span className="mono faint truncate">{m.version}</span>
            </li>
          ))}
          {d.removed.map((m) => (
            <li key={`-${m.key}`}>
              <span className="state removed">Removed</span>
              <span className="truncate">{m.name}</span>
              <span className="mono faint truncate">{m.version}</span>
            </li>
          ))}
          {d.updated.map((m) => (
            <li key={`~${m.name}`}>
              <span className="state changed">Updated</span>
              <span className="truncate">{m.name}</span>
              <span className="mono faint truncate">
                {m.from} → {m.to}
              </span>
            </li>
          ))}
        </ul>
      )}
      {d.files.length > 0 && (
        <ul className="difffiles">
          {d.files.map((f) => (
            <FileRow
              key={f.path}
              f={f}
              action={
                onRestore && (
                  <IconButton size="sm" label={f.status === "added" ? `Delete ${f.path} again` : `Put ${f.path} back`} disabled={busy != null} onClick={() => onRestore(f.path)}>
                    {busy === f.path ? <LoaderCircle size={13} className="spin" /> : <RotateCcw size={13} />}
                  </IconButton>
                )
              }
            />
          ))}
        </ul>
      )}
    </>
  );
}

// ----------------------------------------------------------------- dialogs

function SaveDialog({ pack, open, onClose, onSaved }: { pack: Pack; open: boolean; onClose(): void; onSaved(s: Snapshot): void }) {
  const [label, setLabel] = useState("");
  const [worlds, setWorlds] = useState<World[] | null>(null);
  const [chosen, setChosen] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const { run } = useStore.getState();
  useEffect(() => {
    if (!open) return;
    setLabel("");
    setChosen(new Set());
    void backend.worlds(pack.id, profileOf(pack)).then(setWorlds, () => setWorlds([]));
  }, [open, pack]);
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    const s = await run(backend.saveSnapshot(pack.id, profileOf(pack), label.trim(), [...chosen]), "Kept in the history");
    setBusy(false);
    if (s) onSaved(s);
  };
  return (
    <Modal open={open} onClose={onClose} label="Save a snapshot" title="Keep this state" style={{ width: 460 }}>
      <form onSubmit={(e) => void submit(e)}>
        <div className="modal-body scroll">
          <div className="field">
            <label htmlFor="snap-name">Name</label>
            <input id="snap-name" className="input" autoFocus placeholder="before I try the new worldgen" value={label} onChange={(e) => setLabel(e.target.value)} />
          </div>
          {!!worlds?.length && (
            <div className="field">
              <label>Worlds to keep as well</label>
              <div className="checks">
                {worlds.map((w) => (
                  <label key={w.id} className="check">
                    <input
                      type="checkbox"
                      checked={chosen.has(w.id)}
                      onChange={(e) => {
                        const next = new Set(chosen);
                        if (e.target.checked) next.add(w.id);
                        else next.delete(w.id);
                        setChosen(next);
                      }}
                    />
                    <span>
                      {w.name} <span className="faint">{fmt.bytes(w.size)}</span>
                    </span>
                  </label>
                ))}
              </div>
            </div>
          )}
          <p className="faint small">Mods, versions and settings are always part of it. Only what has changed takes space again. mcpack never deletes a snapshot you made yourself.</p>
        </div>
        <div className="modal-foot">
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" disabled={busy}>
            {busy && <LoaderCircle size={13} className="spin" />}
            {busy ? "Keeping…" : "Keep"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}

/** `kept`: the snapshot with the worlds to bring back, this one or the next later one that has any. */
function RestoreDialog({ pack, snapshot, kept, onClose, onDone }: { pack: Pack; snapshot: Snapshot | null; kept?: Snapshot; onClose(): void; onDone(undo: string): void }) {
  const [worlds, setWorlds] = useState(false);
  const [busy, setBusy] = useState(false);
  const { run, toast } = useStore.getState();
  useEffect(() => setWorlds(false), [snapshot]);
  const go = async () => {
    setBusy(true);
    const r = await run(backend.restoreSnapshot(pack.id, snapshot!.id, { worlds }));
    setBusy(false);
    if (!r) return;
    if (r.warnings.length) toast("error", `Went back, but: ${r.warnings.join("; ")}`);
    else toast("ok", `${pack.name} is as it was: ${plural(r.written.length + r.removed.length, "file")} changed`);
    onDone(r.undo);
  };
  return (
    <Modal open={!!snapshot} onClose={onClose} label="Go back" title="Go back to this state?" style={{ width: 460 }}>
      {snapshot && (
        <>
          <div className="modal-body">
            <p>
              “{snapshot.reason}”, {when(snapshot.at_ms)}: {plural(snapshot.mods, "mod")} for Minecraft {snapshot.minecraft}.
            </p>
            <p className="muted">Mods, versions and settings become what they were then. The state of now is kept first, so you can undo this.</p>
            {kept?.worlds && (
              <label className="check risky">
                <input type="checkbox" checked={worlds} onChange={(e) => setWorlds(e.target.checked)} />
                <span>
                  Bring {kept.worlds.length === 1 ? "the world" : "the worlds"} back as well
                  <span className="desc">
                    {kept.worlds.map((w) => w.split("/").slice(1).join("/")).join(", ")}, {kept.worlds.length === 1 ? "as it was" : "as they were"} {kept.id === snapshot.id ? "then" : `on ${when(kept.at_ms)}, the next time there was a copy`}. What you have built since is only in the snapshot of now.
                  </span>
                </span>
              </label>
            )}
          </div>
          <div className="modal-foot">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button variant="primary" disabled={busy} onClick={() => void go()}>
              {busy ? <LoaderCircle size={13} className="spin" /> : <RotateCcw size={13} />}
              {busy ? "Going back…" : "Go back"}
            </Button>
          </div>
        </>
      )}
    </Modal>
  );
}

// --------------------------------------------------------------------- tab

type Side = "since" | "brought";

export function HistoryTab({ pack }: { pack: Pack }) {
  const profile = useProfile(pack);
  const active = useStore((s) => isActive(s.instances[pack.id]));
  const wanted = useStore((s) => s.snapshotFocus);
  // Something may have been added to the history meanwhile.
  const content = useStore((s) => s.content[pack.id]);
  const status = useStore((s) => s.instances[pack.id]?.status);
  const { run, setTab } = useStore.getState();
  const [all, setAll] = useState<Snapshot[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [side, setSide] = useState<Side>("since");
  const [diff, setDiff] = useState<HistoryDiff | null>(null);
  const [saving, setSaving] = useState(false);
  const [restoring, setRestoring] = useState<Snapshot | null>(null);
  const [deleting, setDeleting] = useState<Snapshot | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const now = useNow(30_000);

  const load = async (select?: string) => {
    try {
      const { snapshots } = await backend.snapshots(pack.id);
      setAll(snapshots);
      setError(null);
      setSelected((s) => select ?? (snapshots.some((x) => x.id === s) ? s : (snapshots[0]?.id ?? null)));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  useEffect(() => void load(), [pack.id, content, status]);
  useEffect(() => {
    if (!wanted) return;
    useStore.setState({ snapshotFocus: null });
    void load(wanted);
  }, [wanted]);

  const at = all?.findIndex((s) => s.id === selected) ?? -1;
  const snap = all?.[at];
  const before = all?.[at + 1];
  const older = side === "brought" ? before?.id : snap?.id;
  const newer = side === "brought" ? snap?.id : "now";
  useEffect(() => {
    setDiff(null);
    if (!older || !newer) return;
    let stale = false;
    void run(backend.historyDiff(pack.id, older, newer)).then((d) => !stale && setDiff(d ?? null));
    return () => {
      stale = true;
    };
  }, [pack.id, older, newer, all]);

  const days = useMemo(() => {
    const out: { day: string; list: Snapshot[] }[] = [];
    for (const s of all ?? []) {
      const day = new Date(s.at_ms).toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" });
      if (out.at(-1)?.day === day) out.at(-1)!.list.push(s);
      else out.push({ day, list: [s] });
    }
    return out;
  }, [all]);

  const remove = async (s: Snapshot) => {
    setDeleting(null);
    const i = all!.indexOf(s);
    if (await run(backend.deleteSnapshots(pack.id, [s.id]).then(() => true), "Deleted")) void load((all![i + 1] ?? all![i - 1])?.id);
  };
  const dialogs = (
    <>
      <Modal open={!!deleting} onClose={() => setDeleting(null)} label="Delete a snapshot" title="Delete this snapshot?" style={{ width: 420 }}>
        {deleting && (
          <>
            <div className="modal-body">
              <p>
                “{deleting.reason}”, {when(deleting.at_ms)}.{" "}
                {!!deleting.worlds?.length && `With it goes the copy of ${deleting.worlds.map((w) => w.split("/").slice(1).join("/")).join(", ")}. The world itself stays as it is.`}
              </p>
            </div>
            <div className="modal-foot">
              <Button variant="ghost" onClick={() => setDeleting(null)}>
                Cancel
              </Button>
              <Button variant="danger" className="solid" onClick={() => void remove(deleting)}>
                <Trash2 size={13} />
                Delete
              </Button>
            </div>
          </>
        )}
      </Modal>
      <SaveDialog
        pack={pack}
        open={saving}
        onClose={() => setSaving(false)}
        onSaved={(s) => {
          setSaving(false);
          void load(s.id);
        }}
      />
      <RestoreDialog
        pack={pack}
        snapshot={restoring}
        kept={restoring && all ? all.slice(0, all.indexOf(restoring) + 1).findLast((s) => s.worlds?.length) : undefined}
        onClose={() => setRestoring(null)}
        onDone={(undo) => {
          setRestoring(null);
          void load(undo);
        }}
      />
    </>
  );

  if (error)
    return (
      <Empty icon={<CircleAlert size={28} strokeWidth={1.5} />} title="The history could not be read" action={<Button onClick={() => void load()}>Try again</Button>}>
        {error}
      </Empty>
    );
  if (!all) return <div className="page-body" />;
  if (!all.length)
    return (
      <>
        <Empty icon={<History size={28} strokeWidth={1.5} />} title="No history yet" action={<Button onClick={() => setSaving(true)}>Keep the state of now</Button>}>
          From now on mcpack keeps the state of the pack at every launch and before every change: mods, versions and settings. It takes almost no space.
        </Empty>
        {dialogs}
      </>
    );

  const putBack = async (path: string) => {
    setBusy(path);
    const r = await run(backend.restoreSnapshot(pack.id, snap!.id, { only: [path] }), `${path.split("/").pop()} is as it was`);
    setBusy(null);
    if (r) void load(snap!.id);
  };

  return (
    <div className="history-page">
      <div className="history-side">
        <div className="toolbar">
          <span className="grow faint small">{plural(all.length, "snapshot")}</span>
          <Button size="sm" onClick={() => setSaving(true)}>
            <Save size={13} />
            Keep this state…
          </Button>
        </div>
        <div className="list" role="listbox" aria-label="Snapshots">
          {days.map(({ day, list }) => (
            <div key={day}>
              <div className="day">{day}</div>
              {list.map((s) => (
                <button key={s.id} type="button" role="option" className="snap" aria-selected={s.id === selected} onClick={() => setSelected(s.id)}>
                  <span className="row">
                    <span className={`truncate grow ${s.auto ? "" : "own"}`}>{s.reason}</span>
                    {!!s.worlds?.length && (
                      <span title={`With ${plural(s.worlds.length, "world")}`}>
                        <Globe size={12} className="faint" />
                      </span>
                    )}
                    <Played s={s} />
                  </span>
                  <span className="row faint small">
                    <span className="truncate grow">{brief(s)}</span>
                    <time>{fmt.clock(s.at_ms).slice(0, 5)}</time>
                  </span>
                </button>
              ))}
            </div>
          ))}
        </div>
      </div>

      {snap && (
        <div className="page-body">
          <div className="stack">
            <div className="page-title">
              <div className="grow">
                <h2 className="snap-title">
                  {snap.reason} <Played s={snap} />
                </h2>
                <div className="sub">
                  <span title={when(snap.at_ms)}>{fmt.ago(snap.at_ms, now)}</span>
                  <span className="sep">·</span>
                  <span>
                    Minecraft {snap.minecraft}, {LOADER_LABEL[snap.loader]} {snap.loader_version}
                  </span>
                  <span className="sep">·</span>
                  <span>{plural(snap.mods, "mod")}</span>
                  {!!snap.worlds?.length && (
                    <>
                      <span className="sep">·</span>
                      <span>with {snap.worlds.map((w) => w.split("/").slice(1).join("/")).join(", ")}</span>
                    </>
                  )}
                  <span className="sep">·</span>
                  <span title="What it added to the disk; the rest was there already">{fmt.bytes(snap.stored)}</span>
                </div>
              </div>
              <div className="row">
                <Button disabled={active} title={active ? "Close the game first" : undefined} onClick={() => setRestoring(snap)}>
                  <RotateCcw size={13} />
                  Go back to this…
                </Button>
                <IconButton
                  variant="danger"
                  label="Delete this snapshot"
                  onClick={() => {
                    // Somebody made these on purpose.
                    if (!snap.auto || snap.worlds?.length) setDeleting(snap);
                    else void remove(snap);
                  }}
                >
                  <Trash2 size={14} />
                </IconButton>
              </div>
            </div>

            {snap.played?.outcome === "crashed" && (
              <div className="notice error" role="status">
                <CircleAlert size={15} />
                <div className="grow">
                  <div style={{ fontWeight: 500 }}>The game crashed with this state</div>
                  <div className="notice-text">mcpack can find the change that did it: it starts copies of the pack with halves of what changed since it last worked.</div>
                </div>
                <Button size="sm" onClick={() => setTab("diagnostics")}>
                  <ScanSearch size={13} />
                  Find the cause
                </Button>
              </div>
            )}

            <section className="panel" aria-label="Changes">
              <div className="panel-head">
                <Segmented<Side>
                  label="Compare"
                  value={side}
                  onChange={setSide}
                  options={[
                    { value: "since", label: "Since then" },
                    { value: "brought", label: "What it brought" },
                  ]}
                />
                <span className="grow" />
                {diff && (
                  <span className="faint small" style={{ paddingRight: 6 }}>
                    {[
                      diff.added.length + diff.removed.length + diff.updated.length > 0 && plural(diff.added.length + diff.removed.length + diff.updated.length, "mod"),
                      diff.files.length > 0 && plural(diff.files.length, "file"),
                    ]
                      .filter(Boolean)
                      .join(", ")}
                  </span>
                )}
              </div>
              {side === "brought" && !before ? (
                <p className="panel-body muted">This is the first one: there is nothing to compare it with.</p>
              ) : !diff ? (
                <p className="panel-body muted row">
                  <LoaderCircle size={13} className="spin" /> Comparing…
                </p>
              ) : side === "since" && !diff.added.length && !diff.removed.length && !diff.updated.length && !diff.files.length ? (
                <p className="panel-body row">
                  <CircleCheck size={15} className="tone-ok" /> The pack is exactly like this now.
                </p>
              ) : (
                <Diff d={diff} busy={busy} onRestore={side === "since" && !active ? (p) => void putBack(p) : undefined} />
              )}
            </section>
            {profile !== pack.profiles[0] && <p className="faint small">The history is the same for all profiles of the pack.</p>}
          </div>
        </div>
      )}
      {dialogs}
    </div>
  );
}
