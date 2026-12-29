// Shapes of the mod graph (`mod_graph`, `mod_usage`) and runtime diagnostics (`runtime_report`,
// `runtime_sample`, `memory_check`) as mcpack-core returns them.

/** What a graph is about: a pack of this launcher, or any instance folder / modpack zip. */
export type GraphSource = { pack: string; profile: string } | { path: string };

export type RelationKind =
  | "requires" | "optional" | "incompatible" | "materials" | "makes" | "machines" | "tags"
  | "loads_with" | "code" | "config" | "script" | "overrides" | "bundles";

/** Label and meaning of each relation A → B. The order is the one in the core. */
export const RELATIONS: { id: RelationKind; label: string; hint: string }[] = [
  { id: "requires", label: "Requires", hint: "does not load without it" },
  { id: "optional", label: "Optional dependency", hint: "declares that it works with it when present" },
  { id: "incompatible", label: "Incompatible", hint: "declares a conflict (dashed when the installed version is fine)" },
  { id: "materials", label: "Uses materials of", hint: "recipes, loot or world generation name its items" },
  { id: "makes", label: "Makes items of", hint: "recipes produce its items" },
  { id: "machines", label: "Recipes for machines of", hint: "adds recipes of a type it defines" },
  { id: "tags", label: "Adds to tags of", hint: "adds entries to its tags, or its items to shared tags" },
  { id: "loads_with", label: "Loads only with", hint: "some files only load when it is present" },
  { id: "code", label: "Compat code for", hint: "classes refer to its classes, items or mod id" },
  { id: "config", label: "Config references", hint: "config files name it or its content" },
  { id: "script", label: "Script modifies", hint: "a script or data pack changes its content" },
  { id: "overrides", label: "Overrides files of", hint: "ships its own version of its files" },
  { id: "bundles", label: "Bundles", hint: "packed inside the jar" },
];

export interface Evidence {
  what: string;
  text: string;
  file?: string;
}

export interface GraphNode {
  id: string;
  name: string;
  kind: "mod" | "bundled" | "library" | "script" | "datapack" | "minecraft" | "missing";
  version?: string;
  file?: string;
  platform?: string;
  size: number;
  parents?: string[];
  counts: { items: number; recipes: number; tags: number; configs: number; classes: number; mixins: number };
  cluster: number;
  library: boolean;
  coremod?: boolean;
  configs: string[];
}

export interface GraphEdge {
  from: string;
  to: string;
  kind: RelationKind;
  weight: number;
  versions?: string;
  fine?: boolean;
  evidence: Evidence[];
}

export interface Problem {
  kind: string;
  severity: "error" | "warning" | "info";
  message: string;
  mods?: string[];
  suggestion?: string | null;
  evidence?: string[];
  files?: string[];
}

export interface ScanRun {
  total_ms: number;
  workers: number;
  stages: { name: string; start_ms: number; ms: number }[];
  jars: { file: string; size: number; entries: number; start_ms: number; ms: number; worker: number }[];
  file_mix: [string, number][];
  classes: number;
}

export interface ModGraph {
  source: { kind: "pack" | "folder" | "archive"; path: string; name: string; minecraft?: string | null; loader?: string | null; not_included?: number };
  summary: {
    mods: number; bundled: number; scripts: number; recipes: number; tags: number; items: number; configs: number;
    relations: number; errors: number; warnings: number;
  };
  issues: Problem[];
  insights: Problem[];
  nodes: GraphNode[];
  edges: GraphEdge[];
  run: ScanRun;
}

export type Verdict = "required" | "used" | "optional" | "unused";

export interface UsageRow {
  id: string;
  name: string;
  file: string;
  library: boolean;
  verdict: Verdict;
  reason: string;
  used_by: number;
}

export interface Related {
  id: string;
  name: string;
  kind: string;
  relations: { kind: RelationKind; weight: number; versions?: string; evidence: Evidence[] }[];
}

export interface Usage {
  id: string;
  name: string;
  kind: string;
  file?: string;
  library: boolean;
  verdict: Verdict;
  reason: string;
  used_by: Related[];
  uses: Related[];
  breaks: string[];
  frees: string[];
  /** Its own items, recipes, tags and configs (long lists are cut; `totals` has the real numbers). */
  content?: {
    items: string[];
    recipes: { file: string; type: string; inputs: string[]; outputs: string[] }[];
    tags: { id: string; entries: number }[];
    configs: string[];
    totals: GraphNode["counts"];
  };
}

export interface SearchResult {
  what: "item" | "recipe" | "tag" | "config";
  id: string;
  owner: string;
  owner_name: string;
  how?: "makes" | "uses";
}

// ---------------------------------------------------------------- runtime

export interface Share {
  id: string;
  name: string;
  ms: number;
  pct: number;
}

export interface Hot {
  method: string;
  mod_id: string;
  mod_name: string;
  ms: number;
  pct: number;
}

export interface ThreadReport {
  name: string;
  count: number;
  role: string;
  owner?: string;
  cpu_ms: number;
  core_pct: number;
  share_pct: number;
  alloc_mb: number;
  waiting_pct?: number;
  waits?: { on: string; pct: number }[];
  mods: Share[];
  hot: Hot[];
  members?: Share[];
}

export interface ModReport {
  id: string;
  name: string;
  ms: number;
  pct: number;
  own_ms: number;
  called_ms: number;
  alloc_mb: number;
  threads: Share[];
  hot: Hot[];
}

export interface PhaseReport {
  name: "startup" | "menu" | "world" | "sample";
  ms: number;
  samples: number;
  cores: number;
  jvm_cores: number;
  recorder_pct: number;
  threads: ThreadReport[];
  mods: ModReport[];
}

export interface RuntimeReport {
  kind: "session" | "sample" | "log";
  file: string;
  started_ms: number;
  length_ms: number;
  closed: boolean;
  java: string;
  cores: number;
  text: string;
  findings: Problem[];
  phases: PhaseReport[];
  memory: {
    heap_max_mb: number; heap_used_mb: number; direct_mb: number; gc_count: number; gc_ms: number; gc_pct: number; gc: string[];
    loaded_classes: number; trend: "steady" | "growing" | "tight" | "unknown"; growth_mb_per_min?: number; detail: string;
  };
  timeline: {
    t_ms: number[];
    heap_mb: number[];
    floor_mb: number[];
    gc_ms: number[];
    /** Cores in use. */
    threads: [string, number[]][];
    marks: [number, string, string][];
  };
  recordings: { file: string; started_ms: number; kind: "session" | "sample"; bytes: number }[];
  log?: { summary: string; problems: Problem[]; crash_report?: string; crash_description?: string };
}

export interface Growth {
  class: string;
  mod_id: string;
  mod_name: string;
  instances: number;
  more_instances: number;
  kb: number;
  more_kb: number;
}

export interface LeakReport {
  seconds: number;
  live_mb: number;
  more_mb: number;
  heap_max_mb: number;
  findings: Problem[];
  mods: { id: string; name: string; mb: number; more_mb: number; pct: number }[];
  grew: Growth[];
  largest: Growth[];
}

/** File formats an analysis can be saved in. */
export const GRAPH_EXPORTS = [
  { ext: "json", label: "Graph and scan report (JSON)" },
  { ext: "graphml", label: "GraphML (Gephi, yEd)" },
  { ext: "dot", label: "Graphviz (DOT)" },
  { ext: "csv", label: "Relations (CSV)" },
  { ext: "trace.json", label: "Scan as Chrome trace" },
];
export const RUNTIME_EXPORTS = [
  { ext: "json", label: "Report (JSON)" },
  { ext: "txt", label: "Summary (text)" },
  { ext: "trace.json", label: "Chrome trace" },
  { ext: "folded", label: "Stacks for a flame graph" },
];
