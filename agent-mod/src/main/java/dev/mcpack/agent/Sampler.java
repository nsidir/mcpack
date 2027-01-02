package dev.mcpack.agent;

import java.lang.instrument.Instrumentation;
import java.lang.management.ManagementFactory;
import java.lang.management.ThreadInfo;
import java.lang.management.ThreadMXBean;
import java.lang.reflect.Method;
import java.security.CodeSource;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * Finds out which code uses the CPU: every tick, the CPU time each thread used since the last
 * tick is charged to the stack it is running. Threads that used none are not looked at, so
 * watching a hundred parked worker threads costs next to nothing.
 *
 * <p>Uses only the JDK's management beans: it never touches (or loads) a class of the game.
 */
final class Sampler {
    private static final int MAX_DEPTH = 200;
    /** Distinct stacks kept; beyond this the cheapest half is folded into "other". */
    private static final int MAX_STACKS = 6000;

    private final ThreadMXBean threads = ManagementFactory.getThreadMXBean();
    private final boolean cpuTime = threads.isThreadCpuTimeSupported();
    private final Method allocated = allocatedBytes();
    private final Object[] allocArgs = new Object[1];

    private final Map<String, Integer> strings = new HashMap<String, Integer>();
    private final List<String> stringList = new ArrayList<String>();
    private final Map<Long, List<Integer>> framesByHash = new HashMap<Long, List<Integer>>();
    private final List<int[]> frames = new ArrayList<int[]>(); // class, method, source, module
    private final List<Integer> unresolved = new ArrayList<Integer>();
    private Map<Stack, long[]> stacks = new HashMap<Stack, long[]>(); // cpu ns, bytes, samples
    private final Map<Long, Row> rows = new LinkedHashMap<Long, Row>();
    private final long startedNs = System.nanoTime();
    private long lastNs = startedNs;
    private long lastProcess = -1;
    private long process;
    int ticks;

    /** What one thread did. */
    static final class Row {
        long id;
        String name = "";
        boolean daemon;
        long lastCpu = -1;
        long lastAlloc = -1;
        long cpu;
        long alloc;
        /** CPU time not charged to a stack yet (the thread had stopped again when we looked). */
        long pendingCpu;
        long pendingAlloc;
        long otherCpu;
        int samples;
        int busy;
        int blocked;
        /** CPU used since somebody asked for a point on the timeline. */
        long sincePoint;
        long lastSeen;
        final Map<String, Integer> waits = new HashMap<String, Integer>();
    }

    private static final class Stack {
        final long thread;
        final int[] frames;
        final int hash;

        Stack(long thread, int[] frames) {
            this.thread = thread;
            this.frames = frames;
            this.hash = 31 * Arrays.hashCode(frames) + (int) (thread ^ (thread >>> 32));
        }

        @Override
        public int hashCode() {
            return hash;
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof Stack && ((Stack) o).thread == thread && Arrays.equals(((Stack) o).frames, frames);
        }
    }

    Sampler() {
        try {
            if (cpuTime && !threads.isThreadCpuTimeEnabled()) threads.setThreadCpuTimeEnabled(true);
        } catch (Throwable ignored) {
        }
        tick(); // baseline
        ticks = 0;
    }

    private static Method allocatedBytes() {
        try {
            Method m = Class.forName("com.sun.management.ThreadMXBean").getMethod("getThreadAllocatedBytes", long[].class);
            Object bean = ManagementFactory.getThreadMXBean();
            return m.getDeclaringClass().isInstance(bean) ? m : null;
        } catch (Throwable e) {
            return null;
        }
    }

    /** The threads whose waiting is worth explaining: when these wait, the game waits. */
    static boolean isMain(String name) {
        return name.equals("Render thread") || name.equals("Client thread") || name.equals("Server thread") || name.equals("main");
    }

    /** Forget the time since the last tick (it was spent on something this sampler does not cover). */
    synchronized void rebase() {
        lastNs = System.nanoTime();
        lastProcess = Memory.processCpu();
        for (Row r : rows.values()) {
            r.lastCpu = -1;
            r.lastAlloc = -1;
        }
    }

    synchronized void tick() {
        long now = System.nanoTime();
        long elapsed = Math.max(1, now - lastNs);
        lastNs = now;
        ticks++;
        long whole = Memory.processCpu();
        if (whole >= 0 && lastProcess >= 0) process += Math.max(0, whole - lastProcess);
        lastProcess = whole;
        long[] ids = threads.getAllThreadIds();
        long[] alloc = null;
        if (allocated != null) {
            try {
                allocArgs[0] = ids;
                alloc = (long[]) allocated.invoke(threads, allocArgs);
            } catch (Throwable ignored) {
            }
        }
        long self = Thread.currentThread().getId();
        List<Row> look = new ArrayList<Row>();
        for (int i = 0; i < ids.length; i++) {
            Row r = rows.get(ids[i]);
            boolean fresh = r == null;
            if (fresh) {
                r = new Row();
                r.id = ids[i];
                rows.put(ids[i], r);
            }
            r.lastSeen = now;
            long cpu = cpuTime ? threads.getThreadCpuTime(ids[i]) : -1;
            long used = cpu >= 0 && r.lastCpu >= 0 ? Math.max(0, cpu - r.lastCpu) : 0;
            r.lastCpu = cpu;
            r.cpu += used;
            r.sincePoint += used;
            r.pendingCpu += used;
            if (alloc != null && alloc[i] >= 0) {
                long bytes = r.lastAlloc >= 0 ? Math.max(0, alloc[i] - r.lastAlloc) : 0;
                r.lastAlloc = alloc[i];
                r.alloc += bytes;
                r.pendingAlloc += bytes;
            }
            if (r.id == self) {
                r.name = Thread.currentThread().getName();
                r.daemon = true;
                r.otherCpu += r.pendingCpu;
                r.pendingCpu = 0;
                continue;
            }
            // A new thread needs its name; others only when they did something.
            if (fresh || !cpuTime || isMain(r.name) || used > elapsed / 100) look.add(r);
        }
        if (look.isEmpty()) return;
        long[] want = new long[look.size()];
        for (int i = 0; i < want.length; i++) want[i] = look.get(i).id;
        ThreadInfo[] infos = threads.getThreadInfo(want, MAX_DEPTH);
        for (int i = 0; i < want.length; i++) {
            ThreadInfo info = infos[i];
            if (info == null) continue;
            Row r = look.get(i);
            r.name = info.getThreadName();
            StackTraceElement[] st = info.getStackTrace();
            r.samples++;
            boolean runnable = info.getThreadState() == Thread.State.RUNNABLE;
            if (info.getThreadState() == Thread.State.BLOCKED) r.blocked++;
            boolean busy = runnable && (cpuTime ? r.pendingCpu > elapsed / 20 : !isParkedNative(st));
            if (!busy) {
                if (isMain(r.name) && st.length > 0) wait(r, info, st);
                if (!runnable) continue; // its CPU time waits for a sample that shows it at work
            } else {
                r.busy++;
            }
            if (st.length == 0) {
                r.otherCpu += r.pendingCpu;
                r.pendingCpu = 0;
                r.pendingAlloc = 0;
                continue;
            }
            long weight = cpuTime ? r.pendingCpu : busy ? elapsed : 0;
            if (weight == 0 && r.pendingAlloc == 0) continue;
            int[] f = new int[st.length];
            for (int k = 0; k < st.length; k++) f[k] = frame(st[k]);
            Stack key = new Stack(r.id, f);
            long[] sum = stacks.get(key);
            if (sum == null) {
                sum = new long[3];
                stacks.put(key, sum);
            }
            sum[0] += weight;
            sum[1] += r.pendingAlloc;
            sum[2]++;
            if (!cpuTime) {
                r.cpu += weight;
                r.sincePoint += weight;
            }
            r.pendingCpu = 0;
            r.pendingAlloc = 0;
        }
        if (stacks.size() > MAX_STACKS) shrink();
        if (ticks % 1000 == 0) forgetIdle();
    }

    /** Some mods start a thread for every little thing: those that are gone and did nothing are not worth keeping. */
    private void forgetIdle() {
        for (java.util.Iterator<Row> i = rows.values().iterator(); i.hasNext(); ) {
            Row r = i.next();
            if (r.lastSeen != lastNs && r.cpu < 1000000) i.remove();
        }
    }

    /** Remember what a main thread was waiting for: the lock's owner, or the calls it waits in. */
    private void wait(Row r, ThreadInfo info, StackTraceElement[] st) {
        String at = st[0].getClassName() + "." + st[0].getMethodName();
        for (StackTraceElement e : st) {
            String c = e.getClassName();
            if (!c.startsWith("java.") && !c.startsWith("jdk.") && !c.startsWith("sun.")) {
                at = c + "." + e.getMethodName();
                break;
            }
        }
        if (info.getLockOwnerName() != null) at += " (lock held by " + info.getLockOwnerName() + ")";
        Integer n = r.waits.get(at);
        if (n != null || r.waits.size() < 200) r.waits.put(at, n == null ? 1 : n + 1);
    }

    /** Without CPU times: native calls that only wait, though the JVM calls them runnable. */
    private static boolean isParkedNative(StackTraceElement[] st) {
        if (st.length == 0) return true;
        String m = st[0].getMethodName();
        return st[0].isNativeMethod()
                && (m.contains("ait") || m.contains("oll") || m.startsWith("accept") || m.startsWith("read") || m.startsWith("socket") || m.contains("wapBuffers") || m.equals("park"));
    }

    private void shrink() {
        List<Map.Entry<Stack, long[]>> all = new ArrayList<Map.Entry<Stack, long[]>>(stacks.entrySet());
        Collections.sort(all, new Comparator<Map.Entry<Stack, long[]>>() {
            @Override
            public int compare(Map.Entry<Stack, long[]> a, Map.Entry<Stack, long[]> b) {
                return Long.compare(b.getValue()[0], a.getValue()[0]);
            }
        });
        Map<Stack, long[]> kept = new HashMap<Stack, long[]>();
        for (int i = 0; i < all.size(); i++) {
            Map.Entry<Stack, long[]> e = all.get(i);
            if (i < MAX_STACKS / 2) {
                kept.put(e.getKey(), e.getValue());
            } else {
                Row r = rows.get(e.getKey().thread);
                if (r != null) r.otherCpu += e.getValue()[0];
            }
        }
        stacks = kept;
    }

    private int string(String s) {
        Integer i = strings.get(s);
        if (i == null) {
            i = stringList.size();
            strings.put(s, i);
            stringList.add(s);
        }
        return i;
    }

    /** Generated classes get a new name every run (or every use): keep the part that means something. */
    static String className(String c) {
        int i = c.indexOf("$$Lambda");
        if (i >= 0) return c.substring(0, i + 8);
        i = c.indexOf("/0x");
        if (i >= 0) c = c.substring(0, i);
        if (c.contains("Generated") && c.contains("Accessor")) return c.replaceAll("\\d+$", "");
        return c;
    }

    private int frame(StackTraceElement e) {
        String c = e.getClassName();
        long h = 31L * c.hashCode() + e.getMethodName().hashCode();
        List<Integer> same = framesByHash.get(h);
        int cls = -1;
        int method = -1;
        if (same != null) {
            for (int i : same) {
                int[] f = frames.get(i);
                if (cls < 0) {
                    cls = string(className(c));
                    method = string(e.getMethodName());
                }
                if (f[0] == cls && f[1] == method) return i;
            }
        } else {
            same = new ArrayList<Integer>(1);
            framesByHash.put(h, same);
        }
        int[] f = {string(className(c)), string(e.getMethodName()), -1, module(e)};
        int i = frames.size();
        frames.add(f);
        same.add(i);
        unresolved.add(i);
        return i;
    }

    private static final Method MODULE = moduleName();

    private static Method moduleName() {
        try {
            return StackTraceElement.class.getMethod("getModuleName");
        } catch (Throwable e) {
            return null; // Java 8
        }
    }

    /** Forge and NeoForge make every mod a Java module named after its id. */
    private int module(StackTraceElement e) {
        if (MODULE == null) return -1;
        try {
            Object m = MODULE.invoke(e);
            return m == null ? -1 : string((String) m);
        } catch (Throwable t) {
            return -1;
        }
    }

    /** Which jar did the classes seen so far come from? */
    private void resolveSources(Instrumentation inst) {
        if (unresolved.isEmpty()) return;
        Set<String> names = new HashSet<String>();
        for (int i : unresolved) names.add(stringList.get(frames.get(i)[0]));
        Map<String, String> found = sources(inst, names);
        for (int i : unresolved) {
            String s = found.get(stringList.get(frames.get(i)[0]));
            if (s != null) frames.get(i)[2] = string(s);
        }
        unresolved.clear();
    }

    static Map<String, String> sources(Instrumentation inst, Set<String> names) {
        Map<String, String> found = new HashMap<String, String>();
        for (Class<?> k : inst.getAllLoadedClasses()) {
            String n = className(k.getName());
            if (!names.contains(n) || found.containsKey(n)) continue;
            try {
                CodeSource cs = k.getProtectionDomain().getCodeSource();
                if (cs != null && cs.getLocation() != null) found.put(n, cs.getLocation().toString());
            } catch (Throwable ignored) {
            }
        }
        return found;
    }

    /** CPU milliseconds used per thread since the last call (only threads that did something). */
    synchronized Map<String, Object> sincePoint() {
        Map<String, Object> m = new LinkedHashMap<String, Object>();
        for (Row r : rows.values()) {
            long ms = r.sincePoint / 1000000;
            r.sincePoint = r.sincePoint % 1000000;
            if (ms > 0) m.put(String.valueOf(r.id), ms);
        }
        return m;
    }

    /** Everything seen so far; the launcher works out which mod each frame belongs to. */
    synchronized Map<String, Object> report(Instrumentation inst) {
        resolveSources(inst);
        Map<String, Object> o = new LinkedHashMap<String, Object>();
        o.put("ms", (System.nanoTime() - startedNs) / 1000000);
        o.put("ticks", ticks);
        o.put("cpu_time", cpuTime);
        o.put("process_us", process / 1000);
        List<Object> ts = new ArrayList<Object>();
        for (Row r : rows.values()) {
            // Threads that came and went without doing anything only make the report longer.
            if (r.cpu < 1000000 && r.lastSeen != lastTickSeen()) continue;
            Map<String, Object> t = new LinkedHashMap<String, Object>();
            t.put("id", r.id);
            t.put("name", r.name);
            t.put("alive", r.lastSeen == lastTickSeen());
            t.put("cpu_us", r.cpu / 1000);
            t.put("other_us", (r.otherCpu + r.pendingCpu) / 1000);
            t.put("alloc_kb", r.alloc / 1024);
            t.put("samples", r.samples);
            t.put("busy", r.busy);
            if (r.blocked > 0) t.put("blocked", r.blocked);
            if (!r.waits.isEmpty()) t.put("waits", new LinkedHashMap<String, Object>(r.waits));
            ts.add(t);
        }
        o.put("threads", ts);
        List<Object> ss = new ArrayList<Object>(stacks.size());
        for (Map.Entry<Stack, long[]> e : stacks.entrySet()) {
            List<Object> s = new ArrayList<Object>(5);
            s.add(e.getKey().thread);
            s.add(e.getValue()[0] / 1000);
            s.add(e.getValue()[1] / 1024);
            s.add(e.getValue()[2]);
            List<Object> fs = new ArrayList<Object>(e.getKey().frames.length);
            for (int f : e.getKey().frames) fs.add(f);
            s.add(fs);
            ss.add(s);
        }
        o.put("stacks", ss);
        List<Object> fl = new ArrayList<Object>(frames.size());
        for (int[] f : frames) fl.add(Arrays.<Object>asList(f[0], f[1], f[2], f[3]));
        o.put("frames", fl);
        o.put("strings", new ArrayList<String>(stringList));
        return o;
    }

    private long lastTickSeen() {
        return lastNs;
    }
}
