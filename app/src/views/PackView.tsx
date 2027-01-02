import { Activity, Bot, Boxes, Check, CircleAlert, Copy, FolderOpen, Gauge, Globe, History, LoaderCircle, Play, RefreshCw, RotateCw, Server, Square, SquareTerminal, Trash2, Upload, Waypoints } from "lucide-react";
import { type CSSProperties, type ReactNode, useEffect, useMemo, useState } from "react";
import { backend, type InstanceState, LOADER_LABEL, type Pack, PHASES } from "../api";
import { Badge, Bar, Button, copy, Dot, Empty, fmt, gb, IconButton, joinPath, Notice, useNow } from "../components/ui";
import { launch, openFolder, type PackTab, pendingRestart, plural, restartGame, setProfile, stateLabel, stop, useProfile, useStore } from "../store";
import { DiagnosticsTab } from "./DiagnosticsTab";
import { GraphTab } from "./GraphTab";
import { HistoryTab } from "./HistoryTab";
import { HotReloadPanel } from "./HotReload";
import { AgentTab, ConsoleTab, ContentTab } from "./PackTabs";
import { OriginBadge, StatusIcon } from "./Pages";
import { ServerTab } from "./ServerTab";
import { WorldsTab } from "./WorldsTab";

/** A pack whose files cannot be read: say why, and leave everything as it is. */
function BrokenPack({ pack }: { pack: Pack }) {
  const { open, run } = useStore.getState();
  return (
    <>
      <header className="page-head plain">
        <div className="page-title">
          <div className="grow">
            <h1 className="truncate">{pack.name}</h1>
            <div className="sub mono selectable">{pack.path}</div>
          </div>
        </div>
      </header>
      <Empty
        icon={<CircleAlert size={28} strokeWidth={1.5} />}
        title="This pack cannot be read"
        action={
          <>
            <pre className="code selectable">{pack.error}</pre>
            <div className="row">
            <Button
              variant="primary"
              onClick={async () => {
                const packs = await run(backend.listPacks());
                if (packs) useStore.setState({ packs });
                if (packs?.some((p) => p.id === pack.id && !p.error)) void useStore.getState().loadContent(pack.id);
              }}
            >
              Try again
            </Button>
            <Button onClick={() => openFolder(pack, "pack")}>Open its folder</Button>
            <Button onClick={() => open("delete-pack")}>Remove from the list</Button>
            </div>
          </>
        }
      >
        Its files are untouched. Correct pack.toml in a text editor and try again.
      </Empty>
    </>
  );
}

export const PackView = ({ pack }: { pack: Pack }) => (pack.error ? <BrokenPack pack={pack} /> : <PackPage pack={pack} />);

function PackPage({ pack }: { pack: Pack }) {
  const tab = useStore((s) => s.tab);
  const setTab = useStore((s) => s.setTab);
  const count = useStore((s) => s.content[pack.id]?.length);
  const instance = useStore((s) => s.instances[pack.id]);
  const profile = useProfile(pack);
  const source = useMemo(() => ({ pack: pack.id, profile }), [pack.id, profile]);

  const tabs: { id: PackTab; label: string; icon: ReactNode; n?: number }[] = [
    { id: "overview", label: "Overview", icon: <Gauge size={14} /> },
    { id: "content", label: "Content", icon: <Boxes size={14} />, n: count },
    { id: "worlds", label: "Worlds", icon: <Globe size={14} /> },
    { id: "history", label: "History", icon: <History size={14} /> },
    { id: "console", label: "Console", icon: <SquareTerminal size={14} /> },
    { id: "agent", label: "Agent", icon: <Bot size={14} /> },
    { id: "graph", label: "Mod graph", icon: <Waypoints size={14} /> },
    { id: "diagnostics", label: "Diagnostics", icon: <Activity size={14} /> },
    { id: "server", label: "Server", icon: <Server size={14} /> },
  ];

  return (
    <>
      <header className="page-head">
        <div className="page-title">
          <div className="grow">
            <h1 className="truncate">{pack.name}</h1>
            <div className="sub">
              <span>Minecraft {pack.minecraft}</span>
              <span className="sep">·</span>
              <span>
                {LOADER_LABEL[pack.loader]} {pack.loaderVersion}
              </span>
              <span className="sep">·</span>
              <span className="mono selectable truncate">{pack.path}</span>
            </div>
          </div>
          <LaunchControl pack={pack} instance={instance} />
        </div>
        <div className="tabs" role="tablist" aria-label="Pack sections">
          {tabs.map((t) => (
            <button key={t.id} type="button" role="tab" className="tab" aria-selected={tab === t.id} onClick={() => setTab(t.id)}>
              {t.icon}
              {t.label}
              {t.n != null && <span className="n">{t.n}</span>}
            </button>
          ))}
        </div>
      </header>
      {tab === "overview" && <Overview pack={pack} instance={instance} />}
      {tab === "content" && <ContentTab pack={pack} />}
      {tab === "worlds" && <WorldsTab pack={pack} />}
      {tab === "history" && <HistoryTab pack={pack} />}
      {tab === "console" && <ConsoleTab pack={pack} />}
      {tab === "agent" && <AgentTab pack={pack} />}
      {tab === "graph" && <GraphTab source={source} name={pack.name} />}
      {tab === "diagnostics" && <DiagnosticsTab pack={pack} />}
      {tab === "server" && <ServerTab pack={pack} />}
    </>
  );
}

/** For how long something has been the case, in ms. */
function useSince(active: boolean, now: number) {
  const [since, setSince] = useState<number | null>(null);
  useEffect(() => setSince(active ? Date.now() : null), [active]);
  return since == null ? 0 : Math.max(0, now - since);
}

/** The launch button doubles as the state display: Launch → Launching (phase) → Running → Stopping. */
function LaunchControl({ pack, instance }: { pack: Pack; instance?: InstanceState }) {
  const status = instance?.status ?? "stopped";
  const now = useNow(1000, status !== "stopped" && status !== "crashed");
  const closingFor = useSince(status === "stopping", now);
  const profile = useProfile(pack);
  const events = useStore((s) => s.watchEvents[pack.id]);
  const pending = pendingRestart(events, instance);
  const { open, setTab } = useStore.getState();
  const up = fmt.uptime(now - (instance?.startedAt ?? now));
  const tools = (
    <>
      <IconButton label="Open instance folder" onClick={() => openFolder(pack)}>
        <FolderOpen size={15} />
      </IconButton>
      <IconButton label="Delete pack…" onClick={() => open("delete-pack")}>
        <Trash2 size={15} />
      </IconButton>
      <IconButton label="Export modpack…" onClick={() => open("export-pack")}>
        <Upload size={15} />
      </IconButton>
    </>
  );

  if (instance && status === "preparing") {
    const phase = PHASES.find((p) => p.id === instance.phase);
    const loading = instance.pid != null;
    return (
      <div className="launch">
        {tools}
        <div className="progress-chip" style={{ "--p": instance.progress ?? 0 } as CSSProperties} role="status" title={instance.detail}>
          <LoaderCircle size={14} className="spin" />
          <span>{loading ? "Loading the game" : `Launching${phase ? ` · ${phase.label}` : ""}`}</span>
          <span className="grow" />
          <span className="muted">{loading ? up : instance.progress != null ? `${Math.round(instance.progress * 100)}%` : ""}</span>
        </div>
        <Button size="lg" onClick={() => void stop(pack)}>
          {loading ? "Stop" : "Cancel"}
        </Button>
      </div>
    );
  }

  if (instance && (status === "running" || status === "stopping")) {
    const stopping = status === "stopping";
    return (
      <div className="launch">
        {tools}
        {pending && !stopping && (
          <Button size="lg" className="restart-needed" title={(pending.restart_reasons ?? []).join("\n")} onClick={() => void restartGame(pack)}>
            <RotateCw size={13} />
            Restart to apply
          </Button>
        )}
        <Button size="lg" variant="primary" className="state" disabled role="status" title={`Profile ${instance.profile}${instance.pid ? ` · pid ${instance.pid}` : ""}`}>
          {stopping ? <LoaderCircle size={13} className="spin" /> : <Dot tone={instance.problem ? "warn" : "ok"} />}
          {stopping ? `Saving and closing${closingFor >= 3000 ? ` · ${fmt.uptime(closingFor)}` : "…"}` : `${instance.problem ? "Error screen" : "Running"} · ${up}`}
        </Button>
        {/* Not at once: a second click on Stop must not end a game that is saving. */}
        {stopping ? (
          closingFor >= 5000 && (
            <Button size="lg" variant="danger" title="End the game at once. What happened since its last save is lost." onClick={() => void stop(pack, true)}>
              Force stop
            </Button>
          )
        ) : (
          <Button size="lg" variant="danger" onClick={() => void stop(pack)}>
            <Square size={12} fill="currentColor" />
            Stop
          </Button>
        )}
      </div>
    );
  }

  return (
    <div className="launch">
      {tools}
      {status === "crashed" && (
        <button type="button" className="crash-note" onClick={() => setTab("diagnostics")} title={`It ended ${instance?.exit ?? "unexpectedly"}. Click to see what went wrong.`}>
          <Dot tone="error" />
          Crashed
        </button>
      )}
      {pack.profiles.length > 1 && (
        <select className="select" style={{ height: 32 }} aria-label="Profile" value={profile} onChange={(e) => setProfile(pack, e.target.value)}>
          {pack.profiles.map((p) => (
            <option key={p}>{p}</option>
          ))}
        </select>
      )}
      <Button size="lg" variant="primary" onClick={() => void launch(pack)} title="Launch (Ctrl+Enter)">
        <Play size={13} fill="currentColor" />
        Launch
      </Button>
    </div>
  );
}

/** What needs attention about the last launch. */
function LaunchNotices({ pack, instance }: { pack: Pack; instance?: InstanceState }) {
  const failed = useStore((s) => s.failed[pack.id]);
  const notes = useStore((s) => s.notes[pack.id]);
  const { setTab } = useStore.getState();
  const look = (
    <Button size="sm" onClick={() => setTab("diagnostics")}>
      See why
    </Button>
  );
  const active = instance && instance.status !== "stopped" && instance.status !== "crashed";
  return (
    <>
      {instance?.problem && (
        <Notice title="The game shows an error" action={look}>
          {instance.problem}
        </Notice>
      )}
      {instance?.status === "crashed" && (
        <Notice tone="error" title="The game crashed" action={look}>
          It ended {instance.exit ?? "unexpectedly"}.
        </Notice>
      )}
      {failed && !active && (
        <Notice tone="error" title="The launch did not work">
          {failed}
        </Notice>
      )}
      {notes && active && (
        <details className="launch-notes">
          <summary>{plural(notes.length, "note")} about this launch</summary>
          <ul className="bullets selectable">
            {notes.map((n) => (
              <li key={n}>{n}</li>
            ))}
          </ul>
        </details>
      )}
    </>
  );
}

/** Memory for the game: chosen by the launcher, or by the player. */
function MemoryChoice({ pack, active }: { pack: Pack; active: boolean }) {
  const memory = useStore((s) => s.memory[pack.id]);
  const { run } = useStore.getState();
  if (!memory) return <>…</>;
  const most = (memory.computer ?? 16_384) * 0.8;
  const choices = [2, 3, 4, 5, 6, 8, 10, 12, 16, 24, 32].map((g) => g * 1024).filter((mb) => mb <= most || mb === 2048);
  if (memory.set != null && !choices.includes(memory.set)) choices.push(memory.set);
  return (
    <>
      <select
        className="select"
        aria-label="Memory for the game"
        value={memory.set ?? ""}
        onChange={(e) => void run(backend.setMemory(pack.id, e.target.value ? Number(e.target.value) : null))}
      >
        <option value="">Automatic ({gb(memory.automatic)})</option>
        {choices
          .sort((a, b) => a - b)
          .map((mb) => (
            <option key={mb} value={mb}>
              {gb(mb)}
            </option>
          ))}
      </select>
      <span className="faint truncate">{active ? "from the next launch on" : memory.computer ? `of ${gb(memory.computer)}` : ""}</span>
    </>
  );
}

function CopyButton({ text, label }: { text: string; label: string }) {
  const [done, setDone] = useState(false);
  return (
    <IconButton
      size="sm"
      label={label}
      onClick={async () => {
        if (await copy(text)) {
          setDone(true);
          setTimeout(() => setDone(false), 1200);
        }
      }}
    >
      {done ? <Check size={13} /> : <Copy size={13} />}
    </IconButton>
  );
}

function Overview({ pack, instance }: { pack: Pack; instance?: InstanceState }) {
  const content = useStore((s) => s.content[pack.id]);
  const activity = useStore((s) => s.activity);
  const recent = useMemo(() => activity.filter((a) => a.packId === pack.id).slice(0, 6), [activity, pack.id]);
  const { run, setView, setTab } = useStore.getState();
  const [resolving, setResolving] = useState(false);
  const now = useNow(15_000);
  const status = instance?.status ?? "stopped";
  const phaseIndex = status === "running" || status === "stopping" ? PHASES.length : PHASES.findIndex((p) => p.id === instance?.phase);
  const kinds = (["mod", "resourcepack", "shaderpack", "datapack"] as const)
    .map((k) => [content?.filter((c) => c.kind === k).length ?? 0, { mod: "mod", resourcepack: "resource pack", shaderpack: "shader", datapack: "data pack" }[k]] as const)
    .filter(([n]) => n > 0)
    .map(([n, label]) => `${n} ${label}${n === 1 ? "" : "s"}`);
  const updates = useStore((s) => Object.keys(s.updates[pack.id] ?? {}).length);
  const instanceDir = joinPath(pack.path, "run", useProfile(pack));
  const active = status === "running" || status === "preparing" || status === "stopping";

  return (
    <div className="page-body">
      <div className="cols">
        <div className="stack">
          <section className="panel" aria-label="Session">
            <div className="panel-body">
              <div className="state-line">
                <Dot
                  tone={status === "running" ? "ok" : status === "preparing" || status === "stopping" ? "warn" : status === "crashed" ? "error" : undefined}
                  pulse={status === "preparing" || status === "stopping"}
                />
                {stateLabel(instance)}
                {status === "preparing" && phaseIndex >= 0 && <span className="muted"> · {PHASES[phaseIndex].label}</span>}
              </div>
              <div className="state-detail">
                {status === "preparing" && (instance?.pid != null ? "The game is loading. With many mods this takes some minutes." : (instance?.detail ?? "Preparing to launch"))}
                {status === "running" && (instance?.agentPort ? "Game is up and the agent is accepting commands." : "Game is up.")}
                {status === "stopping" && (instance?.detail ?? "The game saves and closes. In a big world this can take a minute.")}
                {status === "stopped" && (instance?.exit ? `The last game ended ${instance.exit}.` : "Launch to download what's missing and start the game.")}
                {status === "crashed" && "Diagnostics tells what went wrong."}
              </div>
              <div className="steps" aria-hidden={status === "stopped"}>
                {PHASES.map((p, i) => {
                  const done = i < phaseIndex;
                  const cur = i === phaseIndex;
                  return (
                    <div key={p.id} className={`step ${done ? "done" : cur ? "now" : ""}`}>
                      <Bar value={cur ? instance?.progress : done ? 1 : 0} />
                      <span>{p.label}</span>
                    </div>
                  );
                })}
              </div>
              <LaunchNotices pack={pack} instance={instance} />
            </div>
            {(status === "running" || status === "stopping") && instance && (
              <div className="panel-body" style={{ borderTop: "1px solid var(--border)" }}>
                <dl className="kv">
                  <dt>Profile</dt>
                  <dd>{instance.profile}</dd>
                  {instance.pid != null && (
                    <>
                      <dt>Process</dt>
                      <dd className="mono">pid {instance.pid}</dd>
                    </>
                  )}
                  {instance.agentPort != null && (
                    <>
                      <dt>Agent</dt>
                      <dd>
                        <span className="mono selectable">127.0.0.1:{instance.agentPort}</span>
                        <Button size="sm" variant="ghost" onClick={() => setTab("agent")}>
                          Open
                        </Button>
                      </dd>
                    </>
                  )}
                </dl>
              </div>
            )}
          </section>

          <section className="panel">
            <div className="panel-head">
              <h2>Pack</h2>
            </div>
            <div className="panel-body">
              <dl className="kv">
                <dt>Minecraft</dt>
                <dd>{pack.minecraft}</dd>
                <dt>Loader</dt>
                <dd>
                  {LOADER_LABEL[pack.loader]} {pack.loaderVersion}
                </dd>
                <dt>Content</dt>
                <dd>
                  <span className="truncate">{content ? kinds.join(", ") || "Empty" : "…"}</span>
                  {updates > 0 && (
                    <button type="button" className="update-pill" style={{ fontFamily: "var(--font)" }} onClick={() => setTab("content")}>
                      {updates} update{updates > 1 ? "s" : ""}
                    </button>
                  )}
                </dd>
                <dt>Memory</dt>
                <dd>
                  <MemoryChoice pack={pack} active={active} />
                </dd>
                <dt>Profiles</dt>
                <dd>{pack.profiles.join(", ")}</dd>
                <dt>Location</dt>
                <dd>
                  <span className="mono selectable truncate">{pack.path}</span>
                  <CopyButton text={pack.path} label="Copy path" />
                </dd>
                <dt>Instance</dt>
                <dd>
                  <span className="mono selectable truncate">{instanceDir}</span>
                  <CopyButton text={instanceDir} label="Copy instance path" />
                </dd>
              </dl>
            </div>
          </section>
        </div>

        <div className="stack">
          <section className="panel">
            <div className="setting-row">
              <div className="grow">
                <div className="label row">
                  Lockfile
                  {pack.lock === "synced" ? <Badge tone="ok">In sync</Badge> : <Badge tone="warn">Out of date</Badge>}
                </div>
                <div className="desc">
                  {pack.lock === "synced" ? "pack.lock matches pack.toml." : "pack.toml changed since the last resolve. A launch resolves it, too."}
                </div>
              </div>
              {pack.lock === "stale" && (
                <Button
                  disabled={resolving}
                  onClick={async () => {
                    setResolving(true);
                    await run(backend.resolve(pack.id), "Lockfile resolved");
                    setResolving(false);
                  }}
                >
                  <RefreshCw size={13} className={resolving ? "spin" : ""} />
                  Resolve
                </Button>
              )}
            </div>
          </section>

          <HotReloadPanel pack={pack} instance={instance} />

          <section className="panel">
            <div className="panel-head">
              <h2>Recent activity</h2>
              <Button size="sm" variant="ghost" onClick={() => setView("activity")}>
                View all
              </Button>
            </div>
            {recent.length === 0 ? (
              <div className="panel-body faint">Nothing has touched this pack yet.</div>
            ) : (
              <ul className="mini-list">
                {recent.map((a) => (
                  <li key={a.id}>
                    <StatusIcon event={a} />
                    <span className="truncate" title={a.summary}>
                      {a.summary}
                    </span>
                    <OriginBadge event={a} compact />
                    <time>{a.status === "running" ? "running" : fmt.ago(a.t, now)}</time>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}
