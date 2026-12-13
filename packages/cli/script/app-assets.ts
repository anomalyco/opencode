import { existsSync } from "node:fs"
import path from "node:path"
import { promisify } from "node:util"
import { brotliCompress, constants } from "node:zlib"
import { AppArchive } from "../src/app-archive"
import { collectFiles } from "./files"

const DEFAULT_WEB_DIR = path.resolve(import.meta.dirname, "../../desktop/target/web")
const REQUIRED_WEB_ASSETS = ["index.html", "boot.js", "app.js", "app_bg.wasm"] as const

export async function buildAppArchive(channel: string, _version: string, options?: { skipBuild?: boolean }) {
  if (options?.skipBuild) return AppArchive.encode([])
  const explicit = process.env.OPENCODE_WEB_DIR?.trim()
  const root = explicit ? path.resolve(explicit) : DEFAULT_WEB_DIR
  if (!existsSync(root)) {
    throw new Error(
      `Rune Web bundle not found at ${root}. Build packages/desktop/apps/web (cd packages/desktop && pwsh scripts/web.ps1 -NoServe), set OPENCODE_WEB_DIR, or pass --skip-web-ui for a headless build.`,
    )
  }
  const missing = REQUIRED_WEB_ASSETS.filter((asset) => !existsSync(path.join(root, asset)))
  if (missing.length > 0) {
    throw new Error(
      `Rune Web bundle at ${root} is incomplete (missing ${missing.join(", ")}). Rebuild packages/desktop/apps/web or pass --skip-web-ui for a headless build.`,
    )
  }
  return AppArchive.encode(
    await Promise.all(
      (await collectFiles(root))
        .map((key) => key.replaceAll(path.sep, "/"))
        // Rune's web build writes `.br` sidecars alongside assets; skip them so we never double-compress.
        .filter((key) => !key.endsWith(".br") && !key.endsWith(".map") && key !== "SHA256SUMS")
        .toSorted()
        .map(async (key) => {
          const body = Buffer.from(await Bun.file(path.join(root, key)).arrayBuffer())
          // Independent entries let the server materialize only assets the browser requests.
          return [key, await compress(body, channel)] as const
        }),
    ),
  )
}

// The assets compress once per release, so they take brotli's best quality: about 11% smaller than quality 6 for the
// web UI. Each runs on the thread pool, which keeps the build to about a minute. Beta builds on every push and only
// bundles the CLI into the desktop app, so it keeps quality 6, which takes a few seconds.
function compress(body: Buffer, channel: string) {
  return promisify(brotliCompress)(body, {
    params: {
      [constants.BROTLI_PARAM_QUALITY]: channel === "beta" ? 6 : 11,
      [constants.BROTLI_PARAM_SIZE_HINT]: body.length,
    },
  })
}
