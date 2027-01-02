package dev.mcpack.agent;

import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.Callable;

/** The answer to "what is the game doing?", which has to come quickly whatever it is doing. */
final class State {
    /** The launcher waits no longer than a few seconds, and asks every second. */
    private static final long WAIT = 1000;

    private final Game g;
    private volatile Map<String, Object> last;
    /** Since when the game's thread has not answered (0: it does). */
    private volatile long busySince;
    /** Why the last world that was to be entered could not be. */
    private volatile String joinError;

    State(Game g) {
        this.g = g;
    }

    void joining() {
        joinError = null;
    }

    void joinFailed(String levelId, Throwable t) {
        Log.error("join_world " + levelId + " failed", t);
        joinError = "the world '" + levelId + "' could not be opened: " + (t.getMessage() == null ? t : t.getMessage());
    }

    boolean failedToJoin() {
        return joinError != null;
    }

    private static Map<String, Object> base() {
        Map<String, Object> o = new LinkedHashMap<String, Object>();
        o.put("minecraft", System.getProperty("mcpack.agent.mc"));
        o.put("loader", Handlers.loaderName());
        return o;
    }

    /** {@code look} adds what it sees on the game's own thread. */
    Map<String, Object> get(final Look look) throws Exception {
        if (g.mc() == null) {
            Map<String, Object> o = base();
            o.put("loading", true);
            o.put("title_screen", false);
            o.put("in_world", false);
            o.put("starting", true);
            return o;
        }
        long asked = System.currentTimeMillis();
        Map<String, Object> o;
        try {
            o = g.onClient(new Callable<Map<String, Object>>() {
                @Override
                public Map<String, Object> call() {
                    Map<String, Object> o = base();
                    look.at(o);
                    return o;
                }
            }, WAIT);
            last = o;
            busySince = 0;
        } catch (AgentException.Busy | AgentException.Unfinished e) {
            // Opening a world or loading resources keeps the game from answering, for minutes in
            // a big pack. What it did before is the best there is to say.
            if (busySince == 0) busySince = asked;
            Map<String, Object> before = last;
            o = new LinkedHashMap<String, Object>(before == null ? base() : before);
            if (before == null) {
                o.put("title_screen", false);
                o.put("in_world", false);
            }
            o.put("loading", true);
            o.put("busy_ms", System.currentTimeMillis() - busySince);
        }
        String why = joinError;
        if (why != null) o.put("join_error", why);
        return o;
    }

    interface Look {
        void at(Map<String, Object> o);
    }
}
