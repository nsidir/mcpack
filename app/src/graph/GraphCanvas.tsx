import { forwardRef, type PointerEvent, useEffect, useImperativeHandle, useRef, useState } from "react";
import { RELATIONS, type RelationKind } from "../api";
import { RELATION_COLOR, tone } from "./colors";
import { DEFAULT_FORCES, type Forces, Layout } from "./layout";

export interface VNode {
  id: string;
  label: string;
  r: number;
  color: string;
  /** Drawn as a ring (missing or not a mod). */
  hollow?: boolean;
  /** Second line of the tooltip. */
  detail?: string;
  /** Small nodes only get a label when there is room. */
  minor?: boolean;
}

export interface VEdge {
  from: string;
  to: string;
  kind: RelationKind;
  weight: number;
  dashed?: boolean;
  detail?: string;
}

export interface GraphHandle {
  fit(): void;
  relayout(): void;
  unpin(): void;
  /** Bring a node to the centre. */
  centre(id: string): void;
  png(): string;
}

export type LabelMode = "auto" | "all" | "none";

interface Props {
  nodes: VNode[];
  edges: VEdge[];
  selected: string | null;
  /** Matches of the search box; everything else fades. */
  matches: Set<string> | null;
  highlightKind: RelationKind | null;
  neighbours: boolean;
  arrows: boolean;
  labels: LabelMode;
  forces: Forces;
  frozen: boolean;
  light: boolean;
  onSelect(id: string | null): void;
  onOpen(id: string): void;
}

const LABEL = Object.fromEntries(RELATIONS.map((r) => [r.id, r.label])) as Record<RelationKind, string>;
const MIN_ZOOM = 0.08;
const MAX_ZOOM = 5;

export const GraphCanvas = forwardRef<GraphHandle, Props>(function GraphCanvas(props, ref) {
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const layout = useRef(new Layout());
  const cam = useRef({ x: 0, y: 0, k: 1 });
  /** Keep everything in view until the user moves the camera. */
  const follow = useRef(true);
  const dirty = useRef(true);
  const p = useRef(props);
  p.current = props;
  const hover = useRef<{ node?: string; edge?: number }>({});
  const drag = useRef<{ x: number; y: number; node?: string; moved: boolean } | null>(null);
  const [tip, setTip] = useState<{ x: number; y: number; title: string; detail?: string } | null>(null);
  const [status, setStatus] = useState({ zoom: 1, settled: false, ms: 0, iterations: 0 });

  const size = () => ({ w: wrap.current?.clientWidth ?? 1, h: wrap.current?.clientHeight ?? 1 });

  const fit = () => {
    const bodies = layout.current.bodies;
    if (!bodies.length) return;
    let [x0, y0, x1, y1] = [Infinity, Infinity, -Infinity, -Infinity];
    for (const b of bodies) {
      x0 = Math.min(x0, b.x - b.r);
      x1 = Math.max(x1, b.x + b.r);
      y0 = Math.min(y0, b.y - b.r);
      y1 = Math.max(y1, b.y + b.r);
    }
    const { w, h } = size();
    const k = Math.min(1.4, Math.max(MIN_ZOOM, Math.min((w - 110) / (x1 - x0 + 1), (h - 70) / (y1 - y0 + 1))));
    cam.current = { x: (x0 + x1) / 2, y: (y0 + y1) / 2, k };
    dirty.current = true;
  };

  useImperativeHandle(ref, () => ({
    fit() {
      follow.current = true;
      fit();
    },
    relayout() {
      follow.current = true;
      layout.current.restart();
    },
    unpin() {
      for (const b of layout.current.bodies) b.pinned = false;
      layout.current.heat(0.4);
    },
    centre(id) {
      const b = layout.current.get(id);
      if (!b) return;
      follow.current = false;
      cam.current = { x: b.x, y: b.y, k: Math.max(cam.current.k, 1) };
      dirty.current = true;
    },
    png: () => canvas.current!.toDataURL("image/png"),
  }));

  useEffect(() => {
    layout.current.set(
      props.nodes.map((n) => ({ id: n.id, r: n.r })),
      props.edges.map((e) => ({ from: e.from, to: e.to, strength: Math.min(1, Math.log2(1 + e.weight) / 6) })),
    );
    dirty.current = true;
  }, [props.nodes, props.edges]);

  useEffect(() => {
    layout.current.forces = props.forces;
    if (props.forces !== DEFAULT_FORCES) layout.current.heat(0.5);
  }, [props.forces]);

  useEffect(() => {
    layout.current.frozen = props.frozen;
  }, [props.frozen]);

  dirty.current = true;

  // One loop for layout and drawing; it idles once nothing moves.
  useEffect(() => {
    let frame = 0;
    let last = 0;
    const loop = (t: number) => {
      const moved = layout.current.step();
      if (moved && follow.current) fit();
      if (moved || dirty.current) {
        dirty.current = false;
        draw();
      }
      if (t - last > 250) {
        last = t;
        const l = layout.current;
        const next = { zoom: cam.current.k, settled: l.settled || l.frozen, ms: l.stepMs, iterations: l.iterations };
        setStatus((s) => (s.zoom === next.zoom && s.settled === next.settled && s.iterations === next.iterations ? s : next));
      }
      frame = requestAnimationFrame(loop);
    };
    frame = requestAnimationFrame(loop);
    const ro = new ResizeObserver(() => {
      if (follow.current) fit();
      dirty.current = true;
    });
    ro.observe(wrap.current!);
    return () => {
      cancelAnimationFrame(frame);
      ro.disconnect();
    };
  }, []);

  function draw() {
    const cv = canvas.current;
    if (!cv) return;
    const { w, h } = size();
    const dpr = window.devicePixelRatio || 1;
    if (cv.width !== Math.round(w * dpr) || cv.height !== Math.round(h * dpr)) {
      cv.width = Math.round(w * dpr);
      cv.height = Math.round(h * dpr);
    }
    const g = cv.getContext("2d")!;
    const { nodes, edges, selected, matches, highlightKind, neighbours, arrows, labels, light } = p.current;
    const { x, y, k } = cam.current;
    const css = getComputedStyle(document.documentElement);
    const [bg, ink, ink2] = ["--bg", "--text", "--text-2"].map((v) => css.getPropertyValue(v));
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.fillStyle = bg;
    g.fillRect(0, 0, w, h);
    const sx = (v: number) => (v - x) * k + w / 2;
    const sy = (v: number) => (v - y) * k + h / 2;

    const focus = hover.current.node ?? selected;
    const near = new Set<string>();
    if (focus) {
      near.add(focus);
      for (const e of edges) {
        if (e.from === focus) near.add(e.to);
        if (e.to === focus) near.add(e.from);
      }
    }
    const dimNode = (id: string) => (matches ? !matches.has(id) : !!focus && neighbours && !near.has(id));

    // Several relations between the same two mods fan out.
    const lanes = new Map<string, number>();
    const scale = Math.min(1.3, Math.max(0.55, k));
    edges.forEach((e, i) => {
      const a = layout.current.get(e.from);
      const b = layout.current.get(e.to);
      if (!a || !b) return;
      const pair = e.from < e.to ? `${e.from}|${e.to}` : `${e.to}|${e.from}`;
      const lane = lanes.get(pair) ?? 0;
      lanes.set(pair, lane + 1);
      const on = highlightKind ? e.kind === highlightKind : matches ? matches.has(e.from) && matches.has(e.to) : !focus || !neighbours || e.from === focus || e.to === focus;
      const c = curve(a, b, lane, e.from < e.to);
      const [x0, y0, cx, cy, x1, y1] = [sx(c.x0), sy(c.y0), sx(c.cx), sy(c.cy), sx(c.x1), sy(c.y1)];
      const color = tone(RELATION_COLOR[e.kind], light);
      const strong = hover.current.edge === i || (!!focus && (e.from === focus || e.to === focus));
      g.globalAlpha = !on ? 0.07 : strong || highlightKind ? 0.95 : 0.55;
      g.strokeStyle = color;
      g.lineWidth = (0.9 + Math.min(2.2, Math.log2(1 + e.weight) * 0.3)) * scale * (hover.current.edge === i ? 1.8 : 1);
      g.setLineDash(e.dashed ? [5 * scale, 4 * scale] : []);
      g.beginPath();
      g.moveTo(x0, y0);
      g.quadraticCurveTo(cx, cy, x1, y1);
      g.stroke();
      if (arrows && k > 0.25) {
        const ang = Math.atan2(y1 - cy, x1 - cx);
        const s = 7 * scale;
        g.setLineDash([]);
        g.fillStyle = color;
        g.beginPath();
        g.moveTo(x1, y1);
        g.lineTo(x1 - s * Math.cos(ang - 0.42), y1 - s * Math.sin(ang - 0.42));
        g.lineTo(x1 - s * Math.cos(ang + 0.42), y1 - s * Math.sin(ang + 0.42));
        g.fill();
      }
    });
    g.setLineDash([]);

    for (const n of nodes) {
      const b = layout.current.get(n.id);
      if (!b) continue;
      const r = b.r * k;
      g.globalAlpha = dimNode(n.id) ? 0.16 : 1;
      g.beginPath();
      g.arc(sx(b.x), sy(b.y), Math.max(2, r), 0, Math.PI * 2);
      g.fillStyle = n.hollow ? bg : n.color;
      g.fill();
      g.lineWidth = n.hollow ? 2 : 1.5;
      g.strokeStyle = n.hollow ? n.color : bg;
      g.stroke();
      if (n.id === selected || n.id === hover.current.node) {
        g.beginPath();
        g.arc(sx(b.x), sy(b.y), Math.max(2, r) + 3, 0, Math.PI * 2);
        g.strokeStyle = ink;
        g.lineWidth = 1.5;
        g.stroke();
      }
      if (b.pinned) {
        g.beginPath();
        g.arc(sx(b.x), sy(b.y), 2, 0, Math.PI * 2);
        g.fillStyle = bg;
        g.fill();
      }
    }

    // Labels: biggest first, skipping those that would cover another.
    if (labels !== "none") {
      const taken: [number, number, number, number][] = [];
      const order = [...nodes].sort((a, b) => Number(b.id === focus) - Number(a.id === focus) || Number(!!a.minor) - Number(!!b.minor) || b.r - a.r);
      for (const n of order) {
        const b = layout.current.get(n.id);
        if (!b) continue;
        const dim = dimNode(n.id);
        if (dim && labels === "auto") continue;
        const px = n.minor ? 10 : Math.min(13, Math.max(10, 11 * Math.sqrt(k)));
        g.font = `${n.id === focus ? 600 : 500} ${px}px ${css.getPropertyValue("--font")}`;
        const tw = g.measureText(n.label).width;
        const lx = sx(b.x) - tw / 2;
        const ly = sy(b.y) + Math.max(2, b.r * k) + 3;
        if (lx > w || lx + tw < 0 || ly > h || ly + px < 0) continue;
        const box: [number, number, number, number] = [lx - 2, ly - 1, lx + tw + 2, ly + px + 1];
        if (labels === "auto" && n.id !== focus && taken.some((t) => box[0] < t[2] && box[2] > t[0] && box[1] < t[3] && box[3] > t[1])) continue;
        taken.push(box);
        g.globalAlpha = dim ? 0.25 : 1;
        g.textBaseline = "top";
        g.lineWidth = 3;
        g.lineJoin = "round";
        g.strokeStyle = bg;
        g.strokeText(n.label, lx, ly);
        g.fillStyle = n.minor ? ink2 : ink;
        g.fillText(n.label, lx, ly);
      }
    }
    g.globalAlpha = 1;
  }

  const at = (e: PointerEvent | WheelEvent) => {
    const r = canvas.current!.getBoundingClientRect();
    const [px, py] = [e.clientX - r.left, e.clientY - r.top];
    const { w, h } = size();
    const { x, y, k } = cam.current;
    return { px, py, x: (px - w / 2) / k + x, y: (py - h / 2) / k + y };
  };

  const pick = (x: number, y: number): { node?: string; edge?: number } => {
    const k = cam.current.k;
    let best: string | undefined;
    let dist = Infinity;
    for (const b of layout.current.bodies) {
      const d = Math.hypot(b.x - x, b.y - y) - b.r;
      if (d < 5 / k && d < dist) [best, dist] = [b.id, d];
    }
    if (best) return { node: best };
    const lanes = new Map<string, number>();
    let edge: number | undefined;
    dist = 6 / k;
    p.current.edges.forEach((e, i) => {
      const a = layout.current.get(e.from);
      const b = layout.current.get(e.to);
      if (!a || !b) return;
      const pair = e.from < e.to ? `${e.from}|${e.to}` : `${e.to}|${e.from}`;
      const lane = lanes.get(pair) ?? 0;
      lanes.set(pair, lane + 1);
      const c = curve(a, b, lane, e.from < e.to);
      for (let t = 0.05; t < 1; t += 0.05) {
        const u = 1 - t;
        const d = Math.hypot(u * u * c.x0 + 2 * u * t * c.cx + t * t * c.x1 - x, u * u * c.y0 + 2 * u * t * c.cy + t * t * c.y1 - y);
        if (d < dist) [edge, dist] = [i, d];
      }
    });
    return { edge };
  };

  // Not a React handler: those are passive, and the page must not scroll.
  useEffect(() => {
    const cv = canvas.current!;
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      const m = at(e);
      const k = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, cam.current.k * Math.exp(-e.deltaY * 0.0014)));
      const { w, h } = size();
      cam.current = { k, x: m.x - (m.px - w / 2) / k, y: m.y - (m.py - h / 2) / k };
      follow.current = false;
      dirty.current = true;
    };
    cv.addEventListener("wheel", wheel, { passive: false });
    return () => cv.removeEventListener("wheel", wheel);
  }, []);

  const name = (id: string) => p.current.nodes.find((n) => n.id === id)?.label ?? id;

  return (
    <div className="graph-canvas" ref={wrap}>
      <canvas
        ref={canvas}
        tabIndex={0}
        aria-label="Mod graph. The Mods tab lists the same relations as a table."
        style={{ cursor: tip ? "pointer" : "grab" }}
        onPointerDown={(e) => {
          const m = at(e);
          const hit = pick(m.x, m.y);
          drag.current = { x: e.clientX, y: e.clientY, node: hit.node, moved: false };
          e.currentTarget.setPointerCapture(e.pointerId);
        }}
        onPointerMove={(e) => {
          const m = at(e);
          const d = drag.current;
          if (d) {
            const [dx, dy] = [e.clientX - d.x, e.clientY - d.y];
            if (!d.moved && Math.hypot(dx, dy) < 4) return;
            d.moved = true;
            follow.current = false;
            const b = d.node && layout.current.get(d.node);
            if (b) {
              Object.assign(b, { x: m.x, y: m.y, pinned: true });
              layout.current.heat(0.25);
            } else {
              cam.current.x -= dx / cam.current.k;
              cam.current.y -= dy / cam.current.k;
            }
            [d.x, d.y] = [e.clientX, e.clientY];
            setTip(null);
            dirty.current = true;
            return;
          }
          const hit = pick(m.x, m.y);
          if (hit.node !== hover.current.node || hit.edge !== hover.current.edge) {
            hover.current = hit;
            dirty.current = true;
          }
          const n = hit.node && p.current.nodes.find((v) => v.id === hit.node);
          const v = hit.edge != null ? p.current.edges[hit.edge] : undefined;
          if (n) setTip({ x: m.px, y: m.py, title: n.label, detail: n.detail });
          else if (v) setTip({ x: m.px, y: m.py, title: `${name(v.from)} → ${name(v.to)}`, detail: [LABEL[v.kind], v.detail].filter(Boolean).join("\n") });
          else setTip(null);
        }}
        onPointerUp={(e) => {
          const d = drag.current;
          drag.current = null;
          if (d && !d.moved) {
            const m = at(e);
            const hit = pick(m.x, m.y);
            p.current.onSelect(hit.node ?? (hit.edge != null ? p.current.edges[hit.edge].from : null));
          }
        }}
        onPointerLeave={() => {
          hover.current = {};
          setTip(null);
          dirty.current = true;
        }}
        onDoubleClick={(e) => {
          const r = canvas.current!.getBoundingClientRect();
          const { w, h } = size();
          const { x, y, k } = cam.current;
          const hit = pick((e.clientX - r.left - w / 2) / k + x, (e.clientY - r.top - h / 2) / k + y);
          if (hit.node) p.current.onOpen(hit.node);
        }}
        onKeyDown={(e) => {
          if (e.key.toLowerCase() === "f" && !e.ctrlKey) {
            follow.current = true;
            fit();
          }
          if (e.key === "Escape") p.current.onSelect(null);
        }}
      />
      {tip && (
        <div className="viz-tip" style={place(tip.x, tip.y, size().w)}>
          <b>{tip.title}</b>
          {tip.detail && <span>{tip.detail}</span>}
        </div>
      )}
      <div className="graph-foot">
        <span>
          {props.nodes.length} nodes · {props.edges.length} relations · zoom {status.zoom.toFixed(2)} · {status.settled ? (props.frozen ? "frozen" : "settled") : "arranging"}
        </span>
        <span className="faint">
          layout step {status.ms.toFixed(2)} ms · {status.iterations} iterations
        </span>
      </div>
    </div>
  );
});

/** Keep a tooltip inside its box. */
export const place = (x: number, y: number, w: number) => (x > w - 260 ? { right: w - x + 12, top: y + 12 } : { left: x + 14, top: y + 12 });

function curve(a: { x: number; y: number; r: number }, b: { x: number; y: number; r: number }, lane: number, forward: boolean) {
  const [dx, dy] = [b.x - a.x, b.y - a.y];
  const d = Math.max(1, Math.hypot(dx, dy));
  const bend = lane === 0 ? 0 : Math.ceil(lane / 2) * 16 * (lane % 2 ? 1 : -1) * (forward ? 1 : -1);
  const [cx, cy] = [(a.x + b.x) / 2 - (dy / d) * bend, (a.y + b.y) / 2 + (dx / d) * bend];
  const da = Math.max(1, Math.hypot(cx - a.x, cy - a.y));
  const db = Math.max(1, Math.hypot(cx - b.x, cy - b.y));
  return {
    x0: a.x + ((cx - a.x) / da) * a.r,
    y0: a.y + ((cy - a.y) / da) * a.r,
    cx,
    cy,
    x1: b.x + ((cx - b.x) / db) * (b.r + 3),
    y1: b.y + ((cy - b.y) / db) * (b.r + 3),
  };
}
