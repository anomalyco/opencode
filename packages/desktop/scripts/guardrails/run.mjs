// Single entry point for all cheap repository guardrails.
// Runs every check concurrently in a bounded worker pool, flushes output in
// deterministic order, and exits non-zero if any check fails.
// Slow compile/lint checks stay separate:
//   - scripts/clippy.sh
//   - cargo check -p session-view --examples
//   - pwsh scripts/web.ps1 -Check
// Runs on Bun or Node >= 18. Usage: scripts/guardrails.sh (or pwsh scripts/guardrails.ps1)
import { spawn } from "node:child_process";
import os from "node:os";
import { join } from "node:path";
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

function runCheck(check) {
  return new Promise((resolve) => {
    const t0 = Date.now();
    const output = [];
    const child = spawn(process.execPath, [check.script], {
      cwd: root,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      resolve({ ...result, ms: Date.now() - t0, output });
    };
    child.stdout.on("data", (chunk) => output.push({ stream: process.stdout, chunk }));
    child.stderr.on("data", (chunk) => output.push({ stream: process.stderr, chunk }));
    child.on("error", (error) => finish({ error, status: null, signal: null }));
    child.on("close", (status, signal) => finish({ error: null, status, signal }));
  });
}

const started = Date.now();
const results = new Array(checks.length);
const failed = [];
let nextStart = 0;
let nextFlush = 0;

function flushReady() {
  while (nextFlush < checks.length && results[nextFlush] !== undefined) {
    const check = checks[nextFlush];
    const result = results[nextFlush];
    results[nextFlush] = undefined;
    nextFlush++;

    console.log(`==> ${check.name}`);
    for (const entry of result.output) {
      entry.stream.write(entry.chunk);
    }
    if (result.error) {
      console.error(`  ERROR  ${check.name}: failed to spawn (${result.error.message})`);
      failed.push(check.name);
      continue;
    }
    if (result.signal || result.status !== 0) {
      const reason = result.signal ? `signal ${result.signal}` : `exit ${result.status}`;
      console.error(`  FAIL   ${check.name} (${reason}, ${result.ms} ms)`);
      failed.push(check.name);
    }
  }
}

async function worker() {
  while (nextStart < checks.length) {
    const index = nextStart;
    nextStart++;
    results[index] = await runCheck(checks[index]);
    flushReady();
  }
}

const concurrency = Math.min(checks.length, Math.max(1, os.availableParallelism?.() ?? 4));
await Promise.all(Array.from({ length: concurrency }, worker));

const totalSec = ((Date.now() - started) / 1000).toFixed(1);
if (failed.length > 0) {
  console.error(`guardrails: ${checks.length - failed.length}/${checks.length} passed, failed: ${failed.join(", ")} (${totalSec}s)`);
  process.exitCode = 1;
} else {
  console.log(`guardrails: ok (${checks.length}/${checks.length} passed in ${totalSec}s)`);
}
