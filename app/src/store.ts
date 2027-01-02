import { create } from "zustand";
import {
  type ActivityEvent,
  type AgentStatus,
  backend,
  type BackendEvent,
  type Benchmark,
  type Bisect,
  type BisectStart,
  type BackendInfo,
  BackendError,
  type CheckReport,
  type ContentEntry,
  type DoctorReport,
  type GlobalConfig,
  type GraphSource,
  type ImportResult,
  type InstanceState,
  type LaunchOptions,
  type LogLine,
  type LogPart,
  type ManualFile,
  type ModGraph,
  type Pack,
  type PackDetails,
  type PackFolder,
  parseLog,
  type RepairReport,
  type TryOutcome,
  type WatchEvent,
  type Work,
  type WorldAtRisk,
} from "./api";

export type View = "pack" | "inspect" | "activity" | "settings";
export type PackTab = "overview" | "content" | "worlds" | "history" | "console" | "agent" | "graph" | "diagnostics" | "server";
export type Theme = "system" | "dark" | "light";
export type Dialog = null | "palette" | "add-content" | "new-pack" | "export-pack" | "versions" | "delete-pack" | "missing-files" | "imported" | "worlds-at-risk" | "remove-content";

export interface Toast {
  id: number;
  kind: "ok" | "error" | "info";
  text: string;
  code?: string;
}

export interface ReplEntry {
  id: number;
  command: string;
  output: string[];
  error: boolean;
  pending: boolean;
}

export interface Shot {
  image?: string;
  path: string;
  t: number;
}

/** The console of a pack: the log of its last game. */
export interface GameLog {
  session: string;
  lines: LogLine[];
}

/** What looking a pack over brought up, by the last of these that was asked for. */
export interface Health {
  busy?: "check" | "doctor" | "repair";
  check?: CheckReport;
  doctor?: DoctorReport;
  repair?: RepairReport;
}

const MAX_LOG = 3000;
const MAX_WATCH = 40;
const MAX_ACTIVITY = 500;

export const plural = (n: number, word: string) =>
  `${n} ${n === 1 ? word : /[^aeiou]y$/.test(word) ? `${word.slice(0, -1)}ies` : `${word}${/(s|x|z|ch|sh)$/.test(word) ? "es" : "s"}`}`;

/** One-line summary of a watcher event (the change feed and toasts use it). */
export function describeWatch(e: WatchEvent): string {
  switch (e.action) {
    case "applying":
      return "Applying changes…";
    case "no_change":
      return "No effective change";
    case "synced":
      return e.session ? "Files updated" : "Files updated for the next launch";
    case "live_reload": {
      const what = (e.live_actions ?? []).map((a) => (a === "reload_resources" ? "resource packs" : "data packs"));
      return `Reloaded ${what.join(" and ")} in the game`;
    }
    case "hotswapped": {
      const h = e.hotswap;
      return h ? `Hot-swapped ${plural(h.classes.length, "class")} from ${h.mods.join(", ")}` : "Hot-swapped mod code";
    }
    case "restart_needed":
      return "Restart needed to apply";
    case "restarted":
      return "Restarted the game to apply";
    case "error":
      return e.error ?? "Hot reload failed";
  }
}

function watchToast(e: WatchEvent): { kind: Toast["kind"]; text: string } | null {
  switch (e.action) {
    case "hotswapped":
    case "live_reload":
      return { kind: "ok", text: describeWatch(e) };
    case "restart_needed":
      return { kind: "info", text: `Restart needed: ${e.restart_reasons?.[0] ?? "changes need a restart"}` };
    case "restarted":
      return { kind: "info", text: `Restarted the game: ${e.restart_reasons?.[0] ?? "changes needed a restart"}` };
    case "error":
      return { kind: "error", text: `Hot reload: ${e.error ?? "failed"}` };
    default:
      return null;
  }
}

const saved = <T,>(key: string, fallback: T): T => {
  try {
    const v = localStorage.getItem(`mcpack.${key}`);
    return v == null ? fallback : (JSON.parse(v) as T);
  } catch {
    return fallback;
  }
};
const save = (key: string, value: unknown) => {
  try {
    localStorage.setItem(`mcpack.${key}`, JSON.stringify(value));
  } catch {
    /* storage unavailable — preferences just won't persist */
  }
};

interface State {
  ready: boolean;
  /** Why the launcher could not start. */
  startError: string | null;
  info: BackendInfo | null;
  packs: Pack[];
  packId: string | null;
  /** The profile chosen for each pack. */
  profiles: Record<string, string | undefined>;
  view: View;
  tab: PackTab;
  theme: Theme;
  dialog: Dialog;
  content: Record<string, ContentEntry[] | undefined>;
  memory: Record<string, PackDetails["memory"] | undefined>;
  /** Newer versions by entry key, once somebody looked for them. */
  updates: Record<string, Record<string, string> | undefined>;
  instances: Record<string, InstanceState | undefined>;
  /** What the last launch had to note, and why it failed. */
  notes: Record<string, string[] | undefined>;
  failed: Record<string, string | undefined>;
  health: Record<string, Health | undefined>;
  /** Calls that take a while. */
  work: Record<string, Work | undefined>;
  logs: Record<string, GameLog | undefined>;
  agent: Record<string, AgentStatus | null | undefined>;
  /** Hot-reload watcher events per pack, newest first. */
  watchEvents: Record<string, WatchEvent[] | undefined>;
  repl: Record<string, ReplEntry[] | undefined>;
  shots: Record<string, Shot | undefined>;
  activity: ActivityEvent[];
  config: GlobalConfig | null;
  toasts: Toast[];
  /** Mod graphs by `sourceKey`. */
  graphs: Record<string, { graph?: ModGraph; loading: boolean; error?: string } | undefined>;
  /** Instance folder or archive of another launcher being looked into (view "inspect"). */
  inspecting: string | null;
  /** Mod to select when the graph opens. */
  graphFocus: string | null;
  loadGraph(source: GraphSource, refresh?: boolean): Promise<void>;
  inspect(path: string): void;
  showInGraph(mod: string): void;
  /** The modpack that is being imported, and how it went the last time. */
  importing: { name: string; work?: Work } | null;
  imported: ImportResult | null;
  /** Files that only a person can download, which keep a pack from starting (dialog "missing-files"). */
  missing: { packId: string; files: ManualFile[] } | null;
  /** Worlds that the game would change for good, which the player is asked about first (dialog "worlds-at-risk"). */
  atRisk: { packId: string; worlds: WorldAtRisk[]; opts: LaunchOptions } | null;
  /** Entry that is about to be removed (dialog "remove-content"). */
  removing: ContentEntry | null;
  /** The search for what breaks a pack; `null`: there is none. */
  bisects: Record<string, Bisect | null | undefined>;
  benchmarks: Record<string, Benchmark[] | undefined>;
  /** Snapshot to select when the history opens. */
  snapshotFocus: string | null;
  showSnapshot(id: string): void;
  /** Installed entry whose version is being chosen (dialog "versions"). */
  versionTarget: ContentEntry | null;
  pickVersion(entry: ContentEntry): void;

  start(): Promise<void>;
  selectPack(id: string): void;
  setView(v: View): void;
  setTab(t: PackTab): void;
  setTheme(t: Theme): void;
  open(d: Dialog): void;
  toast(kind: Toast["kind"], text: string, code?: string): void;
  dismiss(id: number): void;
  clearLogs(packId: string): void;
  /** Fetch the log of the last game, for a console that was not open while it ran. */
  loadLog(packId: string): Promise<void>;
  loadContent(packId: string): Promise<void>;
  loadConfig(): Promise<void>;
  saveConfig(patch: Partial<GlobalConfig>): Promise<void>;
  /** Show a failure as a toast with its stable error code. */
  report(err: unknown): void;
  /** Run a backend action; failures are reported. */
  run<T>(action: Promise<T>, ok?: string): Promise<T | undefined>;
  runCommand(packId: string, command: string): Promise<void>;
  screenshot(packId: string): Promise<void>;
}

export const sourceKey = (s: GraphSource) => ("path" in s ? s.path : `${s.pack}|${s.profile}`);

const message = (err: unknown) => (err instanceof Error ? err.message : String(err));

/** Add lines to a console. Each game begins a new one. */
function appendLog(log: GameLog | undefined, part: LogPart): GameLog {
  const old = log?.session === part.session ? log.lines : [];
  const last = old.at(-1);
  const lines = [...old, ...parseLog(last ? part.lines.filter((l) => l.seq > last.id) : part.lines, part.t, last)];
  return { session: part.session, lines: lines.length > MAX_LOG ? lines.slice(-MAX_LOG) : lines };
}

/** The newer versions that are still newer after the content has changed. */
function stillNewer(updates: Record<string, string> | undefined, content: ContentEntry[]) {
  if (!updates) return undefined;
  const has = new Map(content.map((c) => [c.key, c.version]));
  return Object.fromEntries(Object.entries(updates).filter(([key, to]) => has.has(key) && has.get(key) !== to));
}

let toastId = 0;
let replId = 0;
let subscription: Promise<void> | null = null;

export const useStore = create<State>((set, get) => ({
  ready: false,
  startError: null,
  info: null,
  packs: [],
  packId: saved<string | null>("pack", null),
  profiles: saved<Record<string, string>>("profiles", {}),
  view: "pack",
  tab: saved<PackTab>("tab", "overview"),
  theme: saved<Theme>("theme", "system"),
  dialog: null,
  content: {},
  memory: {},
  updates: {},
  instances: {},
  notes: {},
  failed: {},
  health: {},
  work: {},
  logs: {},
  agent: {},
  watchEvents: {},
  repl: {},
  shots: {},
  activity: [],
  config: null,
  toasts: [],
  importing: null,
  imported: null,
  missing: null,
  atRisk: null,
  removing: null,
  bisects: {},
  benchmarks: {},
  snapshotFocus: null,
  showSnapshot(id) {
    set({ snapshotFocus: id });
    get().setTab("history");
  },
  graphs: {},
  inspecting: null,
  graphFocus: null,
  versionTarget: null,
  pickVersion: (entry) => set({ versionTarget: entry, dialog: "versions" }),

  async start() {
    set({ startError: null });
    try {
      // Events first: what happens while the rest is loading must not be missed.
      await (subscription ??= backend.subscribe((e) => onEvent(e)));
      const [info, packs] = await Promise.all([backend.info(), backend.listPacks()]);
      const current = get().packId;
      const packId = packs.some((p) => p.id === current) ? current : (packs[0]?.id ?? null);
      set({ ready: true, info, packs, packId });
      if (packId) void get().loadContent(packId);
    } catch (err) {
      if (!get().info) subscription = null;
      set({ ready: true, startError: message(err) });
      return;
    }
    // Games that were already running before this window opened (started earlier, by the CLI or by
    // an agent). Events that arrived in the meantime are newer, so they win.
    void backend
      .instances()
      .then((snapshot) => set((s) => ({ instances: { ...snapshot, ...s.instances } })))
      .catch(get().report);
    void backend
      .activity()
      .then((old) => set((s) => ({ activity: [...s.activity, ...old.filter((o) => !s.activity.some((a) => a.id === o.id))].slice(0, MAX_ACTIVITY) })))
      .catch(get().report);
    void get().loadConfig();
  },

  selectPack(id) {
    save("pack", id);
    set({ packId: id, view: "pack" });
    if (!get().content[id]) void get().loadContent(id);
  },
  setView: (view) => set({ view }),
  setTab(tab) {
    save("tab", tab);
    set({ tab, view: "pack" });
  },
  setTheme(theme) {
    save("theme", theme);
    set({ theme });
  },
  open: (dialog) => set({ dialog }),

  async loadGraph(source, refresh) {
    const key = sourceKey(source);
    const now = get().graphs[key];
    if (now?.loading || (now?.graph && !refresh)) return;
    const put = (g: { graph?: ModGraph; loading: boolean; error?: string }) => set((s) => ({ graphs: { ...s.graphs, [key]: g } }));
    put({ graph: now?.graph, loading: true });
    try {
      put({ graph: await backend.graph(source, refresh), loading: false });
    } catch (err) {
      put({ graph: now?.graph, loading: false, error: message(err) });
    }
  },
  inspect(path) {
    set({ inspecting: path, view: "inspect" });
    void get().loadGraph({ path });
  },
  showInGraph(mod) {
    set({ graphFocus: mod });
    get().setTab("graph");
  },

  toast(kind, text, code) {
    const id = ++toastId;
    set((s) => ({ toasts: [...s.toasts.slice(-3), { id, kind, text, code }] }));
    setTimeout(() => get().dismiss(id), kind === "error" ? 8000 : 3500);
  },
  dismiss: (id) => set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })),

  clearLogs: (packId) => set((s) => ({ logs: { ...s.logs, [packId]: s.logs[packId] && { ...s.logs[packId], lines: [] } } })),

  async loadLog(packId) {
    const part = await backend.lastLog(packId).catch(() => null);
    if (!part) return;
    set((s) => {
      const now = s.logs[packId];
      const log = appendLog(undefined, part);
      const end = log.lines.at(-1)?.id ?? -1;
      // Lines that came by themselves while these were fetched.
      if (now?.session === part.session) log.lines.push(...now.lines.filter((l) => l.id > end));
      return { logs: { ...s.logs, [packId]: log } };
    });
  },

  async loadContent(packId) {
    if (get().packs.find((p) => p.id === packId)?.error) return;
    const details = await get().run(backend.details(packId));
    if (details) setDetails(packId, details);
  },

  async loadConfig() {
    const config = await get().run(backend.getConfig());
    if (config) set({ config });
  },

  async saveConfig(patch) {
    const prev = get().config;
    if (!prev) return;
    set({ config: { ...prev, ...patch } });
    try {
      await backend.saveConfig(patch);
      // What is used now: an environment variable may have the last word.
      set({ config: await backend.getConfig() });
    } catch (err) {
      set({ config: prev });
      get().report(err);
    }
  },

  report(err) {
    // Cancelling is what was asked for.
    if (err instanceof BackendError && err.code === "cancelled") return;
    get().toast("error", message(err), err instanceof BackendError ? err.code : undefined);
  },

  async run(action, ok) {
    try {
      const r = await action;
      if (ok) get().toast("ok", ok);
      return r;
    } catch (err) {
      get().report(err);
      return undefined;
    }
  },

  async runCommand(packId, command) {
    const id = ++replId;
    const patch = (p: Partial<ReplEntry>) =>
      set((s) => ({ repl: { ...s.repl, [packId]: (s.repl[packId] ?? []).map((r) => (r.id === id ? { ...r, ...p } : r)) } }));
    set((s) => ({
      repl: { ...s.repl, [packId]: [...(s.repl[packId] ?? []).slice(-99), { id, command, output: [], error: false, pending: true }] },
    }));
    try {
      const r = await backend.agent<{ output: string[] }>(packId, "command", { command });
      patch({ output: r.output, pending: false });
    } catch (err) {
      patch({ output: [message(err)], error: true, pending: false });
    }
  },

  async screenshot(packId) {
    const r = await get().run(backend.screenshot(packId));
    if (r) set((s) => ({ shots: { ...s.shots, [packId]: { ...r, t: Date.now() } } }));
  },
}));

function setDetails(packId: string, { content, memory }: PackDetails) {
  useStore.setState((s) => ({
    content: { ...s.content, [packId]: content },
    memory: { ...s.memory, [packId]: memory },
    updates: { ...s.updates, [packId]: stillNewer(s.updates[packId], content) },
  }));
}

function onEvent(e: BackendEvent) {
  const set = useStore.setState;
  switch (e.type) {
    case "packs":
      set((s) => ({ packs: e.packs, packId: e.packs.some((p) => p.id === s.packId) ? s.packId : (e.packs[0]?.id ?? null) }));
      break;
    case "content":
      setDetails(e.packId, e.details);
      // What a check found may be over now.
      set((s) => ({ health: { ...s.health, [e.packId]: s.health[e.packId]?.busy ? s.health[e.packId] : undefined } }));
      break;
    case "instance":
      set((s) => ({ instances: { ...s.instances, [e.packId]: e.state } }));
      break;
    case "work":
      set((s) => {
        const work = e.work ?? undefined;
        if (work?.tool.startsWith("import_")) return { importing: s.importing && { ...s.importing, work } };
        return { work: { ...s.work, [e.packId]: work } };
      });
      break;
    case "watch": {
      set((s) => {
        const list = s.watchEvents[e.packId] ?? [];
        // The outcome replaces its own "applying" entry (seq restarts with each watch).
        const i = list.findIndex((x) => x.seq === e.event.seq && x.action === "applying");
        const next = i >= 0 ? list.map((x, j) => (j === i ? e.event : x)) : [e.event, ...list];
        return { watchEvents: { ...s.watchEvents, [e.packId]: next.slice(0, MAX_WATCH) } };
      });
      const note = watchToast(e.event);
      if (note) useStore.getState().toast(note.kind, note.text);
      break;
    }
    case "agent":
      set((s) => ({ agent: { ...s.agent, [e.packId]: e.status } }));
      break;
    case "log":
      set((s) => ({ logs: { ...s.logs, [e.packId]: appendLog(s.logs[e.packId], e) } }));
      break;
    case "activity":
      set((s) => {
        const known = s.activity.some((a) => a.id === e.event.id);
        return { activity: known ? s.activity.map((a) => (a.id === e.event.id ? e.event : a)) : [e.event, ...s.activity].slice(0, MAX_ACTIVITY) };
      });
      break;
  }
}

export const usePack = () => useStore((s) => s.packs.find((p) => p.id === s.packId) ?? null);

// ---- shared actions (used by buttons, the command palette and keyboard shortcuts)

function pickProfile(s: State, pack: Pack): string {
  const game = s.instances[pack.id];
  if (game && isActive(game)) return game.profile;
  const chosen = s.profiles[pack.id] ?? game?.profile;
  return chosen && pack.profiles.includes(chosen) ? chosen : pack.profiles[0];
}

/** The profile of the running game, or the one that Launch would start. */
export const profileOf = (pack: Pack) => pickProfile(useStore.getState(), pack);
export const useProfile = (pack: Pack) => useStore((s) => pickProfile(s, pack));

export function setProfile(pack: Pack, profile: string) {
  useStore.setState((s) => ({ profiles: { ...s.profiles, [pack.id]: profile } }));
  save("profiles", useStore.getState().profiles);
}

export const isActive = (i?: InstanceState) => i?.status === "running" || i?.status === "preparing" || i?.status === "stopping";

/** Short label for an instance's state, used wherever the state is shown. */
export function stateLabel(i?: InstanceState): string {
  switch (i?.status) {
    case "preparing":
      return "Launching";
    case "running":
      return "Running";
    case "stopping":
      return "Stopping";
    case "crashed":
      return "Crashed";
    default:
      return "Not running";
  }
}

const setInstance = (packId: string, state: InstanceState | undefined) => useStore.setState((s) => ({ instances: { ...s.instances, [packId]: state } }));

/** A launch is over: keep what it had to say, and help with files that are missing. */
function launched(pack: Pack, outcome: { notes?: string[]; error?: unknown; opts?: LaunchOptions }) {
  const { error, notes } = outcome;
  const s = useStore.getState();
  const files = error instanceof BackendError && error.code === "manual_download" ? error.details?.files : undefined;
  const worlds = error instanceof BackendError && error.code === "worlds_at_risk" ? error.details?.worlds : undefined;
  const cancelled = error instanceof BackendError && error.code === "cancelled";
  useStore.setState((s) => ({
    notes: { ...s.notes, [pack.id]: notes?.length ? notes : undefined },
    failed: { ...s.failed, [pack.id]: error && !files && !worlds && !cancelled ? message(error) : undefined },
  }));
  if (files?.length) useStore.setState({ missing: { packId: pack.id, files }, dialog: "missing-files" });
  else if (worlds?.length) useStore.setState({ atRisk: { packId: pack.id, worlds, opts: outcome.opts ?? {} }, dialog: "worlds-at-risk" });
  else if (error) s.report(error);
}

export async function launch(pack: Pack, opts: LaunchOptions = {}) {
  const s = useStore.getState();
  const before = s.instances[pack.id];
  if (pack.error || isActive(before)) return;
  const profile = profileOf(pack);
  // Show "Launching" right away; the backend's progress events take over from here.
  setInstance(pack.id, { status: "preparing", profile, phase: "resolve", detail: "Preparing to launch" });
  launched(pack, {});
  try {
    launched(pack, { notes: await backend.launch(pack.id, profile, { askWorlds: true, ...opts }) });
  } catch (err) {
    const cur = useStore.getState().instances[pack.id];
    if (cur?.status === "preparing" && cur.pid == null) setInstance(pack.id, before && { ...before, status: before.status === "crashed" ? "crashed" : "stopped" });
    launched(pack, { error: err, opts });
  }
}

/** Let the game save and close, or cancel the launch. `now`: end it at once. */
export async function stop(pack: Pack, now = false) {
  const s = useStore.getState();
  const before = s.instances[pack.id];
  if (!before || !isActive(before) || (before.status === "stopping" && !now)) return;
  if (before.pid != null) setInstance(pack.id, { ...before, status: "stopping" });
  try {
    await backend.stop(pack.id, now);
  } catch (err) {
    const cur = useStore.getState().instances[pack.id];
    // It ended by itself in the meantime.
    if (!isActive(cur)) return;
    if (cur?.status === "stopping" && !now) setInstance(pack.id, before);
    s.report(err);
  }
}

/** Pick a .mrpack / CurseForge .zip and import it as a new pack. */
export async function importPack() {
  const s = useStore.getState();
  if (s.importing) return;
  const file = await s.run(backend.pickImportFile());
  if (!file) return;
  const name = file.split(/[\\/]/).pop()!.replace(/\.(zip|mrpack)$/i, "");
  useStore.setState({ importing: { name } });
  const r = await s.run(backend.importPack(file));
  useStore.setState({ importing: null });
  if (!r) return;
  useStore.setState((st) => ({ packs: st.packs.some((p) => p.id === r.pack.id) ? st.packs : [...st.packs, r.pack] }));
  s.selectPack(r.pack.id);
  if (r.ready && !r.warnings.length) s.toast("ok", `Imported ${r.pack.name}: ${plural(r.mods, "mod")}, ready to play`);
  else useStore.setState({ imported: r, dialog: "imported" });
}

/** To the place where the CurseForge key is entered. */
export function enterKey() {
  useStore.setState({ view: "settings", dialog: null });
  setTimeout(() => document.getElementById("s-cf")?.focus(), 50);
}

/** Look for newer compatible versions. */
export async function checkUpdates(pack: Pack) {
  const s = useStore.getState();
  const list = await s.run(backend.checkUpdates(pack.id));
  if (!list) return;
  const found = Object.fromEntries(list.filter((u) => u.to).map((u) => [u.key, u.to!]));
  useStore.setState((st) => ({ updates: { ...st.updates, [pack.id]: found } }));
  if (Object.keys(found).length) return;
  const pinned = (useStore.getState().content[pack.id] ?? []).filter((c) => c.pinned).length;
  if (pinned) s.toast("info", `No updates. ${plural(pinned, "entry")} ${pinned === 1 ? "has" : "have"} a version set in the pack; click a version to change it.`);
  else s.toast("ok", `${pack.name} is up to date`);
}

/** Look a pack over, fix what can be fixed, or replace damaged files. The result is shown under Diagnostics. */
export async function examine(pack: Pack, what: NonNullable<Health["busy"]>) {
  const s = useStore.getState();
  if (s.health[pack.id]?.busy || pack.error) return;
  const put = (h: Health) => useStore.setState((st) => ({ health: { ...st.health, [pack.id]: h } }));
  const profile = profileOf(pack);
  s.setTab("diagnostics");
  put({ busy: what });
  put(
    what === "check" ? { check: await s.run(backend.check(pack.id, profile)) }
    : what === "doctor" ? { doctor: await s.run(backend.doctor(pack.id, profile)) }
    : { repair: await s.run(backend.repair(pack.id, profile)) },
  );
}

/** The latest watcher outcome says a restart is needed and the current session predates it. */
export function pendingRestart(events: WatchEvent[] | undefined, instance: InstanceState | undefined): WatchEvent | null {
  if (instance?.status !== "running") return null;
  const last = events?.find((e) => e.action !== "applying" && e.action !== "no_change");
  if (last?.action !== "restart_needed") return null;
  return instance.startedAt != null && last.at_ms < instance.startedAt ? null : last;
}

/** Restart the running game with re-synced files, rejoining the current world. */
export async function restartGame(pack: Pack) {
  const before = useStore.getState().instances[pack.id];
  if (before) setInstance(pack.id, { ...before, status: "stopping" });
  try {
    launched(pack, { notes: await backend.restart(pack.id, before?.profile ?? profileOf(pack)) });
  } catch (err) {
    if (before && useStore.getState().instances[pack.id]?.status === "stopping") setInstance(pack.id, before);
    launched(pack, { error: err });
  }
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
/** Whether somebody already asks again and again how far something is. */
const following = new Set<string>();

/** Ask `look` until it says that it is over. */
async function follow(key: string, look: () => Promise<boolean>) {
  if (following.has(key)) return;
  following.add(key);
  try {
    while (await look()) await sleep(1500);
  } catch (err) {
    useStore.getState().report(err);
  } finally {
    following.delete(key);
  }
}

const setBisect = (packId: string, b: Bisect | null) => useStore.setState((s) => ({ bisects: { ...s.bisects, [packId]: b } }));

/** Keep what is shown of a search up to date, and say so when it ends. */
export function followBisect(packId: string) {
  let before: Bisect["state"] | undefined;
  return follow(`bisect ${packId}`, async () => {
    const b = await backend.bisect(packId);
    setBisect(packId, b);
    if (before === "running" && b && b.state !== "running") {
      const name = useStore.getState().packs.find((p) => p.id === packId)?.name ?? "the pack";
      const { toast } = useStore.getState();
      if (b.state === "done") toast(b.found?.kind === "culprits" ? "ok" : "info", `${name}: ${b.message}`);
      else if (b.state === "waiting") toast("info", `${name}: a game starts for you to try. Then say under Diagnostics how it was`);
      else if (b.state === "failed") toast("error", `${name}: ${b.message}`);
    }
    before = b?.state;
    return b?.state === "running" || b?.state === "waiting";
  });
}

/** Search for the change that breaks the game. */
export async function startBisect(pack: Pack, opts: BisectStart) {
  const b = await useStore.getState().run(backend.startBisect(pack.id, profileOf(pack), opts));
  if (!b) return false;
  setBisect(pack.id, b);
  void followBisect(pack.id);
  return true;
}

export async function answerBisect(pack: Pack, outcome: TryOutcome) {
  const b = await useStore.getState().run(backend.answerBisect(pack.id, outcome));
  if (!b) return;
  setBisect(pack.id, b);
  void followBisect(pack.id);
}

/** `forget`: also what it found out. */
export async function stopBisect(pack: Pack, forget = false) {
  const s = useStore.getState();
  await s.run(backend.stopBisect(pack.id, forget));
  setBisect(pack.id, (await s.run(backend.bisect(pack.id))) ?? null);
}

export function followBenchmark(packId: string) {
  return follow(`benchmark ${packId}`, async () => {
    const list = await backend.benchmarks(packId);
    useStore.setState((s) => ({ benchmarks: { ...s.benchmarks, [packId]: list } }));
    return list[0]?.state === "running";
  });
}

export async function startBenchmark(pack: Pack, opts: { seconds?: number; world?: string }) {
  const b = await useStore.getState().run(backend.startBenchmark(pack.id, profileOf(pack), opts));
  if (!b) return;
  useStore.setState((s) => ({ benchmarks: { ...s.benchmarks, [pack.id]: [b, ...(s.benchmarks[pack.id] ?? []).filter((x) => x.at_ms !== b.at_ms)] } }));
  void followBenchmark(pack.id);
}

/** Remove an entry. When there are worlds that may have something of it, the player sees first what would vanish. */
export async function removeContent(pack: Pack, entry: ContentEntry) {
  const s = useStore.getState();
  const worlds = entry.kind === "mod" || entry.kind === "datapack" ? await backend.worlds(pack.id, profileOf(pack)).catch(() => []) : [];
  if (worlds.length) useStore.setState({ removing: entry, dialog: "remove-content" });
  else await s.run(backend.removeContent(pack.id, entry.key), `Removed ${entry.name}`);
}

export function agentAction(pack: Pack, method: string, params: Record<string, unknown> = {}, ok?: string) {
  return useStore.getState().run(backend.agent(pack.id, method, params), ok);
}

/** Can this pack's folder be deleted by the launcher? Only packs it created under <home>/packs. */
export function isManaged(pack: Pack): boolean {
  const home = useStore.getState().info?.home;
  if (!home) return false;
  const norm = (p: string) => p.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  return norm(pack.path).startsWith(`${norm(home)}/packs/`);
}

/** Remove a pack from the launcher (optionally with its folder) and move the selection elsewhere. */
export async function deletePack(pack: Pack, files: boolean): Promise<boolean> {
  const s = useStore.getState();
  try {
    await backend.deletePack(pack.id, files);
  } catch (err) {
    s.report(err);
    return false;
  }
  const gone = <T,>({ [pack.id]: _, ...rest }: Record<string, T>) => rest;
  useStore.setState((st) => {
    const packs = st.packs.filter((p) => p.id !== pack.id);
    return {
      packs, packId: st.packId === pack.id ? (packs[0]?.id ?? null) : st.packId,
      content: gone(st.content), memory: gone(st.memory), updates: gone(st.updates), instances: gone(st.instances), profiles: gone(st.profiles),
      notes: gone(st.notes), failed: gone(st.failed), health: gone(st.health), work: gone(st.work), logs: gone(st.logs),
      agent: gone(st.agent), watchEvents: gone(st.watchEvents), repl: gone(st.repl), shots: gone(st.shots), bisects: gone(st.bisects), benchmarks: gone(st.benchmarks),
    };
  });
  save("profiles", useStore.getState().profiles);
  const next = useStore.getState().packId;
  if (next) useStore.getState().selectPack(next);
  s.toast("ok", files ? `Deleted ${pack.name}` : `Removed ${pack.name} from the launcher`);
  return true;
}

/** Project page of a Modrinth / CurseForge entry, when it can be derived from the slug. */
export function pageUrl(item: { slug: string; kind: string; source: string }): string | null {
  if (item.source === "modrinth") return `https://modrinth.com/project/${encodeURIComponent(item.slug)}`;
  if (item.source === "curseforge" && !/^\d+$/.test(item.slug)) {
    const section = { mod: "mc-mods", resourcepack: "texture-packs", shaderpack: "shaders", datapack: "data-packs" }[item.kind] ?? "mc-mods";
    return `https://www.curseforge.com/minecraft/${section}/${encodeURIComponent(item.slug)}`;
  }
  return null;
}

export function openFolder(pack: Pack, what: PackFolder = "instance") {
  void useStore.getState().run(backend.openFolder(pack.id, profileOf(pack), what));
}

export function openUrl(url: string) {
  void useStore.getState().run(backend.openUrl(url));
}
