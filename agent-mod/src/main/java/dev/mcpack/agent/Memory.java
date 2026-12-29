package dev.mcpack.agent;

import java.io.File;
import java.lang.instrument.Instrumentation;
import java.lang.management.BufferPoolMXBean;
import java.lang.management.GarbageCollectorMXBean;
import java.lang.management.ManagementFactory;
import java.lang.management.MemoryPoolMXBean;
import java.lang.management.MemoryType;
import java.lang.management.MemoryUsage;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import javax.management.MBeanServer;
import javax.management.ObjectName;

/** What the JVM knows about its memory. */
final class Memory {
    private Memory() {}

    /** CPU nanoseconds of the whole process (the JVM's own collector and compiler threads included), or -1. */
    static long processCpu() {
        try {
            Object bean = ManagementFactory.getOperatingSystemMXBean();
            Object v = Class.forName("com.sun.management.OperatingSystemMXBean").getMethod("getProcessCpuTime").invoke(bean);
            return ((Number) v).longValue();
        } catch (Throwable e) {
            return -1;
        }
    }

    static long heapUsed() {
        return ManagementFactory.getMemoryMXBean().getHeapMemoryUsage().getUsed();
    }

    /** {collections, milliseconds} so far. */
    static long[] gc() {
        long n = 0;
        long ms = 0;
        for (GarbageCollectorMXBean b : ManagementFactory.getGarbageCollectorMXBeans()) {
            // ZGC and Shenandoah list their concurrent cycles too: those do not stop the game.
            if (b.getName().endsWith("Cycles")) continue;
            n += Math.max(0, b.getCollectionCount());
            ms += Math.max(0, b.getCollectionTime());
        }
        return new long[] {n, ms};
    }

    /** Heap still in use right after the last collection, or -1. */
    static long afterGc() {
        long sum = -1;
        for (MemoryPoolMXBean p : ManagementFactory.getMemoryPoolMXBeans()) {
            if (p.getType() != MemoryType.HEAP) continue;
            MemoryUsage u = p.getCollectionUsage();
            if (u != null) sum = Math.max(0, sum) + u.getUsed();
        }
        return sum;
    }

    static long direct() {
        long n = 0;
        for (BufferPoolMXBean b : ManagementFactory.getPlatformMXBeans(BufferPoolMXBean.class)) n += Math.max(0, b.getMemoryUsed());
        return n;
    }

    static Map<String, Object> now() {
        Map<String, Object> o = new LinkedHashMap<String, Object>();
        MemoryUsage h = ManagementFactory.getMemoryMXBean().getHeapMemoryUsage();
        long[] gc = gc();
        o.put("heap_used", h.getUsed());
        o.put("heap_committed", h.getCommitted());
        o.put("heap_max", h.getMax());
        o.put("non_heap", ManagementFactory.getMemoryMXBean().getNonHeapMemoryUsage().getUsed());
        o.put("direct", direct());
        o.put("gc_count", gc[0]);
        o.put("gc_ms", gc[1]);
        o.put("classes", ManagementFactory.getClassLoadingMXBean().getLoadedClassCount());
        o.put("threads", ManagementFactory.getThreadMXBean().getThreadCount());
        o.put("uptime_ms", ManagementFactory.getRuntimeMXBean().getUptime());
        List<Object> collectors = new ArrayList<Object>();
        for (GarbageCollectorMXBean b : ManagementFactory.getGarbageCollectorMXBeans()) collectors.add(b.getName());
        o.put("collectors", collectors);
        return o;
    }

    /**
     * Live objects per class (this collects garbage first, so the game pauses for a moment).
     * `[class, instances, bytes, source]`, largest first.
     */
    static Map<String, Object> histogram(Instrumentation inst, int max) throws Exception {
        MBeanServer s = ManagementFactory.getPlatformMBeanServer();
        String text =
                (String)
                        s.invoke(
                                new ObjectName("com.sun.management:type=DiagnosticCommand"),
                                "gcClassHistogram",
                                new Object[] {new String[0]},
                                new String[] {String[].class.getName()});
        List<Object[]> rows = new ArrayList<Object[]>();
        Set<String> names = new HashSet<String>();
        long total = 0;
        for (String line : text.split("\n")) {
            // "   1:        123456       7890123  [B (java.base@21)"
            String[] p = line.trim().split("\\s+");
            if (p.length < 4 || !p[0].endsWith(":")) continue;
            long bytes;
            long count;
            try {
                count = Long.parseLong(p[1]);
                bytes = Long.parseLong(p[2]);
            } catch (NumberFormatException e) {
                continue;
            }
            total += bytes;
            // Everything of a mod matters however small; of the JDK and arrays only the big ones.
            if (rows.size() < max || (count > 200 && !p[3].startsWith("java.") && !p[3].startsWith("[") && rows.size() < max * 4)) {
                rows.add(new Object[] {p[3], count, bytes});
                names.add(Sampler.className(p[3]));
            }
        }
        Map<String, String> src = Sampler.sources(inst, names);
        List<Object> out = new ArrayList<Object>(rows.size());
        for (Object[] r : rows) {
            List<Object> l = new ArrayList<Object>(4);
            l.add(r[0]);
            l.add(r[1]);
            l.add(r[2]);
            l.add(src.get(Sampler.className((String) r[0])));
            out.add(l);
        }
        Map<String, Object> o = now();
        o.put("live_bytes", total);
        o.put("classes_seen", out);
        return o;
    }

    static Map<String, Object> dump(String path) throws Exception {
        if (path == null || !path.endsWith(".hprof")) throw new AgentException("path must end in .hprof");
        MBeanServer s = ManagementFactory.getPlatformMBeanServer();
        s.invoke(
                new ObjectName("com.sun.management:type=HotSpotDiagnostic"),
                "dumpHeap",
                new Object[] {path, Boolean.TRUE},
                new String[] {String.class.getName(), "boolean"});
        Map<String, Object> o = new LinkedHashMap<String, Object>();
        o.put("path", path);
        o.put("bytes", new File(path).length());
        return o;
    }
}
