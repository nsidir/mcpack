// Console lines. Games write `[23:11:02] [Render thread/INFO] [Mod name]: text`; the UI shows the parts
// in columns and filters by level, so that a stack trace stays with the error it belongs to.

export type LogLevel = "debug" | "info" | "warn" | "error";

/** A line as it stands in the log; `seq` counts from the start of the game. */
export interface RawLine {
  seq: number;
  text: string;
}

export interface LogLine {
  id: number;
  /** Written by the game, or else when the line arrived. */
  time: string;
  level: LogLevel;
  /** The mod or part of the game that says it, or its thread. */
  source: string;
  text: string;
  raw: string;
}

const HEAD = /^\[(?:\d{2}\w{3}\d{4} )?(\d{2}:\d{2}:\d{2})(?:[.,]\d+)?\] \[(.+?)\/(TRACE|DEBUG|INFO|WARN|ERROR|FATAL)\](?: \[([^\]]*)\])?:? ?/;
const LEVEL: Record<string, LogLevel> = { TRACE: "debug", DEBUG: "debug", INFO: "info", WARN: "warn", ERROR: "error", FATAL: "error" };

/** `net.minecraft.client.Minecraft/GAME` → `Minecraft` */
const short = (logger: string) => logger.split("/")[0].split(".").pop() || logger;

export function parseLog(raw: RawLine[], arrived: number, before?: LogLine): LogLine[] {
  const clock = new Date(arrived).toLocaleTimeString([], { hour12: false });
  let last = before;
  return raw.map(({ seq, text }) => {
    const line: LogLine = { id: seq, time: clock, level: "info", source: "game", text, raw: text };
    const head = HEAD.exec(text);
    if (head) {
      line.time = head[1];
      line.level = LEVEL[head[3]];
      line.source = head[4] ? short(head[4]) : head[2];
      line.text = text.slice(head[0].length);
    } else if (text.startsWith("[mcpack]")) {
      line.source = "mcpack";
      line.text = text.slice(8).trimStart();
      if (/^(warning|cannot|the game (crashed|shows))/i.test(line.text)) line.level = "warn";
    } else if (last && last.source !== "mcpack") {
      // The lines of a stack trace, or a message of several lines.
      line.time = last.time;
      line.source = last.source;
      line.level = last.level === "warn" || last.level === "error" ? last.level : /Exception|Error:|^\s+at |^Caused by:/.test(text) ? "error" : last.level;
    } else if (/Exception|^\s+at |^Caused by:/.test(text)) line.level = "error";
    last = line;
    return line;
  });
}
