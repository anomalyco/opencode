import type { OpenCodeEvent } from "./types.js";

export interface SseFrame {
  readonly event?: string;
  readonly id?: string;
  readonly data: string;
}

/**
 * Incremental Server-Sent Events parser that safely handles UTF-8 chunk boundaries,
 * CRLF and LF line endings, heartbeat comments, and multi-line data fields.
 */
export class SseParser {
  private buffer = "";
  private currentEvent: string | undefined;
  private currentId: string | undefined;
  private dataLines: string[] = [];

  public feed(chunk: string): SseFrame[] {
    this.buffer += chunk;
    const frames: SseFrame[] = [];

    while (true) {
      const newlineIndex = this.buffer.indexOf("\n");
      if (newlineIndex === -1) {
        break;
      }
      const rawLine = this.buffer.slice(0, newlineIndex);
      this.buffer = this.buffer.slice(newlineIndex + 1);
      const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
      const frame = this.processLine(line);
      if (frame !== undefined) {
        frames.push(frame);
      }
    }

    return frames;
  }

  public flush(): SseFrame[] {
    const frames: SseFrame[] = [];
    if (this.buffer.length > 0) {
      const line = this.buffer.endsWith("\r") ? this.buffer.slice(0, -1) : this.buffer;
      this.buffer = "";
      const frame = this.processLine(line);
      if (frame !== undefined) {
        frames.push(frame);
      }
    }
    const trailing = this.dispatch();
    if (trailing !== undefined) {
      frames.push(trailing);
    }
    return frames;
  }

  private processLine(line: string): SseFrame | undefined {
    if (line === "") {
      return this.dispatch();
    }
    if (line.startsWith(":")) {
      return undefined;
    }
    const colon = line.indexOf(":");
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) {
      value = value.slice(1);
    }

    if (field === "data") {
      this.dataLines.push(value);
    } else if (field === "event") {
      this.currentEvent = value;
    } else if (field === "id") {
      this.currentId = value;
    }

    return undefined;
  }

  private dispatch(): SseFrame | undefined {
    if (this.dataLines.length === 0) {
      this.currentEvent = undefined;
      this.currentId = undefined;
      return undefined;
    }
    const frame: SseFrame = {
      data: this.dataLines.join("\n"),
      ...(this.currentEvent !== undefined ? { event: this.currentEvent } : {}),
      ...(this.currentId !== undefined ? { id: this.currentId } : {}),
    };
    this.dataLines = [];
    this.currentEvent = undefined;
    this.currentId = undefined;
    return frame;
  }
}

export function parseOpenCodeEvent(frame: SseFrame): OpenCodeEvent | undefined {
  if (!frame.data) {
    return undefined;
  }
  try {
    const parsed: unknown = JSON.parse(frame.data);
    if (typeof parsed !== "object" || parsed === null) {
      return undefined;
    }
    const record = parsed as Record<string, unknown>;
    if (typeof record["type"] !== "string") {
      return undefined;
    }
    const rawData = record["data"];
    const data = typeof rawData === "object" && rawData !== null ? (rawData as Record<string, unknown>) : {};
    return {
      ...(typeof record["id"] === "string" ? { id: record["id"] } : {}),
      type: record["type"],
      data,
    };
  } catch {
    return undefined;
  }
}
