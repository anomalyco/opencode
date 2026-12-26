import assert from "node:assert/strict";
import { afterEach, describe, it } from "node:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import * as http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  buildAuthHeaders,
  discoverRegisteredEndpoint,
  resolveServerEndpoint,
} from "../src/serviceDiscovery.js";

const cleanups: Array<() => Promise<void> | void> = [];

afterEach(async () => {
  while (cleanups.length > 0) {
    const fn = cleanups.pop();
    if (fn) {
      await fn();
    }
  }
});

async function startInfoServer(options: { readonly pid: number; readonly password?: string }): Promise<string> {
  const server = http.createServer((req, res) => {
    if (options.password) {
      const expected = buildAuthHeaders(options.password)["authorization"];
      if (req.headers["authorization"] !== expected) {
        res.statusCode = 401;
        res.end("Unauthorized");
        return;
      }
    }
    if (req.url === "/api/info") {
      res.setHeader("content-type", "application/json");
      res.end(
        JSON.stringify({
          version: "2.3.0-test",
          pid: options.pid,
          urls: ["http://127.0.0.1"],
          paths: { tmp: tmpdir() },
        }),
      );
      return;
    }
    res.statusCode = 404;
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  cleanups.push(() => new Promise<void>((resolve) => server.close(() => resolve())));
  const address = server.address();
  if (!address || typeof address === "string") {
    throw new Error("Unexpected server address");
  }
  return `http://127.0.0.1:${address.port}`;
}

describe("serviceDiscovery", () => {
  it("discovers an authenticated local service from service.json", async () => {
    const dir = mkdtempSync(join(tmpdir(), "oc-vscode-disc-"));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    const regFile = join(dir, "service.json");
    const url = await startInfoServer({ pid: process.pid, password: "secret-password" });

    writeFileSync(
      regFile,
      JSON.stringify({
        id: "svc_1",
        version: "2.3.0-test",
        url,
        pid: process.pid,
        password: "secret-password",
      }),
    );

    const found = await discoverRegisteredEndpoint({ registrationFile: regFile });
    assert.ok(found);
    assert.deepEqual(found.endpoint, {
      url,
      password: "secret-password",
      source: "discovered",
      version: "2.3.0-test",
      pid: process.pid,
    });
  });

  it("ignores stale service.json registrations whose PID does not match the responder", async () => {
    const dir = mkdtempSync(join(tmpdir(), "oc-vscode-stale-"));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    const regFile = join(dir, "service.json");
    const url = await startInfoServer({ pid: 999999 });

    writeFileSync(regFile, JSON.stringify({ url, pid: 123456 }));

    const found = await discoverRegisteredEndpoint({ registrationFile: regFile });
    assert.equal(found, undefined);
  });

  it("spawns the background service and discovers it in auto mode", async () => {
    const dir = mkdtempSync(join(tmpdir(), "oc-vscode-spawn-"));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    const regFile = join(dir, "service.json");
    const url = await startInfoServer({ pid: process.pid });

    let spawnedWith = "";
    const endpoint = await resolveServerEndpoint(
      {
        serverMode: "auto",
        serverUrl: "",
        serverPassword: "",
        binaryPath: "opencode-custom",
        autoStartServer: true,
      },
      {
        registrationFile: regFile,
        pollIntervalMs: 20,
        startupTimeoutMs: 2000,
        spawnService: (bin) => {
          spawnedWith = bin;
          setTimeout(() => {
            writeFileSync(regFile, JSON.stringify({ url, pid: process.pid }));
          }, 30);
        },
      },
    );

    assert.equal(spawnedWith, "opencode-custom");
    assert.equal(endpoint.source, "started");
    assert.equal(endpoint.url, url);
  });

  it("connects directly to external URLs with password and validates missing URLs", async () => {
    const url = await startInfoServer({ pid: 42, password: "ext-secret" });
    const endpoint = await resolveServerEndpoint({
      serverMode: "external",
      serverUrl: url,
      serverPassword: "ext-secret",
      binaryPath: "opencode",
      autoStartServer: false,
    });
    assert.deepEqual(endpoint, {
      url,
      password: "ext-secret",
      source: "external",
      version: "2.3.0-test",
      pid: 42,
    });

    await assert.rejects(
      () =>
        resolveServerEndpoint({
          serverMode: "external",
          serverUrl: "",
          serverPassword: "",
          binaryPath: "opencode",
          autoStartServer: false,
        }),
      /opencode\.serverUrl is empty/,
    );
  });
});
