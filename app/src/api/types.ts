// Domain types for the UI. These mirror what mcpack-core exposes through its tools
// (`mcpack call <tool>` / MCP `tools/call`). Field names follow the backend's JSON.

import type {
  Benchmark,
  Bisect,
  BisectStart,
  HistoryDiff,
  RestoreReport,
  ServerPlace,
  ServerReport,
  ServerTest,
  SharedSettings,
  Snapshot,
  SyncOptions,
  SyncReport,
  TryOutcome,
  World,
  WorldAtRisk,
  WorldReport,
} from "./care";
import type { GraphSource, LeakReport, ModGraph, Problem, RuntimeReport, SearchResult, Usage, UsageRow } from "./insight";
import type { RawLine } from "./log";

export type Loader = "fabric" | "quilt" | "forge" | "neoforge" | "vanilla";

/** Display names of the loaders. */
export const LOADER_LABEL: Record<Loader, string> = {
  fabric: "Fabric",
  quilt: "Quilt",
  forge: "Forge",
  neoforge: "NeoForge",
  vanilla: "Vanilla",
};

export interface Pack {
  /** Stable id — the pack directory. */
  id: string;
  name: string;
  path: string;
  minecraft: string;
  loader: Loader;
  loaderVersion: string;
  profiles: string[];
  /** pack.lock matches pack.toml? */
  lock: "synced" | "stale";
  /** File watcher (hot reload) active. */
  watch: boolean;
  /** pack.toml `dev.hotswap`: launch with the debug agent so changed mod code can be hot-swapped. */
  hotswap?: boolean;
  /** pack.toml `dev.restart`: what the watcher does when a change needs a restart. */
  restartPolicy?: RestartPolicy;
  /** pack.toml `dev.config_reload`: how config changes reach a running game. */
  configReload?: ConfigReload;
  /** Why the pack cannot be read (a typing error in pack.toml, its folder is gone). The rest says nothing then. */
  error?: string;
}

export type RestartPolicy = "ask" | "auto";
export type ConfigReload = "restart" | "resources" | "none";
export type DevSetting = { key: "hotswap"; value: boolean } | { key: "restart"; value: RestartPolicy } | { key: "config_reload"; value: ConfigReload };

/** What the hot-reload watcher did with one batch of file changes (core `WatchEvent`). */
export interface WatchEvent {
  seq: number;
  at_ms: number;
  pack: string;
  profile: string;
  /** Changed files, relative to the pack (absolute when outside it). */
  paths: string[];
  action: "applying" | "no_change" | "synced" | "live_reload" | "hotswapped" | "restart_needed" | "restarted" | "error";
  session?: string;
  live_actions?: ("reload_resources" | "reload_datapacks")[];
  restart_reasons?: string[];
  hotswap?: { mods: string[]; classes: string[]; not_loaded?: string[]; pending_resources?: string[] };
  hotswap_failed?: string;
  error?: string;
  sync?: { added?: string[]; removed?: string[]; updated?: string[]; config_changed?: string[]; overrides_changed?: string[]; held?: string[]; warnings?: string[] };
}

export type ContentKind = "mod" | "resourcepack" | "shaderpack" | "datapack";
export type ContentSource = "modrinth" | "curseforge" | "local";

export interface ContentEntry {
  /** Unique in the pack. */
  key: string;
  slug: string;
  name: string;
  kind: ContentKind;
  source: ContentSource;
  version: string;
  /** Pulled in by another entry rather than declared in pack.toml. */
  dependency: boolean;
  /** Keys of the entries it needs. */
  deps?: string[];
  filename?: string;
  /** Its author only allows downloads from the project page. */
  manual?: boolean;
  /** The pack asks for exactly this version. */
  pinned?: boolean;
  size: number;
}

/** What a pack consists of (core `PackInfo`). */
export interface PackDetails {
  content: ContentEntry[];
  /** In MB. `set` is missing when the launcher chooses: `automatic` then. */
  memory: { set?: number; automatic: number; computer?: number };
}

/** A newer compatible version of an entry. */
export interface Update {
  key: string;
  name: string;
  from?: string | null;
  to?: string | null;
}

/** A file that only a person can download (core `ManualDownload`). */
export interface ManualFile {
  name: string;
  filename: string;
  page_url?: string | null;
}

export interface SearchHit {
  slug: string;
  name: string;
  kind: ContentKind;
  source: ContentSource;
  description: string;
  downloads: number;
  latest: string;
  author?: string | null;
  /** Project page on Modrinth / CurseForge. */
  url?: string | null;
}

/** Enough to name a project when adding it or listing its versions (a search hit or an installed entry). */
export interface ContentRef {
  slug: string;
  name?: string;
  kind: ContentKind;
  source: ContentSource;
}

/** One published version of a project (core `VersionSummary`). */
export interface VersionSummary {
  id: string;
  version_number: string;
  /** release | beta | alpha */
  version_type: string;
  game_versions: string[];
  loaders: string[];
  date: string;
  filename?: string | null;
}

/** A mod (or resource pack, ...) that is not from Modrinth/CurseForge: a local file or a direct download URL. */
export interface CustomContent {
  kind: ContentKind;
  path?: string;
  url?: string;
}

export type InstancePhase = "resolve" | "download" | "java" | "launch" | "agent";
export const PHASES: { id: InstancePhase; label: string }[] = [
  { id: "resolve", label: "Resolve" },
  { id: "download", label: "Download" },
  { id: "java", label: "Java" },
  { id: "launch", label: "Start game" },
  { id: "agent", label: "Load game" },
];

export type PackFormat = "mrpack" | "curseforge";
export const PACK_FORMATS: { value: PackFormat; label: string; ext: string }[] = [
  { value: "mrpack", label: "Modrinth (.mrpack)", ext: "mrpack" },
  { value: "curseforge", label: "CurseForge (.zip)", ext: "zip" },
];

export interface ExportReport {
  path: string;
  files: number;
  overrides: number;
  warnings: string[];
}

export interface ImportResult {
  pack: Pack;
  mods: number;
  /** Everything is there: it can be launched. */
  ready: boolean;
  /** What to do before that, in order. */
  todo: string[];
  manual: ManualFile[];
  warnings: string[];
}

/** How far a tool call is that takes a while (an import, a repair). */
export interface Work {
  tool: string;
  phase: string;
  /** 0..1 within the phase, when known. */
  progress?: number;
  detail: string;
}

export interface CheckReport {
  ok: boolean;
  problems: Problem[];
  mods_scanned: number;
}

export interface DoctorReport {
  ok: boolean;
  /** What was changed (or could not be) and why. */
  actions: { kind: string; target: string; reason: string; applied: boolean; error?: string }[];
  /** What is still wrong. */
  remaining: Problem[];
  /** Some of it was done because of the log of a crashed game: only the next game shows whether it helped. */
  after_crash?: boolean;
}

export interface RepairReport {
  /** Nothing was damaged. */
  ok: boolean;
  /** Files of the game, its loader and assets that were read, and how many of them were replaced. */
  checked: number;
  replaced: number;
  /** Damaged mods that were replaced. */
  content: string[];
  warnings?: string[];
}

export interface InstanceState {
  /** "preparing" covers everything from clicking Launch to the title screen; "stopping" lasts until the game has saved and closed. */
  status: "stopped" | "preparing" | "running" | "stopping" | "crashed";
  profile: string;
  session?: string;
  phase?: InstancePhase;
  /** 0..1 within the current phase, when known. */
  progress?: number;
  detail?: string;
  /** The game shows this instead of its menu, such as an error screen of the mod loader. */
  problem?: string;
  startedAt?: number;
  pid?: number;
  agentPort?: number;
  /** Set when the session was launched with hot-swap (JVM debug agent port). */
  hotswapPort?: number;
  /** How the last game ended: `with code 1`. */
  exit?: string;
}

/** Shape returned by the agent's `status` method. Much of it is missing while the game cannot answer. */
export interface AgentStatus {
  minecraft?: string;
  mods_loaded?: number;
  screen?: string | null;
  screen_title?: string | null;
  title_screen: boolean;
  loading: boolean;
  /** The game has not reacted for this long: it opens a world, or hangs. */
  busy_ms?: number;
  in_world: boolean;
  singleplayer?: boolean;
  fps?: number;
  world_name?: string;
  level_id?: string;
  position?: { x: number; y: number; z: number };
  dimension?: string;
  health?: number;
}

export type Origin = "mcp" | "cli" | "app";
export interface ActivityEvent {
  id: string;
  t: number;
  origin: Origin;
  /** e.g. "claude-code" for MCP clients. */
  client?: string;
  tool: string;
  packId?: string;
  summary: string;
  status: "running" | "ok" | "error";
  durationMs?: number;
  /** Stable code from mcpack-core's Error::code(). */
  errorCode?: string;
  /** The whole message of a failure. */
  error?: string;
  params?: unknown;
  result?: unknown;
}

export interface GlobalConfig {
  curseforge_api_key: string | null;
  username: string;
  download_concurrency: number;
  java_path: string | null;
  /** Snapshots that mcpack makes by itself and keeps for each pack; 0: none. */
  history_limit: number;
  /** Keys, volume, language and the like are the same in all packs. */
  share_settings: boolean;
  /** config.toml could not be read, so the defaults are used. */
  problem?: string;
}

export interface BackendInfo {
  version: string;
  home: string;
  /** "mock" while the UI runs without the real core. */
  mode: "mock" | "native";
}

export type BackendEvent =
  | { type: "packs"; packs: Pack[] }
  | { type: "watch"; packId: string; event: WatchEvent }
  | { type: "content"; packId: string; details: PackDetails }
  | { type: "instance"; packId: string; state: InstanceState }
  | { type: "work"; packId: string; work: Work | null }
  | ({ type: "log"; packId: string } & LogPart)
  | { type: "agent"; packId: string; status: AgentStatus | null }
  | { type: "activity"; event: ActivityEvent };

/** Lines of the log of one game. */
export interface LogPart {
  session: string;
  /** When they arrived. */
  t: number;
  lines: RawLine[];
}

export class BackendError extends Error {
  constructor(
    /** Stable code from mcpack-core's Error::code(). */
    public code: string,
    message: string,
    /** `files` with code `manual_download`: what has to be downloaded by hand. `worlds` with `worlds_at_risk`. */
    public details?: { files?: ManualFile[]; worlds?: WorldAtRisk[] },
  ) {
    super(message);
  }
}

export type PackFolder = "instance" | "pack" | "manual" | "server";
export interface LaunchOptions {
  allowMissing?: boolean;
  askWorlds?: boolean;
}

/** Everything the UI needs from the launcher. One implementation per transport. */
export interface Backend {
  info(): Promise<BackendInfo>;
  listPacks(): Promise<Pack[]>;
  createPack(input: { name: string; minecraft: string; loader: Loader }): Promise<Pack>;
  /** Minecraft releases, newest first (with `snapshots`, snapshots too). */
  minecraftVersions(snapshots?: boolean): Promise<string[]>;
  details(packId: string): Promise<PackDetails>;
  search(packId: string, query: string, kind: ContentKind, source: ContentSource): Promise<SearchHit[]>;
  /** Add a project, or re-pin one that is already in the pack. Without `version`: latest compatible. */
  addContent(packId: string, item: ContentRef, version?: string): Promise<void>;
  /** Versions compatible with the pack's Minecraft version and loader, newest first. */
  versions(packId: string, item: ContentRef): Promise<VersionSummary[]>;
  /** Ask for a local .jar / .zip to add. null = cancelled. */
  pickContentFile(): Promise<string | null>;
  addCustom(packId: string, input: CustomContent): Promise<void>;
  /** Remove a pack from the launcher; `files` also deletes its folder (only for packs under <home>/packs). */
  deletePack(packId: string, files: boolean): Promise<void>;
  /** Open a web page in the default browser. */
  openUrl(url: string): Promise<void>;
  /** Open a folder of the pack in the system file manager: the instance, the pack, or the one for files downloaded by hand. */
  openFolder(packId: string, profile: string, what: PackFolder): Promise<void>;
  /** Open the launcher's own folder. */
  openHome(): Promise<void>;
  removeContent(packId: string, slug: string): Promise<void>;
  /** Entries with newer compatible versions. Changes nothing. */
  checkUpdates(packId: string): Promise<Update[]>;
  updateContent(packId: string, slugs: string[]): Promise<void>;
  resolve(packId: string): Promise<void>;
  /** Memory for the game in MB; null = the launcher chooses. */
  setMemory(packId: string, mb: number | null): Promise<void>;
  /** Look for missing or conflicting mods without starting the game. */
  check(packId: string, profile: string): Promise<CheckReport>;
  /** The same, and fix what can be fixed. */
  doctor(packId: string, profile: string): Promise<DoctorReport>;
  /** Read all files again and replace damaged ones. */
  repair(packId: string, profile: string): Promise<RepairReport>;
  setWatch(packId: string, on: boolean, profile?: string): Promise<void>;
  /** Change a pack.toml `[dev]` setting. */
  setDev(packId: string, setting: DevSetting): Promise<void>;
  /** Restart the running game with re-synced files, rejoining the current world. Returns what there is to note about the launch. */
  restart(packId: string, profile: string): Promise<string[]>;
  /** Ask for a modpack archive to import. null = cancelled. */
  pickImportFile(): Promise<string | null>;
  importPack(file: string): Promise<ImportResult>;
  /** Ask where to save an export. null = cancelled. */
  pickExportPath(defaultName: string, format: PackFormat): Promise<string | null>;
  exportPack(packId: string, profile: string, format: PackFormat, out: string): Promise<ExportReport>;
  /** Current state of every pack that has (or had) a session — includes games started by other processes. */
  instances(): Promise<Record<string, InstanceState>>;
  /**
   * Returns what there is to note about the launch. `allowMissing`: start without files that only a person can download.
   * `askWorlds`: fail with `worlds_at_risk` when this game would change a world for good.
   */
  launch(packId: string, profile: string, opts?: LaunchOptions): Promise<string[]>;
  /** Let the game save and close, or cancel a launch. `now` ends it at once: progress since the last save is lost. */
  stop(packId: string, now?: boolean): Promise<void>;
  /** The end of the log of the last game. */
  lastLog(packId: string): Promise<LogPart | null>;
  /** A picture of the running game; `image` as a data: URL. */
  screenshot(packId: string): Promise<{ path: string; image?: string }>;
  /** Call the in-game agent (status, command, create_world, ...). */
  agent<T = unknown>(packId: string, method: string, params?: Record<string, unknown>): Promise<T>;
  activity(): Promise<ActivityEvent[]>;
  getConfig(): Promise<GlobalConfig>;
  /** Change some settings. */
  saveConfig(patch: Partial<GlobalConfig>): Promise<void>;
  /** How the mods of a pack (or any instance folder / zip) relate. */
  graph(source: GraphSource, refresh?: boolean): Promise<ModGraph>;
  /** One mod: who uses it and how, what it uses, what would break without it. */
  usage(source: GraphSource, mod: string): Promise<Usage>;
  /** A verdict for every mod, least used first. */
  usages(source: GraphSource): Promise<UsageRow[]>;
  /** Items, recipes, tags and configs across the pack. */
  findContent(source: GraphSource, query: string): Promise<SearchResult[]>;
  /** Write the graph to a file; the extension picks the format. */
  exportGraph(source: GraphSource, out: string): Promise<void>;
  /** CPU per thread and mod, memory: the latest recorded game, or the recording `file`. For a path only its log can be read. */
  runtime(source: GraphSource, file?: string): Promise<RuntimeReport>;
  /** Profile the running game for some seconds. */
  runtimeSample(packId: string, profile: string, seconds: number): Promise<RuntimeReport>;
  /** Count live objects and compare with the previous count (or with one taken `seconds` earlier). */
  memoryCheck(packId: string, profile: string, seconds?: number): Promise<LeakReport>;
  exportRuntime(packId: string, profile: string, file: string, out: string): Promise<void>;
  /** Ask for an instance folder or a modpack archive to look into. null = cancelled. */
  pickInstance(kind: "folder" | "archive"): Promise<string | null>;
  /** Ask where to save a file. null = cancelled. */
  pickSave(title: string, defaultName: string, ext: string, label: string): Promise<string | null>;

  /** States of the pack that can be brought back, newest first. */
  snapshots(packId: string): Promise<{ snapshots: Snapshot[]; total: number }>;
  /** Keep the state as it is now. `worlds`: folders in saves/ to keep as well. */
  saveSnapshot(packId: string, profile: string, label: string, worlds: string[]): Promise<Snapshot>;
  /** What changed from one snapshot to another, or to `now`. `file`: only files with this in their path, with every line. */
  historyDiff(packId: string, from: string, to: string, file?: string): Promise<HistoryDiff>;
  restoreSnapshot(packId: string, id: string, what?: { only?: string[]; worlds?: boolean }): Promise<RestoreReport>;
  deleteSnapshots(packId: string, ids: string[]): Promise<void>;
  /** The search for what breaks the game: the one that is going on, or the last one. */
  bisect(packId: string): Promise<Bisect | null>;
  /** Returns when the search has begun. */
  startBisect(packId: string, profile: string, opts: BisectStart): Promise<Bisect>;
  answerBisect(packId: string, outcome: TryOutcome): Promise<Bisect>;
  /** `forget`: delete what it found out. */
  stopBisect(packId: string, forget?: boolean): Promise<void>;
  worlds(packId: string, profile: string): Promise<World[]>;
  /** Look through worlds block by block: what would vanish with the mods as they are, or `without` some of them. */
  checkWorlds(packId: string, profile: string, world?: string, without?: string[]): Promise<WorldReport[]>;
  /** Newest first. One that is running fills up row by row. */
  benchmarks(packId: string): Promise<Benchmark[]>;
  /** Returns when it has begun. */
  startBenchmark(packId: string, profile: string, opts: { seconds?: number; world?: string; packs?: string[] }): Promise<Benchmark>;
  stopBenchmark(packId: string): Promise<void>;
  /** Places this pack was synced with, the last one first. */
  servers(packId: string): Promise<ServerPlace[]>;
  exportServer(packId: string, profile: string, opts: { memory?: string; port?: number; world?: string; accept_eula?: boolean }): Promise<ServerReport>;
  /** Take a mod along or leave it out, whatever mcpack thinks; null: let mcpack decide. */
  chooseServerMod(packId: string, mod: string, on: boolean | null): Promise<void>;
  syncServer(packId: string, profile: string, opts: SyncOptions): Promise<SyncReport>;
  /** Start the server once in a throw-away folder. `fix`: leave out mods that only players need until it starts. */
  testServer(packId: string, profile: string, opts: { accept_eula: boolean; fix?: boolean }): Promise<ServerTest>;
  stopServerTest(packId: string): Promise<void>;
  /** `at_ms` is 0 when there are none yet. */
  sharedSettings(): Promise<SharedSettings>;
  /** Make the settings of this pack those of all packs. */
  takeSettings(packId: string, profile: string): Promise<SharedSettings>;

  /** Resolves once events arrive. */
  subscribe(fn: (e: BackendEvent) => void): Promise<void>;
}
