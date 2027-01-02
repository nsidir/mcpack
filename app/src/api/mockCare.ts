// Simulated history, search, worlds, benchmarks and server for the mock backend.
// - "Vanilla Plus" crashes: its search finds Continuity
// - "Create Lite" has a world whose mods are gone, so a launch asks first
// - a search by hand (the player says how it was) waits after every try

import type { Benchmark, Bisect, BisectChange, FileChange, HistoryDiff, ServerMod, ServerPlace, SharedSettings, Snapshot, SyncReport, World, WorldAtRisk, WorldReport } from "./care";
import { type Backend, BackendError, type ContentEntry, type Pack, type Work } from "./types";

export interface Around {
  pack(id: string): Pack;
  content(id: string): ContentEntry[];
  changed(id: string): void;
  /** It does not crash any more. */
  mend(id: string): void;
  work(id: string, work: Work | null): void;
  track<T>(tool: string, packId: string, summary: string, params: unknown, fn: () => Promise<T>): Promise<T>;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const min = 60_000;
const day = 24 * 60 * min;
const start = Date.now();
const id = () => Math.random().toString(16).slice(2, 12).padEnd(10, "0");

const histories: Record<string, Snapshot[]> = {};
const undone: Record<string, FileChange[]> = {};

const FILES: FileChange[] = [
  {
    path: "run/client/config/sodium-options.json", status: "changed",
    keys: [{ key: "quality.weather_quality", from: '"DEFAULT"', to: '"FAST"' }, { key: "performance.chunk_builder_threads", from: "0", to: "4" }],
    hunks: [
      {
        old: 2, new: 2,
        lines: [' "quality": {', '-    "weather_quality": "DEFAULT",', '+    "weather_quality": "FAST",', '     "leaves_quality": "DEFAULT",', '     "enable_vignette": true'],
      },
      { old: 14, new: 14, lines: ['   "performance": {', '-    "chunk_builder_threads": 0,', '+    "chunk_builder_threads": 4,', '     "always_defer_chunk_updates_v2": true,'] },
    ],
  },
  { path: "run/client/options.txt", status: "changed", keys: [{ key: "renderDistance", from: "12", to: "16" }, { key: "key_key.jump", from: "key.keyboard.space", to: "key.mouse.5" }], hunks: [{ old: 31, new: 31, lines: [" maxFps:120", "-renderDistance:12", "+renderDistance:16", " simulationDistance:10"] }] },
  { path: "run/client/config/iris.properties", status: "changed", same_settings: true, hunks: [{ old: 1, new: 1, lines: ["-#Fri Dec 25 11:02:11 CET 2026", "+#Sat Jan 02 09:41:53 CET 2027", " enableShaders=true"] }] },
  { path: "run/client/config/entityculling.json", status: "added" },
];

function history(p: Pack): Snapshot[] {
  if (histories[p.id]) return histories[p.id];
  const base = { minecraft: p.minecraft, loader: p.loader, loader_version: p.loaderVersion, auto: true };
  const played = (ago: number, outcome: "ok" | "crashed") => ({ at_ms: start - ago, profile: p.profiles[0], session: "s-1", outcome });
  const crash = p.id === "vanilla-plus";
  return (histories[p.id] = [
    { ...base, id: id(), at_ms: start - 42 * min, reason: "launch", mods: crash ? 4 : 10, changes: { added: crash ? ["Continuity 3.0.0"] : ["Entity Culling 1.7.2"], updated: crash ? [{ name: "Sodium", from: "0.5.8", to: "0.5.11" }] : [], files: 3 }, played: played(41 * min, crash ? "crashed" : "ok"), worked: !crash, stored: 421_000 },
    { ...base, id: id(), at_ms: start - 48 * min, reason: crash ? "before adding Continuity" : "before adding Entity Culling", mods: crash ? 3 : 9, changes: { files: 1 }, worked: false, stored: 3_900 },
    { ...base, id: id(), at_ms: start - 1.2 * day, reason: "before the long journey", auto: false, mods: crash ? 3 : 9, worlds: [`${p.profiles[0]}/New World`], changes: { files: 0 }, played: played(1.1 * day, "ok"), worked: true, stored: 184_000_000 },
    { ...base, id: id(), at_ms: start - 2 * day, reason: "before updating Sodium", mods: crash ? 3 : 9, changes: { updated: [{ name: "Lithium", from: "0.14.1", to: "0.14.3" }], files: 2 }, played: played(2 * day, "ok"), worked: true, stored: 742_000 },
    { ...base, id: id(), at_ms: start - 9 * day, reason: "launch", mods: 8, changes: { added: ["Fabric API", "Sodium", "Lithium", "Iris Shaders", "Mod Menu", "FerriteCore", "ImmediatelyFast", "Just Enough Items"], files: 12 }, played: played(9 * day, "ok"), worked: true, stored: 9_800_000 },
  ]);
}

const worldsOf = (p: Pack): World[] =>
  p.id === "shader-lab"
    ? []
    : [
        { id: "New World", name: "The long journey", last_played: start - 41 * min, minecraft: p.minecraft, game_mode: "survival", hardcore: false, cheats: false, size: 183_400_000, mods: 58, version: "same" },
        {
          id: "Workshop", name: "Workshop", last_played: start - 21 * day, minecraft: p.minecraft, game_mode: "creative", hardcore: false, cheats: true, size: 41_200_000, mods: 61,
          missing_mods: [{ id: "create", version: "6.0.8" }, { id: "createaddition", version: "1.3.1" }], version: "same",
          risk: "was played with mods that are not installed any more (create, createaddition): what they added to it vanishes when it is opened",
        },
        { id: "old_survival", name: "Old survival", last_played: start - 400 * day, minecraft: "1.16.5", game_mode: "survival", hardcore: true, cheats: false, size: 912_000_000, version: "older", risk: `is from Minecraft 1.16.5 and is converted to ${p.minecraft} when it is opened: it cannot go back after that` },
      ];

function report(p: Pack, w: World, without: string[]): WorldReport {
  const base = { world: w, used: ["Minecraft", "Farmer's Delight"], chunks: 8214, unreadable: 0, ms: 640 };
  const gone = p && without.length > 0 && w.id === "New World";
  if (w.id === "Workshop")
    return {
      ...base, verdict: "loses", message: "“Workshop” would lose 1912 blocks, 84 items, 7 creatures and objects of Create, Create Crafts & Additions for good if it were opened now", chunks: 1120,
      losses: [
        {
          namespace: "create", name: "Create", version: "6.0.8", dimensions: [], total_blocks: 1640, total_items: 71, total_entities: 7,
          blocks: [{ id: "create:shaft", count: 612 }, { id: "create:cogwheel", count: 418 }, { id: "create:andesite_casing", count: 233 }, { id: "create:belt", count: 190 }, { id: "create:mechanical_press", count: 12 }],
          items: [{ id: "create:brass_ingot", count: 48 }, { id: "create:wrench", count: 1 }], entities: [{ id: "create:contraption", count: 7 }],
        },
        { namespace: "createaddition", name: "Create Crafts & Additions", version: "1.3.1", dimensions: [], total_blocks: 272, total_items: 13, total_entities: 0, blocks: [{ id: "createaddition:copper_wire", count: 260 }, { id: "createaddition:tesla_coil", count: 12 }], items: [{ id: "createaddition:capacitor", count: 13 }], entities: [] },
      ],
    };
  if (w.version === "older") return { ...base, verdict: "upgrade", message: `“${w.name}” is from 1.16.5. Minecraft ${p.minecraft} converts it when it is opened, and it cannot go back after that`, losses: [], chunks: 31_402 };
  if (gone)
    return {
      ...base, verdict: "loses", message: `“${w.name}” would lose 312 blocks, 20 items of ${without[0]} for good if it were opened now`,
      losses: [{ namespace: without[0], name: without[0], dimensions: [], total_blocks: 312, total_items: 20, total_entities: 0, blocks: [{ id: `${without[0]}:cabinet`, count: 300 }, { id: `${without[0]}:lamp`, count: 12 }], items: [{ id: `${without[0]}:lamp`, count: 20 }], entities: [] }],
    };
  return { ...base, verdict: "safe", message: `everything in “${w.name}” is known to the installed mods`, losses: [] };
}

/** Worlds for which the player has said that it may go on. */
const told = new Set<string>();
export function mockAtRisk(p: Pack): WorldAtRisk[] {
  if (p.id !== "create-lite" || told.has(p.id)) return [];
  return worldsOf(p).filter((w) => w.missing_mods).map((w) => ({ id: w.id, name: w.name, risk: w.risk!, kept: true }));
}
export const mockToldWorlds = (p: Pack) => void told.add(p.id);

const searches: Record<string, Bisect | undefined> = {};
const benches: Record<string, Benchmark[]> = {};
const places: Record<string, ServerPlace[]> = {};
let shared: SharedSettings = { at_ms: 0, from: "", options: {} };

const CHANGES: BisectChange[] = [
  { name: "Continuity", kind: "added", to: "3.0.0", key: "continuity", files: ["mods/continuity-3.0.0.jar"] },
  { name: "Sodium", kind: "updated", from: "0.5.8", to: "0.5.11", key: "sodium", files: ["mods/sodium-0.5.8.jar", "mods/sodium-0.5.11.jar"] },
  { name: "Lithium", kind: "updated", from: "0.11.1", to: "0.11.2", key: "lithium", files: ["mods/lithium-0.11.1.jar", "mods/lithium-0.11.2.jar"] },
  { name: "config/sodium-options.json", kind: "settings", files: ["config/sodium-options.json"] },
];
/** What is tried, and how it goes. */
const STEPS: [number[], "good" | "bad"][] = [[[0, 1, 2, 3], "bad"], [[], "good"], [[0, 1], "bad"], [[0], "bad"], [[1, 2, 3], "good"]];

function conclude(b: Bisect) {
  b.state = "done";
  b.left = 0;
  b.trying = undefined;
  b.found = { kind: "culprits", units: [0], confirmed: true };
  b.message = "the cause is Continuity: with it the game fails, and everything else works without it";
  b.suggestion = "take it out, or try another version of it";
}

async function search(b: Bisect) {
  while (b.state === "running" && b.tries.length < STEPS.length) {
    const [changes, outcome] = STEPS[b.tries.length];
    b.trying = changes;
    b.left = STEPS.length - b.tries.length;
    const n = b.tries.length + 1;
    b.message = !changes.length ? `try ${n}: everything as it was when it worked` : changes.length === b.changes.length ? `try ${n}: all ${changes.length} changes` : `try ${n}: ${changes.length} of ${b.changes.length} changes, about ${b.left} more to go`;
    await sleep(2200);
    if (b.state !== "running") return;
    if (b.options.manual) {
      b.state = "waiting";
      b.message += ". Look whether the problem is there, and say so";
      return;
    }
    b.tries.push({ changes, outcome, detail: outcome === "good" ? "it works" : "crashed: a class of Cloth Config is missing", took_ms: 2200 + changes.length * 9000 });
  }
  if (b.state === "running") conclude(b);
}

async function measure(b: Benchmark, rows: Benchmark["rows"]) {
  for (const r of rows) {
    await sleep(1800);
    if (b.state !== "running") return;
    b.rows.push(r);
    b.message = b.rows.length < rows.length ? `${rows[b.rows.length].file} (${b.rows.length + 1} of ${rows.length})` : "the game without packs once more";
  }
  await sleep(900);
  Object.assign(b, { state: "done", message: `${b.rows.length} measured`, noise: 0.021 });
}

/** What the player has decided about them. */
const chosen: Record<string, boolean | undefined> = {};
const SERVER_MODS: [string, boolean, string, boolean][] = [
  ["Lithium", true, "Modrinth says that servers use it", false],
  ["FerriteCore", true, "its own description says that servers need it", false],
  ["Just Enough Items", true, "nobody says for sure", true],
  ["Sodium", false, "only players need it, says its own description", false],
  ["Iris Shaders", false, "only players need it, says its own description", false],
  ["Mod Menu", false, "only players need it, says its own description", false],
  ["ImmediatelyFast", false, "Modrinth says that only players need it", false],
  ["Entity Culling", false, "Modrinth says that only players need it", false],
];

export function mockCare(a: Around) {
  const plan = (target: string, dry_run: boolean, first: boolean): SyncReport => ({
    target, dry_run,
    push: first ? ["mods/lithium-0.14.3.jar", "mods/ferrite-core-7.0.2.jar", "mods/jei-19.21.0.247.jar", "config/lithium.properties"] : ["mods/lithium-0.14.3.jar"],
    pull: first ? [] : ["config/jei/jei-common.toml"], delete_there: first ? [] : ["mods/lithium-0.14.1.jar"], delete_here: [], conflicts: first ? [] : ["config/lithium.properties"],
    waiting: [], extra_mods: first ? [] : ["mods/luckperms-5.4.jar"], same: first ? 0 : 23,
    message: first ? "4 to the server" : "1 to the server, 1 from it, 1 deleted there; 1 changed on both sides",
  });
  const added = (c: ContentEntry) => ({ key: c.key, name: c.name, version: c.version, file: `${c.slug}-${c.version}.jar`, kind: c.kind });

  const care = {
    async snapshots(packId) {
      await sleep(80);
      const all = history(a.pack(packId));
      return { snapshots: all.map((s) => ({ ...s })), total: all.length };
    },
    saveSnapshot: (packId, profile, label, worlds) =>
      a.track("history_save", packId, `Keep “${label}” in the history`, { label, worlds }, async () => {
        await sleep(worlds.length ? 1500 : 300);
        const p = a.pack(packId);
        const s: Snapshot = {
          id: id(), at_ms: Date.now(), reason: label || "saved by hand", auto: false, minecraft: p.minecraft, loader: p.loader, loader_version: p.loaderVersion,
          mods: a.content(packId).filter((c) => c.kind === "mod").length, worlds: worlds.length ? worlds.map((w) => `${profile}/${w}`) : undefined, changes: { files: 0 }, worked: false, stored: worlds.length * 120_000_000 + 2100,
        };
        history(p).unshift(s);
        return s;
      }),
    async historyDiff(packId, from, to, file): Promise<HistoryDiff> {
      await sleep(180);
      const all = history(a.pack(packId));
      const at = all.findIndex((s) => s.id === from);
      const quiet = to === "now" && at === 0;
      const entry = a.content(packId).find((c) => c.slug === (packId === "vanilla-plus" ? "continuity" : "entityculling"));
      const files = (undone[packId] ?? FILES).filter((f) => !file || f.path.includes(file));
      return { from, to, added: quiet || !entry ? [] : [added(entry)], removed: [], updated: quiet || at < 2 ? [] : [{ name: "Sodium", from: "0.6.4", to: "0.6.5" }], files: quiet ? files.slice(1, 2) : files };
    },
    restoreSnapshot: (packId, snapshot, what = {}) =>
      a.track("history_restore", packId, "Go back to a snapshot", { id: snapshot, ...what }, async () => {
        await sleep(900);
        const p = a.pack(packId);
        const all = history(p);
        const s = all.find((x) => x.id === snapshot);
        if (!s) throw new BackendError("not_found", `not found: snapshot '${snapshot}'`);
        const undo: Snapshot = { ...all[0], id: id(), at_ms: Date.now(), reason: `before going back to “${s.reason}”`, auto: true, changes: { files: 0 }, worlds: undefined, stored: 0, played: undefined, worked: false };
        all.unshift(undo);
        undone[packId] = what.only?.length ? (undone[packId] ?? FILES).filter((f) => !what.only!.includes(f.path)) : [];
        if (!what.only?.length) a.mend(packId);
        a.changed(packId);
        return { undo: undo.id, written: what.only ?? ["pack.toml", "pack.lock", "run/client/options.txt"], removed: [], warnings: [] };
      }),
    deleteSnapshots: (packId, ids) =>
      a.track("history_delete", packId, "Delete snapshots", { ids }, async () => {
        histories[packId] = history(a.pack(packId)).filter((s) => !ids.includes(s.id));
      }),

    async bisect(packId) {
      const b = searches[packId];
      return b ? structuredClone(b) : null;
    },
    startBisect: (packId, profile, o) =>
      a.track("bisect_start", packId, "Search for what breaks the game", o, async () => {
        await sleep(500);
        let b = searches[packId];
        if (b && o.resume && b.state === "stopped") b.state = "running";
        else {
          const none = o.good === "none";
          b = {
            profile, started_ms: Date.now(), options: { manual: !!o.manual, enter_world: !!o.enter_world, world: o.world ?? null }, base: none ? undefined : history(a.pack(packId)).find((s) => s.worked)?.id,
            changes: none ? CHANGES.filter((c) => c.key).map((c) => ({ ...c, kind: "mod", from: undefined })) : CHANGES, tries: [], state: "running", left: STEPS.length, message: "making a copy of the pack",
          };
          searches[packId] = b;
        }
        void search(b);
        return structuredClone(b);
      }),
    async answerBisect(packId, outcome) {
      const b = searches[packId];
      if (b?.state !== "waiting") throw new BackendError("invalid", "invalid input: no try is waiting for an answer");
      b.tries.push({ changes: b.trying ?? [], outcome, detail: "you said so", took_ms: 64_000 });
      b.state = "running";
      void search(b);
      return structuredClone(b);
    },
    async stopBisect(packId, forget) {
      const b = searches[packId];
      if (forget || !b) delete searches[packId];
      else Object.assign(b, { state: "stopped", message: "stopped; it can go on where it was", trying: undefined });
    },

    async worlds(packId) {
      await sleep(120);
      return worldsOf(a.pack(packId));
    },
    async checkWorlds(packId, _profile, world, without = []) {
      await sleep(1400);
      const p = a.pack(packId);
      return worldsOf(p).filter((w) => !world || w.id === world).map((w) => report(p, w, without));
    },

    async benchmarks(packId) {
      return structuredClone(benches[packId] ?? []);
    },
    startBenchmark: (packId, profile, o) =>
      a.track("benchmark_start", packId, "Benchmark shaders and resource packs", o, async () => {
        await sleep(400);
        const p = a.pack(packId);
        const packs = a.content(packId).filter((c) => c.kind === "shaderpack" || c.kind === "resourcepack");
        if (!packs.length) throw new BackendError("not_found", "not found: shader packs or resource packs in this pack");
        const rows: Benchmark["rows"] = [
          { file: "", kind: "none", fps: 187.4, low: 121.2, median_ms: 5.1, p99_ms: 8.3, vram_mb: 2140 },
          ...packs.map((c, i) =>
            c.kind === "shaderpack"
              ? { file: `${c.name}.zip`, kind: "shaderpack" as const, fps: 71.9 - i * 9, low: 48.3 - i * 7, median_ms: 13.6 + i, p99_ms: 20.9 + i * 4, vram_mb: 3710, more_vram_mb: 1570, change: -0.616 - i * 0.05 }
              : { file: `${c.name}.zip`, kind: "resourcepack" as const, fps: 181.8, low: 117.9, median_ms: 5.3, p99_ms: 8.6, vram_mb: 2390, more_vram_mb: 250, change: -0.03 },
          ),
        ];
        const b: Benchmark = {
          at_ms: Date.now(), profile, state: "running", message: "starting the game", minecraft: p.minecraft, loader: p.loader, gpu: "NVIDIA GeForce RTX 3060/PCIe/SSE2", width: 1280, height: 720, render_distance: "12",
          seconds: o.seconds ?? 15, rows: [], planned: rows.length,
        };
        (benches[packId] ??= []).unshift(b);
        void measure(b, rows);
        return structuredClone(b);
      }),
    async stopBenchmark(packId) {
      const b = benches[packId]?.[0];
      if (b?.state === "running") Object.assign(b, { state: "stopped", message: "stopped" });
    },

    servers: async (packId) => places[packId] ?? [],
    exportServer: (packId, profile, o) =>
      a.track("server_export", packId, "server export", o, async () => {
        await sleep(1100);
        const p = a.pack(packId);
        const target = `${p.path}\\server`;
        places[packId] = [{ target, profile, at_ms: Date.now(), files: 24 }, ...(places[packId] ?? []).filter((x) => x.target !== target)];
        const mods: ServerMod[] = SERVER_MODS.map(([name, on_server, why, unsure]) => {
          const slug = name.toLowerCase().replace(/\W+/g, "-");
          const set = chosen[slug];
          return set == null ? { id: slug, file: `${slug}.jar`, name, on_server, why, unsure } : { id: slug, file: `${slug}.jar`, name, on_server: set, why: set ? "pack.toml says so" : "pack.toml leaves it out", unsure: false, set: true };
        });
        return { path: target, minecraft: p.minecraft, loader: p.loader, java: 21, mods, eula: !!o.accept_eula, sync: plan(target, false, true) };
      }),
    async chooseServerMod(_packId, mod, on) {
      chosen[mod] = on ?? undefined;
    },
    syncServer: (packId, profile, o) =>
      a.track("server_sync", packId, o.dry_run ? "Compare with the server" : "Sync with the server", o, async () => {
        const target = o.target || places[packId]?.[0]?.target;
        if (!target) throw new BackendError("invalid", "invalid input: where is the server? Give a folder, or user@host:/folder");
        await sleep(1300);
        const known = places[packId]?.some((x) => x.target === target);
        if (!known && !o.setup) throw new BackendError("not_found", `not found: a server in ${target}: the folder does not exist. With “Set it up” mcpack puts one there`);
        const r = plan(target, !!o.dry_run, !known);
        if (o.prefer) (o.prefer === "pack" ? r.push : r.pull).push(...r.conflicts.splice(0));
        if (!o.dry_run) places[packId] = [{ target, profile, at_ms: Date.now(), files: 24 }, ...(places[packId] ?? []).filter((x) => x.target !== target)];
        return r;
      }),
    testServer: (packId, _profile, o) =>
      a.track("server_test", packId, "server test", o, async () => {
        for (const detail of ["getting the server of the game", "starting the server with 3 mods", "loading the world"]) {
          a.work(packId, { tool: "server_test", phase: "server", detail });
          await sleep(1200);
        }
        a.work(packId, null);
        return { ok: true, message: "the server starts", rounds: [...(o.fix ? [{ ok: false, detail: "Just Enough Items asked for a part of the game that a server does not have", left_out: ["jei"] }] : []), { ok: true, detail: "players could join after 31 s" }], log_tail: ["[Server thread/INFO]: Done (22.898s)! For help, type \"help\""], ready_after_ms: 31_000 };
      }),
    async stopServerTest() {},
    sharedSettings: async () => shared,
    async takeSettings(packId) {
      await sleep(200);
      return (shared = { at_ms: Date.now(), from: a.pack(packId).name, options: { "key_key.jump": "key.mouse.5", soundCategory_music: "0.4", lang: "en_us", mouseSensitivity: "0.42" } });
    },
  } satisfies Partial<Backend>;
  return care;
}
