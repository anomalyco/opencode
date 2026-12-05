import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { parseOpenCodeEvent, SseParser } from "../src/sse.js";

describe("SseParser", () => {
  it("parses chunked frames, ignores heartbeats, and joins multiline data", () => {
    const parser = new SseParser();

    assert.deepEqual(parser.feed(": heartbeat\n\n"), []);

    const part1 = parser.feed('event: message\nid: evt_1\ndata: {"type":"session.text.delta",\r\n');
    assert.deepEqual(part1, []);

    const part2 = parser.feed('data: "data":{"delta":"hello"}}\r\n\r\n');
    assert.equal(part2.length, 1);
    assert.equal(part2[0]?.event, "message");
    assert.equal(part2[0]?.id, "evt_1");

    const parsed = parseOpenCodeEvent(part2[0]!);
    assert.deepEqual(parsed, {
      type: "session.text.delta",
      data: { delta: "hello" },
    });
  });

  it("flushes trailing frame without double newline", () => {
    const parser = new SseParser();
    assert.deepEqual(parser.feed('data: {"id":"evt_2","type":"server.connected","data":{}}'), []);
    const flushed = parser.flush();
    assert.equal(flushed.length, 1);
    assert.deepEqual(parseOpenCodeEvent(flushed[0]!), {
      id: "evt_2",
      type: "server.connected",
      data: {},
    });
  });

  it("ignores malformed JSON payloads safely", () => {
    assert.equal(parseOpenCodeEvent({ data: "{not valid json" }), undefined);
    assert.equal(parseOpenCodeEvent({ data: '{"noType":true}' }), undefined);
  });
});
