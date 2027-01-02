// Simulated mod graph and runtime diagnostics for the mock backend: a small invented pack whose
// numbers hang together, enough to design and try every part of the screens.

import {
  type GraphEdge,
  type GraphNode,
  type LeakReport,
  type ModGraph,
  type PhaseReport,
  type RelationKind,
  type RuntimeReport,
  type SearchResult,
  type Share,
  type Usage,
  type UsageRow,
  type Verdict,
} from "./insight";

// id, name, cluster, items, recipes, classes, library
const MODS: [string, string, number, number, number, number, boolean?][] = [
  ["fabric-api", "Fabric API", 0, 0, 0, 2100, true],
  ["create", "Create", 1, 640, 2900, 3400],
  ["createaddition", "Create Crafts & Additions", 1, 48, 140, 210],
  ["farmersdelight", "Farmer's Delight", 2, 130, 310, 260],
  ["cratedelight", "Crate Delight", 2, 90, 180, 22],
  ["jei", "Just Enough Items", 3, 0, 0, 1500],
  ["jeresources", "Just Enough Resources", 3, 0, 0, 240],
  ["sodium", "Sodium", 4, 0, 0, 820],
  ["iris", "Iris Shaders", 4, 0, 0, 1300],
  ["lithium", "Lithium", 4, 0, 0, 540],
  ["entityculling", "Entity Culling", 5, 0, 0, 40],
  ["xaeros-minimap", "Xaero's Minimap", 6, 0, 0, 900],
  ["modmenu", "Mod Menu", 0, 0, 0, 180],
  ["ferritecore", "FerriteCore", 4, 0, 0, 60, true],
  ["terralith", "Terralith", 7, 0, 60, 0],
];
const REL: [string, string, RelationKind, number, string][] = [
  ["create", "fabric-api", "requires", 1, "requires fabric-api >=0.100"],
  ["createaddition", "create", "requires", 1, "requires create >=0.5.1"],
  ["createaddition", "create", "materials", 61, "createaddition:crafting/tesla_coil uses create:brass_casing"],
  ["createaddition", "create", "machines", 34, "createaddition:mixing/bioethanol is a create:mixing recipe"],
  ["farmersdelight", "fabric-api", "requires", 1, "requires fabric-api"],
  ["cratedelight", "farmersdelight", "requires", 1, "requires farmersdelight"],
  ["cratedelight", "farmersdelight", "materials", 44, "cratedelight:onion_crate uses farmersdelight:onion"],
  ["create", "farmersdelight", "loads_with", 9, "9 recipes only load with farmersdelight"],
  ["farmersdelight", "create", "makes", 6, "farmersdelight:integration/create/milling makes create:wheat_flour"],
  ["create", "jei", "code", 38, "com.simibubi.create.compat.jei.CreateJEI implements a JEI plugin"],
  ["farmersdelight", "jei", "code", 12, "JEIPlugin"],
  ["jeresources", "jei", "requires", 1, "requires jei"],
  ["iris", "sodium", "requires", 1, "requires sodium 0.6.x"],
  ["iris", "sodium", "code", 120, "mixins into net.caffeinemc.mods.sodium"],
  ["modmenu", "fabric-api", "requires", 1, "requires fabric-api"],
  ["entityculling", "create", "config", 2, "config/entityculling.json: \"create:contraption\""],
  ["terralith", "farmersdelight", "tags", 5, "adds to #farmersdelight:wild_crops"],
  ["xaeros-minimap", "fabric-api", "optional", 1, "recommends fabric-api"],
  ["kubejs:oil.js", "create", "script", 7, "oil.js changes recipes of create"],
];

const nodes: GraphNode[] = [
  ...MODS.map(([id, name, cluster, items, recipes, classes, library]): GraphNode => ({
    id, name, cluster, kind: id === "terralith" ? "datapack" : "mod", version: "1.0.0", file: `${id}-1.0.0.jar`, size: 80_000 + classes * 2600, library: !!library,
    counts: { items, recipes, tags: Math.round(items / 6), configs: classes > 500 ? 1 : 0, classes, mixins: Math.round(classes / 20) },
    configs: classes > 500 ? [`config/${id}.json`] : [],
  })),
  { id: "kubejs:oil.js", name: "oil.js", kind: "script", cluster: 1, size: 900, library: false, file: "kubejs/server_scripts/oil.js", configs: [], counts: { items: 0, recipes: 7, tags: 0, configs: 0, classes: 0, mixins: 0 } },
];
const edges: GraphEdge[] = REL.map(([from, to, kind, weight, text]) => ({ from, to, kind, weight, evidence: [{ what: kind, text }] }));
const name = (id: string) => nodes.find((n) => n.id === id)?.name ?? id;
const sum = (k: keyof GraphNode["counts"]) => nodes.reduce((s, n) => s + n.counts[k], 0);

export const mockGraph = (packName: string): ModGraph => ({
  source: { kind: "pack", path: packName, name: packName, minecraft: "1.21.1", loader: "fabric" },
  summary: { mods: MODS.length, bundled: 0, scripts: 1, recipes: sum("recipes"), tags: sum("tags"), items: sum("items"), configs: sum("configs"), relations: edges.length, errors: 0, warnings: 1 },
  issues: [{ kind: "recipe_missing_item", severity: "warning", message: "2 recipes of Crate Delight need items that nothing in the pack adds", mods: ["cratedelight"], evidence: ["cratedelight:rice_crate needs othermod:rice"], suggestion: "they never load; harmless unless you miss them" }],
  insights: [
    { kind: "hub", severity: "info", message: "Create is what most of this pack builds on: 4 mods use it", mods: ["create"] },
    { kind: "unused_library", severity: "info", message: "1 library nothing in this pack uses: FerriteCore", mods: ["ferritecore"], suggestion: "probably left over from a mod that was removed; try the pack without" },
    { kind: "same_ore", severity: "info", message: "2 ores generated by more than one mod: zinc (Create, Create Crafts & Additions), tin (Crate Delight, Farmer's Delight)", mods: ["create", "createaddition"], suggestion: "switch all but one off in their configs, so that one kind of ore is enough", evidence: ["zinc: create:zinc_ore, createaddition:zinc_ore"] },
    { kind: "same_job", severity: "info", message: "item and recipe list: Just Enough Items and Just Enough Resources do the same; one is enough", mods: ["jei", "jeresources"] },
    { kind: "standalone", severity: "info", message: "3 mods have no relation to any other", mods: ["lithium"] },
  ],
  nodes,
  edges,
  run: {
    total_ms: 640,
    workers: 4,
    stages: [{ name: "read jars", start_ms: 0, ms: 410 }, { name: "read configs and scripts", start_ms: 410, ms: 60 }, { name: "relate", start_ms: 470, ms: 170 }],
    jars: MODS.map(([id, , , , , c], i) => ({ file: `${id}-1.0.0.jar`, size: 80_000 + c * 2600, entries: c + 40, start_ms: Math.floor(i / 4) * 95, ms: 12 + c / 40, worker: i % 4 })),
    file_mix: [["class", 21_000_000], ["png", 4_100_000], ["json", 3_300_000], ["nbt", 900_000]],
    classes: sum("classes"),
  },
});

const verdictOf = (id: string): [Verdict, string] => {
  const by = edges.filter((e) => e.to === id);
  const need = by.filter((e) => e.kind === "requires").map((e) => name(e.from));
  if (need.length) return ["required", `${need.join(", ")} cannot load without it`];
  const use = by.filter((e) => e.kind !== "config" && e.kind !== "optional");
  if (use.length) return ["used", `${[...new Set(use.map((e) => name(e.from)))].join(", ")} build on it`];
  return by.length ? ["optional", "only mentioned by others"] : ["unused", "nothing in the pack refers to it"];
};

export function mockUsage(id: string): Usage {
  const n = nodes.find((x) => x.id === id)!;
  const group = (list: GraphEdge[], other: (e: GraphEdge) => string) =>
    [...new Set(list.map(other))].map((o) => ({
      id: o,
      name: name(o),
      kind: "mod",
      relations: list.filter((e) => other(e) === o).map((e) => ({ kind: e.kind, weight: e.weight, evidence: e.evidence })),
    }));
  const [verdict, reason] = verdictOf(id);
  return {
    id, name: n.name, kind: n.kind, file: n.file, library: n.library, verdict, reason,
    used_by: group(edges.filter((e) => e.to === id), (e) => e.from),
    uses: group(edges.filter((e) => e.from === id), (e) => e.to),
    breaks: edges.filter((e) => e.to === id && e.kind === "requires").map((e) => name(e.from)),
    frees: [],
    content: {
      items: n.counts.items ? ["gear", "casing", "shaft", "press", "belt"].map((x) => `${id}:${x}`) : [],
      recipes: n.counts.recipes ? ["gear", "casing", "press"].map((x) => ({ file: `data/${id}/recipe/${x}.json`, type: "minecraft:crafting_shaped", inputs: ["minecraft:iron_ingot"], outputs: [`${id}:${x}`] })) : [],
      tags: n.counts.tags ? [{ id: `${id}:item/tools`, entries: 4 }] : [],
      configs: n.configs,
      totals: n.counts,
    },
  };
}

export const mockUsages = (): UsageRow[] => {
  const order: Verdict[] = ["unused", "optional", "used", "required"];
  return nodes
    .filter((n) => n.kind === "mod")
    .map((n) => {
      const [verdict, reason] = verdictOf(n.id);
      return { id: n.id, name: n.name, file: n.file!, library: n.library, verdict, reason, used_by: new Set(edges.filter((e) => e.to === n.id).map((e) => e.from)).size };
    })
    .sort((a, b) => order.indexOf(a.verdict) - order.indexOf(b.verdict));
};

export const mockFind = (q: string): SearchResult[] =>
  nodes
    .flatMap((n) => mockUsage(n.id).content!.items.map((id): SearchResult => ({ what: "item", id, owner: n.id, owner_name: n.name })))
    .filter((h) => h.id.includes(q.toLowerCase()))
    .slice(0, 20);

// ---------------------------------------------------------------- runtime

const PLATFORM: Record<string, string> = { minecraft: "Minecraft", java: "Java", graphics: "Graphics driver", loader: "Mod loader" };

function phase(kind: PhaseReport["name"], ms: number, threads: [string, number, string, number, Record<string, number>][]): PhaseReport {
  const label = (id: string) => PLATFORM[id] ?? name(id);
  const totals = new Map<string, number>();
  const all = threads.reduce((s, t) => s + (t[3] / 100) * ms, 0);
  const list = threads.map(([tn, count, role, core, mods]) => {
    const cpu = (core / 100) * ms;
    const parts: Share[] = Object.entries(mods).map(([id, p]) => {
      totals.set(id, (totals.get(id) ?? 0) + (p / 100) * cpu);
      return { id, name: label(id), ms: (p / 100) * cpu, pct: p };
    });
    return {
      name: tn, count, role, cpu_ms: cpu, core_pct: core, share_pct: (100 * cpu) / all, alloc_mb: core * 3,
      waiting_pct: Math.max(0, 100 - core), waits: [{ on: "the next tick (idle)", pct: Math.max(0, 100 - core) }], mods: parts,
      hot: parts.slice(0, 3).map((m) => ({ method: `${m.id}.example.Hot.${m.id === "minecraft" ? "render" : "tick"}`, mod_id: m.id, mod_name: m.name, ms: m.ms / 2, pct: m.pct / 2 })),
    };
  });
  return {
    name: kind, ms, samples: Math.round(ms / 100), cores: all / ms, jvm_cores: 0.3, recorder_pct: 1.4, threads: list,
    mods: [...totals].sort((a, b) => b[1] - a[1]).map(([id, v]) => ({
      id, name: label(id), ms: v, pct: (100 * v) / all, own_ms: v * 0.7, called_ms: v * 0.3, alloc_mb: v / 900,
      threads: list.filter((t) => t.mods.some((m) => m.id === id)).map((t) => ({ id: t.name, name: t.name, ms: v, pct: 100 })),
      hot: [{ method: `${id}.example.Hot.tick`, mod_id: id, mod_name: label(id), ms: v / 2, pct: 50 }],
    })),
  };
}

export function mockRuntime(kind: "session" | "sample", running: boolean, crashed = false): RuntimeReport {
  const now = Date.now();
  const n = 120;
  const t_ms = Array.from({ length: n }, (_, i) => i * 5000);
  const floor = t_ms.map((_, i) => (i < 12 ? 300 + i * 70 : 1150 + (i % 24) * 4));
  const world = phase(kind === "sample" ? "sample" : "world", kind === "sample" ? 10_000 : 480_000, [
    ["Render thread", 1, "draws the picture", 84, { minecraft: 38, graphics: 21, create: 17, iris: 13, sodium: 7, "xaeros-minimap": 4 }],
    ["Server thread", 1, "runs the world (20 ticks a second)", 46, { minecraft: 55, create: 31, farmersdelight: 6, java: 8 }],
    ["Chunk Render Task Executor", 7, "builds chunk meshes", 34, { sodium: 78, minecraft: 22 }],
    ["Worker-Main", 7, "loads and generates chunks", 12, { minecraft: 70, terralith: 30 }],
  ]);
  return {
    kind,
    file: kind === "sample" ? "sample-1.json" : "1.json",
    started_ms: now - 600_000,
    length_ms: kind === "sample" ? 10_000 : 600_000,
    closed: !running,
    java: "21.0.5",
    cores: 16,
    text: "simulated summary",
    findings: [
      { kind: "heavy_mod", severity: "info", message: "Create is behind 22 % of the CPU time in the world, mostly on the render thread", mods: ["create"], suggestion: "large contraptions cost the most" },
    ],
    phases: kind === "sample" ? [world] : [phase("startup", 60_000, [["main", 1, "starts the game", 96, { loader: 40, minecraft: 25, create: 20, jei: 15 }]]), world],
    memory: { heap_max_mb: 4096, heap_used_mb: 1650, direct_mb: 210, gc_count: 64, gc_ms: 900, gc_pct: 0.2, gc: ["G1"], loaded_classes: 41_200, trend: "steady", growth_mb_per_min: 0.4, detail: "What stays after cleaning levels off at about 1.2 GB." },
    timeline: kind === "sample" ? { t_ms: [], heap_mb: [], floor_mb: [], gc_ms: [], threads: [], marks: [] } : {
      t_ms,
      floor_mb: floor,
      heap_mb: floor.map((f, i) => f + ((i * 37) % 11) * 55),
      gc_ms: t_ms.map(() => 8),
      threads: [["Render thread", t_ms.map((_, i) => (i < 12 ? 0.95 : 0.78 + ((i * 13) % 17) / 100))], ["Server thread", t_ms.map((_, i) => (i < 12 ? 0 : 0.4 + ((i * 7) % 15) / 100))], ["Chunk Render Task Executor", t_ms.map((_, i) => (i < 12 ? 0 : 1.6 / (1 + ((i - 12) % 30))))]],
      marks: [[0, "startup", ""], [60_000, "world", "test|overworld"]],
    },
    log: crashed
      ? {
          summary: "the game crashed: java.lang.NoClassDefFoundError: me/shedaniel/clothconfig2/api/ConfigBuilder",
          problems: [{ kind: "missing_class", severity: "error", message: "Continuity needs a class of Cloth Config, which is not in the pack", mods: ["cloth-config", "continuity"], suggestion: "add Cloth Config", evidence: ["java.lang.NoClassDefFoundError: me/shedaniel/clothconfig2/api/ConfigBuilder", "at com.example.continuity.ConfigScreen.build(ConfigScreen.java:42)"] }],
          crash_report: "C:\\packs\\vanilla-plus\\run\\client\\crash-reports\\crash-2027-01-02_00.53.44-client.txt",
          crash_description: "Initializing game",
        }
      : undefined,
    recordings: [{ file: "1.json", started_ms: now - 600_000, kind: "session", bytes: 300_000 }, ...(kind === "sample" ? [{ file: "sample-1.json", started_ms: now, kind: "sample" as const, bytes: 40_000 }] : [])],
  };
}

export const mockLeak = (again: boolean): LeakReport => ({
  seconds: again ? 312 : 0,
  live_mb: 1204,
  more_mb: again ? 6.2 : 0,
  heap_max_mb: 4096,
  findings: again
    ? [{ kind: "growing_objects", severity: "warning", message: "objects of Xaero's Minimap grew by 5.1 MB in 312 s, mostly xaero.map.region.MapTile", mods: ["xaeros-minimap"], suggestion: "normal while exploring or loading; a leak if it keeps happening while you stand still" }]
    : [{ kind: "first_count", severity: "info", message: "first count of this session: run it again later to see what grew since" }],
  mods: [{ id: "xaeros-minimap", name: "Xaero's Minimap", mb: 48, more_mb: again ? 5.1 : 0, pct: 4 }, { id: "create", name: "Create", mb: 21, more_mb: 0, pct: 1.7 }],
  grew: again ? [{ class: "xaero.map.region.MapTile", mod_id: "xaeros-minimap", mod_name: "Xaero's Minimap", instances: 52_000, more_instances: 9_100, kb: 29_000, more_kb: 5_100 }] : [],
  largest: [{ class: "byte[]", mod_id: "java", mod_name: "Java", instances: 610_000, more_instances: 0, kb: 402_000, more_kb: 0 }],
});

