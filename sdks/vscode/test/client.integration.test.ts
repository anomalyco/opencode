import assert from "node:assert/strict";
import { afterEach, describe, it } from "node:test";
import * as http from "node:http";
import { OpenCodeClient, OpenCodeHttpError } from "../src/client.js";
import { buildAuthHeaders } from "../src/serviceDiscovery.js";
import { SessionStore } from "../src/sessionStore.js";
import type { OpenCodeEvent } from "../src/types.js";

const cleanups: Array<() => Promise<void> | void> = [];

afterEach(async () => {
  while (cleanups.length > 0) {
    const fn = cleanups.pop();
    if (fn) {
      await fn();
    }
  }
});

describe("OpenCodeClient + SSE integration", () => {
  it("communicates with a real HTTP+SSE server using Basic Auth and workspace directory headers", async () => {
    const recorded: Array<{
      readonly method: string;
      readonly pathname: string;
      readonly query: Record<string, string>;
      readonly directoryHeader?: string;
      readonly body?: unknown;
    }> = [];
    let sseRes: http.ServerResponse | undefined;

    const expectedAuth = buildAuthHeaders("test-pw")["authorization"];
    const server = http.createServer((req, res) => {
      if (req.headers["authorization"] !== expectedAuth) {
        res.statusCode = 401;
        res.end(JSON.stringify({ message: "Unauthorized" }));
        return;
      }

      const url = new URL(req.url ?? "/", "http://127.0.0.1");
      if (req.method === "GET" && url.pathname === "/api/event") {
        res.writeHead(200, {
          "content-type": "text/event-stream",
          "cache-control": "no-cache",
        });
        sseRes = res;
        res.write(`data: ${JSON.stringify({ id: "evt_0", type: "server.connected", data: {} })}\n\n`);
        return;
      }

      const chunks: Buffer[] = [];
      req.on("data", (chunk: Buffer) => chunks.push(chunk));
      req.on("end", () => {
        const raw = Buffer.concat(chunks).toString("utf8");
        const body = raw ? JSON.parse(raw) : undefined;
        const query: Record<string, string> = {};
        url.searchParams.forEach((v, k) => {
          query[k] = v;
        });
        recorded.push({
          method: req.method ?? "GET",
          pathname: url.pathname,
          query,
          directoryHeader:
            typeof req.headers["x-opencode-directory"] === "string"
              ? decodeURIComponent(req.headers["x-opencode-directory"])
              : undefined,
          body,
        });

        res.setHeader("content-type", "application/json");
        if (req.method === "POST" && url.pathname === "/api/session") {
          res.end(
            JSON.stringify({
              data: {
                id: "ses_live",
                projectID: "prj_live",
                agent: "build",
                cost: 0,
                tokens: { input: 0, output: 0 },
                location: { directory: "/repo" },
                time: { created: 1, updated: 1 },
              },
            }),
          );
          return;
        }
        if (req.method === "POST" && url.pathname === "/api/session/ses_live/prompt") {
          res.end(JSON.stringify({ data: { id: "msg_1" } }));
          sseRes?.write(
            `data: ${JSON.stringify({
              type: "session.step.started",
              data: {
                sessionID: "ses_live",
                assistantMessageID: "msg_ast",
                agent: "build",
                model: { providerID: "openai", id: "gpt-5" },
                started: 10,
              },
            })}\n\n`,
          );
          sseRes?.write(
            `data: ${JSON.stringify({
              type: "session.text.delta",
              data: { sessionID: "ses_live", assistantMessageID: "msg_ast", ordinal: 0, delta: "Hello from server" },
            })}\n\n`,
          );
          return;
        }
        if (req.method === "GET" && url.pathname === "/api/model") {
          res.end(
            JSON.stringify({
              location: { directory: "/repo" },
              data: [
                {
                  id: "gpt-5",
                  modelID: "gpt-5",
                  providerID: "openai",
                  name: "GPT-5",
                  status: "active",
                  enabled: true,
                  variants: [],
                  limit: { context: 128000, output: 16384 },
                },
              ],
            }),
          );
          return;
        }
        if (req.method === "GET" && url.pathname === "/api/session/ses_live/diff") {
          res.end(
            JSON.stringify({
              data: [{ file: "src/app.ts", patch: "@@ -1 +1 @@\n-old\n+new\n", additions: 1, deletions: 1, status: "modified" }],
            }),
          );
          return;
        }
        if (req.method === "POST" && url.pathname === "/api/session/ses_live/permission/per_1/reply") {
          res.statusCode = 204;
          res.end();
          return;
        }
        if (req.method === "GET" && url.pathname === "/api/missing") {
          res.statusCode = 404;
          res.end(JSON.stringify({ message: "Not found" }));
          return;
        }
        res.end(JSON.stringify({ data: [] }));
      });
    });

    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => {
      sseRes?.end();
      return new Promise<void>((resolve) => server.close(() => resolve()));
    });

    const address = server.address();
    if (!address || typeof address === "string") {
      throw new Error("Expected TCP address");
    }
    const client = new OpenCodeClient({ url: `http://127.0.0.1:${address.port}`, password: "test-pw" });
    const store = new SessionStore();

    const abort = new AbortController();
    cleanups.push(() => abort.abort());
    const receivedEvents: OpenCodeEvent[] = [];
    const connected = new Promise<void>((resolve) => {
      void client
        .subscribeEvents((event) => {
          receivedEvents.push(event);
          store.applyEvent(event);
          if (event.type === "server.connected") {
            resolve();
          }
        }, abort.signal)
        .catch(() => undefined);
    });
    await connected;

    const session = await client.createSession({ directory: "/repo" });
    store.upsertSession(session, true);
    store.setActiveSession(session.id);

    const models = await client.listModels("/repo");
    assert.equal(models.length, 1);
    assert.equal(models[0]?.id, "gpt-5");

    await client.prompt("ses_live", { text: "Say hello", directory: "/repo" });

    for (let i = 0; i < 30; i += 1) {
      if (receivedEvents.some((e) => e.type === "session.text.delta")) {
        break;
      }
      await new Promise<void>((r) => setTimeout(r, 20));
    }

    const snap = store.snapshot();
    assert.equal(snap.messages.length, 1);
    assert.equal(snap.messages[0]?.type, "assistant");
    if (snap.messages[0]?.type === "assistant") {
      assert.deepEqual(snap.messages[0].content, [{ type: "text", text: "Hello from server" }]);
    }

    await client.replyPermission("ses_live", "per_1", "always");
    const diffs = await client.getSessionDiff("ses_live");
    assert.equal(diffs[0]?.file, "src/app.ts");

    const promptReq = recorded.find((r) => r.pathname === "/api/session/ses_live/prompt");
    assert.equal(promptReq?.directoryHeader, "/repo");
    assert.deepEqual(promptReq?.body, { text: "Say hello" });

    const modelReq = recorded.find((r) => r.pathname === "/api/model");
    assert.equal(modelReq?.query["location[directory]"], "/repo");

    const badClient = new OpenCodeClient({ url: `http://127.0.0.1:${address.port}`, password: "wrong" });
    await assert.rejects(() => badClient.getInfo(), OpenCodeHttpError);
  });
});
