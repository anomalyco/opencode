// Guardrail: one OFFICE_ENGINE_REVISION names one office-engine source.
//
// The release workflow builds and publishes the office engine only when the live index lacks
// `<betteroffice>-<OFFICE_ENGINE_REVISION>` (.github/release/opencode-rune-plan.sh), so a change
// to apps/office-engine/, crates/office-preview/, or crates/office-protocol/ merged without a
// bump would leave `dev` at a revision whose published bytes came from other sources.
//
//   node scripts/guardrails/office-engine-revision.mjs            check
//   node scripts/guardrails/office-engine-revision.mjs --write    refresh the record
//   node scripts/guardrails/office-engine-revision.mjs --list     print the derived input paths
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { gitLsFiles, gitPrefix } from "./rust-scan.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const RECORD = "scripts/guardrails/office-engine-inputs.txt";
const INSTALLER = "features/office/src/engine/installer.rs";
const INPUT_DIRS = ["apps/office-engine", "crates/office-preview", "crates/office-protocol"];

const read = (rel) => readFileSync(join(root, rel), "utf8");

function revision() {
  const m = read(INSTALLER).match(/^pub const OFFICE_ENGINE_REVISION: u32 = (\d+);$/m);
  if (!m) throw new Error(`office-engine-revision: cannot read OFFICE_ENGINE_REVISION from ${INSTALLER}`);
  return Number(m[1]);
}

// `git hash-object --stdin-paths` splits on line endings and C-unquotes paths with quotes/escapes.
const UNSAFE_STDIN_PATH = /[\n\r\t"\\]/;

function tracked(paths) {
  return gitLsFiles(root, "--", ...paths).filter((f) => existsSync(join(root, f))).sort();
}

function hash(rel) {
  return execFileSync("git", ["hash-object", "--", rel], { cwd: root, encoding: "utf8" }).trim();
}

function hashAll(files) {
  const result = new Map();
  if (files.length === 0) return result;
  // `git hash-object --stdin-paths` resolves paths from the git worktree top-level, not `cwd`.
  // Prefix only the stdin paths when nested in a monorepo; keep the returned keys desktop-relative.
  const prefix = gitPrefix(root);
  const stdinPaths = files.map((f) => `${prefix}${f}`);
  if (stdinPaths.some((p) => UNSAFE_STDIN_PATH.test(p))) {
    for (const f of files) result.set(f, hash(f));
    return result;
  }
  const raw = execFileSync("git", ["hash-object", "--stdin-paths"], {
    cwd: root,
    input: stdinPaths.join("\n") + "\n",
    encoding: "utf8",
    maxBuffer: 1 << 26,
  }).trim();
  const blobs = raw ? raw.split(/\r?\n/).map((line) => line.trim()) : [];
  if (blobs.length !== files.length) {
    throw new Error(`office-engine-revision: expected ${files.length} hashes from git hash-object, got ${blobs.length}`);
  }
  for (let i = 0; i < files.length; i++) result.set(files[i], blobs[i]);
  return result;
}

function parseRecord() {
  const lines = read(RECORD).split(/\r?\n/);
  let rev = null;
  const files = new Map();
  for (const raw of lines) {
    const line = raw.trim();
    if (!line) continue;
    if (line.startsWith("#")) {
      const m = line.match(/^#\s*OFFICE_ENGINE_REVISION:\s*(\d+)$/);
      if (m) rev = Number(m[1]);
      continue;
    }
    const m = line.match(/^([0-9a-f]{40})\s+(.+)$/);
    if (!m) throw new Error(`office-engine-revision: malformed line in ${RECORD}: ${line}`);
    files.set(m[2], m[1]);
  }
  if (rev === null) throw new Error(`office-engine-revision: missing OFFICE_ENGINE_REVISION header in ${RECORD}`);
  return { rev, files };
}

const mode = process.argv[2] ?? "";
const currentRev = revision();
const currentFiles = tracked(INPUT_DIRS);

if (mode === "--list") {
  for (const f of currentFiles) console.log(f);
  process.exit(0);
}

if (mode === "--write") {
  const hashes = hashAll(currentFiles);
  const lines = [
    `# OFFICE_ENGINE_REVISION: ${currentRev}`,
    `# Inputs: ${INPUT_DIRS.join(", ")}`,
    "",
    ...currentFiles.map((f) => `${hashes.get(f)} ${f}`),
    "",
  ];
  writeFileSync(join(root, RECORD), lines.join("\n"), "utf8");
  console.log(`office-engine-revision: wrote ${currentFiles.length} inputs for OFFICE_ENGINE_REVISION ${currentRev}`);
  process.exit(0);
}

if (!existsSync(join(root, RECORD))) {
  console.error(`office-engine-revision: missing ${RECORD} (run with --write)`);
  process.exit(1);
}

const rec = parseRecord();
const hashes = hashAll(currentFiles);
const changed = [];
const curSet = new Set(currentFiles);
for (const f of currentFiles) {
  const h = hashes.get(f);
  if (!rec.files.has(f)) changed.push(`added: ${f}`);
  else if (rec.files.get(f) !== h) changed.push(`modified: ${f}`);
}
for (const f of rec.files.keys()) {
  if (!curSet.has(f)) changed.push(`removed: ${f}`);
}

if (changed.length > 0 && currentRev === rec.rev) {
  console.error(`office-engine-revision: ${changed.length} input(s) changed without bumping OFFICE_ENGINE_REVISION (${currentRev}):`);
  for (const c of changed.slice(0, 20)) console.error(`  ${c}`);
  console.error(`Bump OFFICE_ENGINE_REVISION in ${INSTALLER} and run: node scripts/guardrails/office-engine-revision.mjs --write`);
  process.exit(1);
}
if (changed.length === 0 && currentRev !== rec.rev) {
  console.error(`office-engine-revision: OFFICE_ENGINE_REVISION changed (${rec.rev} -> ${currentRev}) with no input changes.`);
  process.exit(1);
}
if (changed.length > 0 && currentRev !== rec.rev) {
  console.error(`office-engine-revision: OFFICE_ENGINE_REVISION bumped (${rec.rev} -> ${currentRev}); refresh ${RECORD} with: node scripts/guardrails/office-engine-revision.mjs --write`);
  process.exit(1);
}
console.log(`office-engine-revision: ok (OFFICE_ENGINE_REVISION ${currentRev}; ${currentFiles.length} input files under ${INPUT_DIRS.join(", ")} match ${RECORD})`);
