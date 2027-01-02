// The search for what broke the game: copies of the pack with halves of what has changed since it
// worked are started until one change is left.

import { CircleAlert, CircleCheck, CircleHelp, LoaderCircle, RotateCcw, ScanSearch, Square, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { backend, type Bisect, type BisectChange, type Pack, type Snapshot, type TryOutcome, type World } from "../api";
import { Bar, Button, fmt, Segmented, useNow } from "../components/ui";
import { answerBisect, followBisect, isActive, plural, removeContent, startBisect, stopBisect, useProfile, useStore } from "../store";

const OUTCOME: Record<TryOutcome, { icon: typeof CircleCheck; tone: string }> = {
  good: { icon: CircleCheck, tone: "tone-ok" },
  bad: { icon: CircleAlert, tone: "tone-error" },
  skip: { icon: CircleHelp, tone: "tone-warn" },
};

const label = (c: BisectChange) =>
  c.kind === "updated" || c.kind === "game" ? `${c.name} ${c.from} → ${c.to}` : c.kind === "removed" ? `${c.name} (removed)` : c.name;

/** Which changes were in a try, in a few words. */
function which(b: Bisect, changes: number[]): string {
  if (changes.length === b.changes.length) return b.base ? `all ${plural(changes.length, "change")}` : `all ${plural(changes.length, "mod")}`;
  if (!changes.length) return b.base ? "as it was when it worked" : "no mods";
  const names = changes.slice(0, 3).map((i) => b.changes[i].name);
  return changes.length > 3 ? `${names.join(", ")} and ${changes.length - 3} more` : names.join(", ");
}

function Tries({ b }: { b: Bisect }) {
  return (
    <ul className="tries">
      {b.tries.map((t, i) => {
        const { icon: Icon, tone } = OUTCOME[t.outcome];
        return (
          <li key={i}>
            <Icon size={14} className={tone} />
            <span className="truncate" title={t.changes.map((c) => label(b.changes[c])).join("\n")}>
              {which(b, t.changes)}
            </span>
            <span className="muted truncate" title={t.detail}>
              {t.detail}
            </span>
            <span className="faint num">{fmt.duration(t.took_ms)}</span>
          </li>
        );
      })}
    </ul>
  );
}

/** One click to take a change back. */
function Fix({ pack, b, c }: { pack: Pack; b: Bisect; c: BisectChange }) {
  const entry = useStore((s) => s.content[pack.id]?.find((e) => e.key === c.key));
  const { run, pickVersion, showSnapshot } = useStore.getState();
  const [busy, setBusy] = useState(false);
  const act = (text: string, title: string, go: () => unknown) => (
    <Button
      size="sm"
      title={title}
      disabled={busy}
      onClick={async () => {
        setBusy(true);
        await go();
        setBusy(false);
      }}
    >
      {busy ? <LoaderCircle size={13} className="spin" /> : <RotateCcw size={13} />}
      {text}
    </Button>
  );
  if (c.key && !entry && c.kind !== "removed") return <span className="faint small">{c.name} is not in the pack any more</span>;
  if (entry && (c.kind === "added" || c.kind === "mod")) return act(`Take ${c.name} out`, "Remove it from the pack", () => removeContent(pack, entry));
  if (entry && c.kind === "updated" && c.from) {
    if (entry.version === c.from) return <span className="faint small">{c.name} is at {c.from} again</span>;
    if (entry.source === "curseforge") return act(`Choose another ${c.name}`, `It worked with ${c.from}`, () => pickVersion(entry));
    return act(`Back to ${c.name} ${c.from}`, "The version stays until you choose another one", () => run(backend.addContent(pack.id, entry, c.from), `${c.name} is at ${c.from} again`));
  }
  if (b.base && c.files.length && !c.key && c.kind !== "game")
    return act(`Put ${c.name} back`, `As it was when the game worked: ${c.files.join(", ")}`, () =>
      run(backend.restoreSnapshot(pack.id, b.base!, { only: c.files.map((f) => `run/${b.profile}/${f}`) }), `${c.name} is as it was`),
    );
  if (b.base) return act("Show the state that worked", "Go back to it from there", () => showSnapshot(b.base!));
  return null;
}

function Result({ pack, b }: { pack: Pack; b: Bisect }) {
  const units = b.found && "units" in b.found ? b.found.units : [];
  const found = b.found?.kind === "culprits";
  return (
    <div className="panel-body stack tight">
      <div className="verdict">
        {found ? <CircleCheck size={16} className="tone-ok" /> : <CircleHelp size={16} className="tone-warn" />}
        <div className="grow">
          <div className="selectable strong">{b.message.charAt(0).toUpperCase() + b.message.slice(1)}.</div>
          {b.suggestion && <div className="muted selectable">{b.suggestion.charAt(0).toUpperCase() + b.suggestion.slice(1)}.</div>}
        </div>
      </div>
      {units.length > 0 && (
        <div className="actions-row">
          {units.slice(0, 6).map((u) => (
            <Fix key={u} pack={pack} b={b} c={b.changes[u]} />
          ))}
        </div>
      )}
    </div>
  );
}

type Where = "start" | "world" | "manual";

function Begin({ pack, onCancel }: { pack: Pack; onCancel(): void }) {
  const profile = useProfile(pack);
  const [good, setGood] = useState("");
  const [where, setWhere] = useState<Where>("start");
  const [world, setWorld] = useState("");
  const [snaps, setSnaps] = useState<Snapshot[]>([]);
  const [worlds, setWorlds] = useState<World[]>([]);
  const [busy, setBusy] = useState(false);
  const now = useNow(60_000);
  useEffect(() => {
    void backend.snapshots(pack.id).then((r) => setSnaps(r.snapshots.filter((s) => s.worked && s.minecraft === pack.minecraft && s.loader === pack.loader)), () => {});
    void backend.worlds(pack.id, profile).then(setWorlds, () => {});
  }, [pack, profile]);
  const go = async () => {
    setBusy(true);
    const inWorld = where !== "start" && world !== "";
    await startBisect(pack, {
      good: good || (snaps.length ? undefined : "none"),
      enter_world: where === "world" && !inWorld ? true : undefined,
      world: inWorld ? world : undefined,
      manual: where === "manual" || undefined,
    });
    setBusy(false);
  };
  return (
    <>
      <div className="setting-row">
        <div className="grow">
          <div className="label">Compare with</div>
          <div className="desc">{snaps.length ? "Only what has changed since then can be the cause." : "No snapshot is known to have worked, so all mods are looked at."}</div>
        </div>
        <select className="select" aria-label="Compare with" value={good || (snaps.length ? "" : "none")} onChange={(e) => setGood(e.target.value)}>
          {snaps.length > 0 && <option value="">The last time it worked ({fmt.ago((snaps[0].played ?? snaps[0]).at_ms, now)})</option>}
          {snaps.slice(1, 25).map((s) => (
            <option key={s.id} value={s.id}>
              {s.reason}, {fmt.ago((s.played ?? s).at_ms, now)}
            </option>
          ))}
          <option value="none">Nothing: search all mods</option>
        </select>
      </div>
      <div className="setting-row">
        <div className="grow">
          <div className="label">The problem shows</div>
          <div className="desc">
            {where === "start"
              ? "mcpack sees by itself whether the game comes to its menu."
              : where === "world"
                ? "mcpack also goes into a world each time, and sees whether the game stays up."
                : "You look at each game and say whether the problem is there: for wrong pictures, lag or missing things."}
          </div>
        </div>
        <Segmented<Where>
          label="The problem shows"
          value={where}
          onChange={setWhere}
          options={[
            { value: "start", label: "When it starts" },
            { value: "world", label: "In a world" },
            { value: "manual", label: "Only I can see it" },
          ]}
        />
      </div>
      {where !== "start" && (
        <div className="setting-row">
          <div className="grow">
            <div className="label">World</div>
            <div className="desc">Always a copy: yours are not touched.</div>
          </div>
          <select className="select" aria-label="World" value={world} onChange={(e) => setWorld(e.target.value)}>
            <option value="">{where === "world" ? "A new one" : "None: I choose in the game"}</option>
            {worlds.map((w) => (
              <option key={w.id} value={w.id}>
                {w.name}
              </option>
            ))}
          </select>
        </div>
      )}
      <div className="setting-row">
        <p className="grow faint small">The game starts several times in a throw-away copy of the pack. That takes as long as your pack needs to start, about five to ten times.</p>
        <Button variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button variant="primary" disabled={busy} onClick={() => void go()}>
          {busy ? <LoaderCircle size={13} className="spin" /> : <ScanSearch size={13} />}
          Start the search
        </Button>
      </div>
    </>
  );
}

export function BisectPanel({ pack }: { pack: Pack }) {
  const b = useStore((s) => s.bisects[pack.id]);
  const crashed = useStore((s) => s.instances[pack.id]?.status === "crashed");
  const active = useStore((s) => isActive(s.instances[pack.id]));
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => void followBisect(pack.id), [pack.id]);
  useEffect(() => setOpen(false), [pack.id, b?.started_ms]);
  const busily = async (p: Promise<unknown>) => {
    setBusy(true);
    await p;
    setBusy(false);
  };
  const going = b?.state === "running" || b?.state === "waiting";
  const share = b ? b.tries.length / Math.max(1, b.tries.length + b.left) : 0;
  return (
    <section className="panel" aria-label="Find what broke it">
      <div className="panel-head">
        <h2>Find what broke it</h2>
        <div className="row">
          {going ? (
            <Button size="sm" variant="danger" disabled={busy} onClick={() => void busily(stopBisect(pack))}>
              <Square size={11} fill="currentColor" />
              Stop
            </Button>
          ) : b && !open ? (
            <>
              {(b.state === "stopped" || b.state === "failed") && (
                <Button size="sm" disabled={busy} onClick={() => void busily(startBisect(pack, { resume: true }))}>
                  Go on
                </Button>
              )}
              <Button size="sm" disabled={busy} onClick={() => setOpen(true)}>
                <ScanSearch size={13} />
                Search again…
              </Button>
              <Button size="sm" variant="ghost" icon aria-label="Forget this search" title="Forget this search" disabled={busy} onClick={() => void busily(stopBisect(pack, true))}>
                <Trash2 size={13} />
              </Button>
            </>
          ) : (
            !open && (
              <Button size="sm" variant={crashed ? "primary" : "default"} onClick={() => setOpen(true)}>
                <ScanSearch size={13} />
                Search…
              </Button>
            )
          )}
        </div>
      </div>
      {open && !going ? (
        <Begin pack={pack} onCancel={() => setOpen(false)} />
      ) : !b ? (
        <p className="panel-body faint">
          The game worked before, and now it does not? mcpack starts throw-away copies of the pack with halves of what has changed since, until it knows which mod or setting it is.
        </p>
      ) : (
        <>
          {b.state === "running" && (
            <div className="panel-body" role="status">
              <p className="muted truncate">{b.message ? `${b.message.charAt(0).toUpperCase()}${b.message.slice(1)}…` : "Making a copy of the pack…"}</p>
              <Bar value={b.tries.length ? share : undefined} />
              {active && <p className="faint small" style={{ marginTop: 8 }}>Your own game runs at the same time. Both are slower for it.</p>}
            </div>
          )}
          {b.state === "waiting" && (
            <div className="panel-body stack tight" role="status">
              <div>
                <div className="strong">Is the problem there?</div>
                <p className="muted">
                  mcpack has started a game with {which(b, b.trying ?? [])}. Try what went wrong, then answer: it closes that game and starts the next one. {b.left > 1 && `About ${b.left} more.`}
                </p>
              </div>
              <div className="actions-row">
                <Button disabled={busy} onClick={() => void busily(answerBisect(pack, "bad"))}>
                  <CircleAlert size={13} className="tone-error" />
                  The problem is there
                </Button>
                <Button disabled={busy} onClick={() => void busily(answerBisect(pack, "good"))}>
                  <CircleCheck size={13} className="tone-ok" />
                  It works
                </Button>
                <Button variant="ghost" disabled={busy} title="Something else is wrong with this one" onClick={() => void busily(answerBisect(pack, "skip"))}>
                  Cannot tell
                </Button>
              </div>
            </div>
          )}
          {b.state === "done" && <Result pack={pack} b={b} />}
          {(b.state === "stopped" || b.state === "failed") && (
            <p className={`panel-body selectable ${b.state === "failed" ? "tone-error" : "muted"}`}>{b.message.charAt(0).toUpperCase() + b.message.slice(1)}.</p>
          )}
          {b.tries.length > 0 &&
            (going ? (
              <Tries b={b} />
            ) : (
              <details className="tries-done">
                <summary>{plural(b.tries.length, "game")} tried</summary>
                <Tries b={b} />
              </details>
            ))}
        </>
      )}
    </section>
  );
}
