package dev.mcpack.agent;

/** An error reported to the launcher as the call's error message. */
class AgentException extends RuntimeException {
    AgentException(String message) {
        super(message);
    }

    /** The game's thread did not get to a task in time. The task will not run any more. */
    static final class Busy extends AgentException {
        Busy() {
            super("the game is busy and does not answer");
        }
    }

    /** The game's thread is still at it. */
    static final class Unfinished extends AgentException {
        Unfinished() {
            super("the game started this, but did not finish it in time");
        }
    }
}
