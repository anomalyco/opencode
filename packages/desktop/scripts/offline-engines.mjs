#!/usr/bin/env node
// The browser and Office engines an offline package ships, for machines without internet
// (crates/browser-pane/README.md):
//
//   node scripts/offline-engines.mjs fetch --target <target> --dest <dir> [--channel latest|dev]
//       Downloads the engines this checkout asks for into <dir>/browser and <dir>/office, each with
//       an index.json listing only its archives. A Linux target also gets <dir>/trust.env: the
//       hashes its app must be built with.
//   node scripts/offline-engines.mjs stage --target <target> --from <dir> --dest <dir> [--binary <app>]
//       Checks that folder against this checkout and copies it into a package (the packaging scripts
//       run it for OPENCODE_OFFLINE_ENGINES_DIR). --binary: a Linux app, which must trust them.
//
// Plain ESM for Bun or Node >= 18 with zero external packages.

import { createHash } from "node:crypto";
import { copyFileSync, createReadStream, createWriteStream, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { fileURLToPath } from "node:url";

const TARGETS = ["linux-x64", "linux-arm64", "macos-arm64", "macos-x64", "windows-x64", "windows-arm64"];

const source = (path) => readFileSync(fileURLToPath(new URL(`../${path}`, import.meta.url)), "utf8").replaceAll("\r\n", "\n");
const find = (path, pattern) => {
  const found = source(path).match(pattern)?.[1];
  if (!found) throw new Error(`cannot read the engine version from ${path}`);
  return found;
};

// The versions a release build of this checkout pins (.github/release/engine-feed.sh).
const ENGINES = [
  {
    name: "browser",
    base: find("apps/browser-engine/Cargo.lock", /^name = "cef-dll-sys"\nversion = "[^+"]*\+([\d.]+)"$/m),
    revision: find("crates/browser-pane/src/installer.rs", /^pub const ENGINE_REVISION: u32 = (\d+);$/m),
    // The split pair is what the app prefers, and what a Linux build pins by hash.
    keys: (target) => [`${target}-wrapper`, `${target}-cef`],
    trust: ["OPENCODE_BROWSER_ENGINE_TRUST", "OPENCODE_BROWSER_CEF_TRUST"],
  },
  {
    name: "office",
    base: find("apps/office-engine/Cargo.lock", /^name = "betteroffice-opc"\nversion = "([\d.]+)"$/m),
    revision: find("features/office/src/engine/installer.rs", /^pub const OFFICE_ENGINE_REVISION: u32 = (\d+);$/m),
    keys: (target) => [target],
    trust: ["OPENCODE_OFFICE_ENGINE_TRUST"],
  },
];

const fileName = (url) => basename(new URL(url).pathname);
const normal = (version) => String(version).trim().replace("-", ".");
const revokedIn = (index) =>
  [index, index.metadata].flatMap((slot) => [...(slot.revoked_versions ?? []), ...(slot.revokedVersions ?? [])]);

const matches = async (path, sha256) => {
  if (!existsSync(path)) return false;
  const hash = createHash("sha256");
  await pipeline(createReadStream(path), hash);
  return hash.digest("hex") === sha256.toLowerCase();
};

const get = async (url) => {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
  return response;
};

function pickRelease(engine, index, target) {
  const revoked = revokedIn(index).map(normal);
  const releases = [{ version: index.version, targets: index.metadata.targets }, ...(index.metadata.history ?? [])].filter(
    (entry) => !revoked.includes(normal(entry.version)) && engine.keys(target).every((key) => entry.targets?.[key]),
  );
  const wanted = `${engine.base}.${engine.revision}`;
  const exact = releases.find((entry) => normal(entry.version) === wanted);
  if (exact) return exact;
  // A signed engine of the same revision works too; a Linux app only takes the one it pins.
  const near = target.startsWith("linux-")
    ? undefined
    : releases.find((entry) => normal(entry.version).split(".")[3] === engine.revision);
  if (!near) throw new Error(`no ${engine.name} engine ${wanted} for ${target} is published on this channel`);
  console.error(`offline-engines: ${engine.name} ${wanted} isn't published; using ${near.version}`);
  return near;
}

async function fetchEngine(engine, { target, dest, channel }) {
  const index = await (await get(`https://opencode.ai/update/api/${channel}/${engine.name}-engine/opencode`)).json();
  const release = pickRelease(engine, index, target);
  const dir = join(dest, engine.name);
  const indexPath = join(dir, "index.json");
  mkdirSync(dir, { recursive: true });
  const targets = Object.fromEntries(engine.keys(target).map((key) => [key, release.targets[key]]));
  const names = Object.values(targets).map(({ url }) => fileName(url));

  // The archives an earlier run listed and this one doesn't.
  if (existsSync(indexPath)) {
    const before = Object.values(JSON.parse(readFileSync(indexPath, "utf8")).metadata?.targets ?? {});
    for (const { url } of before) if (!names.includes(fileName(url))) rmSync(join(dir, fileName(url)), { force: true });
    rmSync(indexPath);
  }
  for (const { url, sha256 } of Object.values(targets)) {
    const path = join(dir, fileName(url));
    if (await matches(path, sha256)) continue;
    console.error(`offline-engines: ${url}`);
    await pipeline(Readable.fromWeb((await get(url)).body), createWriteStream(path));
    if (!(await matches(path, sha256))) throw new Error(`${path}: SHA-256 differs from the index`);
  }
  const metadata = { revoked_versions: revokedIn(index), targets };
  writeFileSync(indexPath, JSON.stringify({ version: release.version, metadata }, null, 2) + "\n");
  console.error(`offline-engines: ${engine.name} ${release.version} for ${target} in ${dir}`);
  return engine.keys(target).map((key, i) => `${engine.trust[i]}=sha256:${targets[key].sha256.toLowerCase()}\n`);
}

async function stageEngine(engine, { target, from, dest, binary }) {
  const dir = join(from, engine.name);
  const indexPath = join(dir, "index.json");
  if (!existsSync(indexPath)) throw new Error(`no ${indexPath}: run offline-engines.mjs fetch first`);
  const { version, metadata } = JSON.parse(readFileSync(indexPath, "utf8"));
  if (normal(version).split(".")[3] !== engine.revision) {
    throw new Error(`${dir} holds ${engine.name} ${version}, but this app needs revision ${engine.revision}: fetch it again`);
  }
  const out = join(dest, engine.name);
  mkdirSync(out, { recursive: true });
  for (const key of engine.keys(target)) {
    const artifact = metadata.targets[key];
    if (!artifact) throw new Error(`${dir} holds no ${key} engine`);
    const path = join(dir, fileName(artifact.url));
    if (!(await matches(path, artifact.sha256))) throw new Error(`${path} is missing or damaged: fetch it again`);
    if (binary && !binary.includes(artifact.sha256.toLowerCase())) {
      throw new Error(`the app doesn't trust ${path}: build it with the variables in ${join(from, "trust.env")}`);
    }
    copyFileSync(path, join(out, fileName(artifact.url)));
  }
  copyFileSync(indexPath, join(out, "index.json"));
  console.error(`offline-engines: ${engine.name} ${version} ships with the app`);
}

const [command, ...rest] = process.argv.slice(2);
const args = { channel: "latest" };
for (let i = 0; i < rest.length; i += 2) args[rest[i].replace(/^--/, "")] = rest[i + 1];
const valid = TARGETS.includes(args.target) && args.dest && ["latest", "dev"].includes(args.channel);
if (!valid || !(command === "fetch" || (command === "stage" && args.from))) {
  console.error(`usage: offline-engines.mjs fetch --target <target> --dest <dir> [--channel latest|dev]
       offline-engines.mjs stage --target <target> --from <dir> --dest <dir> [--binary <app>]
targets: ${TARGETS.join(", ")}`);
  process.exit(2);
}

try {
  if (command === "fetch") {
    const trust = [];
    for (const engine of ENGINES) trust.push(...(await fetchEngine(engine, args)));
    if (args.target.startsWith("linux-")) writeFileSync(join(args.dest, "trust.env"), trust.join(""));
  } else {
    const binary = args.binary && readFileSync(args.binary);
    for (const engine of ENGINES) await stageEngine(engine, { ...args, binary });
  }
} catch (error) {
  console.error(`offline-engines: ${error.message}${error.cause ? ` (${error.cause.message ?? error.cause})` : ""}`);
  process.exit(1);
}
