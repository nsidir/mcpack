// Simulated backend: the whole UI runs in a plain browser tab. It behaves like the real thing: async
// calls, pushed events, stable error codes, and an activity record for every action. To see what
// goes wrong with real packs as well:
// - importing a pack gives one with a file to download by hand, which the launch then asks for
// - "Vanilla Plus" crashes until "Find and fix" has been used on it
// - "Shader Lab" takes a while to save and close
// - "Create Lite" has a world that the next game would change for good, which the launch asks about
// - "Old Server Pack" cannot be read; with #fail in the address the launcher does not start at first

import {
  type ActivityEvent,
  type AgentStatus,
  type Backend,
  type BackendEvent,
  BackendError,
  type ContentEntry,
  type ContentKind,
  type GlobalConfig,
  type InstanceState,
  type ManualFile,
  type Pack,
  type PackDetails,
  type SearchHit,
  type WatchEvent,
} from "./types";
import type { Problem } from "./insight";
import type { LogLevel, RawLine } from "./log";
import { mockAtRisk, mockCare, mockToldWorlds } from "./mockCare";
import { mockFind, mockGraph, mockLeak, mockRuntime, mockUsage, mockUsages } from "./mockInsight";

const listeners = new Set<(e: BackendEvent) => void>();
const emit = (e: BackendEvent) => listeners.forEach((f) => f(e));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
/** Packs whose objects were counted before (a second count can compare). */
const counted = new Set<string>();
let seq = 0;
const uid = () => `a${(seq++).toString(36)}${Math.random().toString(36).slice(2, 6)}`;

// ---------------------------------------------------------------- seed data

const packs: Pack[] = [
  {
    id: "create-lite",
    name: "Create Lite",
    path: "C:\\packs\\create-lite",
    minecraft: "1.21.1",
    loader: "fabric",
    loaderVersion: "0.16.9",
    profiles: ["client", "test"],
    lock: "synced",
    watch: true,
  },
  {
    id: "vanilla-plus",
    name: "Vanilla Plus",
    path: "C:\\packs\\vanilla-plus",
    minecraft: "1.20.1",
    loader: "fabric",
    loaderVersion: "0.16.9",
    profiles: ["client"],
    lock: "stale",
    watch: false,
  },
  {
    id: "shader-lab",
    name: "Shader Lab",
    path: "C:\\packs\\shader-lab",
    minecraft: "1.21.1",
    loader: "fabric",
    loaderVersion: "0.16.9",
    profiles: ["client", "bench"],
    lock: "synced",
    watch: false,
  },
  {
    id: "old-server",
    name: "old-server-pack",
    path: "C:\\packs\\old-server-pack",
    minecraft: "",
    loader: "vanilla",
    loaderVersion: "",
    profiles: [],
    lock: "stale",
    watch: false,
    error: "toml parse error: TOML parse error at line 3, column 13\n  |\n3 | minecraft = 1.20.1\n  |             ^^^^^^\ninvalid float",
  },
];

/** Entries with a newer version. */
const newer: Record<string, string> = { sodium: "0.6.6", "xaeros-minimap": "24.7.0" };
const memory: Record<string, number | undefined> = {};
/** Packs that miss a file which only a person can download. */
const missing = new Map<string, ManualFile[]>();
/** Packs that do not start as they are. */
const broken = new Set(["vanilla-plus"]);

const details = (packId: string): PackDetails => ({
  content: (content[packId] ?? []).map((c) => ({ ...c, filename: `${c.slug === "ferrite-core" ? "ferritecore" : c.slug}-1.0.0.jar` })),
  memory: { set: memory[packId], automatic: (content[packId]?.length ?? 0) > 40 ? 6144 : 4096, computer: 16_310 },
});

const e = (
  slug: string,
  name: string,
  version: string,
  size: number,
  o: Partial<ContentEntry> = {},
): ContentEntry => ({
  key: slug,
  slug,
  name,
  version,
  size,
  kind: "mod",
  source: "modrinth",
  dependency: false,
  ...o,
});

const content: Record<string, ContentEntry[]> = {
  "create-lite": [
    e("fabric-api", "Fabric API", "0.115.0+1.21.1", 2_310_000, { dependency: true }),
    e("sodium", "Sodium", "0.6.5", 1_240_000, { deps: ["fabric-api"] }),
    e("lithium", "Lithium", "0.14.3", 720_000),
    e("iris", "Iris Shaders", "1.8.1", 2_870_000),
    e("modmenu", "Mod Menu", "11.0.3", 790_000),
    e("ferrite-core", "FerriteCore", "7.0.2", 130_000),
    e("immediatelyfast", "ImmediatelyFast", "1.3.3", 610_000),
    e("entityculling", "Entity Culling", "1.7.2", 240_000),
    e("jei", "Just Enough Items", "19.21.0.247", 1_120_000, { source: "curseforge" }),
    e("xaeros-minimap", "Xaero's Minimap", "24.6.1", 980_000, { source: "curseforge" }),
    e("faithful-32x", "Faithful 32x", "1.21.1-r4", 18_400_000, { kind: "resourcepack" }),
    e("complementary-reimagined", "Complementary Reimagined", "5.4", 640_000, { kind: "shaderpack" }),
  ],
  "vanilla-plus": [
    e("fabric-api", "Fabric API", "0.92.2+1.20.1", 2_100_000, { dependency: true }),
    e("sodium", "Sodium", "0.5.11", 1_010_000),
    e("lithium", "Lithium", "0.11.2", 640_000),
    e("continuity", "Continuity", "3.0.0", 410_000),
    e("terralith", "Terralith", "2.5.4", 3_200_000, { kind: "datapack" }),
  ],
  "shader-lab": [
    e("fabric-api", "Fabric API", "0.115.0+1.21.1", 2_310_000, { dependency: true }),
    e("sodium", "Sodium", "0.6.6", 1_250_000),
    e("iris", "Iris Shaders", "1.8.1", 2_870_000),
    e("complementary-reimagined", "Complementary Reimagined", "5.4", 640_000, { kind: "shaderpack" }),
    e("bsl-shaders", "BSL Shaders", "8.4.01", 520_000, { kind: "shaderpack" }),
  ],
};

const h = (
  slug: string,
  name: string,
  description: string,
  downloads: number,
  latest: string,
  o: Partial<SearchHit> = {},
): SearchHit => {
  const hit: SearchHit = { slug, name, description, downloads, latest, kind: "mod", source: "modrinth", author: "someone", ...o };
  hit.url = hit.source === "modrinth" ? `https://modrinth.com/project/${slug}` : `https://www.curseforge.com/minecraft/mc-mods/${slug}`;
  return hit;
};

const catalog: SearchHit[] = [
  h("sodium", "Sodium", "The fastest rendering optimization mod for Minecraft.", 98_400_000, "0.6.6"),
  h("lithium", "Lithium", "General-purpose optimization of game physics, AI and ticking.", 61_200_000, "0.14.3"),
  h("iris", "Iris Shaders", "Modern shader pack loader, compatible with existing packs.", 74_900_000, "1.8.1"),
  h("create-fabric", "Create Fabric", "Aesthetic technology that falls short of magic.", 22_100_000, "6.0.8"),
  h("modmenu", "Mod Menu", "Adds a screen to view and configure installed mods.", 70_300_000, "11.0.3"),
  h("worldedit", "WorldEdit", "In-game map editor for building and automation.", 12_700_000, "7.3.9"),
  h("carpet", "Carpet", "Take full control over what matters in vanilla mechanics.", 9_800_000, "1.4.147"),
  h("appleskin", "AppleSkin", "Food and hunger related HUD improvements.", 31_500_000, "3.0.6"),
  h("jei", "Just Enough Items", "View items and recipes.", 310_000_000, "19.21.0.247", { source: "curseforge" }),
  h("xaeros-world-map", "Xaero's World Map", "Self-writing full screen world map.", 140_000_000, "1.39.2", { source: "curseforge" }),
  h("faithful-32x", "Faithful 32x", "Vanilla textures at double the resolution.", 14_200_000, "1.21.1-r4", { kind: "resourcepack" }),
  h("fresh-animations", "Fresh Animations", "Animated, more expressive mobs.", 19_600_000, "1.9.2", { kind: "resourcepack" }),
  h("complementary-reimagined", "Complementary Reimagined", "Vanilla-faithful shaders with strong performance.", 27_300_000, "5.4", { kind: "shaderpack" }),
  h("bsl-shaders", "BSL Shaders", "Bright, colourful shader pack with deep customisation.", 18_900_000, "8.4.01", { kind: "shaderpack" }),
  h("terralith", "Terralith", "Overworld overhaul with nearly 100 new biomes.", 16_400_000, "2.5.8", { kind: "datapack" }),
];

let config: GlobalConfig = {
  curseforge_api_key: null,
  username: "Player",
  download_concurrency: 24,
  java_path: null,
  history_limit: 40,
  share_settings: false,
};

const now = Date.now();
const min = 60_000;
const activity: ActivityEvent[] = [
  {
    id: uid(), t: now - 2 * min, origin: "mcp", client: "claude-code", tool: "stop", packId: "create-lite",
    summary: "Stopped session client", status: "ok", durationMs: 412,
    params: { pack: "C:\\packs\\create-lite", profile: "client" }, result: { exit_code: 0 },
  },
  {
    id: uid(), t: now - 3 * min, origin: "mcp", client: "claude-code", tool: "screenshot", packId: "create-lite",
    summary: "Captured after-reload.png", status: "ok", durationMs: 188,
    params: { name: "after-reload" }, result: { path: "C:\\packs\\create-lite\\run\\client\\screenshots\\after-reload.png" },
  },
  {
    id: uid(), t: now - 4 * min, origin: "mcp", client: "claude-code", tool: "game_command", packId: "create-lite",
    summary: "/time set noon", status: "ok", durationMs: 36,
    params: { command: "time set noon" }, result: { output: ["Set the time to 6000"] },
  },
  {
    id: uid(), t: now - 5 * min, origin: "mcp", client: "claude-code", tool: "create_world", packId: "create-lite",
    summary: "Created flat creative world mcpack-test", status: "ok", durationMs: 6240,
    params: { level_id: "mcpack-test", flat: true, game_mode: "creative" }, result: { ok: true },
  },
  {
    id: uid(), t: now - 6 * min, origin: "mcp", client: "claude-code", tool: "launch", packId: "create-lite",
    summary: "Launched profile client", status: "ok", durationMs: 21_480,
    params: { pack: "C:\\packs\\create-lite", profile: "client" }, result: { pid: 18244, agent_port: 51877 },
  },
  {
    id: uid(), t: now - 8 * min, origin: "mcp", client: "claude-code", tool: "pack_add", packId: "create-lite",
    summary: "optifine — no project with that slug", status: "error", durationMs: 640, errorCode: "not_found",
    params: { slug: "optifine", source: "modrinth" },
    result: { error: { code: "not_found", message: "not found: modrinth project 'optifine'" } },
  },
  {
    id: uid(), t: now - 9 * min, origin: "mcp", client: "claude-code", tool: "pack_add", packId: "create-lite",
    summary: "Added entityculling 1.7.2", status: "ok", durationMs: 910,
    params: { slug: "entityculling", source: "modrinth" }, result: { version: "1.7.2", dependencies: [] },
  },
  {
    id: uid(), t: now - 47 * min, origin: "cli", tool: "sync", packId: "shader-lab",
    summary: "Synced 5 files into run/client", status: "ok", durationMs: 3110,
    params: { profile: "client" }, result: { linked: 5, removed: 0 },
  },
  {
    id: uid(), t: now - 26 * 60 * min, origin: "mcp", client: "claude-code", tool: "smoke_test", packId: "vanilla-plus",
    summary: "Game exited before the agent connected", status: "error", durationMs: 48_300, errorCode: "launch",
    params: { profile: "client", timeout_secs: 180 },
    result: { error: { code: "launch", message: "launch failed: process exited with code 1 (see logs)" } },
  },
];

// ---------------------------------------------------------------- sessions

interface Session {
  state: InstanceState;
  agent: AgentStatus | null;
  token: number;
  ticker?: number;
  lines: RawLine[];
}
const sessions = new Map<string, Session>();
const session = (packId: string): Session => {
  let s = sessions.get(packId);
  if (!s) {
    const pack = findPack(packId);
    s = { state: { status: "stopped", profile: pack.profiles[0] }, agent: null, token: 0, lines: [] };
    sessions.set(packId, s);
  }
  return s;
};

function findPack(packId: string): Pack {
  const p = packs.find((x) => x.id === packId);
  if (!p) throw new BackendError("not_found", `not found: pack '${packId}'`);
  return p;
}

function log(packId: string, level: LogLevel, source: string, text: string) {
  const s = session(packId);
  const clock = new Date().toLocaleTimeString([], { hour12: false });
  const lines = text.split("\n").map((l, i) => ({ seq: s.lines.length + i, text: source === "mcpack" ? `[mcpack] ${l}` : i ? l : `[${clock}] [${source}/${level.toUpperCase()}]: ${l}` }));
  s.lines.push(...lines);
  if (s.state.session) emit({ type: "log", packId, session: s.state.session, t: Date.now(), lines });
}

function setState(packId: string, patch: Partial<InstanceState>) {
  const s = session(packId);
  s.state = { ...s.state, ...patch };
  emit({ type: "instance", packId, state: s.state });
}

function record(ev: Omit<ActivityEvent, "id" | "t"> & { id?: string }): ActivityEvent {
  const full: ActivityEvent = { id: ev.id ?? uid(), t: Date.now(), ...ev };
  const i = activity.findIndex((a) => a.id === full.id);
  if (i >= 0) {
    full.t = activity[i].t;
    activity[i] = full;
  } else activity.unshift(full);
  emit({ type: "activity", event: full });
  return full;
}

/** Run an action and mirror it into the activity log, the way the core reports tool calls. */
async function track<T>(
  tool: string,
  packId: string | undefined,
  summary: string,
  params: unknown,
  fn: () => Promise<T>,
  done?: (r: T) => string,
): Promise<T> {
  const started = performance.now();
  const base = { origin: "app" as const, tool, packId, params };
  const ev = record({ ...base, summary, status: "running" });
  try {
    const result = await fn();
    record({
      ...base, id: ev.id, status: "ok", result: result ?? { ok: true },
      summary: done ? done(result) : summary, durationMs: Math.round(performance.now() - started),
    });
    return result;
  } catch (err) {
    const be = err instanceof BackendError ? err : new BackendError("other", String(err));
    record({
      ...base, id: ev.id, status: "error", summary: be.message, errorCode: be.code,
      result: { error: { code: be.code, message: be.message } },
      durationMs: Math.round(performance.now() - started),
    });
    throw be;
  }
}

async function runLaunch(pack: Pack, profile: string) {
  const s = session(pack.id);
  const token = ++s.token;
  const alive = () => s.token === token;
  const id = pack.id;
  const items = content[id]?.length ?? 0;

  s.lines = [];
  setState(id, { status: "preparing", profile, session: `s-${token}-${id}`, phase: "resolve", progress: undefined, detail: "Checking pack.lock", exit: undefined, problem: undefined });
  log(id, "info", "mcpack", `Launching ${pack.name} (${profile}) — Minecraft ${pack.minecraft}, Fabric ${pack.loaderVersion}`);
  await sleep(600);
  if (!alive()) return;
  log(id, "info", "mcpack", `Lockfile up to date: ${items} entries`);

  const total = 412;
  for (let i = 0; i <= 20; i++) {
    if (!alive()) return;
    setState(id, { phase: "download", progress: i / 20, detail: `${Math.round((i / 20) * total)} / ${total} files` });
    await sleep(90);
  }
  log(id, "info", "mcpack", `Verified ${total} files (libraries, assets, ${items} pack files)`);

  setState(id, { phase: "java", progress: undefined, detail: "Java 21 (Mojang runtime)" });
  await sleep(500);
  if (!alive()) return;
  log(id, "info", "mcpack", "Using Java 21.0.5 from cache/java/java-runtime-delta");

  setState(id, { phase: "launch", detail: "Starting Minecraft", pid: 10_000 + Math.floor(Math.random() * 20_000), startedAt: Date.now(), hotswapPort: pack.hotswap ? 5005 : undefined });
  const boot: [LogLevel, string, string][] = [
    ["info", "main", `Loading Minecraft ${pack.minecraft} with Fabric Loader ${pack.loaderVersion}`],
    ["info", "main", `Loading ${items + 48} mods`],
    ["warn", "main", "Mod 'sodium' recommends a newer version of 'fabric-api'"],
    ["info", "main", "SpongePowered MIXIN Subsystem Version=0.8.7"],
    ["info", "Render thread", `Setting user: ${config.username}`],
    ["info", "Render thread", "Backend library: LWJGL version 3.3.3"],
    ["info", "Render thread", "OpenGL 4.6 — reloading ResourceManager: vanilla, fabric"],
    ["info", "Render thread", "Sound engine started"],
    ["info", "Render thread", "Created: 1024x512x4 minecraft:textures/atlas/blocks.png-atlas"],
  ];
  for (const [lvl, src, text] of boot) {
    await sleep(210);
    if (!alive()) return;
    log(id, lvl, src, text);
  }

  const port = 49_152 + Math.floor(Math.random() * 10_000);
  setState(id, { phase: "agent", detail: "Loading the mods" });
  await sleep(3500);
  if (!alive()) return;
  if (broken.has(id)) {
    log(id, "error", "main", "Reported exception thrown!\njava.lang.NoClassDefFoundError: me/shedaniel/clothconfig2/api/ConfigBuilder\n\tat com.example.continuity.ConfigScreen.build(ConfigScreen.java:42)\n\tat net.minecraft.client.main.Main.main(Main.java:214)\nCaused by: java.lang.ClassNotFoundException: me.shedaniel.clothconfig2.api.ConfigBuilder");
    return endSession(id, 1);
  }
  log(id, "info", "mcpack", `agent is listening on 127.0.0.1:${port}`);

  s.agent = {
    minecraft: pack.minecraft,
    mods_loaded: items + 48,
    screen: "net.minecraft.client.gui.screens.TitleScreen",
    screen_title: "Title Screen",
    title_screen: true,
    loading: false,
    in_world: false,
    singleplayer: false,
    fps: 60,
  };
  setState(id, { status: "running", phase: undefined, progress: undefined, detail: undefined, agentPort: port });
  emit({ type: "agent", packId: id, status: s.agent });

  s.ticker = window.setInterval(() => {
    if (!s.agent) return;
    const a = { ...s.agent, fps: (s.agent.in_world ? 138 : 60) + Math.round((Math.random() - 0.5) * 8) };
    if (a.position) a.position = { ...a.position, x: a.position.x + (Math.random() - 0.5) * 0.4, z: a.position.z + (Math.random() - 0.5) * 0.4 };
    s.agent = a;
    emit({ type: "agent", packId: id, status: a });
  }, 1000);
}

function endSession(packId: string, exitCode: number) {
  const s = session(packId);
  s.token++;
  if (s.ticker) clearInterval(s.ticker);
  s.ticker = undefined;
  s.agent = null;
  if (s.state.pid != null) log(packId, "info", "mcpack", `the game ended with code ${exitCode}`);
  setState(packId, {
    status: exitCode ? "crashed" : "stopped", phase: undefined, progress: undefined, detail: undefined, pid: undefined, agentPort: undefined, hotswapPort: undefined, startedAt: undefined,
    exit: s.state.pid != null ? `with code ${exitCode}` : undefined,
  });
  emit({ type: "agent", packId, status: null });
}

function requireAgent(packId: string): AgentStatus {
  const a = session(packId).agent;
  if (!a) throw new BackendError("agent", "agent error: no running session for this pack");
  return a;
}

const COMMANDS: Partial<Record<string, (args: string) => string>> = {
  time: (a) => `Set the time to ${{ day: 1000, noon: 6000, night: 13000, midnight: 18000 }[a.split(" ")[1]] ?? a.split(" ")[1] ?? 0}`,
  gamemode: (a) => `Set own game mode to ${a.charAt(0).toUpperCase() + a.slice(1)} Mode`,
  weather: (a) => `Set the weather to ${a}`,
  say: (a) => `[${config.username}] ${a}`,
  list: () => `There are 1 of a max of 8 players online: ${config.username}`,
  seed: () => "Seed: [-4172144997902289642]",
  give: (a) => `Gave 1 [${a.split(" ")[1] ?? "item"}] to ${config.username}`,
  tp: (a) => `Teleported ${config.username} to ${a}`,
  setblock: (a) => `Changed the block at ${a.split(" ").slice(0, 3).join(", ")}`,
  fill: () => "Successfully filled 64 block(s)",
  summon: (a) => `Summoned new ${a.split(" ")[0].replace("minecraft:", "")}`,
  kill: () => "Killed 3 entities",
  reload: () => "Reloading!",
};

function drawScreenshot(a: AgentStatus): string {
  const c = document.createElement("canvas");
  c.width = 480;
  c.height = 270;
  const g = c.getContext("2d")!;
  if (!a.in_world) {
    g.fillStyle = "#1b1410";
    g.fillRect(0, 0, 480, 270);
    for (let y = 0; y < 270; y += 30) for (let x = 0; x < 480; x += 30) {
      g.fillStyle = (x + y) % 60 ? "#2a1f18" : "#33261d";
      g.fillRect(x, y, 29, 29);
    }
    g.fillStyle = "rgba(0,0,0,.45)";
    g.fillRect(0, 0, 480, 270);
    g.fillStyle = "#d8d8d8";
    for (let i = 0; i < 3; i++) g.fillRect(150, 120 + i * 34, 180, 24);
    return c.toDataURL("image/png");
  }
  const sky = g.createLinearGradient(0, 0, 0, 170);
  sky.addColorStop(0, "#6aa7ee");
  sky.addColorStop(1, "#b8d7f5");
  g.fillStyle = sky;
  g.fillRect(0, 0, 480, 270);
  const B = 15;
  for (let x = 0; x < 480; x += B) {
    const hgt = 150 + Math.round((Math.sin(x / 70) * 22 + Math.sin(x / 23) * 8) / B) * B;
    for (let y = hgt; y < 270; y += B) {
      const d = (y - hgt) / B;
      g.fillStyle = d === 0 ? ((x / B) % 2 ? "#5fa043" : "#69ad4a") : d < 4 ? ((x / B + d) % 2 ? "#7a5536" : "#84603e") : (x / B + d) % 3 ? "#7b7b7b" : "#868686";
      g.fillRect(x, y, B, B);
    }
  }
  g.fillStyle = "#fff";
  g.fillRect(238, 133, 4, 4);
  return c.toDataURL("image/png");
}

// ------------------------------------------------------------- hot reload

const watchTimers = new Map<string, number>();
let watchSeq = 0;
let scenario = 0;

function watchEvent(pack: Pack, paths: string[], patch: Partial<WatchEvent>) {
  const event: WatchEvent = { seq: ++watchSeq, at_ms: Date.now(), pack: pack.id, profile: session(pack.id).state.profile, paths, action: "synced", ...patch };
  emit({ type: "watch", packId: pack.id, event });
}

/** Cycle through the kinds of change a real watcher reports. */
function simulateChange(pack: Pack) {
  const running = session(pack.id).state.status === "running";
  const step = scenario++ % 3;
  const restart = (reasons: string[], paths: string[], extra: Partial<WatchEvent> = {}) =>
    watchEvent(pack, paths, pack.restartPolicy === "auto" ? { action: "restarted", restart_reasons: reasons, ...extra } : { action: "restart_needed", restart_reasons: reasons, ...extra });
  if (step === 0) {
    const paths = ["overrides/resourcepacks/ui-tweaks/assets/minecraft/textures/gui/widgets.png"];
    watchEvent(pack, paths, { action: "applying" });
    setTimeout(() => watchEvent(pack, paths, running ? { action: "live_reload", live_actions: ["reload_resources"] } : { action: "synced" }), 900);
  } else if (step === 1) {
    const paths = ["C:\\dev\\my-mod\\build\\libs\\my-mod-0.1.0.jar"];
    if (!running) return watchEvent(pack, paths, { action: "synced", sync: { updated: ["my-mod 0.1.0"] } });
    if (pack.hotswap)
      return watchEvent(pack, paths, {
        action: "hotswapped",
        hotswap: { mods: ["my-mod 0.1.0"], classes: ["com.example.mymod.TickHandler", "com.example.mymod.Config"], not_loaded: [] },
      });
    restart(["mods changed: my-mod 0.1.0"], paths);
  } else {
    const paths = ["overrides/config/sodium-options.json"];
    if (!running) return watchEvent(pack, paths, { action: "synced", sync: { config_changed: ["config/sodium-options.json"] } });
    restart(["configs changed: config/sodium-options.json (most mods read configs at startup; set dev.config_reload = \"resources\" for mods that reload them)"], paths);
  }
}

// ---------------------------------------------------------------- backend

export const mockBackend: Backend = {
  ...mockCare({
    pack: (id) => findPack(id),
    content: (id) => content[id] ?? [],
    changed: (packId) => emit({ type: "content", packId, details: details(packId) }),
    mend: (id) => void broken.delete(id),
    work: (packId, work) => emit({ type: "work", packId, work }),
    track: (tool, packId, summary, params, fn) => track(tool, packId, summary, params, fn),
  }),

  async info() {
    if (location.hash === "#fail") {
      location.hash = "";
      throw new BackendError("start", "io error at C:\\Users\\you\\AppData\\Roaming\\mcpack: Access is denied. (os error 5)");
    }
    return { version: "0.1.0", home: "C:\\Users\\you\\AppData\\Roaming\\mcpack", mode: "mock" };
  },

  async listPacks() {
    await sleep(120);
    return packs.map((p) => ({ ...p }));
  },

  async minecraftVersions(snapshots) {
    await sleep(150);
    return [...(snapshots ? ["26.4-snapshot-2", "26.4-snapshot-1"] : []), "26.3", "26.2", "26.1", "1.21.11", "1.21.4", "1.21.1", "1.20.6", "1.20.4", "1.20.1", "1.19.4", "1.18.2", "1.16.5", "1.12.2", "1.8.9", "1.7.10"];
  },

  createPack(input) {
    return track("pack_init", undefined, `Created ${input.name}`, input, async () => {
      await sleep(400);
      const id = input.name.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
      if (!id) throw new BackendError("invalid", "invalid input: pack name is empty");
      if (packs.some((p) => p.id === id)) throw new BackendError("invalid", `invalid input: a pack named '${id}' already exists`);
      const pack: Pack = {
        id, name: input.name.trim(), path: `C:\\packs\\${id}`, minecraft: input.minecraft, loader: input.loader,
        loaderVersion: input.loader === "vanilla" ? "" : "0.16.9", profiles: ["client"], lock: "synced", watch: false,
      };
      packs.push(pack);
      content[id] = input.loader === "fabric" ? [e("fabric-api", "Fabric API", "0.115.0+1.21.1", 2_310_000)] : [];
      emit({ type: "packs", packs: packs.map((p) => ({ ...p })) });
      return pack;
    });
  },

  async details(packId) {
    findPack(packId);
    await sleep(100);
    return details(packId);
  },

  async search(_packId, query, kind: ContentKind, source) {
    await sleep(260);
    if (source === "curseforge" && !config.curseforge_api_key)
      throw new BackendError("config", "missing configuration: CurseForge only answers launchers with an API key. Get a free one at https://console.curseforge.com and enter it in Settings");
    const q = query.trim().toLowerCase();
    return catalog
      .filter((c) => c.kind === kind && c.source === source)
      .filter((c) => !q || c.name.toLowerCase().includes(q) || c.slug.includes(q) || c.description.toLowerCase().includes(q))
      .sort((a, b) => b.downloads - a.downloads);
  },

  addContent(packId, item, version) {
    const hit = catalog.find((c) => c.slug === item.slug);
    const v = version ?? hit?.latest ?? "1.0.0";
    return track("pack_add", packId, `Added ${item.slug} ${v}`, { slug: item.slug, source: item.source, version }, async () => {
      await sleep(700);
      if (item.source === "curseforge" && !config.curseforge_api_key)
        throw new BackendError("config", "missing configuration: CurseForge API key (set it in Settings)");
      const list = content[packId] ?? (content[packId] = []);
      const i = list.findIndex((c) => c.slug === item.slug);
      if (i >= 0) list[i] = { ...list[i], version: v };
      else list.push(e(item.slug, item.name ?? hit?.name ?? item.slug, v, 900_000, { kind: item.kind, source: item.source }));
      emit({ type: "content", packId, details: details(packId) });
    });
  },

  async versions(packId, item) {
    const pack = findPack(packId);
    await sleep(350);
    const cur = (content[packId] ?? []).find((c) => c.slug === item.slug);
    const latest = newer[item.slug] ?? catalog.find((c) => c.slug === item.slug)?.latest ?? cur?.version ?? "1.0.0";
    // Count the last numeric component down to fabricate a history.
    const m = /^(.*?)(\d+)([^\d]*)$/.exec(latest);
    const day = 86_400_000;
    return Array.from({ length: 8 }, (_, i) => {
      const n = m ? Number(m[2]) - i : 0;
      return {
        id: `${item.slug}-v${i}`,
        version_number: m && n >= 0 ? `${m[1]}${n}${m[3]}` : `${latest}-${i}`,
        version_type: i === 1 ? "beta" : i === 5 ? "alpha" : "release",
        game_versions: [pack.minecraft],
        loaders: item.kind === "mod" ? [pack.loader] : [],
        date: new Date(Date.now() - i * 19 * day).toISOString(),
        filename: `${item.slug}.jar`,
      };
    }).filter((v, i, all) => all.findIndex((x) => x.version_number === v.version_number) === i);
  },

  async pickContentFile() {
    return "C:\\Users\\you\\dev\\my-mod\\build\\libs\\my-mod-0.1.0.jar";
  },

  addCustom(packId, input) {
    const from = input.url ?? input.path ?? "";
    const filename = from.split(/[\\/?#]/).filter(Boolean).pop() ?? "custom";
    return track("pack_add", packId, `Added ${filename}`, { ...input }, async () => {
      await sleep(500);
      if (!from.trim()) throw new BackendError("invalid", "invalid input: give a file or a URL");
      const list = content[packId] ?? (content[packId] = []);
      const slug = filename.replace(/\.(jar|zip)$/i, "");
      if (list.some((c) => c.slug === slug)) throw new BackendError("invalid", `invalid input: '${slug}' is already in the pack`);
      list.push(e(slug, slug, "local", 420_000, { kind: input.kind, source: "local" }));
      emit({ type: "content", packId, details: details(packId) });
    });
  },

  deletePack(packId, files) {
    const pack = findPack(packId);
    return track("pack_delete", undefined, `Deleted ${pack.name}`, { pack: pack.path, files }, async () => {
      await sleep(300);
      const st = session(packId).state.status;
      if (st !== "stopped" && st !== "crashed") throw new BackendError("invalid", "invalid input: the game is running for this pack; stop it first");
      packs.splice(packs.indexOf(pack), 1);
      delete content[packId];
      sessions.delete(packId);
      emit({ type: "packs", packs: packs.map((p) => ({ ...p })) });
    });
  },

  async openUrl(url) {
    window.open(url, "_blank", "noopener");
  },

  // No file manager in the browser preview.
  async openFolder() {},
  async openHome() {},

  removeContent(packId, slug) {
    const user = (content[packId] ?? []).find((c) => c.deps?.includes(slug));
    if (user) return Promise.reject(new BackendError("invalid", `invalid input: '${slug}' is only there because ${user.name} needs it, and stays as long as that does`));
    return track("pack_remove", packId, `Removed ${slug}`, { slug }, async () => {
      await sleep(250);
      content[packId] = (content[packId] ?? []).filter((c) => c.slug !== slug);
      emit({ type: "content", packId, details: details(packId) });
    });
  },

  async checkUpdates(packId) {
    await sleep(900);
    return (content[packId] ?? []).filter((c) => newer[c.slug] && newer[c.slug] !== c.version).map((c) => ({ key: c.key, name: c.name, from: c.version, to: newer[c.slug] }));
  },

  updateContent(packId, ids) {
    return track("update", packId, `Updated ${ids.join(", ")}`, { ids }, async () => {
      await sleep(900);
      content[packId] = content[packId].map((c) => (ids.includes(c.key) ? { ...c, version: newer[c.slug] ?? c.version } : c));
      emit({ type: "content", packId, details: details(packId) });
    });
  },

  setMemory(packId, mb) {
    return track("pack_set", packId, `Set jvm.memory = ${mb}`, { path: "jvm.memory", value: mb }, async () => {
      await sleep(150);
      memory[packId] = mb ?? undefined;
      emit({ type: "content", packId, details: details(packId) });
    });
  },

  check(packId) {
    return track("check", packId, "check", {}, async () => {
      await sleep(900);
      const problems: Problem[] = broken.has(packId)
        ? [{ kind: "missing_dependency", severity: "error", message: "Continuity needs Cloth Config, which is not in the pack", mods: ["continuity", "cloth-config"], suggestion: "add it: pack_add id=cloth-config", files: ["mods/continuity-3.0.0.jar"] }]
        : [];
      return { ok: !problems.length, problems, mods_scanned: content[packId]?.length ?? 0 };
    });
  },

  doctor(packId) {
    return track("doctor", packId, "doctor", {}, async () => {
      await sleep(1600);
      if (!broken.delete(packId)) return { ok: true, actions: [], remaining: [] };
      content[packId].push(e("cloth-config", "Cloth Config API", "11.1.136+fabric", 1_100_000));
      emit({ type: "content", packId, details: details(packId) });
      return {
        ok: true, after_crash: true, remaining: [],
        actions: [{ kind: "add_dependency", target: "cloth-config", reason: "Continuity needs Cloth Config, which is not in the pack", applied: true }],
      };
    });
  },

  repair(packId) {
    return track("repair", packId, "repair", {}, async () => {
      for (let i = 0; i <= 10; i++) {
        emit({ type: "work", packId, work: { tool: "repair", phase: "download", progress: i / 10, detail: `reading the files of the game: ${i * 412} of 4120` } });
        await sleep(160);
      }
      emit({ type: "work", packId, work: null });
      return { ok: false, checked: 4120, replaced: 2, content: ["sodium-0.6.5.jar"] };
    });
  },

  resolve(packId) {
    const pack = findPack(packId);
    return track("resolve", packId, "Resolved pack.lock", { pack: pack.path }, async () => {
      await sleep(1100);
      pack.lock = "synced";
      emit({ type: "packs", packs: packs.map((p) => ({ ...p })) });
    });
  },

  setWatch(packId, on) {
    const pack = findPack(packId);
    return track(on ? "watch_start" : "watch_stop", packId, on ? "Watching pack for changes" : "Stopped watching", { pack: pack.path }, async () => {
      await sleep(150);
      pack.watch = on;
      clearInterval(watchTimers.get(packId));
      watchTimers.delete(packId);
      if (on) watchTimers.set(packId, window.setInterval(() => simulateChange(pack), 7000));
      emit({ type: "packs", packs: packs.map((p) => ({ ...p })) });
    });
  },

  setDev(packId, { key, value }) {
    const pack = findPack(packId);
    return track("pack_set", packId, `Set dev.${key} = ${JSON.stringify(value)}`, { path: `dev.${key}`, value }, async () => {
      await sleep(150);
      if (key === "hotswap") pack.hotswap = value;
      else if (key === "restart") pack.restartPolicy = value;
      else pack.configReload = value;
      emit({ type: "packs", packs: packs.map((p) => ({ ...p })) });
    });
  },

  restart(packId, profile) {
    const pack = findPack(packId);
    return track("restart", packId, "Restarted the game", { pack: pack.path, profile }, async () => {
      endSession(packId, 0);
      await runLaunch(pack, profile);
      watchEvent(pack, ["mods/"], { action: "restarted", restart_reasons: ["restart requested"] });
      return [];
    });
  },

  // No file pickers in a browser tab: pretend the user chose something.
  async pickImportFile() {
    return "C:\\Users\\you\\Downloads\\50 Days Later V2.2 1.12.2.zip";
  },

  importPack(file) {
    return track("import_pack", undefined, "Imported pack", { file }, async () => {
      for (let i = 0; i <= 12; i++) {
        emit({ type: "work", packId: "new", work: { tool: "import_pack", phase: "resolve", progress: i < 4 ? undefined : i / 12, detail: i < 4 ? "unpacking" : `looking up the mods: ${i * 4} of 48` } });
        await sleep(180);
      }
      emit({ type: "work", packId: "new", work: null });
      const name = (file.split(/[\\/]/).pop() ?? "Imported").replace(/\.(mrpack|zip)$/i, "");
      const base = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "imported";
      let id = base;
      for (let n = 2; packs.some((p) => p.id === id); n++) id = `${base}-${n}`;
      const pack: Pack = {
        id, name, path: `C:\\packs\\${id}`, minecraft: "1.12.2", loader: "forge", loaderVersion: "14.23.5.2860",
        profiles: ["default"], lock: "synced", watch: false,
      };
      packs.push(pack);
      content[id] = ["Just Enough Items (JEI)", "MixinBooter", "Scape and Run: Parasites", "Tinkers Construct", "Tinkers' Disassembler", "The Camping Mod", "Lost Cities"].map((n, i) =>
        e(n.toLowerCase().replace(/[^a-z]+/g, "-"), n, `1.12.2-${i + 1}.4.2`, 900_000 + i * 411_000, { source: "curseforge", pinned: true, manual: n.includes("Disassembler") }),
      );
      const files = [{ name: "Tinkers' Disassembler", filename: "TinkersDisassembler-1.12.2-1.2.2.jar", page_url: "https://www.curseforge.com/minecraft/mc-mods/tinkers-disassembler/files/3039936" }];
      missing.set(id, files);
      emit({ type: "packs", packs: packs.map((p) => ({ ...p })) });
      const needsKey = !config.curseforge_api_key;
      return {
        pack: { ...pack }, mods: 48, ready: false, manual: needsKey ? [] : files,
        todo: needsKey
          ? ["The mods are not installed yet: CurseForge only answers launchers with an API key. Get a free one at https://console.curseforge.com and enter it in Settings. After that, launch the pack (or resolve it again)."]
          : [`1 file can only be downloaded by hand: ${files[0].filename}`],
        warnings: ["2 mods are switched off in the archive and were added as optional: Entity Culling, Extra TAN"],
      };
    }, (r) => `Imported ${r.pack.name}`);
  },

  async pickExportPath(defaultName, format) {
    return `C:\\Users\\you\\Downloads\\${defaultName}.${format === "mrpack" ? "mrpack" : "zip"}`;
  },

  exportPack(packId, profile, format, out) {
    const pack = findPack(packId);
    return track("export_pack", packId, `Exported ${pack.name}`, { pack: pack.path, profile, format, out }, async () => {
      await sleep(900);
      const list = content[packId] ?? [];
      const local = list.filter((c) => c.source === "local").length;
      return { path: out, files: list.length - local, overrides: local, warnings: [] as string[] };
    });
  },

  async instances() {
    return Object.fromEntries([...sessions].map(([id, s]) => [id, s.state]));
  },

  launch(packId, profile, { allowMissing, askWorlds } = {}) {
    const pack = findPack(packId);
    return track("launch", packId, `Launched profile ${profile}`, { pack: pack.path, profile }, async () => {
      const s = session(packId);
      const files = missing.get(packId);
      if (files && !allowMissing) {
        await sleep(700);
        throw new BackendError("manual_download", `1 file can only be downloaded by hand: ${files[0].filename}`, { files });
      }
      const worlds = mockAtRisk(pack);
      if (worlds.length && askWorlds) {
        await sleep(700);
        mockToldWorlds(pack);
        throw new BackendError("worlds_at_risk", `this would change ${worlds.map((w) => w.name).join(", ")} for good`, { worlds });
      }
      if (s.state.status === "running" || s.state.status === "preparing" || s.state.status === "stopping")
        throw new BackendError("launch", "launch failed: a session is already active for this profile");
      // Like the real one, this is done when the game's process has started.
      void runLaunch(pack, profile);
      const state = () => session(packId).state;
      while (state().status === "preparing" && state().pid == null) await sleep(50);
      if (state().status === "stopped") throw new BackendError("cancelled", "the launch was cancelled");
      return files ? [`${files[0].name} (${files[0].filename}) is missing; the game starts without it`] : [];
    });
  },

  stop(packId, atOnce) {
    return track("stop", packId, "Stopped session", { pack: findPack(packId).path }, async () => {
      const s = session(packId);
      if (s.state.pid != null) setState(packId, { status: "stopping", detail: undefined });
      const token = s.token;
      for (let i = 0; !atOnce && s.state.pid != null && i < (packId === "shader-lab" ? 120 : 8); i++) await sleep(100);
      if (s.token === token) endSession(packId, 0);
    });
  },

  async lastLog(packId) {
    const s = session(packId);
    return s.state.session ? { session: s.state.session, t: Date.now(), lines: [...s.lines] } : null;
  },

  screenshot: (packId) => mockBackend.agent(packId, "screenshot"),

  agent<T>(packId: string, method: string, params: Record<string, unknown> = {}) {
    const tool = { command: "game_command", reload_resources: "reload", reload_datapacks: "reload" }[method] ?? method;
    if (method === "status") return Promise.resolve(requireAgent(packId) as T);
    const summary =
      method === "command" ? `/${String(params.command ?? "").replace(/^\//, "")}`
      : method === "create_world" ? `Created world ${params.level_id ?? "mcpack-test"}`
      : method === "reload_resources" ? "Reloaded resource packs"
      : method === "reload_datapacks" ? "Reloaded data packs"
      : method === "screenshot" ? "Captured screenshot"
      : method === "leave_world" ? "Left world"
      : method;
    return track(tool, packId, summary, params, async () => {
      const s = session(packId);
      const a = requireAgent(packId);
      const set = (patch: Partial<AgentStatus>) => {
        s.agent = { ...requireAgent(packId), ...patch };
        emit({ type: "agent", packId, status: s.agent });
      };
      switch (method) {
        case "command": {
          await sleep(60);
          if (!a.in_world) throw new BackendError("agent", "agent error: command requires a singleplayer world (use create_world/join_world first)");
          const raw = String(params.command ?? "").trim().replace(/^\//, "");
          const [root, ...rest] = raw.split(" ");
          const fn = COMMANDS[root];
          const line = fn ? fn(rest.join(" ")) : `Unknown or incomplete command, see below for error\n${raw}<--[HERE]`;
          log(packId, fn ? "info" : "warn", "Server thread", `[${config.username}: ${line.split("\n")[0]}]`);
          return { output: line.split("\n") };
        }
        case "create_world": {
          const level = String(params.level_id ?? "mcpack-test");
          set({ loading: true, title_screen: false, screen: "net.minecraft.client.gui.screens.LevelLoadingScreen", screen_title: "Loading world" });
          log(packId, "info", "Server thread", `Starting integrated minecraft server, level '${level}'`);
          await sleep(1600);
          log(packId, "info", "Server thread", `${config.username} joined the game`);
          set({
            loading: false, in_world: true, singleplayer: true, screen: null, screen_title: null, world_name: level, level_id: level,
            position: { x: 0.5, y: params.flat ? -60 : 71, z: 0.5 }, dimension: "minecraft:overworld", health: 20,
          });
          return { ok: true };
        }
        case "leave_world":
          await sleep(500);
          log(packId, "info", "Server thread", "Stopping singleplayer server as player logged out");
          set({
            in_world: false, singleplayer: false, title_screen: true, screen: "net.minecraft.client.gui.screens.TitleScreen", screen_title: "Title Screen",
            world_name: undefined, level_id: undefined, position: undefined, dimension: undefined, health: undefined,
          });
          return { ok: true };
        case "reload_resources":
          set({ loading: true });
          await sleep(1300);
          set({ loading: false });
          log(packId, "info", "Render thread", "Reloading ResourceManager: vanilla, fabric, file/faithful-32x");
          return { ok: true, selected: ["vanilla", "fabric", "file/faithful-32x"] };
        case "reload_datapacks":
          await sleep(500);
          if (!a.in_world) throw new BackendError("agent", "agent error: command requires a singleplayer world (use create_world/join_world first)");
          log(packId, "info", "Server thread", "Reloading!");
          return { output: ["Reloading!"] };
        case "screenshot": {
          await sleep(180);
          const name = String(params.name ?? `mcpack-${Date.now()}`);
          return { ok: true, path: `${findPack(packId).path}\\run\\${s.state.profile}\\screenshots\\${name}.png`, image: drawScreenshot(a) };
        }
        default:
          throw new BackendError("agent", `agent error: unknown method: ${method}`);
      }
    }) as Promise<T>;
  },

  async graph(source) {
    await sleep(700);
    return mockGraph("path" in source ? source.path : findPack(source.pack).name);
  },
  usage: async (_source, mod) => mockUsage(mod),
  usages: async () => mockUsages(),
  async findContent(_source, query) {
    await sleep(120);
    return mockFind(query);
  },
  exportGraph: () => sleep(200).then(() => undefined),
  async runtime(source) {
    await sleep(300);
    const status = "pack" in source ? session(source.pack).state.status : "stopped";
    return mockRuntime("session", status === "running", status === "crashed");
  },
  runtimeSample(packId, _profile, seconds) {
    return track("runtime_sample", packId, `Sample ${seconds} s`, { seconds }, async () => {
      await sleep(2000);
      return mockRuntime("sample", true);
    });
  },
  memoryCheck(packId) {
    return track("memory_check", packId, "Count live objects", {}, async () => {
      await sleep(900);
      const again = counted.has(packId);
      counted.add(packId);
      return mockLeak(again);
    });
  },
  exportRuntime: () => sleep(200).then(() => undefined),
  pickInstance: async (kind) => (kind === "folder" ? "C:\\Games\\instances\\Old Forge" : "C:\\Downloads\\old-forge.zip"),
  pickSave: async (_title, defaultName, ext) => `C:\\Users\\you\\${defaultName}.${ext}`,

  async activity() {
    return [...activity];
  },

  // Like the core, it does not give the key itself away.
  async getConfig() {
    return { ...config, curseforge_api_key: config.curseforge_api_key && "<set>" };
  },

  async saveConfig(patch) {
    await sleep(150);
    if (patch.username && patch.username.length > 16) throw new BackendError("invalid", "invalid input: a player name has 1 to 16 characters");
    config = { ...config, ...patch };
  },

  async subscribe(fn) {
    listeners.add(fn);
  },
};
