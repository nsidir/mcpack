import type { RelationKind } from "../api";

type Pair = { dark: string; light: string };

// Thirteen relations are more than colours alone can tell apart, so colour is only the first hint:
// every relation can be switched and highlighted by itself, and hovering names it.
export const RELATION_COLOR: Record<RelationKind, Pair> = {
  requires: { dark: "#eb6263", light: "#d33a3b" },
  optional: { dark: "#e8873a", light: "#c75f12" },
  incompatible: { dark: "#ff4f9a", light: "#d01f6e" },
  materials: { dark: "#4a97ee", light: "#257de0" },
  makes: { dark: "#3fbf57", light: "#008a17" },
  machines: { dark: "#1fb5a4", light: "#008a78" },
  tags: { dark: "#b3a5ef", light: "#8273c9" },
  loads_with: { dark: "#d9b52c", light: "#a57c00" },
  code: { dark: "#9887ef", light: "#6a4ce2" },
  config: { dark: "#a5cc3a", light: "#5f8500" },
  script: { dark: "#d36bd6", light: "#a934ad" },
  overrides: { dark: "#b98a6a", light: "#8a5a38" },
  bundles: { dark: "#7c838c", light: "#8a929b" },
};

/** Categorical slots, used in this order and never cycled: groups after the last are grey. */
export const SLOTS: Pair[] = [
  { dark: "#338ced", light: "#257de0" },
  { dark: "#e76624", light: "#f47230" },
  { dark: "#00a888", light: "#00b894" },
  { dark: "#d28e05", light: "#f2a600" },
  { dark: "#e24d8b", light: "#ee7fac" },
  { dark: "#0aac23", light: "#008a17" },
  { dark: "#9887ef", light: "#6a4ce2" },
  { dark: "#eb6263", light: "#ec4647" },
];
export const OTHER: Pair = { dark: "#6d747d", light: "#a3abb4" };

/** One hue, faint to strong, for a share of 0..1. */
export function heat(share: number, light: boolean): string {
  const steps = light ? ["#cfd6dd", "#9dc8f7", "#519ced", "#1b64be", "#0e3d7e"] : ["#3a4149", "#1757ac", "#257de0", "#6aabf1", "#cce3fd"];
  return steps[Math.min(steps.length - 1, Math.ceil(Math.sqrt(Math.max(0, share)) * (steps.length - 1)))];
}

export const isLight = () => document.documentElement.dataset.theme === "light";
export const tone = (p: Pair, light: boolean) => (light ? p.light : p.dark);
