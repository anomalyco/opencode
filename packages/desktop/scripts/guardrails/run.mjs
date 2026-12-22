// Single entry point for all cheap repository guardrails.
// Runs every check concurrently in a bounded worker pool, redirects child stdio
// to temporary regular files so `process.exit(...)` never truncates pipe writes,
// flushes output in deterministic order, and exits non-zero if any check fails.
// Slow compile/lint checks stay separate:
//   - scripts/clippy.sh
//   - cargo check -p session-view --examples
//   - pwsh scripts/web.ps1 -Check
// Runs on Bun or Node >= 18. Usage: scripts/guardrails.sh (or pwsh scripts/guardrails.ps1)
import { execFileSync, spawn } from "node:child_process";
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));
const root = join(here, "../..");

const checks = [
  { name: "arch-check", script: join(here, "arch-check.mjs") },
  { name: "file-size", script: join(here, "file-size.mjs") },
  { name: "folder-shape", script: join(here, "folder-shape.mjs") },
  { name: "dialog-size", script: join(here, "dialog-size.mjs") },
  { name: "tables-check", script: join(here, "tables-check.mjs") },
  { name: "plugin-props", script: join(here, "plugin-props.mjs") },
  { name: "external-open", script: join(here, "external-open.mjs") },
  { name: "net-trust", script: join(here, "net-trust.mjs") },
  { name: "engine-revision", script: join(here, "engine-revision.mjs") },
  { name: "office-engine-revision", script: join(here, "office-engine-revision.mjs") },
  { name: "cursor-allow", script: join(here, "cursor-allow.mjs") },
  { name: "text-clip", script: join(here, "text-clip.mjs") },
  { name: "private-strings", script: join(here, "private-strings.mjs") },
  { name: "motion-check", script: join(here, "motion-check.mjs") },
];

// Dispatch slowest checks first to shrink tail latency; results still flush in `checks` order.
const DISPATCH_PRIORITY = [
  "arch-check",
  "tables-check",
  "text-clip",
  "file-size",
  "cursor-allow",
  "private-strings",
  "net-trust",
  "external-open",
  "dialog-size",
  "plugin-props",
  "motion-check",
  "engine-revision",
  "folder-shape",
  "office-engine-revision",
];
const DISPATCH_RANK = new Map(DISPATCH_PRIORITY.map((name, i) => [name, i]));

function closeQuiet(fd) {
  if (fd === undefined) return;
  try {
    closeSync(fd);
  } catch {}
}

function unlinkQuiet(filePath) {
  if (!filePath) return;
  try {
    unlinkSync(filePath);
  } catch {}
}

function flushFile(filePath, stream) {
  if (!filePath) return null;
  try {
    const data = readFileSync(filePath);
    if (data.length > 0) stream.write(data);
    return null;
  } catch (error) {
    return error;
  } finally {
    unlinkQuiet(filePath);
  }
}

function writeNulList(filePath, entries) {
  writeFileSync(filePath, entries.length > 0 ? `${entries.join("\0")}\0` : "");
}

function prepareCacheEnv(tmpDir) {
  const resolvedRoot = resolve(root);
  const norm = (p) => (process.platform === "win32" ? resolve(p).toLowerCase() : resolve(p));
  const sameRoot = Boolean(process.env.OPENCODE_GUARDRAILS_ROOT) && norm(process.env.OPENCODE_GUARDRAILS_ROOT) === norm(resolvedRoot);
  const env = { ...process.env };
  delete env.OPENCODE_GUARDRAILS_ROOT;
  delete env.OPENCODE_GUARDRAILS_GIT_PREFIX;
  delete env.OPENCODE_GUARDRAILS_FILES_PATH;
  delete env.OPENCODE_GUARDRAILS_SLICE_DIR;
  if (!tmpDir) return env;
  let cached = false;
  if (sameRoot && process.env.OPENCODE_GUARDRAILS_GIT_PREFIX !== undefined) {
    env.OPENCODE_GUARDRAILS_GIT_PREFIX = process.env.OPENCODE_GUARDRAILS_GIT_PREFIX;
    cached = true;
  } else {
    try {
      env.OPENCODE_GUARDRAILS_GIT_PREFIX = execFileSync("git", ["rev-parse", "--show-prefix"], {
        cwd: root,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      }).trim();
      cached = true;
    } catch {}
  }
  try {
    const rawFiles = execFileSync("git", ["ls-files", "-z"], {
      cwd: root,
      maxBuffer: 32 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    });
    const sliceDir = mkdtempSync(join(tmpDir, "slices-"));
    const allPath = join(sliceDir, "all.nul");
    writeFileSync(allPath, rawFiles);
    const rs = [];
    const desktopSrcRs = [];
    const sessionViewRs = [];
    for (const file of rawFiles.toString("utf8").split("\0")) {
      if (!file || !file.endsWith(".rs")) continue;
      if (file.startsWith("apps/")) {
        rs.push(file);
        if (file.startsWith("apps/desktop/src/")) desktopSrcRs.push(file);
      } else if (file.startsWith("crates/")) {
        rs.push(file);
        if (file.startsWith("crates/session-view/src/")) sessionViewRs.push(file);
      } else if (file.startsWith("features/")) {
        rs.push(file);
      }
    }
    writeNulList(join(sliceDir, "rs.nul"), rs);
    writeNulList(join(sliceDir, "desktop-src-rs.nul"), desktopSrcRs);
    writeNulList(join(sliceDir, "session-view-rs.nul"), sessionViewRs);
    env.OPENCODE_GUARDRAILS_FILES_PATH = allPath;
    env.OPENCODE_GUARDRAILS_SLICE_DIR = sliceDir;
    cached = true;
  } catch {}
  if (cached) {
    env.OPENCODE_GUARDRAILS_ROOT = resolvedRoot;
  }
  return env;
}

function runCheck(check, index, tmpDir, env) {
  return new Promise((resolve) => {
    const t0 = Date.now();
    const outPath = join(tmpDir, `${index}.out`);
    const errPath = join(tmpDir, `${index}.err`);
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      resolve({ ...result, ms: Date.now() - t0 });
    };
    let outFd;
    let errFd;
    let spawnError;
    try {
      outFd = openSync(outPath, "w");
      errFd = openSync(errPath, "w");
      const child = spawn(process.execPath, [check.script], {
        cwd: root,
        env,
        stdio: ["ignore", outFd, errFd],
      });
      child.on("error", (error) => finish({ error, status: null, signal: null, outPath, errPath }));
      child.on("close", (status, signal) => finish({ error: null, status, signal, outPath, errPath }));
    } catch (error) {
      spawnError = error;
    } finally {
      closeQuiet(outFd);
      closeQuiet(errFd);
    }
    if (spawnError) {
      unlinkQuiet(outPath);
      unlinkQuiet(errPath);
      finish({ error: spawnError, status: null, signal: null, outPath: null, errPath: null });
    }
  });
}

const started = Date.now();
const dispatchOrder = checks
  .map((check, index) => ({ index, rank: DISPATCH_RANK.get(check.name) ?? checks.length }))
  .sort((a, b) => a.rank - b.rank || a.index - b.index)
  .map((entry) => entry.index);
const results = new Array(checks.length);
const failed = [];
let nextStart = 0;
let nextFlush = 0;

// Use process.stdout/stderr.write exclusively so buffered large writes and
// runner lines share the same stream queue (avoiding console interleaving in Bun).
function flushReady() {
  while (nextFlush < checks.length && results[nextFlush] !== undefined) {
    const check = checks[nextFlush];
    const result = results[nextFlush];
    results[nextFlush] = undefined;
    nextFlush++;

    process.stdout.write(`==> ${check.name}\n`);
    if (result.error) {
      unlinkQuiet(result.outPath);
      unlinkQuiet(result.errPath);
      process.stderr.write(`  ERROR  ${check.name}: failed to spawn (${result.error.message})\n`);
      failed.push(check.name);
      continue;
    }
    const outError = flushFile(result.outPath, process.stdout);
    const errError = flushFile(result.errPath, process.stderr);
    if (outError) {
      process.stderr.write(`  ERROR  ${check.name}: failed to read stdout (${outError.message})\n`);
    }
    if (errError) {
      process.stderr.write(`  ERROR  ${check.name}: failed to read stderr (${errError.message})\n`);
    }
    if (result.signal || result.status !== 0) {
      const reason = result.signal ? `signal ${result.signal}` : `exit ${result.status}`;
      process.stderr.write(`  FAIL   ${check.name} (${reason}, ${result.ms} ms)\n`);
      failed.push(check.name);
      continue;
    }
    if (outError || errError) {
      failed.push(check.name);
    }
  }
}

const tmpDir = checks.length > 0 ? mkdtempSync(join(os.tmpdir(), "opencode-guardrails-")) : "";
let childEnv;

async function worker() {
  while (nextStart < dispatchOrder.length) {
    const index = dispatchOrder[nextStart];
    nextStart++;
    results[index] = await runCheck(checks[index], index, tmpDir, childEnv);
    flushReady();
  }
}

try {
  childEnv = prepareCacheEnv(tmpDir);
  const concurrency = Math.min(checks.length, Math.max(1, os.availableParallelism?.() ?? 4));
  await Promise.all(Array.from({ length: concurrency }, worker));
} finally {
  if (tmpDir) {
    try {
      rmSync(tmpDir, { recursive: true, force: true });
    } catch {}
  }
}

const totalSec = ((Date.now() - started) / 1000).toFixed(1);
if (failed.length > 0) {
  process.stderr.write(`guardrails: ${checks.length - failed.length}/${checks.length} passed, failed: ${failed.join(", ")} (${totalSec}s)\n`);
  process.exitCode = 1;
} else {
  process.stdout.write(`guardrails: ok (${checks.length}/${checks.length} passed in ${totalSec}s)\n`);
}
