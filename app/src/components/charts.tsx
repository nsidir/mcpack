import { type ReactNode, useEffect, useRef, useState } from "react";
import { OTHER, SLOTS } from "../graph/colors";
import { place } from "../graph/GraphCanvas";

export const slot = (i: number) => `light-dark(${(SLOTS[i] ?? OTHER).light}, ${(SLOTS[i] ?? OTHER).dark})`;
export const grey = `light-dark(${OTHER.light}, ${OTHER.dark})`;

function useWidth() {
  const ref = useRef<HTMLDivElement>(null);
  const [w, setW] = useState(600);
  useEffect(() => {
    const ro = new ResizeObserver(([e]) => setW(e.contentRect.width));
    ro.observe(ref.current!);
    return () => ro.disconnect();
  }, []);
  return [ref, w] as const;
}

/** Round axis steps: 0, 1 or 2 or 5 × 10ⁿ. */
function ticks(max: number, n: number): number[] {
  const raw = Math.max(max, 1e-9) / n;
  const p = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 5, 10].map((m) => m * p).find((s) => s >= raw)!;
  return Array.from({ length: Math.ceil(max / step) + 1 }, (_, i) => +(i * step).toPrecision(6));
}

const clock = (ms: number) => {
  const s = Math.round(ms / 1000);
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
};

export interface Series {
  name: string;
  values: number[];
  color: string;
  /** Wash under the line. */
  area?: boolean;
}

export function LineChart({
  x,
  series,
  unit,
  height = 150,
  max,
  marks = [],
  limit,
  label,
}: {
  /** Milliseconds since the start. */
  x: number[];
  series: Series[];
  unit: string;
  height?: number;
  max?: number;
  /** Vertical markers: time and name. */
  marks?: [number, string][];
  /** Horizontal reference line. */
  limit?: { value: number; label: string };
  label: string;
}) {
  const [ref, w] = useWidth();
  const [at, setAt] = useState<number | null>(null);
  const pad = { l: 46, r: 12, t: 16, b: 20 };
  const top = Math.max(1e-6, max ?? 0, limit?.value ?? 0, ...series.flatMap((s) => s.values));
  const ys = ticks(top, 3);
  const yMax = ys[ys.length - 1];
  const end = Math.max(1, x[x.length - 1] ?? 1);
  const px = (t: number) => pad.l + (t / end) * (w - pad.l - pad.r);
  const py = (v: number) => height - pad.b - (v / yMax) * (height - pad.t - pad.b);
  const line = (v: number[]) => v.map((y, i) => `${i ? "L" : "M"}${px(x[i]).toFixed(1)},${py(y).toFixed(1)}`).join("");
  const gap = [1, 2, 5, 10, 20, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14_400].find((s) => end / 1000 / s <= 6) ?? 28_800;
  const xs = Array.from({ length: Math.floor(end / 1000 / gap) + 1 }, (_, i) => i * gap * 1000);
  const n = (v: number) => (v >= 10_000 ? `${(v / 1000).toFixed(0)}K` : v.toLocaleString("en", { maximumFractionDigits: v < 10 ? 1 : 0 }));
  return (
    <div className="chart" ref={ref}>
      {series.length > 1 && (
        <div className="legend">
          {series.map((s) => (
            <span key={s.name}>
              <i style={{ background: s.color }} />
              {s.name}
            </span>
          ))}
        </div>
      )}
      <svg
        width={w}
        height={height}
        role="img"
        aria-label={label}
        onPointerMove={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          const t = ((e.clientX - r.left - pad.l) / Math.max(1, w - pad.l - pad.r)) * end;
          let best = 0;
          for (let i = 1; i < x.length; i++) if (Math.abs(x[i] - t) < Math.abs(x[best] - t)) best = i;
          setAt(x.length ? best : null);
        }}
        onPointerLeave={() => setAt(null)}
      >
        {ys.map((v) => (
          <g key={v}>
            <line x1={pad.l} x2={w - pad.r} y1={py(v)} y2={py(v)} className="grid" />
            <text x={pad.l - 7} y={py(v) + 3.5} textAnchor="end">
              {n(v)}
            </text>
          </g>
        ))}
        {xs.map((t) => (
          <text key={t} x={px(t)} y={height - 5} textAnchor={t === 0 ? "start" : "middle"}>
            {clock(t)}
          </text>
        ))}
        {marks
          .filter(([t]) => t <= end)
          .map(([t, name], i, all) => (
            <g key={i}>
              <line x1={px(t)} x2={px(t)} y1={pad.t - 4} y2={height - pad.b} className="mark" />
              {(px(all[i + 1]?.[0] ?? end) - px(t) > name.length * 6 + 8) && (
                <text x={px(t) + 4} y={pad.t - 5}>
                  {name}
                </text>
              )}
            </g>
          ))}
        {series.map((s) => (
          <g key={s.name}>
            {s.area && x.length > 1 && <path d={`${line(s.values)}L${px(end)},${py(0)}L${px(x[0])},${py(0)}Z`} fill={s.color} opacity={0.12} />}
            <path d={line(s.values)} fill="none" stroke={s.color} strokeWidth={s.area ? 1.5 : 2} strokeLinejoin="round" strokeLinecap="round" />
          </g>
        ))}
        {limit && (
          <g>
            <line x1={pad.l} x2={w - pad.r} y1={py(limit.value)} y2={py(limit.value)} className="limit" />
            <text x={w - pad.r} y={py(limit.value) - 5} textAnchor="end">
              {limit.label}
            </text>
          </g>
        )}
        {at != null && x[at] != null && (
          <g>
            <line x1={px(x[at])} x2={px(x[at])} y1={pad.t} y2={height - pad.b} className="cross" />
            {series.map((s) => (
              <circle key={s.name} cx={px(x[at])} cy={py(s.values[at] ?? 0)} r={4} fill={s.color} stroke="var(--surface)" strokeWidth={2} />
            ))}
          </g>
        )}
      </svg>
      {at != null && x[at] != null && (
        <div className="viz-tip" style={place(px(x[at]), pad.t, w)}>
          <b>{clock(x[at])}</b>
          {series.map((s) => (
            <span key={s.name} className="tip-row">
              <i style={{ background: s.color }} />
              {s.name}
              <em>
                {n(s.values[at] ?? 0)} {unit}
              </em>
            </span>
          ))}
        </div>
      )}
    </div>
  );
}

/** One horizontal bar made of parts (a thread by mod, a mod by thread). `scale` is the full width. */
export function PartBar({ parts, scale, height = 10 }: { parts: { name: string; value: number; color: string; note?: string }[]; scale: number; height?: number }) {
  return (
    <div className="partbar" style={{ height }}>
      {parts
        .filter((p) => p.value > 0)
        .map((p) => (
          <i key={p.name} style={{ width: `${Math.min(100, (100 * p.value) / Math.max(scale, 1e-9))}%`, background: p.color }} title={p.note ? `${p.name}: ${p.note}` : p.name} />
        ))}
    </div>
  );
}

export function Stats({ items }: { items: { label: string; value: ReactNode; note?: string }[] }) {
  return (
    <dl className="tiles">
      {items.map((i) => (
        <div key={i.label} className="tile" title={i.note}>
          <dt>{i.label}</dt>
          <dd>{i.value}</dd>
          {i.note && <span>{i.note}</span>}
        </div>
      ))}
    </dl>
  );
}
