package dev.mcpack.agent;

import java.io.IOException;
import java.lang.reflect.Array;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.IntBuffer;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Callable;

/**
 * For benchmarks and tests: how long each frame takes, what the graphics card says about its memory,
 * switching shader packs, and keeping the window out of the way.
 *
 * <p>The game itself writes down the duration of its last 240 frames for its F3 charts, whether those are
 * shown or not. Nothing has to be changed in the game to read them.
 */
final class Bench {
    private static final int RENDERER = 0x1F01;
    /** KB: of the whole card, and what is free of it. */
    private static final int NVX_DEDICATED = 0x9047;
    private static final int NVX_AVAILABLE = 0x9049;
    private static final int ATI_TEXTURE_FREE = 0x87FC;

    private final Game g;

    Bench(Game g) {
        this.g = g;
    }

    /** {@code null} when this is none of the methods here. */
    Object dispatch(String method, Map<String, Object> p) throws Exception {
        if (method.equals("measure")) return measure(number(p, "ms", 15000), !Boolean.FALSE.equals(p.get("turn")));
        if (method.equals("graphics")) return graphics();
        if (method.equals("shaders")) return shaders(p);
        return null;
    }

    private static long number(Map<String, Object> p, String key, long fallback) {
        Object v = p.get(key);
        return v instanceof Number ? ((Number) v).longValue() : fallback;
    }

    // ------------------------------------------------------------------ frames

    /** The list in which the game keeps the durations of its last frames, in nanoseconds. */
    private Object frameLog(Object mc) {
        Object log = null;
        if (g.hasField(mc, "frameTimer")) {
            log = g.get(mc, "frameTimer");
        } else if (!g.legacy() && g.has(mc, "getDebugOverlay", 0)) {
            log = g.getOrNull(g.call(mc, "getDebugOverlay"), "frameTimeLogger");
        }
        if (log == null) return null;
        for (String name : new String[] {"loggedTimes", "samples", "frames"}) {
            if (g.hasField(log, name)) return g.get(log, name);
        }
        return null;
    }

    private static long at(Object log, int i) {
        Object v = Array.get(log, i);
        // Since 1.20.5 each entry can have several parts; the first is the whole.
        return v instanceof long[] ? ((long[]) v)[0] : ((Long) v).longValue();
    }

    private Object player(Object mc) {
        for (String n : new String[] {"player", "thePlayer"}) {
            if (g.hasField(mc, n)) return g.get(mc, n);
        }
        return null;
    }

    private float yaw(Object player) {
        Object v = g.legacy() ? g.get(player, "rotationYaw") : g.get(player, "yRot");
        return ((Number) v).floatValue();
    }

    private void look(Object player, float yaw) {
        if (g.legacy()) {
            g.set(player, "rotationYaw", yaw);
            g.set(player, "prevRotationYaw", yaw);
        } else {
            if (g.has(player, "setYRot", 1)) g.call(player, "setYRot", yaw);
            else g.set(player, "yRot", yaw);
            g.set(player, "yRotO", yaw);
        }
    }

    private void closeScreen(Object mc) {
        if (g.legacy()) {
            if (g.getOrNull(mc, "currentScreen") != null) g.call(mc, "displayGuiScreen", (Object) null);
        } else if (g.hasField(mc, "screen")) {
            if (g.get(mc, "screen") != null) g.call(mc, "setScreen", (Object) null);
        } else {
            Object gui = g.getOrNull(mc, "gui");
            if (gui != null && g.has(gui, "setScreen", 1)) g.call(gui, "setScreen", (Object) null);
        }
    }

    /** Collect the duration of every frame for a while, in microseconds; meanwhile the player looks around once. */
    private Map<String, Object> measure(long ms, boolean turn) throws Exception {
        final Object mc = g.requireMc();
        final Object player = player(mc);
        if (player == null) throw new AgentException("not in a world");
        final float from = g.onClient(new Callable<Float>() {
            @Override
            public Float call() {
                closeScreen(mc);
                return yaw(player);
            }
        });
        Object log = frameLog(mc);
        if (log == null) throw new AgentException("this version does not say how long its frames take");
        int size = Array.getLength(log);
        long[] seen = new long[size];
        for (int i = 0; i < size; i++) seen[i] = at(log, i);
        List<Object> frames = new ArrayList<Object>();
        final long start = System.nanoTime();
        final long length = ms * 1000000L;
        while (true) {
            long now = System.nanoTime() - start;
            for (int i = 0; i < size; i++) {
                long v = at(log, i);
                if (v != seen[i]) {
                    seen[i] = v;
                    if (v > 0) frames.add(v / 1000);
                }
            }
            if (now >= length) break;
            if (turn) {
                final float yaw = from + 360f * now / length;
                g.onClient(new Callable<Object>() {
                    @Override
                    public Object call() {
                        look(player, yaw);
                        return null;
                    }
                });
            }
            Thread.sleep(8);
        }
        Map<String, Object> o = Handlers.ok();
        o.put("ms", (System.nanoTime() - start) / 1000000L);
        o.put("frames_us", frames);
        o.putAll(graphics());
        return o;
    }

    // ------------------------------------------------------------------ graphics card

    private Class<?> lwjgl(String name) throws ClassNotFoundException {
        return Class.forName(name, true, g.requireMc().getClass().getClassLoader());
    }

    private Map<String, Object> graphics() throws Exception {
        return g.onClient(new Callable<Map<String, Object>>() {
            @Override
            public Map<String, Object> call() {
                Map<String, Object> o = new LinkedHashMap<String, Object>();
                try {
                    Class<?> gl = lwjgl("org.lwjgl.opengl.GL11");
                    o.put("gpu", gl.getMethod("glGetString", int.class).invoke(null, RENDERER));
                    // Asking a card for something it does not know leaves an error the game may trip over.
                    if (supports("GL_NVX_gpu_memory_info")) {
                        int all = ints(gl, NVX_DEDICATED);
                        o.put("vram_mb", all / 1024);
                        o.put("vram_used_mb", (all - ints(gl, NVX_AVAILABLE)) / 1024);
                    } else if (supports("GL_ATI_meminfo")) {
                        o.put("vram_free_mb", ints(gl, ATI_TEXTURE_FREE) / 1024);
                    }
                } catch (Throwable e) {
                    Log.info("graphics card: " + e);
                }
                return o;
            }
        });
    }

    private boolean supports(String extension) {
        for (String[] w : new String[][] {{"org.lwjgl.opengl.GL", "getCapabilities"}, {"org.lwjgl.opengl.GLContext", "getCapabilities"}}) {
            try {
                Object caps = lwjgl(w[0]).getMethod(w[1]).invoke(null);
                return caps.getClass().getField(extension).getBoolean(caps);
            } catch (Throwable ignored) {
            }
        }
        return false;
    }

    /** The first of up to 16 numbers: LWJGL leaves it to the caller that there is room for the answer. */
    private static int ints(Class<?> gl, int what) throws Exception {
        IntBuffer b = ByteBuffer.allocateDirect(64).order(ByteOrder.nativeOrder()).asIntBuffer();
        for (String name : new String[] {"glGetIntegerv", "glGetInteger"}) {
            try {
                gl.getMethod(name, int.class, IntBuffer.class).invoke(null, what, b);
                return b.get(0);
            } catch (NoSuchMethodException ignored) {
            }
        }
        throw new NoSuchMethodException("glGetInteger");
    }

    // ------------------------------------------------------------------ shaders

    /** Switch the shader pack of Iris or Oculus; {@code pack: null} turns shaders off. */
    private Map<String, Object> shaders(Map<String, Object> p) throws Exception {
        final String pack = p.get("pack") == null ? null : p.get("pack").toString();
        Class<?> found = null;
        for (String n : new String[] {"net.irisshaders.iris.Iris", "net.coderbot.iris.Iris"}) {
            try {
                found = lwjgl(n);
                break;
            } catch (ClassNotFoundException ignored) {
            }
        }
        if (found == null) throw new AgentException("no Iris or Oculus in this game");
        final Class<?> iris = found;
        g.onClient(new Callable<Object>() {
            @Override
            public Object call() throws Exception {
                Object config = iris.getMethod("getIrisConfig").invoke(null);
                if (pack != null) config.getClass().getMethod("setShaderPackName", String.class).invoke(config, pack);
                config.getClass().getMethod("setShadersEnabled", boolean.class).invoke(config, pack != null);
                config.getClass().getMethod("save").invoke(config);
                try {
                    iris.getMethod("reload").invoke(null);
                } catch (InvocationTargetException e) {
                    Throwable t = e.getTargetException();
                    if (t instanceof Exception) throw (Exception) t;
                    throw new IOException(t);
                }
                return null;
            }
        });
        // The programs are compiled when the next frame needs them, which can take a minute.
        for (int i = 0; i < 3; i++) {
            g.onClient(new Callable<Object>() {
                @Override
                public Object call() {
                    return null;
                }
            }, 180000);
            Thread.sleep(100);
        }
        return g.onClient(new Callable<Map<String, Object>>() {
            @Override
            public Map<String, Object> call() throws Exception {
                Map<String, Object> o = Handlers.ok();
                o.put("pack", iris.getMethod("getCurrentPackName").invoke(null));
                // Iris shows the plain game when a pack does not work.
                boolean failed = Boolean.TRUE.equals(iris.getMethod("isFallback").invoke(null));
                o.put("failed", failed);
                try {
                    Object error = iris.getMethod("getStoredError").invoke(null);
                    Method get = error.getClass().getMethod("orElse", Object.class);
                    Object e = get.invoke(error, (Object) null);
                    if (e != null) o.put("error", String.valueOf(e));
                } catch (NoSuchMethodException ignored) {
                    // Before 1.7 it only says so in the log.
                }
                return o;
            }
        });
    }

    // ------------------------------------------------------------------ the window

    /**
     * Hide the window as soon as the game has one and runs. Not minimized: a minimized window has no size,
     * and some mods do not get over that.
     */
    void hideWindow() {
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    while (g.mc() == null) Thread.sleep(250);
                    g.onClient(new Callable<Object>() {
                        @Override
                        public Object call() throws Exception {
                            try {
                                Class<?> glfw = lwjgl("org.lwjgl.glfw.GLFW");
                                Object window = glfw.getMethod("glfwGetCurrentContext").invoke(null);
                                glfw.getMethod("glfwHideWindow", long.class).invoke(null, window);
                            } catch (ClassNotFoundException e) {
                                // LWJGL 2 cannot hide it, but move it to where nobody sees it.
                                lwjgl("org.lwjgl.opengl.Display").getMethod("setLocation", int.class, int.class).invoke(null, -20000, -20000);
                            }
                            return null;
                        }
                    }, 600000);
                    Log.info("window hidden");
                } catch (Throwable e) {
                    Log.info("cannot hide the window: " + e);
                }
            }
        }, "mcpack-agent-window");
        t.setDaemon(true);
        t.start();
    }
}
