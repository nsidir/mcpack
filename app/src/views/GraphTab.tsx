import { Archive, ArrowLeft, ArrowRight, CircleAlert, CircleCheck, Crosshair, FolderOpen, Info, LoaderCircle, Maximize, PinOff, RefreshCw, Search, Shuffle, Trash2, TriangleAlert, Waypoints, X } from "lucide-react";
import { memo, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { backend, GRAPH_EXPORTS, type GraphNode, type GraphSource, type ModGraph, type Problem, type Related, type RelationKind, RELATIONS, type RuntimeReport, type SearchResult, type Usage, type UsageRow, type Verdict } from "../api";
import { grey, PartBar, slot, Stats } from "../components/charts";
import { Badge, Button, Empty, fmt, IconButton, Segmented, Switch } from "../components/ui";
import { heat, isLight, OTHER, RELATION_COLOR, SLOTS, tone } from "../graph/colors";
import { GraphCanvas, type GraphHandle, type LabelMode, type VEdge, type VNode } from "../graph/GraphCanvas";
import { DEFAULT_FORCES, type Forces } from "../graph/layout";
import { removeContent, sourceKey, useStore } from "../store";

type Sub = "graph" | "mods" | "issues" | "insights" | "scan";
type ColourBy = "cluster" | "kind" | "use" | "cpu";

const VERDICT: Record<Verdict, { label: string; tone?: "ok" | "warn"; hint: string }> = {
  required: { label: "Required", tone: "ok", hint: "Another mod does not load without it" },
  used: { label: "Used", tone: "ok", hint: "Recipes, tags, scripts or code of other mods build on it" },
  optional: { label: "Optional", hint: "Others only mention it or work with it if it is there" },
  unused: { label: "Stands alone", tone: "warn", hint: "Nothing else in the pack refers to it" },
};
const KIND_LABEL: Record<GraphNode["kind"], string> = {
  mod: "Mod",
  bundled: "Bundled mod",
  library: "Library in a jar",
  script: "Script",
  datapack: "Data pack",
  minecraft: "Minecraft",
  missing: "Not installed",
};
const REL = Object.fromEntries(RELATIONS.map((r) => [r.id, r])) as Record<RelationKind, (typeof RELATIONS)[number]>;
const relColor = (k: RelationKind) => `light-dark(${RELATION_COLOR[k].light}, ${RELATION_COLOR[k].dark})`;

function useLight() {
  const [light, setLight] = useState(isLight);
  useEffect(() => {
    const mo = new MutationObserver(() => setLight(isLight()));
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    return () => mo.disconnect();
  }, []);
  return light;
}

/** Look into an instance folder or archive of another launcher, without importing it. */
export function InspectPage() {
  const path = useStore((s) => s.inspecting);
  const { inspect, run } = useStore.getState();
  const pick = async (kind: "folder" | "archive") => {
    const p = await run(backend.pickInstance(kind));
    if (p) inspect(p);
  };
  const source = useMemo(() => (path ? { path } : null), [path]);
  const buttons = (
    <>
      <Button onClick={() => void pick("folder")}>
        <FolderOpen size={14} />
        Open folder…
      </Button>
      <Button onClick={() => void pick("archive")}>
        <Archive size={14} />
        Open archive…
      </Button>
    </>
  );
  return (
    <>
      <header className="page-head plain">
        <div className="page-title">
          <div className="grow">
            <h1 className="truncate">{path ? path.split(/[\\/]/).filter(Boolean).pop() : "Inspect a modpack"}</h1>
            <div className="sub">{path ? <span className="mono selectable truncate">{path}</span> : <span>How the mods of any instance or modpack zip depend on each other. Nothing is imported or changed.</span>}</div>
          </div>
          <div className="launch">{path && buttons}</div>
        </div>
      </header>
      {source ? (
        <GraphTab key={path} source={source} name={path!.split(/[\\/]/).filter(Boolean).pop() ?? "modpack"} />
      ) : (
        <Empty icon={<Waypoints size={28} strokeWidth={1.5} />} title="Open a modpack" action={<div className="row">{buttons}</div>}>
          Choose the game folder of an instance from any launcher (the folder with mods in it), or a .zip or .mrpack. Works from Minecraft 1.7 to today.
        </Empty>
      )}
    </>
  );
}

export function GraphTab({ source, name }: { source: GraphSource; name: string }) {
  const key = sourceKey(source);
  const state = useStore((s) => s.graphs[key]);
  const { loadGraph, run, toast } = useStore.getState();
  const [sub, setSub] = useState<Sub>("graph");
  const [selected, setSelected] = useState<string | null>(null);
  const [focus, setFocus] = useState<string | null>(null);
  const [format, setFormat] = useState("");
  const wanted = useStore((s) => s.graphFocus);

  useEffect(() => void loadGraph(source), [key]);
  const g = state?.graph;
  useEffect(() => {
    if (!g || !wanted) return;
    useStore.setState({ graphFocus: null });
    if (g.nodes.some((n) => n.id === wanted)) {
      setSub("graph");
      setSelected(wanted);
    }
  }, [g, wanted]);

  if (!g) {
    return state?.error ? (
      <Empty icon={<CircleAlert size={28} strokeWidth={1.5} />} title="Could not read this modpack" action={<Button onClick={() => void loadGraph(source, true)}>Try again</Button>}>
        {state.error}
      </Empty>
    ) : (
      <Empty icon={<LoaderCircle size={28} strokeWidth={1.5} className="spin" />} title="Reading the mods">
        Every jar is opened for its dependencies, recipes, tags and code. The first time takes a few seconds, longer for hundreds of mods.
      </Empty>
    );
  }
  const show = (id: string) => {
    setSub("graph");
    setFocus(null);
    setSelected(id);
  };
  const save = async (ext: string) => {
    const f = GRAPH_EXPORTS.find((x) => x.ext === ext)!;
    const out = await run(backend.pickSave("Save the mod graph", `${name}-graph`, ext, f.label));
    if (out && (await run(backend.exportGraph(source, out).then(() => true)))) toast("ok", `Saved ${out.split(/[\\/]/).pop()}`);
  };
  const { errors, warnings } = g.summary;
  return (
    <div className="page-body flush">
      <div className="toolbar">
        <Segmented
          label="Section"
          value={sub}
          onChange={setSub}
          options={[
            { value: "graph", label: "Graph" },
            { value: "mods", label: "Is it used?" },
            { value: "issues", label: errors + warnings ? `Issues (${errors + warnings})` : "Issues" },
            { value: "insights", label: "Insights" },
            { value: "scan", label: "Scan" },
          ]}
        />
        <span className="grow" />
        <select
          className="select action"
          aria-label="Export"
          value={format}
          onChange={(e) => {
            const v = e.target.value;
            setFormat("");
            if (v) void save(v);
          }}
        >
          <option value="">Export…</option>
          {GRAPH_EXPORTS.map((f) => (
            <option key={f.ext} value={f.ext}>
              {f.label}
            </option>
          ))}
        </select>
        <Button disabled={state?.loading} onClick={() => void loadGraph(source, true)} title="Read the mods again">
          <RefreshCw size={13} className={state?.loading ? "spin" : ""} />
          Re-run
        </Button>
      </div>
      {state?.error && <div className="note error">{state.error}</div>}
      {sub === "graph" && <GraphView g={g} source={source} name={name} selected={selected} setSelected={setSelected} focus={focus} setFocus={setFocus} />}
      {sub === "mods" && <ModsTable source={source} g={g} onShow={show} />}
      {sub === "issues" && <Problems list={g.issues} g={g} source={source} onShow={show} empty="No problems found: every dependency is there and fits." />}
      {sub === "insights" && <Problems list={g.insights} g={g} source={source} onShow={show} empty="Nothing stands out." />}
      {sub === "scan" && <Scan g={g} />}
    </div>
  );
}

// -------------------------------------------------------------------- graph

const SAT_KIND: Record<"item" | "recipe" | "tag" | "config", RelationKind> = { item: "makes", recipe: "materials", tag: "tags", config: "config" };

function GraphView({ g, source, name, selected, setSelected, focus, setFocus }: {
  g: ModGraph;
  source: GraphSource;
  name: string;
  selected: string | null;
  setSelected(id: string | null): void;
  focus: string | null;
  setFocus(id: string | null): void;
}) {
  const light = useLight();
  const canvas = useRef<GraphHandle>(null);
  const [query, setQuery] = useState("");
  const [showMc, setShowMc] = useState(false);
  const [showBundled, setShowBundled] = useState(false);
  const [showScripts, setShowScripts] = useState(true);
  const [hideAlone, setHideAlone] = useState(false);
  const [off, setOff] = useState<Set<RelationKind>>(new Set());
  const [hoverKind, setHoverKind] = useState<RelationKind | null>(null);
  const [minWeight, setMinWeight] = useState(1);
  const [colourBy, setColourBy] = useState<ColourBy>("cluster");
  const [labels, setLabels] = useState<LabelMode>("auto");
  const [neighbours, setNeighbours] = useState(true);
  const [arrows, setArrows] = useState(true);
  const [forces, setForces] = useState<Forces>(DEFAULT_FORCES);
  const [frozen, setFrozen] = useState(false);
  const [usage, setUsage] = useState<Usage | null>(null);
  const [verdicts, setVerdicts] = useState<Map<string, UsageRow> | null>(null);
  const [cpu, setCpu] = useState<Map<string, number> | null | "none">(null);
  const { run } = useStore.getState();

  const byId = useMemo(() => new Map(g.nodes.map((n) => [n.id, n])), [g]);
  const counts = useMemo(() => {
    const m = new Map<RelationKind, number>();
    for (const e of g.edges) m.set(e.kind, (m.get(e.kind) ?? 0) + 1);
    return m;
  }, [g]);

  // Details of the selected (or focused) mod.
  const detailOf = focus ?? (selected && byId.has(selected) ? selected : null);
  useEffect(() => {
    setUsage(null);
    if (!detailOf) return;
    let live = true;
    backend.usage(source, detailOf).then((u) => live && setUsage(u), () => undefined);
    return () => void (live = false);
  }, [detailOf, g]);

  useEffect(() => {
    if (colourBy === "use" && !verdicts) void run(backend.usages(source)).then((r) => r && setVerdicts(new Map(r.map((x) => [x.id, x]))));
    if (colourBy === "cpu" && !cpu)
      backend.runtime(source).then(
        (r) => setCpu(r.kind === "log" ? "none" : cpuShare(r)),
        () => setCpu("none"),
      );
  }, [colourBy]);

  // Clusters by size: the biggest eight get a colour, the rest share grey.
  const clusterSlot = useMemo(() => {
    const n = new Map<number, number>();
    for (const x of g.nodes) if (x.kind !== "library" && x.kind !== "minecraft") n.set(x.cluster, (n.get(x.cluster) ?? 0) + 1);
    const order = [...n].filter(([, c]) => c > 1).sort((a, b) => b[1] - a[1] || a[0] - b[0]);
    return new Map(order.map(([c], i) => [c, i]));
  }, [g]);

  const colorOf = (n: GraphNode): string => {
    const pick = (i: number | undefined) => tone(i == null ? OTHER : (SLOTS[i] ?? OTHER), light);
    if (n.kind === "missing") return light ? "#d33a3b" : "#eb6263";
    if (colourBy === "kind") return pick({ mod: 0, script: 1, datapack: 2, bundled: 3, library: undefined, minecraft: undefined, missing: undefined }[n.kind]);
    if (colourBy === "use") {
      const v = verdicts?.get(n.id)?.verdict;
      return pick(v && { required: 0, used: 2, optional: 3, unused: undefined }[v]);
    }
    if (colourBy === "cpu") return heat(cpu && cpu !== "none" ? (cpu.get(n.id) ?? 0) : 0, light);
    return pick(clusterSlot.get(n.cluster));
  };

  const view = useMemo(() => {
    const edgeOn = (e: ModGraph["edges"][number]) => !off.has(e.kind) && (e.weight >= minWeight || ["requires", "optional", "incompatible"].includes(e.kind));
    const kindOn = (n: GraphNode) =>
      n.kind === "minecraft" ? showMc
      : n.kind === "bundled" || n.kind === "library" ? showBundled
      : n.kind === "script" || n.kind === "datapack" ? showScripts
      : true;
    let nodes = g.nodes.filter((n) => kindOn(n) && (n.kind !== "missing" || g.edges.some((e) => e.to === n.id && e.kind === "requires" && edgeOn(e))));
    if (focus) {
      const near = new Set([focus]);
      for (const e of g.edges) {
        if (!edgeOn(e)) continue;
        if (e.from === focus) near.add(e.to);
        if (e.to === focus) near.add(e.from);
      }
      nodes = g.nodes.filter((n) => near.has(n.id) && (n.id === focus || kindOn(n)));
    }
    let ids = new Set(nodes.map((n) => n.id));
    const edges = g.edges.filter((e) => ids.has(e.from) && ids.has(e.to) && edgeOn(e) && (!focus || e.from === focus || e.to === focus));
    if (hideAlone && !focus) {
      const linked = new Set(edges.flatMap((e) => [e.from, e.to]));
      nodes = nodes.filter((n) => linked.has(n.id));
      ids = new Set(nodes.map((n) => n.id));
    }
    return { nodes, edges };
  }, [g, off, minWeight, showMc, showBundled, showScripts, hideAlone, focus]);

  const nodes: VNode[] = useMemo(() => {
    const out: VNode[] = view.nodes.map((n) => {
      const c = n.counts;
      const has = [[c.items, "items"], [c.recipes, "recipes"], [c.tags, "tags"], [c.configs, "configs"]].filter(([x]) => x).map(([x, w]) => `${Number(x).toLocaleString("en")} ${w}`);
      const extra =
        colourBy === "cpu" && cpu && cpu !== "none" ? `${(100 * (cpu.get(n.id) ?? 0)).toFixed(1)} % of the CPU time in the last game`
        : colourBy === "use" ? VERDICT[verdicts?.get(n.id)?.verdict ?? "optional"].label
        : undefined;
      return {
        id: n.id,
        label: n.name,
        r: n.id === focus ? 17 : 5 + Math.min(12, Math.log2(1 + c.items + c.recipes / 2 + c.classes / 60) * 1.15),
        color: colorOf(n),
        hollow: n.kind === "missing" || n.kind === "minecraft",
        minor: n.kind === "bundled" || n.kind === "library",
        detail: [`${KIND_LABEL[n.kind]}${n.version ? ` ${n.version}` : ""}`, has.join(" · "), extra].filter(Boolean).join("\n"),
      };
    });
    // Focus view: the mod's own content around it.
    const c = focus && usage?.id === focus ? usage.content : undefined;
    if (c) {
      const sat = (what: keyof typeof SAT_KIND, id: string, detail: string) =>
        out.push({ id: `${what}:${id}`, label: id.split(/[/:]/).pop()!.replace(/\.json$/, ""), r: 4, minor: true, color: tone(RELATION_COLOR[SAT_KIND[what]], light), detail });
      if (!off.has("makes")) c.items.slice(0, 24).forEach((i) => sat("item", i, `Item ${i}`));
      if (!off.has("materials")) c.recipes.slice(0, 24).forEach((r) => sat("recipe", r.file, `Recipe (${r.type})\n${r.outputs.join(", ") || "?"} from ${r.inputs.slice(0, 6).join(", ") || "?"}`));
      if (!off.has("tags")) c.tags.slice(0, 16).forEach((t) => sat("tag", t.id, `Tag #${t.id}\n${t.entries} entries`));
      if (!off.has("config")) c.configs.slice(0, 12).forEach((f) => sat("config", f, `Config ${f}`));
    }
    return out;
  }, [view.nodes, colourBy, verdicts, cpu, light, focus, usage, clusterSlot, off]);

  const edges: VEdge[] = useMemo(() => {
    const out: VEdge[] = view.edges.map((e) => ({
      from: e.from,
      to: e.to,
      kind: e.kind,
      weight: e.weight,
      dashed: e.kind === "optional" || e.fine,
      detail: e.evidence.slice(0, 3).map((x) => x.text).join("\n"),
    }));
    if (focus) for (const n of nodes) {
      const what = n.id.split(":")[0] as keyof typeof SAT_KIND;
      if (n.minor && what in SAT_KIND && !byId.has(n.id)) out.push({ from: focus, to: n.id, kind: SAT_KIND[what], weight: 1 });
    }
    return out;
  }, [view.edges, focus, nodes]);

  // Another set of nodes: show all of it.
  useEffect(() => canvas.current?.fit(), [focus, usage?.id === focus]);

  const { matches, hits } = useSearch(query, source, view.nodes);
  const visible = (id: string) => view.nodes.some((n) => n.id === id);
  const go = (id: string) => {
    if (focus) return setFocus(id);
    setSelected(id);
    if (visible(id)) canvas.current?.centre(id);
  };
  const toggle = (k: RelationKind) => setOff((s) => (s.has(k) ? new Set([...s].filter((x) => x !== k)) : new Set([...s, k])));
  const open = (id: string) => {
    if (!byId.has(id)) return;
    setFocus(id);
    setSelected(id);
    setQuery("");
  };

  return (
    <div className="graph-page">
      <aside className="graph-side" aria-label="What to show">
        <div className="search">
          <Search size={14} />
          <input className="input" placeholder="Mods, items, tags, recipes…" aria-label="Search mods, items, tags and recipes" value={query} onChange={(e) => setQuery(e.target.value)} />
        </div>
        {query.trim().length > 1 && <Hits nodes={g.nodes} query={query} hits={hits} onPick={go} />}
        <Segmented
          label="Mode"
          value={focus ? "focus" : "all"}
          onChange={(v) => setFocus(v === "focus" ? (selected && byId.has(selected) ? selected : (view.nodes[0]?.id ?? null)) : null)}
          options={[
            { value: "all", label: "All mods" },
            { value: "focus", label: "Focus" },
          ]}
        />
        <section>
          <h3>Show</h3>
          <Toggle label="Minecraft (vanilla)" on={showMc} set={setShowMc} />
          <Toggle label="Mods inside other jars" on={showBundled} set={setShowBundled} n={g.summary.bundled} />
          <Toggle label="Data packs and scripts" on={showScripts} set={setShowScripts} n={g.summary.scripts} />
          <Toggle label="Hide unconnected mods" on={hideAlone} set={setHideAlone} />
        </section>
        <section>
          <h3>
            Relations
            <button type="button" className="link" onClick={() => setOff(off.size ? new Set() : new Set(RELATIONS.map((r) => r.id)))}>
              {off.size ? "All" : "None"}
            </button>
          </h3>
          {RELATIONS.filter((r) => counts.get(r.id)).map((r) => (
            <label key={r.id} className={`rel ${off.has(r.id) ? "off" : ""}`} title={`A → B: A ${r.hint}`} onPointerEnter={() => setHoverKind(r.id)} onPointerLeave={() => setHoverKind(null)}>
              <input type="checkbox" checked={!off.has(r.id)} onChange={() => toggle(r.id)} />
              <i style={{ background: relColor(r.id) }} />
              <span className="grow truncate">{r.label}</span>
              <em>{counts.get(r.id)}</em>
            </label>
          ))}
          <Slider label="Minimum weight" value={minWeight} min={1} max={50} set={setMinWeight} title="Hide relations backed by fewer recipes, tags or classes. Dependencies and conflicts always show." />
        </section>
        <section>
          <h3>Appearance</h3>
          <div className="opt">
            <span>Colour by</span>
            <select className="select" value={colourBy} onChange={(e) => setColourBy(e.target.value as ColourBy)}>
              <option value="cluster">Group</option>
              <option value="kind">Kind</option>
              <option value="use">Is it used?</option>
              {"pack" in source && <option value="cpu">CPU in the last game</option>}
            </select>
          </div>
          <ColourKey by={colourBy} light={light} missing={colourBy === "cpu" && cpu === "none"} />
          <div className="opt">
            <span>Labels</span>
            <select className="select" value={labels} onChange={(e) => setLabels(e.target.value as LabelMode)}>
              <option value="auto">Where they fit</option>
              <option value="all">All</option>
              <option value="none">None</option>
            </select>
          </div>
          <Toggle label="Highlight neighbours" on={neighbours} set={setNeighbours} />
          <Toggle label="Arrow heads" on={arrows} set={setArrows} />
        </section>
        <section>
          <h3>Layout</h3>
          <Slider label="Repulsion" value={forces.repulsion} min={10} max={400} set={(repulsion) => setForces({ ...forces, repulsion })} />
          <Slider label="Link length" value={forces.link} min={20} max={400} set={(link) => setForces({ ...forces, link })} />
          <Slider label="Gravity" value={forces.gravity} min={0} max={400} set={(gravity) => setForces({ ...forces, gravity })} />
          <div className="row">
            <Button size="sm" onClick={() => canvas.current?.relayout()}>
              <Shuffle size={12} />
              Arrange
            </Button>
            <Button size="sm" onClick={() => canvas.current?.fit()}>
              <Maximize size={12} />
              Fit
            </Button>
            <Button size="sm" onClick={() => canvas.current?.unpin()} title="Let moved nodes go">
              <PinOff size={12} />
              Unpin
            </Button>
          </div>
          <Toggle label="Freeze" on={frozen} set={setFrozen} />
        </section>
      </aside>
      <GraphCanvas
        ref={canvas}
        nodes={nodes}
        edges={edges}
        selected={selected}
        matches={matches}
        highlightKind={hoverKind}
        neighbours={neighbours}
        arrows={arrows}
        labels={labels}
        forces={forces}
        frozen={frozen}
        light={light}
        onSelect={(id) => setSelected(id && byId.has(id) ? id : null)}
        onOpen={open}
      />
      <aside className="graph-info" aria-label="Details">
        {detailOf ? (
          <Details nameOf={(id) => byId.get(id)?.name ?? id} node={byId.get(detailOf)!} usage={usage} focused={!!focus} onGo={go} onFocus={() => open(detailOf)} onClose={() => (focus ? setFocus(null) : setSelected(null))} />
        ) : (
          <PackSummary g={g} name={name} />
        )}
      </aside>
    </div>
  );
}

/** CPU share per mod over the whole recording; platform code (Minecraft, Java, drivers) left out. */
function cpuShare(r: RuntimeReport): Map<string, number> {
  const total = r.phases.reduce((s, p) => s + p.mods.reduce((a, m) => a + m.ms, 0), 0) || 1;
  const m = new Map<string, number>();
  for (const p of r.phases) for (const x of p.mods) m.set(x.id, (m.get(x.id) ?? 0) + x.ms / total);
  return m;
}

function useSearch(query: string, source: GraphSource, nodes: GraphNode[]) {
  const [hits, setHits] = useState<SearchResult[] | null>(null);
  const q = query.trim().toLowerCase();
  useEffect(() => {
    setHits(null);
    if (q.length < 2) return;
    let live = true;
    const t = setTimeout(() => backend.findContent(source, q).then((h) => live && setHits(h), () => live && setHits([])), 250);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [q, source]);
  const matches = useMemo(() => {
    if (q.length < 2) return null;
    const ids = nodes.filter((n) => n.name.toLowerCase().includes(q) || n.id.includes(q)).map((n) => n.id);
    return new Set([...ids, ...(hits ?? []).map((h) => h.owner)]);
  }, [q, hits, nodes]);
  return { matches, hits };
}

function Hits({ nodes, query, hits, onPick }: { nodes: GraphNode[]; query: string; hits: SearchResult[] | null; onPick(id: string): void }) {
  const q = query.trim().toLowerCase();
  const mods = nodes.filter((n) => n.name.toLowerCase().includes(q) || n.id.includes(q)).slice(0, 8);
  return (
    <div className="hits-box">
      {mods.map((n) => (
        <button key={n.id} type="button" onClick={() => onPick(n.id)}>
          <span className="truncate">{n.name}</span>
          <em>{KIND_LABEL[n.kind]}</em>
        </button>
      ))}
      {hits?.map((h, i) => (
        <button key={i} type="button" onClick={() => onPick(h.owner)} title={`${h.what} ${h.id}, from ${h.owner_name}`}>
          <span className="truncate">
            <span className="mono">{h.id}</span>
            <small>{h.owner_name}</small>
          </span>
          <em>{h.how ? `${h.what} (${h.how} it)` : h.what}</em>
        </button>
      ))}
      {!hits && <div className="faint pad">Searching items and recipes…</div>}
      {hits && !hits.length && !mods.length && <div className="faint pad">Nothing found.</div>}
    </div>
  );
}

function ColourKey({ by, light, missing }: { by: ColourBy; light: boolean; missing: boolean }) {
  if (missing) return <p className="faint small">No recorded game yet. Launch this pack once.</p>;
  const c = (i: number) => slot(i);
  const rows: [string, string][] =
    by === "kind" ? [[c(0), "Mod"], [c(1), "Script"], [c(2), "Data pack"], [c(3), "Bundled mod"], [grey, "Library"]]
    : by === "use" ? [[c(0), "Required"], [c(2), "Used"], [c(3), "Optional"], [grey, "Stands alone"]]
    : by === "cpu" ? [[heat(0, light), "None"], [heat(0.1, light), "Some"], [heat(1, light), "Most"]]
    : [];
  if (!rows.length) return <p className="faint small">Mods that are closely related share a colour.</p>;
  return (
    <div className="legend">
      {rows.map(([color, label]) => (
        <span key={label}>
          <i className="round" style={{ background: color }} />
          {label}
        </span>
      ))}
    </div>
  );
}

function PackSummary({ g, name }: { g: ModGraph; name: string }) {
  const s = g.summary;
  const n = (v: number) => v.toLocaleString("en");
  return (
    <div className="info-pad">
      <h2>{name}</h2>
      <p className="muted">{[g.source.minecraft && `Minecraft ${g.source.minecraft}`, g.source.loader].filter(Boolean).join(" · ")}</p>
      <dl className="kv wide">
        <dt>Mods</dt>
        <dd>{n(s.mods)}</dd>
        <dt>Inside other jars</dt>
        <dd>{n(s.bundled)}</dd>
        <dt>Data packs, scripts</dt>
        <dd>{n(s.scripts)}</dd>
        <dt>Recipes</dt>
        <dd>{n(s.recipes)}</dd>
        <dt>Tags</dt>
        <dd>{n(s.tags)}</dd>
        <dt>Items</dt>
        <dd>{n(s.items)}</dd>
        <dt>Configs</dt>
        <dd>{n(s.configs)}</dd>
        <dt>Relations</dt>
        <dd>{n(s.relations)}</dd>
      </dl>
      <p className="row">
        <Badge tone={s.errors ? "error" : "ok"}>{s.errors} {s.errors === 1 ? "error" : "errors"}</Badge>
        <Badge tone={s.warnings ? "warn" : undefined}>{s.warnings} {s.warnings === 1 ? "warning" : "warnings"}</Badge>
      </p>
      {!!g.source.not_included && <p className="muted small">{g.source.not_included} mods are only listed in this archive, not included, so they are missing from the graph.</p>}
      <p className="faint small">Click a mod to see who uses it. Double-click to focus on it with its items, recipes, tags and configs.</p>
      <p className="faint small">Scroll to zoom, drag to pan or to move a mod, F to fit everything.</p>
    </div>
  );
}

function Details({ nameOf, node, usage, focused, onGo, onFocus, onClose }: { nameOf(id: string): string; node: GraphNode; usage: Usage | null; focused: boolean; onGo(id: string): void; onFocus(): void; onClose(): void }) {
  const v = usage && VERDICT[usage.verdict];
  const c = node.counts;
  return (
    <div className="info-pad">
      <div className="info-head">
        <h2 className="grow">{node.name}</h2>
        {!focused && (
          <IconButton size="sm" label="Focus on this mod" onClick={onFocus}>
            <Crosshair size={14} />
          </IconButton>
        )}
        <IconButton size="sm" label={focused ? "Back to all mods" : "Close"} onClick={onClose}>
          <X size={14} />
        </IconButton>
      </div>
      <p className="muted">
        {KIND_LABEL[node.kind]}
        {node.version && <span className="mono"> {node.version}</span>}
        {node.library && " · library"}
      </p>
      {node.file && <p className="mono faint selectable wrap">{node.file}</p>}
      {!usage ? (
        <p className="faint">
          <LoaderCircle size={13} className="spin" />
        </p>
      ) : (
        <>
          {(node.kind === "mod" || node.kind === "bundled") && (
            <div className="verdict">
              <Badge tone={v!.tone}>{v!.label}</Badge>
              <span>{usage.reason}</span>
            </div>
          )}
          {usage.breaks.length > 0 && <p className="muted small">Without it these do not load: {usage.breaks.map(nameOf).join(", ")}.</p>}
          {usage.frees.length > 0 && <p className="muted small">Only needed by it: {usage.frees.map(nameOf).join(", ")}.</p>}
          <Relations title="Used by" list={usage.used_by} onGo={onGo} icon={<ArrowLeft size={12} />} empty="Nothing in this pack refers to it." />
          <Relations title="Uses" list={usage.uses} onGo={onGo} icon={<ArrowRight size={12} />} empty="It does not refer to other mods." />
          <h3>Contents</h3>
          <dl className="kv wide">
            {([["Items", c.items], ["Recipes", c.recipes], ["Tags", c.tags], ["Classes", c.classes], ["Mixins", c.mixins]] as const).filter(([, n]) => n).map(([k, n]) => (
              <FragmentRow key={k} k={k} v={n.toLocaleString("en")} />
            ))}
            {node.size > 0 && <FragmentRow k="Size" v={fmt.bytes(node.size)} />}
          </dl>
          {node.configs.length > 0 && (
            <>
              <h3>Configs</h3>
              <ul className="files">
                {node.configs.slice(0, 20).map((f) => (
                  <li key={f} className="mono selectable wrap">
                    {f}
                  </li>
                ))}
              </ul>
            </>
          )}
        </>
      )}
    </div>
  );
}

const FragmentRow = ({ k, v }: { k: string; v: string }) => (
  <>
    <dt>{k}</dt>
    <dd>{v}</dd>
  </>
);

function Relations({ title, list, onGo, icon, empty }: { title: string; list: Related[]; onGo(id: string): void; icon: ReactNode; empty: string }) {
  return (
    <>
      <h3>
        {title}
        <em>{list.length || ""}</em>
      </h3>
      {!list.length && <p className="faint small">{empty}</p>}
      {list.map((r) => (
        <details key={r.id} className="related">
          <summary>
            {icon}
            <button type="button" className="link truncate" onClick={() => onGo(r.id)}>
              {r.name}
            </button>
            <span className="chips">
              {r.relations.map((x) => (
                <i key={x.kind} style={{ background: relColor(x.kind) }} title={REL[x.kind].label} />
              ))}
            </span>
          </summary>
          {r.relations.map((x) => (
            <div key={x.kind} className="why">
              <b>
                {REL[x.kind].label}
                {x.weight > 1 && ` ×${x.weight}`}
              </b>
              {x.evidence.slice(0, 6).map((e, i) => (
                <p key={i} title={e.file} className="wrap selectable">
                  {e.text}
                </p>
              ))}
              {x.evidence.length > 6 && <p className="faint">and more</p>}
            </div>
          ))}
        </details>
      ))}
    </>
  );
}

// -------------------------------------------------------------------- table

function ModsTable({ source, g, onShow }: { source: GraphSource; g: ModGraph; onShow(id: string): void }) {
  const [rows, setRows] = useState<UsageRow[] | null>(null);
  const [only, setOnly] = useState<"all" | Verdict>("all");
  const [q, setQ] = useState("");
  const { run } = useStore.getState();
  useEffect(() => void run(backend.usages(source)).then((r) => setRows(r ?? [])), [g]);
  if (!rows) return <Empty icon={<LoaderCircle size={24} className="spin" />} title="Checking every mod" />;
  const n = (v: Verdict) => rows.filter((r) => r.verdict === v).length;
  const list = rows.filter((r) => (only === "all" || r.verdict === only) && (r.name + r.id + r.file).toLowerCase().includes(q.trim().toLowerCase()));
  return (
    <>
      <div className="toolbar">
        <div className="search">
          <Search size={14} />
          <input className="input" placeholder="Filter mods" aria-label="Filter mods" value={q} onChange={(e) => setQ(e.target.value)} />
        </div>
        <Segmented
          label="Verdict"
          value={only}
          onChange={setOnly}
          options={[{ value: "all", label: `All ${rows.length}` }, ...(Object.keys(VERDICT) as Verdict[]).map((v) => ({ value: v, label: `${VERDICT[v].label} ${n(v)}` }))]}
        />
      </div>
      <div className="list">
        <div className="trow head use-grid">
          <span>Mod</span>
          <span>Verdict</span>
          <span>Why</span>
          <span>Used by</span>
        </div>
        {list.map((r) => (
          <button key={r.id} type="button" className="trow use-grid" onClick={() => onShow(r.id)} title="Show in the graph">
            <span className="truncate">
              {r.name}
              {r.library && <em className="faint"> library</em>}
            </span>
            <span title={VERDICT[r.verdict].hint}>
              <Badge tone={VERDICT[r.verdict].tone}>{VERDICT[r.verdict].label}</Badge>
            </span>
            <span className="muted wrap">{r.reason}</span>
            <span className="num">{r.used_by || "–"}</span>
          </button>
        ))}
        {!list.length && <div className="note">No mod matches.</div>}
      </div>
    </>
  );
}

// ----------------------------------------------------------------- problems

export const SEVERITY: Record<Problem["severity"], ReactNode> = {
  error: <CircleAlert size={15} className="tone-error" aria-label="Error" />,
  warning: <TriangleAlert size={15} className="tone-warn" aria-label="Warning" />,
  info: <Info size={15} className="faint" aria-label="Note" />,
};

/** Libraries that nothing uses any more can go right away. */
function Leftovers({ p, g, packId }: { p: Problem; g: ModGraph; packId: string }) {
  const pack = useStore((s) => s.packs.find((x) => x.id === packId));
  const content = useStore((s) => s.content[packId]);
  const [busy, setBusy] = useState<string | null>(null);
  const files = new Map(g.nodes.filter((n) => p.mods?.includes(n.id) && n.file).map((n) => [n.file!.split(/[\\/]/).pop()!, n.name]));
  // What something in the pack asks for stays as long as that does.
  const gone = (content ?? []).filter((c) => !c.dependency && c.filename && files.has(c.filename));
  if (!pack || !gone.length) return null;
  return (
    <div className="actions-row" style={{ marginTop: 6 }}>
      {gone.slice(0, 12).map((c) => (
        <Button
          key={c.key}
          size="sm"
          disabled={busy !== null}
          onClick={async () => {
            setBusy(c.key);
            await removeContent(pack, c);
            setBusy(null);
          }}
        >
          {busy === c.key ? <LoaderCircle size={13} className="spin" /> : <Trash2 size={13} />}
          Remove {c.name}
        </Button>
      ))}
    </div>
  );
}

export function Problems({ list, g, source, onShow, empty }: { list: Problem[]; g?: ModGraph; source?: GraphSource; onShow?(id: string): void; empty: string }) {
  if (!list.length) return <Empty icon={<CircleCheck size={28} strokeWidth={1.5} />} title={empty} />;
  const known = new Map(g?.nodes.map((n) => [n.id, n.name]));
  return (
    <div className="page-body">
      <ul className="problems">
        {list.map((p, i) => (
          <ProblemRow
            key={i}
            p={p}
            known={known}
            onShow={onShow}
            extra={g && source && "pack" in source && p.kind === "unused_library" ? <Leftovers p={p} g={g} packId={source.pack} /> : undefined}
          />
        ))}
      </ul>
    </div>
  );
}

export const ProblemRow = memo(function ProblemRow({ p, known, onShow, extra }: { p: Problem; known?: Map<string, string>; onShow?(id: string): void; extra?: ReactNode }) {
  return (
    <li>
      {SEVERITY[p.severity]}
      <div className="grow">
        <div className="selectable">{p.message}</div>
        {p.suggestion && <div className="muted small selectable">{p.suggestion}</div>}
        {!!p.evidence?.length && (
          <details>
            <summary>Details</summary>
            {p.evidence.map((e, i) => (
              <div key={i} className="mono wrap selectable">
                {e}
              </div>
            ))}
          </details>
        )}
        {onShow && (
          <div className="mods">
            {p.mods?.filter((m) => !known || known.has(m)).slice(0, 8).map((m) => (
              <button key={m} type="button" className="link" onClick={() => onShow(m)}>
                {known?.get(m) ?? m}
              </button>
            ))}
          </div>
        )}
        {extra}
      </div>
    </li>
  );
});

// --------------------------------------------------------------------- scan

function Scan({ g }: { g: ModGraph }) {
  const r = g.run;
  const total = Math.max(1, r.total_ms);
  const jars = [...r.jars].sort((a, b) => b.ms - a.ms);
  const workers = Array.from({ length: r.workers }, (_, w) => r.jars.filter((j) => j.worker === w).reduce((s, j) => s + j.ms, 0));
  const scanMs = Math.max(1, ...r.jars.map((j) => j.start_ms + j.ms)) - Math.min(...r.jars.map((j) => j.start_ms), Infinity);
  const bytes = r.file_mix.reduce((s, [, b]) => s + b, 0);
  const mix = r.file_mix.slice(0, 6);
  const rest = bytes - mix.reduce((s, [, b]) => s + b, 0);
  return (
    <div className="page-body">
      <div className="stack">
        <p className="muted">How long reading this modpack took. For the game itself, see Diagnostics.</p>
        <Stats
          items={[
            { label: "Total", value: fmt.duration(r.total_ms) },
            { label: "Jars", value: r.jars.length },
            { label: "Classes read", value: r.classes.toLocaleString("en") },
            { label: "Unpacked", value: fmt.bytes(bytes) },
          ]}
        />
        <section className="panel">
          <div className="panel-head">
            <h2>Stages</h2>
          </div>
          <div className="panel-body rows">
            {r.stages.map((s) => (
              <div key={s.name} className="barrow">
                <span className="truncate">{s.name}</span>
                <div className="partbar" style={{ height: 10 }}>
                  <i style={{ marginLeft: `${(100 * s.start_ms) / total}%`, width: `${Math.max(0.3, (100 * s.ms) / total)}%`, background: slot(0) }} />
                </div>
                <em>{fmt.duration(s.ms)}</em>
              </div>
            ))}
          </div>
        </section>
        <div className="cols">
          <section className="panel">
            <div className="panel-head">
              <h2>Slowest jars</h2>
            </div>
            <table className="grid-table">
              <thead>
                <tr>
                  <th>Jar</th>
                  <th>Time</th>
                  <th>Size</th>
                  <th>Files</th>
                  <th>ms/MB</th>
                  <th>Worker</th>
                </tr>
              </thead>
              <tbody>
                {jars.slice(0, 15).map((j) => (
                  <tr key={j.file}>
                    <td className="wrap">{j.file}</td>
                    <td>{fmt.duration(j.ms)}</td>
                    <td>{fmt.bytes(j.size)}</td>
                    <td>{j.entries.toLocaleString("en")}</td>
                    <td>{(j.ms / Math.max(0.01, j.size / 1048576)).toFixed(0)}</td>
                    <td>{j.worker + 1}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </section>
          <div className="stack">
            <section className="panel">
              <div className="panel-head">
                <h2>Worker use</h2>
              </div>
              <div className="panel-body rows">
                {workers.map((ms, i) => (
                  <div key={i} className="barrow narrow">
                    <span>Worker {i + 1}</span>
                    <PartBar scale={scanMs} parts={[{ name: `Worker ${i + 1}`, value: ms, color: slot(0) }]} />
                    <em>{Math.min(100, Math.round((100 * ms) / scanMs))} %</em>
                  </div>
                ))}
              </div>
            </section>
            <section className="panel">
              <div className="panel-head">
                <h2>What the jars are made of</h2>
              </div>
              <div className="panel-body rows">
                {[...mix, ...(rest > 0 ? [["other", rest] as [string, number]] : [])].map(([k, b]) => (
                  <div key={k} className="barrow narrow">
                    <span className="mono">{k}</span>
                    <PartBar scale={mix[0]?.[1] ?? 1} parts={[{ name: k, value: b, color: slot(0) }]} />
                    <em>{fmt.bytes(b)}</em>
                  </div>
                ))}
              </div>
            </section>
          </div>
        </div>
      </div>
    </div>
  );
}

function Toggle({ label, on, set, n }: { label: string; on: boolean; set(v: boolean): void; n?: number }) {
  return (
    <div className="opt">
      <span className="grow">
        {label}
        {n != null && <em> {n}</em>}
      </span>
      <Switch label={label} checked={on} onChange={set} />
    </div>
  );
}

function Slider({ label, value, min, max, set, title }: { label: string; value: number; min: number; max: number; set(v: number): void; title?: string }) {
  return (
    <label className="slider" title={title}>
      <span>{label}</span>
      <input type="range" min={min} max={max} value={value} onChange={(e) => set(Number(e.target.value))} />
      <em>{value}</em>
    </label>
  );
}
