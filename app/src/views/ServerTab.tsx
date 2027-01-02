// A dedicated server from the pack: a folder with everything a server needs, kept the same as the
// pack, here or on another computer, and a test whether it starts.

import { ArrowDown, ArrowLeftRight, ArrowUp, CircleAlert, CircleCheck, Copy, ExternalLink, FolderOpen, LoaderCircle, Play, Server, Square, Trash2, TriangleAlert } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { backend, type Pack, type ServerMod, type ServerPlace, type ServerReport, type ServerTest, type SyncOptions, type SyncReport, type World } from "../api";
import { Badge, Bar, Button, copy, fmt, IconButton, Segmented, Switch, useNow } from "../components/ui";
import { openFolder, openUrl, plural, useProfile, useStore } from "../store";

const EULA = "https://aka.ms/MinecraftEULA";

// --------------------------------------------------------------------- sync

function Files({ icon, title, list, tone }: { icon: ReactNode; title: string; list: string[]; tone?: string }) {
  const [all, setAll] = useState(false);
  if (!list.length) return null;
  const shown = all ? list : list.slice(0, 8);
  return (
    <div className={`synclist ${tone ?? ""}`}>
      <div className="row">
        {icon}
        {title}
        <span className="faint">{list.length}</span>
      </div>
      <ul className="mono small selectable">
        {shown.map((f) => (
          <li key={f} className="truncate" title={f}>
            {f}
          </li>
        ))}
      </ul>
      {list.length > shown.length && (
        <button type="button" className="link small" onClick={() => setAll(true)}>
          {list.length - shown.length} more
        </button>
      )}
    </div>
  );
}

function SyncResult({ r }: { r: SyncReport }) {
  const nothing = !r.push.length && !r.pull.length && !r.delete_there.length && !r.delete_here.length && !r.conflicts.length;
  return (
    <div className="panel-body stack tight">
      {nothing ? (
        <p className="row">
          <CircleCheck size={15} className="tone-ok" /> Both sides are the same ({plural(r.same, "file")}).
        </p>
      ) : (
        <p className="row">
          {r.dry_run ? <ArrowLeftRight size={15} className="muted" /> : <CircleCheck size={15} className="tone-ok" />}
          {r.dry_run ? "This is what would happen. Nothing has been changed yet." : `Done: ${r.message}.`}
        </p>
      )}
      <div className="synclists">
        <Files icon={<ArrowUp size={13} className="tone-ok" />} title="To the server" list={r.push} />
        <Files icon={<ArrowDown size={13} className="tone-ok" />} title="From the server" list={r.pull} />
        <Files icon={<Trash2 size={13} className="tone-warn" />} title="Deleted there" list={r.delete_there} />
        <Files icon={<Trash2 size={13} className="tone-warn" />} title="Deleted here" list={r.delete_here} />
        <Files icon={<CircleAlert size={13} className="tone-error" />} title="Changed on both sides" list={r.conflicts} />
        <Files icon={<TriangleAlert size={13} className="tone-warn" />} title="Changed, but not asked for" list={r.waiting} />
        <Files icon={<Server size={13} className="muted" />} title="Mods only the server has" list={r.extra_mods} />
      </div>
      {r.warnings?.map((w) => (
        <p key={w} className="row tone-warn selectable">
          <TriangleAlert size={14} />
          {w}
        </p>
      ))}
    </div>
  );
}

function SyncPanel({ pack, profile, places, eula, onDone }: { pack: Pack; profile: string; places: ServerPlace[]; eula: boolean; onDone(): void }) {
  const { run } = useStore.getState();
  const [target, setTarget] = useState("");
  const [direction, setDirection] = useState<SyncOptions["direction"]>("both");
  const [setup, setSetup] = useState(false);
  const [r, setR] = useState<SyncReport | null>(null);
  const [busy, setBusy] = useState<null | "look" | "pack" | "server" | "go">(null);
  const now = useNow(30_000);
  const where = target.trim() || places[0]?.target || "";
  // What was found out is about another place or direction.
  useEffect(() => setR(null), [where, direction, profile]);
  const sync = async (what: NonNullable<typeof busy>) => {
    setBusy(what);
    const prefer = what === "pack" || what === "server" ? what : undefined;
    const done = await run(backend.syncServer(pack.id, profile, { target: where, direction, prefer, dry_run: what === "look", setup, accept_eula: setup && eula }));
    setBusy(null);
    if (!done) return;
    setR(done);
    if (!done.dry_run) onDone();
  };
  return (
    <section className="panel" aria-label="Keep in sync">
      <div className="panel-head">
        <h2>Keep a server the same</h2>
        {places[0] && <span className="faint small" style={{ paddingRight: 6 }}>last time {fmt.ago(places[0].at_ms, now)}</span>}
      </div>
      <div className="panel-body stack tight">
        <div className="field">
          <label htmlFor="sync-target">Where the server is</label>
          <input
            id="sync-target"
            className="input mono"
            list="sync-places"
            spellCheck={false}
            autoComplete="off"
            placeholder={places[0]?.target ?? "user@host:/srv/minecraft"}
            value={target}
            onChange={(e) => setTarget(e.target.value)}
          />
          <datalist id="sync-places">
            {places.map((p) => (
              <option key={p.target} value={p.target} />
            ))}
          </datalist>
          <span className="faint small">A folder, or user@host:/folder over SSH. The key has to work without a password. Worlds, players and logs are never touched.</span>
        </div>
        <div>
          <Segmented<SyncOptions["direction"]>
            label="Direction"
            value={direction}
            onChange={setDirection}
            options={[
              { value: "both", label: "Both ways" },
              { value: "push", label: "Only to the server" },
              { value: "pull", label: "Only from it" },
            ]}
          />
        </div>
        <label className="check">
          <input type="checkbox" checked={setup} onChange={(e) => setSetup(e.target.checked)} />
          Put a whole new server there if the folder is empty
        </label>
        <div className="row">
          <span className="grow" />
          <Button disabled={busy !== null || !where} onClick={() => void sync("look")}>
            {busy === "look" ? <LoaderCircle size={13} className="spin" /> : <ArrowLeftRight size={13} />}
            Compare
          </Button>
          <Button variant="primary" disabled={busy !== null || !where || !r?.dry_run} title={r?.dry_run ? undefined : "Compare first"} onClick={() => void sync("go")}>
            {busy === "go" && <LoaderCircle size={13} className="spin" />}
            Sync
          </Button>
        </div>
      </div>
      {r && <SyncResult r={r} />}
      {r && r.conflicts.length > 0 && (
        <div className="setting-row">
          <div className="grow">
            <div className="label">{r.conflicts.length === 1 ? "One file was" : `${r.conflicts.length} files were`} changed here and there</div>
            <div className="desc">They stay as they are on both sides until you say which one is right.</div>
          </div>
          <Button size="sm" disabled={busy !== null} onClick={() => void sync("pack")}>
            {busy === "pack" && <LoaderCircle size={13} className="spin" />}
            Use the pack's
          </Button>
          <Button size="sm" disabled={busy !== null} onClick={() => void sync("server")}>
            {busy === "server" && <LoaderCircle size={13} className="spin" />}
            Use the server's
          </Button>
        </div>
      )}
    </section>
  );
}

// -------------------------------------------------------------------- mods

function Mods({ mods, busy, onChoose }: { mods: ServerMod[]; busy: string | null; onChoose(m: ServerMod, on: boolean | null): void }) {
  const [show, setShow] = useState<"on" | "off" | "unsure">("on");
  const unsure = mods.filter((m) => m.unsure);
  const list = show === "unsure" ? unsure : mods.filter((m) => m.on_server === (show === "on"));
  return (
    <>
      <div className="panel-body" style={{ paddingBottom: 8 }}>
        <Segmented<typeof show>
          label="Mods"
          value={show}
          onChange={setShow}
          options={[
            { value: "on", label: `On the server (${mods.filter((m) => m.on_server).length})` },
            { value: "off", label: `Only for players (${mods.filter((m) => !m.on_server).length})` },
            { value: "unsure", label: `Not sure (${unsure.length})` },
          ]}
        />
      </div>
      <ul className="server-mods">
        {list.map((m) => (
          <li key={m.file}>
            <div className="grow" style={{ minWidth: 0 }}>
              <div className="row">
                <span className="truncate" title={m.file}>
                  {m.name}
                </span>
                {m.unsure && <Badge tone="warn" title="If the server does not start, look at these first">not sure</Badge>}
              </div>
              <div className="faint small truncate">{m.set ? "you decided this" : m.why}</div>
            </div>
            {m.set && (
              <button type="button" className="link small" disabled={busy !== null} onClick={() => onChoose(m, null)}>
                Let mcpack decide
              </button>
            )}
            {busy === m.id ? <LoaderCircle size={13} className="spin" /> : <Switch checked={m.on_server} onChange={(on) => onChoose(m, on)} label={`${m.name} on the server`} />}
          </li>
        ))}
        {!list.length && <li className="faint">None.</li>}
      </ul>
    </>
  );
}

// --------------------------------------------------------------------- tab

export function ServerTab({ pack }: { pack: Pack }) {
  const profile = useProfile(pack);
  const work = useStore((s) => s.work[pack.id]);
  const { run, toast } = useStore.getState();
  const [memory, setMemory] = useState("");
  const [port, setPort] = useState("");
  const [world, setWorld] = useState("");
  const [eula, setEula] = useState(false);
  const [worlds, setWorlds] = useState<World[]>([]);
  const [places, setPlaces] = useState<ServerPlace[]>([]);
  const [r, setR] = useState<ServerReport | null>(null);
  const [test, setTest] = useState<ServerTest | null>(null);
  const [fix, setFix] = useState(true);
  const [busy, setBusy] = useState<string | null>(null);

  const load = () => void backend.servers(pack.id).then(setPlaces, () => {});
  useEffect(() => {
    setR(null);
    setTest(null);
    load();
    void backend.worlds(pack.id, profile).then(setWorlds, () => {});
  }, [pack.id, profile]);

  const make = async (what = "make") => {
    setBusy(what);
    const p = Number(port);
    const done = await run(
      backend.exportServer(pack.id, profile, { memory: memory.trim() || undefined, port: port.trim() && Number.isInteger(p) ? p : undefined, world: world || undefined, accept_eula: eula }),
    );
    setBusy(null);
    if (!done) return;
    setR(done);
    load();
  };
  const choose = async (m: ServerMod, on: boolean | null) => {
    setBusy(m.id);
    if (await run(backend.chooseServerMod(pack.id, m.id, on).then(() => true))) await make(m.id);
    setBusy(null);
  };
  const start = async () => {
    setBusy("test");
    setTest(null);
    const done = await run(backend.testServer(pack.id, profile, { accept_eula: eula, fix }));
    setBusy(null);
    if (done) setTest(done);
  };
  const up = "docker compose up -d";
  const made = r ?? places.find((p) => p.target.replace(/\\/g, "/") === `${pack.path.replace(/\\/g, "/")}/server`);

  return (
    <div className="page-body">
      <div className="cols">
        <div className="stack">
          <section className="panel" aria-label="Server folder">
            <div className="panel-head">
              <h2>Server folder</h2>
              {made && (
                <Button size="sm" variant="ghost" onClick={() => openFolder(pack, "server")}>
                  <FolderOpen size={13} />
                  Open
                </Button>
              )}
            </div>
            <div className="panel-body stack tight">
              <p className="muted">
                Everything a server of this pack needs, in one folder: the mods without those only players need, the configs, start scripts, and a docker-compose.yml with the right Java and memory.
              </p>
              <div className="server-form">
                <div className="field">
                  <label htmlFor="srv-mem">Memory</label>
                  <input id="srv-mem" className="input" placeholder="4G" value={memory} onChange={(e) => setMemory(e.target.value)} />
                </div>
                <div className="field">
                  <label htmlFor="srv-port">Port</label>
                  <input id="srv-port" className="input" inputMode="numeric" placeholder="25565" value={port} onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))} />
                </div>
                <div className="field">
                  <label htmlFor="srv-world">World</label>
                  <select id="srv-world" className="select" value={world} onChange={(e) => setWorld(e.target.value)}>
                    <option value="">A new one</option>
                    {worlds.map((w) => (
                      <option key={w.id} value={w.id}>
                        {w.name}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
              <label className="check">
                <input type="checkbox" checked={eula} onChange={(e) => setEula(e.target.checked)} />
                <span>
                  I have read and accept the{" "}
                  <button type="button" className="link" onClick={() => openUrl(EULA)}>
                    Minecraft EULA
                    <ExternalLink size={11} />
                  </button>
                  <span className="desc">Without it no Minecraft server starts.</span>
                </span>
              </label>
              <div className="row">
                <Button variant="primary" disabled={busy !== null} onClick={() => void make()}>
                  {busy === "make" ? <LoaderCircle size={13} className="spin" /> : <Server size={13} />}
                  {made ? "Bring it up to date" : "Make the folder"}
                </Button>
                {r && <span className="mono faint truncate selectable" title={r.path}>{r.path}</span>}
              </div>
              {r && (
                <>
                  <div className="snippet">
                    <code>{up}</code>
                    <IconButton size="sm" label="Copy" onClick={async () => toast((await copy(up)) ? "ok" : "error", "Copied")}>
                      <Copy size={13} />
                    </IconButton>
                  </div>
                  <p className="faint small">
                    Run it in that folder. Without Docker, start.sh or start.bat does the same with Java {r.java}.{!r.eula && " It starts once you accept the EULA, here or in the files."}
                  </p>
                </>
              )}
            </div>
            {r && <Mods mods={r.mods} busy={busy} onChoose={(m, on) => void choose(m, on)} />}
          </section>
        </div>

        <div className="stack">
          <section className="panel" aria-label="Test">
            <div className="panel-head">
              <h2>Does it start?</h2>
              {busy === "test" ? (
                <Button size="sm" variant="danger" onClick={() => void run(backend.stopServerTest(pack.id))}>
                  <Square size={11} fill="currentColor" />
                  Stop
                </Button>
              ) : (
                <Button size="sm" disabled={busy !== null || !eula} title={eula ? undefined : "Accept the EULA first"} onClick={() => void start()}>
                  <Play size={12} fill="currentColor" />
                  Try it
                </Button>
              )}
            </div>
            {busy === "test" ? (
              <div className="panel-body" role="status">
                <p className="muted truncate">{work?.tool === "server_test" && work.detail ? `${work.detail.charAt(0).toUpperCase()}${work.detail.slice(1)}…` : "Starting the server…"}</p>
                <Bar />
              </div>
            ) : test ? (
              <div className="panel-body stack tight">
                <p className="row">
                  {test.ok ? <CircleCheck size={15} className="tone-ok" /> : <CircleAlert size={15} className="tone-error" />}
                  <span className="selectable">{test.message.charAt(0).toUpperCase() + test.message.slice(1)}.</span>
                </p>
                {(test.rounds.length > 1 || !test.ok) && (
                  <ul className="bullets selectable">
                    {test.rounds.map((x, i) => (
                      <li key={i}>
                        {x.detail}
                        {!!x.left_out?.length && <span className="faint">, so {x.left_out.join(", ")} stays out</span>}
                      </li>
                    ))}
                  </ul>
                )}
                {!test.ok && (
                  <details>
                    <summary>The end of its log</summary>
                    <pre className="code">{test.log_tail.join("\n")}</pre>
                  </details>
                )}
              </div>
            ) : (
              <p className="panel-body faint">Starts the server once in a throw-away folder on this computer, and looks whether players could join.</p>
            )}
            <div className="setting-row">
              <div className="grow">
                <div className="label">Leave out what breaks it</div>
                <div className="desc">When a mod turns out to be only for players, take it off the server and try again.</div>
              </div>
              <Switch checked={fix} onChange={setFix} label="Leave out what breaks it" />
            </div>
          </section>
          <SyncPanel pack={pack} profile={profile} places={places} eula={eula} onDone={load} />
        </div>
      </div>
    </div>
  );
}
