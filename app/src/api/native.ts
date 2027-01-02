// Native transport: forwards to mcpack-core through the Tauri shell (app/src-tauri/src/main.rs).
//
//   invoke("mcpack_call", { tool, args })  -> result JSON, or rejects with { code, message, details }
//   event  "mcpack://event"                -> BackendEvents (logs, game state, activity), from bridge.rs
//
// `tool` uses the same names as `mcpack call <tool>` / MCP tools, so the UI, the CLI and
// AI agents all drive one surface. This file only adapts result shapes to ./types.ts.

import type { Benchmark, Bisect, HistoryDiff, RestoreReport, ServerPlace, ServerReport, ServerTest, SharedSettings, Snapshot, SyncReport, World, WorldAtRisk, WorldReport } from "./care";
import type { LeakReport, ModGraph, RuntimeReport, SearchResult, Usage, UsageRow } from "./insight";
import {
  type ActivityEvent,
  type Backend,
  type BackendEvent,
  type CheckReport,
  type DoctorReport,
  type ExportReport,
  type GlobalConfig,
  type InstanceState,
  type LogPart,
  type ManualFile,
  type Pack,
  type PackDetails,
  type RepairReport,
  type SearchHit,
  type Update,
  type VersionSummary,
  BackendError,
  PACK_FORMATS,
} from "./types";

interface TauriGlobal {
  core: { invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> };
  event: { listen<T>(name: string, fn: (e: { payload: T }) => void): Promise<() => void> };
  /** tauri-plugin-opener */
  opener: { openUrl(url: string): Promise<void> };
  /** tauri-plugin-dialog */
  dialog: {
    open(opts: { title?: string; multiple?: boolean; directory?: boolean; filters?: { name: string; extensions: string[] }[] }): Promise<string | string[] | null>;
    save(opts: { title?: string; defaultPath?: string; filters?: { name: string; extensions: string[] }[] }): Promise<string | null>;
  };
}
const tauri = () => (window as unknown as { __TAURI__: TauriGlobal }).__TAURI__;

/** A command of the shell (app/src-tauri/src/main.rs). */
async function invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await tauri().core.invoke<T>(command, args);
  } catch (err) {
    const e = err as { code?: string; message?: string; details?: { files?: ManualFile[]; worlds?: WorldAtRisk[] } };
    throw new BackendError(e?.code ?? "other", e?.message ?? String(err), e?.details);
  }
}

const call = <T>(tool: string, args: Record<string, unknown> = {}) => invoke<T>("mcpack_call", { tool, args });

/** Do two paths mean the same folder? Windows writes them in more than one way. */
const samePath = (a: string, b: string) => {
  const norm = (p: string) => p.replace(/\\/g, "/").replace(/\/$/, "").toLowerCase();
  return norm(a) === norm(b);
};

/** What `launch` and `restart` have to say besides that it worked. */
const notes = (r: { sync?: { warnings?: string[] } }) => r.sync?.warnings ?? [];

/** Raw activity journal entry (core `ActivityEntry`). */
interface RawActivity {
  id: string;
  ts: number;
  origin: ActivityEvent["origin"];
  client?: string;
  tool: string;
  pack?: string;
  args: Record<string, unknown>;
  status: ActivityEvent["status"];
  error_code?: string;
  error?: string;
  duration_ms?: number;
  result?: unknown;
}

function summarize(a: RawActivity): string {
  if (a.error) return a.error.slice(0, 160);
  const arg = (k: string) => (typeof a.args?.[k] === "string" ? (a.args[k] as string) : "");
  const packName = a.pack ? a.pack.split(/[\\/]/).pop() : undefined;
  const result = (a.result ?? {}) as { passed?: boolean; outcome?: string; actions?: unknown[]; name?: string };
  let s: string;
  switch (a.tool) {
    case "pack_add":
      s = `Add ${arg("id") || arg("slug") || arg("path") || arg("url")}`;
      break;
    case "pack_remove":
      s = `Remove ${arg("id") || arg("slug")}`;
      break;
    case "pack_set":
      s = `Set ${arg("path")} = ${JSON.stringify(a.args?.value)}`;
      break;
    case "pack_init":
      s = `Create ${arg("name")}`;
      break;
    case "import_pack":
      s = `Import ${result.name ?? arg("file").split(/[\\/]/).pop()}`;
      break;
    case "launch":
      s = `Launch profile ${arg("profile") || "default"}`;
      break;
    case "smoke_test":
      s = result.passed == null ? "Smoke test" : result.passed ? "Smoke test passed" : `Smoke test failed: ${result.outcome}`;
      break;
    case "doctor":
      s = result.actions ? `Doctor: ${result.actions.length} ${result.actions.length === 1 ? "fix" : "fixes"}` : "Doctor";
      break;
    case "history_save":
      s = arg("label") ? `Keep “${arg("label")}” in the history` : "Keep the state in the history";
      break;
    case "history_restore":
      s = Array.isArray(a.args?.only) && a.args.only.length ? `Bring back ${(a.args.only as string[]).join(", ")}` : "Go back to a snapshot";
      break;
    case "history_delete":
      s = "Delete snapshots";
      break;
    case "world_check":
      s = arg("world") ? `Check world ${arg("world")}` : "Check the worlds";
      break;
    case "bisect_start":
      s = "Search for what breaks the game";
      break;
    case "bisect_answer":
      s = `Search: ${{ good: "this one works", bad: "the problem is there", skip: "cannot tell" }[arg("outcome")] ?? arg("outcome")}`;
      break;
    case "bisect_stop":
      s = "Stop the search";
      break;
    case "benchmark_start":
      s = "Benchmark shaders and resource packs";
      break;
    case "server_sync":
      s = a.args?.dry_run ? "Compare with the server" : "Sync with the server";
      break;
    case "game_command":
      s = `/${arg("command").replace(/^\//, "")}`;
      break;
    case "agent_call":
      s = `Agent ${arg("method")}`;
      break;
    default:
      s = a.tool.replace(/_/g, " ");
  }
  return packName ? `${s} · ${packName}` : s;
}

function toActivity(a: RawActivity): ActivityEvent {
  return {
    id: a.id,
    t: a.ts,
    origin: a.origin,
    client: a.client,
    tool: a.tool,
    packId: a.pack,
    summary: summarize(a),
    status: a.status,
    durationMs: a.duration_ms,
    errorCode: a.error_code,
    error: a.error,
    params: a.args,
    result: a.result,
  };
}

/** Event payloads as the shell sends them: two of them carry the core's own structures. */
type RawEvent = Exclude<BackendEvent, { type: "activity" | "content" }> | { type: "activity"; event: RawActivity } | { type: "content"; packId: string; info: PackDetails };

function toEvent(e: RawEvent): BackendEvent {
  if (e.type === "activity") return { type: "activity", event: toActivity(e.event) };
  if (e.type === "content") return { type: "content", packId: e.packId, details: e.info };
  return e;
}

export const nativeBackend: Backend = {
  info: () => call("app_info"),
  listPacks: () => call<Pack[]>("pack_list"),
  minecraftVersions: (snapshots) => call<string[]>("minecraft_versions", { snapshots: !!snapshots }),
  async createPack(input) {
    const info = await call<{ dir: string }>("pack_init", { ...input });
    const packs = await call<Pack[]>("pack_list");
    const pack = packs.find((p) => samePath(p.id, info.dir));
    if (!pack) throw new BackendError("not_found", `created ${info.dir} but it is not in the pack list`);
    return pack;
  },
  details: (pack) => call<PackDetails>("pack_show", { pack }),
  search: (pack, query, kind, source) => call<SearchHit[]>("search_mods", { pack, query, kind, source, limit: 20 }),
  async addContent(pack, item, version) {
    await call("pack_add", {
      pack,
      id: item.slug,
      source: item.source === "local" ? undefined : item.source,
      kind: item.kind,
      version,
    });
  },
  versions: (pack, item) => call<VersionSummary[]>("mod_versions", { pack, id: item.slug, source: item.source }),
  async pickContentFile() {
    const r = await tauri().dialog.open({
      title: "Add a file to the pack",
      multiple: false,
      directory: false,
      filters: [{ name: "Mods and packs (.jar, .zip)", extensions: ["jar", "zip"] }],
    });
    return typeof r === "string" ? r : null;
  },
  async addCustom(pack, input) {
    await call("pack_add", { pack, kind: input.kind, ...(input.url ? { source: "url", url: input.url } : { source: "file", path: input.path }) });
  },
  async deletePack(pack, files) {
    await call("pack_delete", { pack, files });
  },
  async openFolder(pack, profile, what) {
    await call("open_folder", { pack, profile, what });
  },
  openHome: () => invoke<void>("mcpack_open_home"),
  async openUrl(url) {
    // The opener capability (src-tauri/capabilities/default.json) only allows https pages.
    if (!/^https:\/\//i.test(url)) throw new BackendError("invalid", `only https pages can be opened: ${url}`);
    try {
      await tauri().opener.openUrl(url);
    } catch (err) {
      // Plugin errors arrive as plain strings.
      throw new BackendError("open_url", `could not open ${url}: ${err instanceof Error ? err.message : String(err)}`);
    }
  },
  async removeContent(pack, slug) {
    await call("pack_remove", { pack, id: slug });
  },
  checkUpdates: (pack) => call<Update[]>("check_updates", { pack }),
  async updateContent(pack, ids) {
    await call("update", { pack, ids });
  },
  async resolve(pack) {
    await call("resolve", { pack });
  },
  async setMemory(pack, mb) {
    if (mb == null) await call("pack_unset", { pack, path: "jvm.memory" });
    else await call("pack_set", { pack, path: "jvm.memory", value: mb % 1024 ? `${mb}M` : `${mb / 1024}G` });
  },
  check: (pack, profile) => call<CheckReport>("check", { pack, profile }),
  doctor: (pack, profile) => call<DoctorReport>("doctor", { pack, profile }),
  repair: (pack, profile) => call<RepairReport>("repair", { pack, profile }),
  async setWatch(pack, on, profile) {
    if (on) {
      await call("watch_start", { pack, profile });
      return;
    }
    // Stop every watch on this pack, whichever profile it was started for.
    const watches = await call<{ id: string; pack_dir: string }[]>("watches");
    for (const w of watches.filter((x) => samePath(x.pack_dir, pack))) await call("watch_stop", { watch: w.id });
  },
  async setDev(pack, { key, value }) {
    await call("pack_set", { pack, path: `dev.${key}`, value });
  },
  restart: async (pack, profile) => notes(await call("restart", { pack, profile })),
  async pickImportFile() {
    const r = await tauri().dialog.open({
      title: "Import modpack",
      multiple: false,
      directory: false,
      filters: [{ name: "Modpack (.mrpack, CurseForge .zip)", extensions: ["mrpack", "zip"] }],
    });
    return typeof r === "string" ? r : null;
  },
  async importPack(file) {
    const r = await call<{ pack_dir: string; mods: number; ready: boolean; todo?: string[]; manual_downloads?: ManualFile[]; warnings?: string[] }>("import_pack", { file });
    const packs = await call<Pack[]>("pack_list");
    const pack = packs.find((p) => samePath(p.id, r.pack_dir));
    if (!pack) throw new BackendError("not_found", `imported into ${r.pack_dir} but it is not in the pack list`);
    return { pack, mods: r.mods, ready: r.ready, todo: r.todo ?? [], manual: r.manual_downloads ?? [], warnings: r.warnings ?? [] };
  },
  async pickExportPath(defaultName, format) {
    const f = PACK_FORMATS.find((x) => x.value === format)!;
    return tauri().dialog.save({ title: "Export modpack", defaultPath: `${defaultName}.${f.ext}`, filters: [{ name: f.label, extensions: [f.ext] }] });
  },
  exportPack: (pack, profile, format, out) => call<ExportReport>("export_pack", { pack, profile, format, out }),
  instances: () => invoke<Record<string, InstanceState>>("mcpack_instances"),
  launch: async (pack, profile, { allowMissing = false, askWorlds = false } = {}) =>
    notes(await call("launch", { pack, profile, allow_missing: allowMissing, ask_worlds: askWorlds })),
  async stop(pack, now) {
    await call("stop", { pack, grace_secs: now ? 0 : undefined });
  },
  lastLog: (pack) => invoke<LogPart | null>("mcpack_log", { pack }),
  async screenshot(pack) {
    const { path } = await call<{ path: string }>("screenshot", { pack });
    // Without the preview there is still the file.
    return { path, image: await invoke<string>("mcpack_image", { path }).catch(() => undefined) };
  },
  agent: (pack, method, params = {}) => call("agent_call", { pack, method, params }),
  graph: (source, refresh) => call<ModGraph>("mod_graph", { ...source, refresh: !!refresh, evidence: 3 }),
  usage: (source, mod) => call<Usage>("mod_usage", { ...source, mod, evidence: 25, content: true }),
  usages: (source) => call<UsageRow[]>("mod_usage", { ...source }),
  findContent: (source, find) => call<SearchResult[]>("mod_usage", { ...source, find, limit: 32 }),
  async exportGraph(source, out) {
    await call("mod_graph", { ...source, out });
  },
  runtime: (source, file) => call<RuntimeReport>("runtime_report", { ...source, file }),
  runtimeSample: (pack, profile, seconds) => call<RuntimeReport>("runtime_sample", { pack, profile, seconds }),
  memoryCheck: (pack, profile, seconds) => call<LeakReport>("memory_check", { pack, profile, seconds }),
  async exportRuntime(pack, profile, file, out) {
    await call("runtime_report", { pack, profile, file, out });
  },
  async pickInstance(kind) {
    const r = await tauri().dialog.open(
      kind === "folder"
        ? { title: "Open an instance folder (the one with mods in it)", multiple: false, directory: true }
        : { title: "Open a modpack archive", multiple: false, directory: false, filters: [{ name: "Modpack (.zip, .mrpack)", extensions: ["zip", "mrpack"] }] },
    );
    return typeof r === "string" ? r : null;
  },
  pickSave: (title, defaultName, ext, label) =>
    tauri().dialog.save({ title, defaultPath: `${defaultName}.${ext}`, filters: [{ name: label, extensions: [ext] }] }),
  async activity() {
    const raw = await call<RawActivity[]>("activity", { limit: 300 });
    return raw.map(toActivity);
  },
  getConfig: () => call<GlobalConfig>("config_get"),
  async saveConfig(patch) {
    await call("config_set", { config: patch });
  },

  snapshots: (pack) => call<{ snapshots: Snapshot[]; total: number }>("history_list", { pack, limit: 300 }),
  saveSnapshot: (pack, profile, label, worlds) => call<Snapshot>("history_save", { pack, profile, label, worlds }),
  historyDiff: (pack, from, to, file) => call<HistoryDiff>("history_diff", { pack, from, to, file }),
  restoreSnapshot: (pack, id, what = {}) => call<RestoreReport>("history_restore", { pack, id, ...what }),
  async deleteSnapshots(pack, ids) {
    await call("history_delete", { pack, ids });
  },
  bisect: (pack) => call<Bisect | null>("bisect_status", { pack }),
  // These go on in the launcher; the UI asks how far they are.
  startBisect: (pack, profile, opts) => call<Bisect>("bisect_start", { pack, profile, ...opts, wait: false }),
  answerBisect: (pack, outcome) => call<Bisect>("bisect_answer", { pack, outcome, wait: false }),
  async stopBisect(pack, forget) {
    await call("bisect_stop", { pack, forget: !!forget });
  },
  worlds: (pack, profile) => call<World[]>("worlds", { pack, profile }),
  checkWorlds: (pack, profile, world, without) => call<WorldReport[]>("world_check", { pack, profile, world, without }),
  benchmarks: (pack) => call<Benchmark[]>("benchmark_results", { pack }),
  startBenchmark: (pack, profile, opts) => call<Benchmark>("benchmark_start", { pack, profile, ...opts, wait: false }),
  async stopBenchmark(pack) {
    await call("benchmark_stop", { pack });
  },
  servers: (pack) => call<ServerPlace[]>("servers", { pack }),
  exportServer: (pack, profile, opts) => call<ServerReport>("server_export", { pack, profile, ...opts }),
  async chooseServerMod(pack, mod, on) {
    for (const [key, has] of [["include", on === true], ["exclude", on === false]] as const) {
      const path = `server.${key}`;
      const list = (await call<string[] | null>("pack_get", { pack, path }).catch(() => null)) ?? [];
      const next = list.filter((m) => m.toLowerCase() !== mod.toLowerCase());
      if (has) next.push(mod);
      if (next.length !== list.length || has) await call("pack_set", { pack, path, value: next });
    }
  },
  syncServer: (pack, profile, opts) => call<SyncReport>("server_sync", { pack, profile, ...opts }),
  testServer: (pack, profile, opts) => call<ServerTest>("server_test", { pack, profile, ...opts }),
  async stopServerTest(pack) {
    await call("server_test_stop", { pack });
  },
  sharedSettings: () => call<SharedSettings>("shared_settings"),
  takeSettings: (pack, profile) => call<SharedSettings>("shared_settings", { take_from: pack, profile }),

  async subscribe(fn) {
    await tauri().event.listen<RawEvent>("mcpack://event", (e) => fn(toEvent(e.payload)));
  },
};
