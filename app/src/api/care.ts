// Shapes of what looks after a pack: its history, the search for what broke it, worlds, benchmarks,
// and its server. As mcpack-core returns them.

import type { ContentKind, Loader } from "./types";

// ----------------------------------------------------------------- history

export interface VersionChange {
  name: string;
  from: string;
  to: string;
}

/** A state of the pack that can be brought back. */
export interface Snapshot {
  id: string;
  at_ms: number;
  /** Why it was made: `before removing Create`, `launch`, or what the player wrote. */
  reason: string;
  auto: boolean;
  minecraft: string;
  loader: Loader;
  loader_version: string;
  /** How many mods are in it. */
  mods: number;
  /** Worlds that are part of it: `<profile>/<folder>`. */
  worlds?: string[];
  /** What is different from the one before. */
  changes: { added?: string[]; removed?: string[]; updated?: VersionChange[]; files: number };
  /** The last game with exactly this state. */
  played?: { at_ms: number; profile: string; session: string; outcome: "started" | "ok" | "crashed" | "failed" };
  /** The game came to its menu with it. */
  worked: boolean;
  /** What it took on the disk. */
  stored: number;
}

/** One setting: `from` is missing when it is new, `to` when it is gone. */
export interface KeyChange {
  key: string;
  from?: string;
  to?: string;
}

export interface FileChange {
  /** From the pack's folder on. */
  path: string;
  status: "added" | "removed" | "changed";
  /** Settings that are different. */
  keys?: KeyChange[];
  /** Lines that are different; each begins with ` `, `-` or `+`. */
  hunks?: { old: number; new: number; lines: string[] }[];
  /** How many there are altogether, if not all are shown. */
  more?: number;
  /** Only the order, comments or spaces are different. */
  same_settings?: boolean;
}

export interface HistoryDiff {
  from: string;
  to: string;
  added: { key: string; name: string; version: string; file: string; kind: ContentKind }[];
  removed: { key: string; name: string; version: string; file: string; kind: ContentKind }[];
  updated: VersionChange[];
  files: FileChange[];
}

export interface RestoreReport {
  /** The snapshot of the state before. */
  undo: string;
  written: string[];
  removed: string[];
  /** The snapshot that the worlds are from, if they were brought back. */
  worlds_from?: string;
  warnings: string[];
}

// ------------------------------------------------------------------ bisect

export type TryOutcome = "good" | "bad" | "skip";

export interface BisectChange {
  name: string;
  kind: "added" | "updated" | "removed" | "mod" | "settings" | "game";
  from?: string;
  to?: string;
  /** Key of the entry in the pack; missing for files that only lie in the folder. */
  key?: string;
  /** From the instance folder on. */
  files: string[];
}

/** The search for the change that breaks the game. */
export interface Bisect {
  profile: string;
  started_ms: number;
  options: { manual: boolean; enter_world: boolean; world?: string | null };
  /** The snapshot that worked; missing when it searches among all mods. */
  base?: string;
  changes: BisectChange[];
  tries: { changes: number[]; outcome: TryOutcome; detail: string; took_ms: number }[];
  state: "running" | "waiting" | "stopped" | "done" | "failed";
  trying?: number[];
  /** About how many tries are left. */
  left: number;
  found?: { kind: "culprits"; units: number[]; confirmed: boolean } | { kind: "one_of"; units: number[] } | { kind: "not_reproduced" } | { kind: "broken_before" };
  message: string;
  suggestion?: string;
}

export interface BisectStart {
  /** A snapshot, or `none` to search among all mods. Default: the last one that worked. */
  good?: string;
  enter_world?: boolean;
  world?: string;
  /** The player looks at every try and says how it is. */
  manual?: boolean;
  /** Go on with the one that was stopped. */
  resume?: boolean;
}

// ------------------------------------------------------------------ worlds

export interface World {
  /** Its folder in `saves/`. */
  id: string;
  name: string;
  last_played?: number;
  minecraft?: string;
  game_mode?: "survival" | "creative" | "adventure" | "spectator";
  hardcore: boolean;
  cheats: boolean;
  size: number;
  /** Mods it was last played with, if the loader writes them down. */
  mods?: number;
  missing_mods?: { id: string; version: string }[];
  version: "same" | "older" | "newer";
  /** Why opening it now changes it for good. */
  risk?: string;
  error?: string;
}

interface Counted {
  id: string;
  count: number;
}

/** What of one mod would vanish from a world. */
export interface Loss {
  namespace: string;
  name?: string;
  version?: string;
  blocks: Counted[];
  items: Counted[];
  entities: Counted[];
  dimensions: string[];
  total_blocks: number;
  total_items: number;
  total_entities: number;
}

export interface WorldReport {
  world: World;
  verdict: "safe" | "upgrade" | "loses" | "newer";
  message: string;
  losses: Loss[];
  /** Blocks of installed mods that those do not seem to have any more. */
  doubtful?: Counted[];
  used: string[];
  chunks: number;
  unreadable: number;
  ms: number;
}

/** A world that the next game would change for good. */
export interface WorldAtRisk {
  id: string;
  name: string;
  risk: string;
  /** It goes into the history as it is now. Too big a one does not. */
  kept: boolean;
}

// --------------------------------------------------------------- benchmark

export interface BenchmarkRow {
  /** Empty for the game without any of them. */
  file: string;
  kind: "none" | "shaderpack" | "resourcepack";
  fps: number;
  /** Of the slowest hundredth of the frames. */
  low: number;
  median_ms: number;
  p99_ms: number;
  vram_mb?: number;
  more_vram_mb?: number;
  /** -0.4: 40 % fewer frames than without. */
  change?: number;
  error?: string;
}

export interface Benchmark {
  at_ms: number;
  profile: string;
  state: "running" | "done" | "stopped" | "failed";
  message: string;
  minecraft: string;
  loader: string;
  gpu?: string;
  width: number;
  height: number;
  render_distance?: string;
  seconds: number;
  rows: BenchmarkRow[];
  /** How far apart two measurements of the same were: a smaller difference says nothing. */
  noise?: number;
  planned: number;
}

// ------------------------------------------------------------------ server

export interface ServerMod {
  id: string;
  file: string;
  name: string;
  on_server: boolean;
  why: string;
  /** Nobody says for sure. */
  unsure: boolean;
  /** The player has decided this one. */
  set?: boolean;
}

export interface SyncReport {
  target: string;
  dry_run: boolean;
  push: string[];
  pull: string[];
  delete_there: string[];
  delete_here: string[];
  /** Changed on both sides since the last time. */
  conflicts: string[];
  /** Changed on the side that was not asked. */
  waiting: string[];
  /** Mods on the server that did not come from here. */
  extra_mods: string[];
  same: number;
  message: string;
  warnings?: string[];
}

export interface ServerReport {
  path: string;
  minecraft: string;
  loader: Loader;
  java: number;
  mods: ServerMod[];
  eula: boolean;
  sync: SyncReport;
}

export interface ServerTest {
  ok: boolean;
  message: string;
  rounds: { ok: boolean; detail: string; left_out?: string[] }[];
  log_tail: string[];
  ready_after_ms?: number;
}

/** A place the pack was synced with. */
export interface ServerPlace {
  target: string;
  profile: string;
  at_ms: number;
  files: number;
}

export interface SyncOptions {
  target?: string;
  direction: "both" | "push" | "pull";
  /** Who is right about files that changed on both sides. */
  prefer?: "pack" | "server";
  dry_run?: boolean;
  /** Put a whole new server there. */
  setup?: boolean;
  accept_eula?: boolean;
}

/** Keys, volume and the like that are the same in all packs. */
export interface SharedSettings {
  at_ms: number;
  /** Name of the pack the last change came from. */
  from: string;
  options: Record<string, string>;
}
