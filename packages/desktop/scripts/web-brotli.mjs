// Precompresses compressible release web assets beside themselves with Brotli-11 (`.br`) in
// parallel using a worker pool, dispatching largest-first (LPT) to avoid a serial tail while
// keeping every `.br` file and the summary totals identical to serial `zlib.brotliCompressSync`.
// Usage: node (or bun) scripts/web-brotli.mjs <dir>
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import { extname, join } from "node:path";
import { isMainThread, parentPort, Worker } from "node:worker_threads";
import { brotliCompressSync, constants } from "node:zlib";

const EXTS = new Set([".wasm", ".js", ".html", ".json", ".webmanifest", ".otf", ".ttf", ".dic", ".aff", ".md", ".body", ".psbcpack"]);
const TEXT_EXTS = new Set([".js", ".html", ".json", ".webmanifest", ".dic", ".aff", ".md", ".body"]);

function collectFiles(rootDir) {
  const files = [];
  const stack = [rootDir];
  while (stack.length > 0) {
    const dir = stack.pop();
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = join(dir, entry.name);
      if (entry.isDirectory()) {
        stack.push(full);
        continue;
      }
      if (EXTS.has(extname(full).toLowerCase())) {
        files.push({ file: full, size: statSync(full).size });
      }
    }
  }
  files.sort((a, b) => b.size - a.size || (a.file < b.file ? -1 : a.file > b.file ? 1 : 0));
  return files;
}

function compressFile(file) {
  const ext = extname(file).toLowerCase();
  const input = readFileSync(file);
  const mode = TEXT_EXTS.has(ext) ? constants.BROTLI_MODE_TEXT : constants.BROTLI_MODE_GENERIC;
  const output = brotliCompressSync(input, {
    params: {
      [constants.BROTLI_PARAM_MODE]: mode,
      [constants.BROTLI_PARAM_QUALITY]: 11,
      [constants.BROTLI_PARAM_SIZE_HINT]: input.length,
    },
  });
  if (output.length >= input.length) {
    return { written: false, raw: 0, packed: 0 };
  }
  writeFileSync(`${file}.br`, output);
  return { written: true, raw: input.length, packed: output.length };
}

function runPool(files, workerCount) {
  return new Promise((resolve, reject) => {
    const scriptUrl = new URL(import.meta.url);
    const results = new Array(files.length);
    const workers = [];
    const exitPromises = [];
    let nextIndex = 0;
    let completed = 0;
    let failed = false;
    let finishing = false;

    const stopWorker = (entry) => {
      if (entry.stopping || entry.exited) return;
      entry.stopping = true;
      entry.worker.postMessage(null);
    };

    const fail = (error) => {
      if (failed) return;
      failed = true;
      const terminations = workers
        .filter((entry) => !entry.exited)
        .map((entry) => {
          entry.stopping = true;
          return Promise.resolve(entry.worker.terminate()).catch(() => {});
        });
      Promise.allSettled(terminations).then(() => reject(error));
    };

    const finish = () => {
      if (finishing || failed) return;
      finishing = true;
      for (const entry of workers) {
        stopWorker(entry);
      }
      Promise.all(exitPromises).then(() => {
        if (!failed) resolve(results);
      }, fail);
    };

    const dispatch = (entry) => {
      if (failed || entry.stopping || entry.exited) return;
      if (nextIndex >= files.length) {
        stopWorker(entry);
        return;
      }
      const index = nextIndex;
      nextIndex += 1;
      entry.worker.postMessage({ index, file: files[index].file });
    };

    for (let i = 0; i < workerCount; i += 1) {
      const entry = { worker: new Worker(scriptUrl), stopping: false, exited: false };
      let resolveExit;
      let rejectExit;
      const exitPromise = new Promise((res, rej) => {
        resolveExit = res;
        rejectExit = rej;
      });
      // Prevent unhandled rejection if a worker fails before `finish()` awaits `exitPromises`.
      exitPromise.catch(() => {});
      workers.push(entry);
      exitPromises.push(exitPromise);

      const failWorker = (error) => {
        rejectExit(error);
        fail(error);
      };

      entry.worker.on("message", (msg) => {
        if (failed) return;
        if (msg.error !== undefined) {
          failWorker(new Error(msg.error));
          return;
        }
        results[msg.index] = msg;
        completed += 1;
        if (completed === files.length) {
          finish();
          return;
        }
        dispatch(entry);
      });
      entry.worker.on("error", failWorker);
      entry.worker.on("messageerror", failWorker);
      entry.worker.on("exit", (code) => {
        entry.exited = true;
        if (code === 0 && (entry.stopping || failed)) {
          resolveExit();
          return;
        }
        const message = code === 0
          ? "web-brotli worker exited before shutdown"
          : `web-brotli worker exited with code ${code}`;
        failWorker(new Error(message));
      });
      dispatch(entry);
    }
  });
}

async function main() {
  const rootDir = process.argv[2];
  if (!rootDir) {
    throw new Error("usage: node scripts/web-brotli.mjs <dir>");
  }
  const files = collectFiles(rootDir);
  const workerCount = Math.min(files.length, Math.max(1, os.availableParallelism?.() ?? os.cpus().length));
  const results = files.length <= 1 || workerCount <= 1
    ? files.map((item) => compressFile(item.file))
    : await runPool(files, workerCount);
  let count = 0;
  let raw = 0;
  let packed = 0;
  for (const result of results) {
    if (!result.written) continue;
    count += 1;
    raw += result.raw;
    packed += result.packed;
  }
  console.log(`web brotli: ${count} files, ${raw} -> ${packed} bytes`);
}

if (isMainThread) {
  await main();
} else if (parentPort) {
  parentPort.on("message", (task) => {
    if (task === null) {
      parentPort.close();
      return;
    }
    try {
      const result = compressFile(task.file);
      parentPort.postMessage({
        index: task.index,
        written: result.written,
        raw: result.raw,
        packed: result.packed,
      });
    } catch (error) {
      const detail = error instanceof Error ? error.stack || error.message : String(error);
      parentPort.postMessage({ error: `${task.file}: ${detail}` });
    }
  });
}
