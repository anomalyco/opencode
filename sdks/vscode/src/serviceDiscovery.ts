import { spawn } from "node:child_process";
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import type { OpenCodeSettings, ServerEndpoint, ServerInfo, ServiceRegistration } from "./types.js";

export interface DiscoverServiceOptions {
  readonly registrationFile?: string;
  readonly requestTimeoutMs?: number;
  readonly startupTimeoutMs?: number;
  readonly pollIntervalMs?: number;
  readonly spawnService?: (binaryPath: string) => void;
}

export function defaultRegistrationFile(env: NodeJS.ProcessEnv = process.env): string {
  const stateHome = env["XDG_STATE_HOME"] || join(homedir(), ".local", "state");
  return join(stateHome, "opencode", "service.json");
}

export function buildAuthHeaders(password?: string): Record<string, string> {
  if (!password) {
    return {};
  }
  const encoded = Buffer.from(`opencode:${password}`, "utf8").toString("base64");
  return {
    authorization: `Basic ${encoded}`,
  };
}

export async function readServiceRegistration(filePath: string): Promise<ServiceRegistration | undefined> {
  const raw = await readFile(filePath, "utf8").catch(() => undefined);
  if (raw === undefined) {
    return undefined;
  }
  try {
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null) {
      return undefined;
    }
    const candidate = parsed as Record<string, unknown>;
    if (typeof candidate["url"] !== "string" || typeof candidate["pid"] !== "number") {
      return undefined;
    }
    return {
      ...(typeof candidate["id"] === "string" ? { id: candidate["id"] } : {}),
      ...(typeof candidate["version"] === "string" ? { version: candidate["version"] } : {}),
      url: candidate["url"],
      pid: candidate["pid"],
      ...(typeof candidate["password"] === "string" ? { password: candidate["password"] } : {}),
    };
  } catch {
    return undefined;
  }
}

export async function probeServerInfo(
  url: string,
  password?: string,
  timeoutMs = 2500,
): Promise<ServerInfo | undefined> {
  const signal = AbortSignal.timeout(timeoutMs);
  try {
    const targetUrl = new URL("/api/info", url);
    const response = await fetch(targetUrl, {
      headers: {
        accept: "application/json",
        ...buildAuthHeaders(password),
      },
      signal,
    });
    if (!response.ok) {
      return undefined;
    }
    const body: unknown = await response.json();
    if (typeof body !== "object" || body === null) {
      return undefined;
    }
    const info = body as Record<string, unknown>;
    if (typeof info["version"] !== "string" || typeof info["pid"] !== "number") {
      return undefined;
    }
    return body as ServerInfo;
  } catch {
    return undefined;
  }
}

export async function discoverRegisteredEndpoint(
  options: DiscoverServiceOptions = {},
): Promise<{ readonly endpoint: ServerEndpoint; readonly info: ServerInfo } | undefined> {
  const file = options.registrationFile ?? defaultRegistrationFile();
  const reg = await readServiceRegistration(file);
  if (!reg) {
    return undefined;
  }
  const info = await probeServerInfo(reg.url, reg.password, options.requestTimeoutMs ?? 2500);
  if (!info || info.pid !== reg.pid) {
    return undefined;
  }
  return {
    endpoint: {
      url: reg.url,
      ...(reg.password !== undefined ? { password: reg.password } : {}),
      source: "discovered",
      version: info.version,
      pid: info.pid,
    },
    info,
  };
}

export function spawnBackgroundService(binaryPath: string): void {
  const child = spawn(binaryPath, ["serve", "--service"], {
    detached: true,
    stdio: "ignore",
    windowsHide: true,
  });
  child.on("error", () => {
    // Poll loop reports startup failure or missing binary cleanly.
  });
  child.unref();
}

export async function resolveServerEndpoint(
  settings: Pick<OpenCodeSettings, "serverMode" | "serverUrl" | "serverPassword" | "binaryPath" | "autoStartServer">,
  options: DiscoverServiceOptions = {},
): Promise<ServerEndpoint> {
  const requestTimeout = options.requestTimeoutMs ?? 2500;

  if (settings.serverMode === "external") {
    const url = settings.serverUrl.trim();
    if (!url) {
      throw new Error("opencode.serverUrl is empty. Configure a running OpenCode server URL or switch serverMode to 'auto'.");
    }
    const password = settings.serverPassword.trim() || undefined;
    const info = await probeServerInfo(url, password, requestTimeout);
    if (!info) {
      throw new Error(`Could not connect to OpenCode server at ${url}. Verify the server is running and credentials match.`);
    }
    return {
      url,
      ...(password !== undefined ? { password } : {}),
      source: "external",
      version: info.version,
      pid: info.pid,
    };
  }

  const existing = await discoverRegisteredEndpoint(options);
  if (existing) {
    return existing.endpoint;
  }

  if (!settings.autoStartServer) {
    throw new Error(
      "No running OpenCode background service was found and opencode.autoStartServer is disabled.",
    );
  }

  const binary = settings.binaryPath.trim() || "opencode";
  const launcher = options.spawnService ?? spawnBackgroundService;
  launcher(binary);

  const startupTimeout = options.startupTimeoutMs ?? 15000;
  const pollInterval = options.pollIntervalMs ?? 250;
  const deadline = Date.now() + startupTimeout;

  while (Date.now() < deadline) {
    await new Promise<void>((resolve) => setTimeout(resolve, pollInterval));
    const discovered = await discoverRegisteredEndpoint(options);
    if (discovered) {
      return {
        ...discovered.endpoint,
        source: "started",
      };
    }
  }

  throw new Error(
    `Timed out starting OpenCode service with "${binary} serve --service". Check that "${binary}" is installed on PATH or configure opencode.binaryPath / opencode.serverUrl.`,
  );
}
