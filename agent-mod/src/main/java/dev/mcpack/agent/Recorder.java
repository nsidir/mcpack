package dev.mcpack.agent;

import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStreamWriter;
import java.io.Writer;
import java.lang.instrument.Instrumentation;
import java.lang.management.ManagementFactory;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * The flight recorder: while the game runs, samples what its threads do and how its memory
 * develops, and keeps a report on disk ({@code -Dmcpack.agent.record=<folder>}) that is still
 * there after the game was closed, or crashed.
 */
final class Recorder implements Runnable {
    private static final int TICK_MS = 100;
    private static final int POINT_MS = 2000;
    private static final int SAVE_MS = 20000;
    private static final int KEEP = 5;
    private static final int MAX_POINTS = 1800;

    private final Instrumentation inst;
    private final Handlers handlers;
    private final File file;
    private final long started = ManagementFactory.getRuntimeMXBean().getStartTime();
    /** startup, menu, world: what the game was doing, each with its own numbers. */
    private final Map<String, Sampler> phases = new LinkedHashMap<String, Sampler>();
    private final Map<String, Long> phaseMs = new LinkedHashMap<String, Long>();
    private final List<Map<String, Object>> points = new ArrayList<Map<String, Object>>();
    private final List<Object> marks = new ArrayList<Object>();
    private int pointEvery = POINT_MS;
    private volatile String phase = "startup";
    private volatile String place = "";
    private boolean closed;

    private Recorder(Instrumentation inst, Handlers handlers, File dir) {
        this.inst = inst;
        this.handlers = handlers;
        this.file = new File(dir, started + ".json");
    }

    static void start(Instrumentation inst, Handlers handlers) {
        String dir = System.getProperty("mcpack.agent.record");
        if (dir == null || dir.trim().isEmpty()) return;
        File d = new File(dir);
        if (!d.isDirectory() && !d.mkdirs()) {
            Log.info("cannot write to " + d + "; not recording");
            return;
        }
        prune(d);
        final Recorder r = new Recorder(inst, handlers, d);
        daemon(r, "mcpack-recorder").start();
        daemon(new Runnable() {
            @Override
            public void run() {
                r.watchPhase();
            }
        }, "mcpack-recorder-phase").start();
        Runtime.getRuntime().addShutdownHook(new Thread(new Runnable() {
            @Override
            public void run() {
                r.save(true);
            }
        }, "mcpack-recorder-save"));
    }

    private static Thread daemon(Runnable r, String name) {
        Thread t = new Thread(r, name);
        t.setDaemon(true);
        t.setPriority(Thread.MAX_PRIORITY);
        return t;
    }

    /** Keep the newest recordings only. */
    private static void prune(File dir) {
        File[] old = dir.listFiles();
        if (old == null) return;
        Arrays.sort(old);
        int json = 0;
        for (int i = old.length - 1; i >= 0; i--) {
            String n = old[i].getName();
            if (n.matches("\\d+\\.json") && ++json >= KEEP) old[i].delete();
            if (n.matches("\\d+\\.json\\.tmp")) old[i].delete();
        }
    }

    /** Asks the game what it is doing, on a thread of its own: a hung game does not answer. */
    private void watchPhase() {
        while (true) {
            try {
                Thread.sleep(phase.equals("startup") ? 1000 : 3000);
                Object st = handlers.dispatch("status", new LinkedHashMap<String, Object>());
                if (!(st instanceof Map)) continue;
                Map<?, ?> m = (Map<?, ?>) st;
                if (Boolean.TRUE.equals(m.get("in_world"))) {
                    place = String.valueOf(m.get("world_name")) + "|" + m.get("dimension");
                    phase = "world";
                } else if (Boolean.TRUE.equals(m.get("title_screen"))
                        // A mod may show its own screen (first-start settings, warnings) before the title.
                        || (!Boolean.TRUE.equals(m.get("loading")) && (m.get("screen") != null || !phase.equals("startup")))) {
                    place = "";
                    phase = "menu";
                }
            } catch (InterruptedException e) {
                return;
            } catch (Throwable ignored) {
                // Not ready yet.
            }
        }
    }

    @Override
    public void run() {
        long nextPoint = 0;
        long nextSave = System.currentTimeMillis() + SAVE_MS;
        String last = "";
        long lastMs = System.currentTimeMillis();
        try {
            while (true) {
                Thread.sleep(TICK_MS);
                String p = phase;
                long now = System.currentTimeMillis();
                synchronized (this) {
                    if (closed) return;
                    Sampler s = phases.get(p);
                    if (s == null) {
                        s = new Sampler();
                        phases.put(p, s);
                    }
                    String at = p + "|" + place;
                    if (!at.equals(last)) {
                        // Time spent in another phase is not this one's.
                        s.rebase();
                        last = at;
                        Map<String, Object> m = new LinkedHashMap<String, Object>();
                        m.put("t", now - started);
                        m.put("phase", p);
                        if (!place.isEmpty()) m.put("place", place);
                        if (marks.size() < 500) marks.add(m);
                    } else {
                        s.tick();
                    }
                    Long had = phaseMs.get(p);
                    phaseMs.put(p, (had == null ? 0 : had) + now - lastMs);
                    lastMs = now;
                    if (now >= nextPoint) {
                        nextPoint = now + pointEvery;
                        point(now, s);
                    }
                }
                if (now >= nextSave) {
                    nextSave = now + SAVE_MS;
                    save(false);
                }
            }
        } catch (InterruptedException ignored) {
        } catch (Throwable e) {
            Log.error("recorder stopped", e);
        }
    }

    private void point(long now, Sampler s) {
        Map<String, Object> p = new LinkedHashMap<String, Object>();
        long[] gc = Memory.gc();
        p.put("t", now - started);
        p.put("heap", Memory.heapUsed());
        p.put("floor", Memory.afterGc());
        p.put("gc", gc[0]);
        p.put("gc_ms", gc[1]);
        p.put("cpu", s.sincePoint());
        points.add(p);
        if (points.size() >= MAX_POINTS) {
            // Long session: halve the resolution. CPU numbers are per point, so pairs are added up.
            List<Map<String, Object>> half = new ArrayList<Map<String, Object>>();
            for (int i = 0; i + 1 < points.size(); i += 2) {
                Map<String, Object> b = points.get(i + 1);
                b.put("cpu", add(points.get(i).get("cpu"), b.get("cpu")));
                half.add(b);
            }
            points.clear();
            points.addAll(half);
            pointEvery *= 2;
        }
    }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> add(Object a, Object b) {
        Map<String, Object> m = new LinkedHashMap<String, Object>((Map<String, Object>) a);
        for (Map.Entry<String, Object> e : ((Map<String, Object>) b).entrySet()) {
            Object had = m.get(e.getKey());
            m.put(e.getKey(), ((Long) e.getValue()) + (had == null ? 0L : (Long) had));
        }
        return m;
    }

    static Map<String, Object> header() {
        Map<String, Object> o = new LinkedHashMap<String, Object>();
        o.put("version", 1);
        o.put("java", System.getProperty("java.version"));
        o.put("cores", Runtime.getRuntime().availableProcessors());
        o.put("memory", Memory.now());
        return o;
    }

    private synchronized void save(boolean last) {
        if (closed) return;
        closed = last;
        try {
            Map<String, Object> o = header();
            o.put("started_ms", started);
            o.put("saved_ms", System.currentTimeMillis());
            o.put("closed", last);
            o.put("marks", marks);
            o.put("points", points);
            List<Object> ps = new ArrayList<Object>();
            for (Map.Entry<String, Sampler> e : phases.entrySet()) {
                Map<String, Object> p = new LinkedHashMap<String, Object>();
                p.put("name", e.getKey());
                p.putAll(e.getValue().report(inst));
                p.put("ms", phaseMs.get(e.getKey()));
                ps.add(p);
            }
            o.put("phases", ps);
            File tmp = new File(file.getPath() + ".tmp");
            Writer w = new OutputStreamWriter(new FileOutputStream(tmp), "UTF-8");
            try {
                w.write(Json.write(o));
            } finally {
                w.close();
            }
            Files.move(tmp.toPath(), file.toPath(), StandardCopyOption.REPLACE_EXISTING);
        } catch (Throwable e) {
            Log.error("cannot save the recording", e);
        }
    }

    /** A closer look for a few seconds, on request. */
    static Map<String, Object> sample(Instrumentation inst, long ms, long interval) throws InterruptedException {
        ms = Math.max(200, Math.min(ms, 120000));
        interval = Math.max(5, Math.min(interval, 1000));
        Sampler s = new Sampler();
        List<Object> points = new ArrayList<Object>();
        long start = System.currentTimeMillis();
        long nextPoint = start + 500;
        while (true) {
            Thread.sleep(interval);
            s.tick();
            long now = System.currentTimeMillis();
            boolean end = now - start >= ms;
            if (now >= nextPoint || end) {
                nextPoint = now + 500;
                Map<String, Object> p = new LinkedHashMap<String, Object>();
                long[] gc = Memory.gc();
                p.put("t", now - start);
                p.put("heap", Memory.heapUsed());
                p.put("floor", Memory.afterGc());
                p.put("gc", gc[0]);
                p.put("gc_ms", gc[1]);
                p.put("cpu", s.sincePoint());
                points.add(p);
            }
            if (end) break;
        }
        Map<String, Object> o = header();
        o.put("started_ms", start);
        o.put("saved_ms", System.currentTimeMillis());
        o.put("points", points);
        Map<String, Object> p = new LinkedHashMap<String, Object>();
        p.put("name", "sample");
        p.putAll(s.report(inst));
        o.put("phases", new ArrayList<Object>(Arrays.asList(p)));
        return o;
    }
}
