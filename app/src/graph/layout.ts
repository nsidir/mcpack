// Force-directed layout: nodes push each other away, relations pull together, gravity keeps
// everything on screen. Plain arrays and one pass per frame; a few hundred nodes cost ~1 ms.

export interface Body {
  id: string;
  x: number;
  y: number;
  vx: number;
  vy: number;
  r: number;
  /** Fixed in place by the user. */
  pinned: boolean;
}

export interface Spring {
  a: number;
  b: number;
  /** 0..1 */
  strength: number;
}

export interface Forces {
  repulsion: number;
  link: number;
  gravity: number;
}

export const DEFAULT_FORCES: Forces = { repulsion: 100, link: 100, gravity: 100 };

const START_ENERGY = 1;
const COOL = 0.985;
const SETTLED = 0.004;

export class Layout {
  bodies: Body[] = [];
  springs: Spring[] = [];
  forces: Forces = { ...DEFAULT_FORCES };
  frozen = false;
  iterations = 0;
  /** Duration of the last step, smoothed. */
  stepMs = 0;
  private energy = 0;
  private index = new Map<string, number>();
  private degree: number[] = [];

  get settled() {
    return this.energy < SETTLED;
  }

  /** Replace the graph. Nodes that stay keep their place. */
  set(nodes: { id: string; r: number }[], links: { from: string; to: string; strength: number }[]) {
    const old = new Map(this.bodies.map((b) => [b.id, b]));
    const same = nodes.length === this.bodies.length && nodes.every((n) => old.has(n.id));
    this.index = new Map(nodes.map((n, i) => [n.id, i]));
    this.bodies = nodes.map((n, i) => {
      const o = old.get(n.id);
      if (o) return { ...o, r: n.r };
      // New nodes start on a sunflower spiral: no overlaps, no randomness.
      const d = 26 * Math.sqrt(i + 0.5);
      const a = i * 2.399963;
      return { id: n.id, x: d * Math.cos(a), y: d * Math.sin(a), vx: 0, vy: 0, r: n.r, pinned: false };
    });
    this.springs = [];
    this.degree = nodes.map(() => 0);
    for (const l of links) {
      const a = this.index.get(l.from);
      const b = this.index.get(l.to);
      if (a == null || b == null || a === b) continue;
      this.springs.push({ a, b, strength: l.strength });
      this.degree[a]++;
      this.degree[b]++;
    }
    this.heat(same ? 0.3 : START_ENERGY);
  }

  get(id: string): Body | undefined {
    const i = this.index.get(id);
    return i == null ? undefined : this.bodies[i];
  }

  heat(energy = 0.5) {
    this.energy = Math.max(this.energy, energy);
  }

  restart() {
    const n = this.bodies.length;
    this.bodies.forEach((b, i) => {
      if (b.pinned) return;
      const d = 26 * Math.sqrt(((i * 7) % n) + 0.5);
      const a = i * 2.399963;
      Object.assign(b, { x: d * Math.cos(a), y: d * Math.sin(a), vx: 0, vy: 0 });
    });
    this.heat(START_ENERGY);
  }

  /** Advance once. Returns whether anything moved. */
  step(): boolean {
    if (this.frozen || this.settled || !this.bodies.length) return false;
    const t0 = performance.now();
    const { bodies, springs, degree, energy } = this;
    const n = bodies.length;
    const push = 6000 * (this.forces.repulsion / 100);
    const length = 85 * (this.forces.link / 100);
    const pull = 0.03 * (this.forces.gravity / 100);
    for (let i = 0; i < n; i++) {
      const a = bodies[i];
      for (let j = i + 1; j < n; j++) {
        const b = bodies[j];
        let dx = a.x - b.x;
        let dy = a.y - b.y;
        let d2 = dx * dx + dy * dy;
        if (d2 > 490_000) continue;
        if (d2 < 0.01) {
          dx = (i - j) * 0.1;
          dy = 0.1;
          d2 = dx * dx + dy * dy;
        }
        const d = Math.sqrt(d2);
        const room = a.r + b.r + 10;
        let f = (push / d2) * energy;
        if (d < room) f += ((room - d) / 2) * Math.max(energy, 0.15);
        f /= d;
        a.vx += dx * f;
        a.vy += dy * f;
        b.vx -= dx * f;
        b.vy -= dy * f;
      }
    }
    for (const s of springs) {
      const a = bodies[s.a];
      const b = bodies[s.b];
      const dx = b.x - a.x;
      const dy = b.y - a.y;
      const d = Math.max(1, Math.hypot(dx, dy));
      // Hubs would collapse everything onto themselves without the division by degree.
      const k = (0.55 * (0.4 + 0.6 * s.strength)) / Math.min(degree[s.a], degree[s.b]);
      const f = ((d - length - a.r - b.r) / d) * k * energy;
      const share = degree[s.a] / (degree[s.a] + degree[s.b]);
      a.vx += dx * f * (1 - share);
      a.vy += dy * f * (1 - share);
      b.vx -= dx * f * share;
      b.vy -= dy * f * share;
    }
    for (const b of bodies) {
      b.vx = (b.vx - b.x * pull * energy) * 0.6;
      b.vy = (b.vy - b.y * pull * energy) * 0.6;
      if (b.pinned) {
        b.vx = b.vy = 0;
        continue;
      }
      const v = Math.hypot(b.vx, b.vy);
      const cap = v > 40 ? 40 / v : 1;
      b.x += b.vx * cap;
      b.y += b.vy * cap;
    }
    this.energy *= COOL;
    this.iterations++;
    this.stepMs = this.stepMs * 0.9 + (performance.now() - t0) * 0.1;
    return true;
  }
}
