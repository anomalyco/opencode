import fs from "node:fs"
import fsp from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { fileURLToPath } from "node:url"

interface BenchResult {
  scenario: string
  mode: "baseline" | "rust"
  durationMs: number
  opsPerSec?: number
  itemsProcessed?: number
  rssBytes: number
  peakRssBytes: number
  heapUsedBytes: number
  heapTotalBytes: number
  deltaRssBytes: number
  deltaHeapBytes: number
  extra?: Record<string, unknown>
}

const HERE = path.dirname(fileURLToPath(import.meta.url))
const CORE_DIR = path.resolve(HERE, "../packages/core")
const WORKER = path.join(CORE_DIR, "bench/worker.ts")

async function createCleanCorpus(root: string, fileCount = 4_500) {
  const dirs = [
    "src/services",
    "src/components",
    "src/handlers",
    "src/parsers",
    "src/workers",
    "crates/engine/src",
    "scripts/py",
    "cmd/server",
  ]
  for (const d of dirs) {
    await fsp.mkdir(path.join(root, d), { recursive: true })
  }
  await fsp.mkdir(path.join(root, "node_modules/ignored_pkg"), { recursive: true })
  await fsp.mkdir(path.join(root, "target/release"), { recursive: true })
  await fsp.writeFile(path.join(root, ".gitignore"), "node_modules/\ntarget/\n*.log\n")
  await fsp.writeFile(path.join(root, "node_modules/ignored_pkg/index.ts"), "export function ignored() {}\n")
  await fsp.writeFile(path.join(root, "target/release/ignored.rs"), "pub fn ignored() {}\n")

  const writes: Array<Promise<void>> = []
  for (let i = 0; i < fileCount; i++) {
    const mod = i % 5
    const bucket = Math.floor(i / 50)
    if (mod === 0 || mod === 1) {
      const ext = mod === 0 ? "ts" : "tsx"
      const dir = path.join(root, dirs[i % 5], `mod_${bucket}`)
      fs.mkdirSync(dir, { recursive: true })
      const content = [
        `import { Effect } from "effect"`,
        `export interface ServiceConfig_${i} { readonly id: number; readonly name: string }`,
        `export async function handleRequest_${i}(cfg: ServiceConfig_${i}) {`,
        `  const tag = "handler_${i}";`,
        `  return { ok: true, id: cfg.id, tag };`,
        `}`,
        `export class RouterHandler_${i} { run() { return ${i} } }`,
      ].join("\n")
      writes.push(fsp.writeFile(path.join(dir, `service_${i}.${ext}`), content))
    } else if (mod === 2) {
      const dir = path.join(root, "crates/engine/src", `part_${bucket}`)
      fs.mkdirSync(dir, { recursive: true })
      const content = [
        `use std::collections::HashMap;`,
        `pub struct EngineState_${i} { pub count: usize }`,
        `pub fn execute_task_${i}(state: &mut EngineState_${i}) -> usize { state.count += 1; state.count }`,
      ].join("\n")
      writes.push(fsp.writeFile(path.join(dir, `worker_${i}.rs`), content))
    } else if (mod === 3) {
      const dir = path.join(root, "scripts/py", `pkg_${bucket}`)
      fs.mkdirSync(dir, { recursive: true })
      const content = [
        `import json`,
        `class Pipeline_${i}:`,
        `    def run(self, x): return x + ${i}`,
        `def process_batch_${i}(items):`,
        `    return [i for i in items]`,
      ].join("\n")
      writes.push(fsp.writeFile(path.join(dir, `pipeline_${i}.py`), content))
    } else {
      const dir = path.join(root, "cmd/server", `svc_${bucket}`)
      fs.mkdirSync(dir, { recursive: true })
      const content = [
        `package main`,
        `import "fmt"`,
        `type Handler_${i} struct { ID int }`,
        `func Handle_${i}(id int) string { return fmt.Sprintf("%d", id) }`,
      ].join("\n")
      writes.push(fsp.writeFile(path.join(dir, `handler_${i}.go`), content))
    }
    if (writes.length >= 250) {
      await Promise.all(writes.splice(0))
    }
  }
  await Promise.all(writes)
  Bun.spawnSync(["git", "init", "-q"], { cwd: root })
}

function runInCleanProcess(
  scenario: string,
  mode: "baseline" | "rust",
  corpusDir: string,
  cleanEnvRoot: string,
): BenchResult {
  const procHome = path.join(cleanEnvRoot, `${scenario}-${mode}`)
  const tmpDir = path.join(procHome, "tmp")
  fs.mkdirSync(tmpDir, { recursive: true })

  const env: Record<string, string> = {
    PATH: process.env.PATH ?? "",
    HOME: procHome,
    OPENCODE_TEST_HOME: procHome,
    XDG_CONFIG_HOME: path.join(procHome, ".config"),
    XDG_DATA_HOME: path.join(procHome, ".local/share"),
    XDG_CACHE_HOME: path.join(procHome, ".cache"),
    XDG_STATE_HOME: path.join(procHome, ".local/state"),
    OPENCODE_CONFIG_DIR: path.join(procHome, ".config/opencode"),
    TMPDIR: tmpDir,
    OPENCODE_DISABLE_NATIVE: mode === "baseline" ? "1" : "0",
  }

  const res = Bun.spawnSync([process.execPath, "run", WORKER, scenario, mode, corpusDir], {
    cwd: CORE_DIR,
    env,
    stdout: "pipe",
    stderr: "pipe",
  })

  if (res.exitCode !== 0) {
    throw new Error(
      `Benchmark ${scenario} (${mode}) failed with code ${res.exitCode}:\n${res.stderr.toString()}\n${res.stdout.toString()}`,
    )
  }

  const lines = res.stdout.toString().trim().split("\n")
  const marker = lines.find((l) => l.startsWith("BENCH_JSON:"))
  if (!marker) {
    throw new Error(`Missing BENCH_JSON output for ${scenario} (${mode}):\n${res.stdout.toString()}`)
  }
  return JSON.parse(marker.slice("BENCH_JSON:".length)) as BenchResult
}

function mb(bytes: number) {
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`
}

function fmtSpeedup(baseMs: number, rustMs: number) {
  const factor = baseMs / Math.max(rustMs, 0.001)
  return `${factor.toFixed(2)}x`
}

async function main() {
  const cleanRoot = await fsp.mkdtemp(path.join(os.tmpdir(), "opencode-clean-bench-"))
  const corpusDir = path.join(cleanRoot, "corpus")
  const envRoot = path.join(cleanRoot, "isolated-homes")
  await fsp.mkdir(corpusDir, { recursive: true })
  await fsp.mkdir(envRoot, { recursive: true })

  console.log(`Clean environment root: ${cleanRoot}`)
  console.log("Generating isolated multi-language codebase (4,500 source files + .gitignore)...")
  const genStart = performance.now()
  await createCleanCorpus(corpusDir, 4_500)
  console.log(`Corpus generated in ${(performance.now() - genStart).toFixed(0)} ms\n`)

  const scenarios = [
    "file-index-ram",
    "file-index-20k-ram",
    "models-dev-ram",
    "scan-find",
    "scan-grep",
    "shell-ast",
    "code-ast",
    "codebase-ast-dir",
    "diff-patch",
  ]

  const rows: Array<{ scenario: string; base: BenchResult; rust: BenchResult }> = []
  try {
    for (const s of scenarios) {
      process.stdout.write(`Running ${s} [baseline]... `)
      const base = runInCleanProcess(s, "baseline", corpusDir, envRoot)
      process.stdout.write(`${base.durationMs.toFixed(1)} ms | `)
      process.stdout.write(`[rust]... `)
      const rust = runInCleanProcess(s, "rust", corpusDir, envRoot)
      console.log(`${rust.durationMs.toFixed(1)} ms (${fmtSpeedup(base.durationMs, rust.durationMs)})`)
      rows.push({ scenario: s, base, rust })
    }

    console.log("\n=== CLEAN ENVIRONMENT BENCHMARK SUMMARY (opencode v2.4.2) ===\n")
    console.log(
      "| Scenario | Baseline Time | Rust Time | Speedup | Baseline Peak RSS | Rust Peak RSS | Baseline Heap | Rust Heap |",
    )
    console.log("|---|---:|---:|---:|---:|---:|---:|---:|")
    for (const { scenario, base, rust } of rows) {
      console.log(
        `| ${scenario} | ${base.durationMs.toFixed(1)} ms | ${rust.durationMs.toFixed(1)} ms | **${fmtSpeedup(base.durationMs, rust.durationMs)}** | ${mb(base.peakRssBytes)} | ${mb(rust.peakRssBytes)} | ${mb(base.heapUsedBytes)} | ${mb(rust.heapUsedBytes)} |`,
      )
    }

    const reportPath = path.join(HERE, "results.json")
    await fsp.writeFile(reportPath, JSON.stringify({ timestamp: new Date().toISOString(), rows }, null, 2))
    console.log(`\nSaved raw JSON results to ${reportPath}`)
  } finally {
    await fsp.rm(cleanRoot, { recursive: true, force: true })
  }
}

main().catch((err) => {
  console.error(err)
  process.exit(1)
})
