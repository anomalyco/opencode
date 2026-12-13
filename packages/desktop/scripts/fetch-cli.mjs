#!/usr/bin/env node
// Downloads the official @opencode/cli-<os>-<cpu> binary and writes opencode-cli[.exe] plus
// opencode-cli.version into --dest, matching packages/desktop/script/utils.ts (CLI_BINARIES,
// downloadCliToResources, copyCliToResources).
//
// Usage:
//   node scripts/fetch-cli.mjs --target <target> --dest <dir> [--local-dir <dir>] [--channel <ch>] [--version <ver>] [--wait-seconds <sec>]
// When --local-dir (or OPENCODE_CLI_DIR) is set, stages directly from a prebuilt build-cli dist
// directory (<local-dir>/cli-<target>/bin/<bin> + package.json) with zero network calls.
// For a pinned version (--version or OPENCODE_CLI_VERSION), wait up to <sec> for npm publication
// (OPENCODE_CLI_WAIT_SECONDS; default: 0).
//
// Plain ESM for Bun or Node >= 18 with zero external packages.

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  createWriteStream,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { setTimeout as sleep } from "node:timers/promises";

// Exact target-to-npm-package table from packages/desktop/script/utils.ts:17-54.
const CLI_BINARIES = {
  "darwin-arm64": { pkg: "@opencode/cli-darwin-arm64", os: "darwin", bin: "opencode", lipo: "arm64" },
  "darwin-x64": { pkg: "@opencode/cli-darwin-x64-baseline", os: "darwin", bin: "opencode", lipo: "x86_64" },
  "windows-x64": { pkg: "@opencode/cli-windows-x64-baseline", os: "win32", bin: "opencode.exe" },
  "windows-arm64": { pkg: "@opencode/cli-windows-arm64", os: "win32", bin: "opencode.exe" },
  "linux-x64": { pkg: "@opencode/cli-linux-x64-baseline", os: "linux", bin: "opencode" },
  "linux-arm64": { pkg: "@opencode/cli-linux-arm64", os: "linux", bin: "opencode" },
};

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (k.startsWith("--wait-seconds=")) {
      args["wait-seconds"] = k.slice("--wait-seconds=".length);
    } else if (k.startsWith("--local-dir=")) {
      args["local-dir"] = k.slice("--local-dir=".length);
    } else if (k === "--wait-seconds" && (i + 1 === argv.length || argv[i + 1].startsWith("--"))) {
      throw new Error("--wait-seconds requires a value");
    } else if (k.startsWith("--") && i + 1 < argv.length) {
      args[k.slice(2)] = argv[++i];
    }
  }
  return args;
}

function tagForChannel(channel) {
  switch ((channel || "").toLowerCase()) {
    case "stable":
    case "prod":
    case "latest":
      return "latest";
    case "beta":
      return "beta";
    default:
      return "dev";
  }
}

class NotPublished extends Error {}

async function fetchOnce(url, signal, noCache = false) {
  const opts = { redirect: "follow", signal };
  if (noCache) opts.headers = { "cache-control": "no-cache" };
  const res = await fetch(url, opts);
  if (res.ok) return res;
  const message = `HTTP ${res.status} for ${url}`;
  if (res.status === 404) throw new NotPublished(message);
  throw new Error(message);
}

async function fetchRetry(url, attempts = 4) {
  let lastErr;
  for (let i = 1; i <= attempts; i++) {
    try {
      return await fetchOnce(url);
    } catch (err) {
      lastErr = err;
      if (i < attempts) {
        await new Promise((r) => setTimeout(r, 1000 * i));
      }
    }
  }
  throw lastErr;
}

function publicationWait(args, pkg, versionSpec) {
  const hasFlag = Object.hasOwn(args, "wait-seconds");
  const envRaw = process.env.OPENCODE_CLI_WAIT_SECONDS;
  const raw = hasFlag ? args["wait-seconds"] : envRaw && envRaw.trim() ? envRaw : "0";
  const seconds = Number(raw);
  if (!raw.trim() || !Number.isFinite(seconds) || seconds < 0) {
    throw new Error("--wait-seconds (OPENCODE_CLI_WAIT_SECONDS) must be a finite non-negative number");
  }
  // Channel tags can resolve to a different release between requests.
  const version = versionSpec.replace(/^v/, "");
  const pinned = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;
  if (!seconds || !pinned.test(version)) return null;
  return { seconds, start: performance.now(), label: `${pkg}@${version}`, version };
}

async function fetchForVersion(url, wait, read = (res) => res) {
  if (!wait) return read(await fetchRetry(url));
  const elapsed = () => (performance.now() - wait.start) / 1000;
  const timeout = () => new Error(`Timed out after waiting ${wait.seconds}s for ${wait.label}`);
  let finalAttempt = false;
  let attempt = 0;
  for (;;) {
    attempt++;
    const leftBefore = wait.seconds - elapsed();
    const reqMs = leftBefore > 0 && !finalAttempt ? leftBefore * 1000 : 15_000;
    const controller = new AbortController();
    // Bound a slow registry request too. A successful tarball can stream past the deadline.
    const timer = reqMs <= 2 ** 31 - 1 ? setTimeout(() => controller.abort(), reqMs) : undefined;
    let reason;
    try {
      return await read(await fetchOnce(url, controller.signal, attempt > 1), wait.version);
    } catch (err) {
      if (controller.signal.aborted) throw timeout();
      controller.abort();
      if (!(err instanceof NotPublished)) throw err;
      reason = err.message;
    } finally {
      clearTimeout(timer);
    }
    if (finalAttempt) throw timeout();
    const spent = elapsed();
    const left = wait.seconds - spent;
    if (left <= 0) throw timeout();
    const delay = Math.min(15, left);
    console.error(`fetch-cli: ${wait.label}: ${reason}; ${spent.toFixed(1)}s elapsed, ${left.toFixed(1)}s remaining; waiting ${delay.toFixed(1)}s`);
    await sleep(delay * 1000);
    if (delay === left) finalAttempt = true;
  }
}

// npm's CDN edges can return HTTP 404 for a freshly published tarball for 15-60s after the
// package metadata JSON already resolves the new version. Wait out propagation with no-cache
// retries while preserving standard 4-try retries for transient non-404 errors.
async function fetchTarball(url, wait, label) {
  if (wait) return fetchForVersion(url, wait);
  const raw = process.env.OPENCODE_CLI_TARBALL_WAIT_SECONDS;
  const maxSeconds = raw && raw.trim() ? Number(raw) : 90;
  const waitSeconds = Number.isFinite(maxSeconds) && maxSeconds > 0 ? maxSeconds : 0;
  if (!waitSeconds) return fetchRetry(url);

  const start = performance.now();
  const delays = [2, 4, 6, 10, 15];
  let notFoundTries = 0;
  let otherTries = 0;
  for (;;) {
    try {
      return await fetchOnce(url, undefined, notFoundTries > 0);
    } catch (err) {
      if (err instanceof NotPublished) {
        const spent = (performance.now() - start) / 1000;
        const left = waitSeconds - spent;
        if (left <= 0) throw err;
        const delay = Math.min(delays[Math.min(notFoundTries, delays.length - 1)], left);
        notFoundTries++;
        console.error(`fetch-cli: ${label}: ${err.message}; ${spent.toFixed(1)}s elapsed, ${left.toFixed(1)}s remaining; retrying in ${delay.toFixed(1)}s`);
        await sleep(delay * 1000);
        continue;
      }
      otherTries++;
      if (otherTries >= 4) throw err;
      await sleep(1000 * otherTries);
    }
  }
}

async function readMetadata(res, pinnedVersion) {
  const meta = await res.json();
  // The version endpoint normally returns a manifest. A packument lists manifests by version.
  if (pinnedVersion && meta?.versions && typeof meta.versions === "object" && !Array.isArray(meta.versions)) {
    if (!Object.hasOwn(meta.versions, pinnedVersion)) throw new NotPublished("version missing from npm metadata");
    return meta.versions[pinnedVersion];
  }
  return meta;
}

function tarBinary() {
  if (process.platform === "win32") {
    const sysRoot = process.env.SystemRoot || "C:\\Windows";
    return join(sysRoot, "System32", "tar.exe");
  }
  return "tar";
}

function stageBinary(srcBin, version, spec, destDir) {
  mkdirSync(destDir, { recursive: true });
  const destName = spec.os === "win32" ? "opencode-cli.exe" : "opencode-cli";
  const destBin = join(destDir, destName);
  const destVer = join(destDir, "opencode-cli.version");
  copyFileSync(srcBin, destBin);
  if (spec.os !== "win32" && process.platform !== "win32") {
    chmodSync(destBin, 0o755);
  }
  const size = statSync(destBin).size;
  if (size === 0) {
    throw new Error(`Bundled CLI is empty: ${destBin}`);
  }
  if (spec.os === "darwin" && process.platform === "darwin") {
    const actualArch = execFileSync("lipo", ["-archs", destBin], { encoding: "utf8" }).trim();
    if (actualArch !== spec.lipo) {
      throw new Error(`Bundled CLI arch '${actualArch}', expected '${spec.lipo}'`);
    }
    execFileSync("codesign", ["--force", "--sign", "-", destBin], { stdio: "inherit" });
  }
  writeFileSync(destVer, `${version}\n`, "utf8");
  console.error(`fetch-cli: staged ${destBin} (${version}, ${size} bytes)`);
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const target = args.target;
  const destDir = args.dest;
  if (!target || !destDir) {
    console.error("Usage: fetch-cli.mjs --target <target> --dest <dir> [--local-dir <dir>] [--channel <ch>] [--version <ver>] [--wait-seconds <sec>]");
    process.exit(2);
  }
  const spec = CLI_BINARIES[target];
  if (!spec) {
    console.error(`Unsupported CLI target '${target}'. Expected one of: ${Object.keys(CLI_BINARIES).join(", ")}`);
    process.exit(2);
  }

  const localDir = (args["local-dir"] || process.env.OPENCODE_CLI_DIR || "").trim();
  if (localDir) {
    const pkgDir = spec.pkg.replace(/^@opencode\//, "");
    const srcBin = join(localDir, pkgDir, "bin", spec.bin);
    const srcPkg = join(localDir, pkgDir, "package.json");
    if (!existsSync(srcBin)) {
      throw new Error(`Missing prebuilt CLI binary at ${srcBin}`);
    }
    if (!existsSync(srcPkg)) {
      throw new Error(`Missing prebuilt CLI package.json at ${srcPkg}`);
    }
    const parsed = JSON.parse(readFileSync(srcPkg, "utf8"));
    const version = typeof parsed?.version === "string" ? parsed.version.trim() : "";
    if (!version) {
      throw new Error(`Invalid or empty version in ${srcPkg}`);
    }
    if (statSync(srcBin).size === 0) {
      throw new Error(`Prebuilt CLI binary is empty: ${srcBin}`);
    }
    console.error(`fetch-cli: staging local ${spec.pkg}@${version} from ${localDir}`);
    stageBinary(srcBin, version, spec, destDir);
    return;
  }

  const versionSpec =
    args.version ||
    process.env.OPENCODE_CLI_VERSION ||
    tagForChannel(args.channel || process.env.OPENCODE_RUNE_BUILD_CHANNEL);

  const wait = publicationWait(args, spec.pkg, versionSpec);
  const queryVersion = wait ? wait.version : versionSpec;
  const metaUrl = `https://registry.npmjs.org/${spec.pkg}/${encodeURIComponent(queryVersion)}`;
  console.error(`fetch-cli: resolving ${spec.pkg}@${queryVersion}`);
  const meta = await fetchForVersion(metaUrl, wait, readMetadata);
  const version = typeof meta.version === "string" ? meta.version.trim() : "";
  const tarballUrl = meta.dist?.tarball;
  const integrity = meta.dist?.integrity;
  if (!version || !tarballUrl || (wait && version !== wait.version && version !== wait.version.split("+")[0])) {
    throw new Error(`Invalid npm metadata for ${spec.pkg}@${queryVersion}`);
  }

  console.error(`fetch-cli: downloading ${spec.pkg}@${version}`);
  const tgzRes = await fetchTarball(tarballUrl, wait, `${spec.pkg}@${version}`);
  if (!tgzRes.body) throw new Error("Empty tarball response");

  const work = mkdtempSync(join(tmpdir(), "opencode-cli-"));
  try {
    const tgzPath = join(work, "cli.tgz");
    const hasher = integrity?.startsWith("sha512-") ? createHash("sha512") : null;
    const nodeStream = Readable.fromWeb(tgzRes.body);
    if (hasher) {
      nodeStream.on("data", (chunk) => hasher.update(chunk));
    }
    await pipeline(nodeStream, createWriteStream(tgzPath));

    if (hasher) {
      const actual = "sha512-" + hasher.digest("base64");
      if (actual !== integrity) {
        throw new Error(`SHA-512 integrity mismatch for ${spec.pkg}@${version}: got ${actual}, expected ${integrity}`);
      }
    }

    execFileSync(tarBinary(), ["-xzf", tgzPath, "-C", work], { stdio: "inherit" });
    const extracted = join(work, "package", "bin", spec.bin);
    if (!existsSync(extracted)) {
      throw new Error(`Missing expected binary ${extracted} in ${spec.pkg}@${version}`);
    }

    stageBinary(extracted, version, spec, destDir);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(`fetch-cli: ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
});
