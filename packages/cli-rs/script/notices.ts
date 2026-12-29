// Writes the third-party notices a release archive of opencode-native carries:
//   THIRD-PARTY-NOTICES.txt   the licence texts of the crates linked into the binary for one target, and of the
//                             highlight queries compiled into it, each text once with what it covers
//   RUST-LIBRARY-NOTICES.html the Rust standard library's, as the toolchain ships them
// The texts of the OpenTUI library opentui-sys links are its release zip's (script/opentui-native.ts).
//
// Usage: bun run script/notices.ts <rust-target> <directory>
//
// A crate's texts are the licence files in its package. About 35 crates are published without one, so theirs come from
// the commit the package was made from. A crate whose text is in neither place fails the run until `elsewhere` names it.
import path from "node:path"

const root = path.resolve(import.meta.dir, "..")
const [target, directory] = process.argv.slice(2)
if (!target || !directory) throw new Error("usage: bun run script/notices.ts <rust-target> <directory>")

// By exact version, so an upgrade looks again.
const elsewhere: Record<string, string[]> = {
  // The package names a repository that moved.
  "tree-sitter-diff@0.1.0": [
    "https://raw.githubusercontent.com/tree-sitter-grammars/tree-sitter-diff/4867e8470e1b0ad7364c4e3ffab762c361bbb635/LICENSE",
  ],
  // The package records no commit.
  "tree-sitter-vim@0.4.0": ["https://raw.githubusercontent.com/tree-sitter-grammars/tree-sitter-vim/v0.4.0/LICENSE"],
  // The repository states the licences (Zlib, Apache-2.0 or MIT) and has no text of them.
  ...Object.fromEntries(
    ["objc2-core-foundation@0.3.2", "objc2-core-services@0.3.2"].map((crate) => [
      crate,
      [
        "https://raw.githubusercontent.com/madsmtm/objc2/7b1abfd750a2cacaea71d6a56ecfb83cb7de560b/LICENSE.md",
        "https://www.apache.org/licenses/LICENSE-2.0.txt",
      ],
    ]),
  ),
}

// Words of the licences themselves: a file that only names its licence, or links to it, is no text.
const licence =
  /Permission is hereby granted|Permission to use, copy, modify|Redistribution and use in source|TERMS AND CONDITIONS FOR USE, REPRODUCTION|provided ['‘]as-is['’]|CC0 1\.0 Universal|Community Data License Agreement|This is free and unencumbered software/i
const names = ["LICENSE", "LICENSE.md", "LICENSE.txt", "LICENSE-MIT", "LICENSE-APACHE", "COPYING"]

type Package = {
  name: string
  version: string
  source: string | null
  repository: string | null
  manifest_path: string
}
const packages = new Map(
  (JSON.parse(cargo("metadata", "--locked", "--format-version=1")).packages as Package[]).map((item) => [
    `${item.name} v${item.version}`,
    item,
  ]),
)
const linked = new Set(
  cargo("tree", "--locked", "-p", "opencode-cli", "-e", "normal", "--target", target, "--prefix", "none", "-f", "{p}")
    .trim()
    .split("\n")
    .map((line) => line.split(" (")[0]),
)
// The workspace's own crates have no source.
const crates = [...linked].map((id) => packages.get(id)!).filter((item) => item.source)

const covers = new Map<string, Set<string>>()
const missing: string[] = []
await Promise.all(
  crates.map(async (item) => add(`${item.name} ${item.version}`, (await packaged(item)) ?? (await upstream(item)))),
)
const queries: { filetype: string; sources: string[] }[] = await Bun.file(`${root}/assets/queries/manifest.json`).json()
// OpenTUI's own copies (`@opentui/core@…`) are under its licence, in its zip.
const repositories = new Set(
  queries
    .flatMap((query) => query.sources.filter((source) => source.startsWith("https:")))
    .map((source) => source.split("/queries/")[0]),
)
await Promise.all(
  [...repositories].map(async (base) =>
    add(`highlight queries from ${base}`, await fetched(names.map((name) => `${base}/${name}`))),
  ),
)
if (missing.length) {
  console.error(
    `notices: no licence text found for:\n  ${missing.sort().join("\n  ")}\nAdd each to \`elsewhere\` in script/notices.ts.`,
  )
  process.exit(1)
}

const sections = [...covers].map(([text, users]) => `${[...users].sort().join("\n")}\n\n${text}\n`).sort()
await Bun.write(
  path.join(directory, "THIRD-PARTY-NOTICES.txt"),
  [
    `Third-party notices for opencode-native (${target})\n\nEach section names what it covers, then gives the licence text. OpenTUI's native library has its own in licenses/,\nand the Rust standard library in RUST-LIBRARY-NOTICES.html.\n`,
    ...sections,
  ].join(`\n${"=".repeat(80)}\n`),
)
const sysroot = Bun.spawnSync(["rustc", "--print", "sysroot"], { cwd: root }).stdout.toString().trim()
await Bun.write(
  path.join(directory, "RUST-LIBRARY-NOTICES.html"),
  await Bun.file(path.join(sysroot, "share/doc/rust/COPYRIGHT-library.html")).bytes(),
)
console.log(`notices: ${crates.length} crates, ${covers.size} texts for ${target}`)

function add(user: string, texts: string[]) {
  if (!texts.some((text) => licence.test(text))) missing.push(user)
  for (const text of texts) covers.set(text, (covers.get(text) ?? new Set()).add(user))
}

/** The licence files anywhere in the package: some also carry those of code they include. */
async function packaged(item: Package) {
  const cwd = path.dirname(item.manifest_path)
  const files = [...new Bun.Glob("**/*").scanSync({ cwd })].filter(
    (file) =>
      /^(un)?licen[sc]e|^copying|^copyright|^notice/i.test(path.basename(file)) && !/\.(rs|json|toml)$/.test(file),
  )
  const texts = await Promise.all(files.sort().map(async (file) => clean(await Bun.file(path.join(cwd, file)).text())))
  return texts.some((text) => licence.test(text)) ? texts : undefined
}

async function upstream(item: Package) {
  const known = elsewhere[`${item.name}@${item.version}`]
  if (known) return fetched(known)
  const info = Bun.file(path.join(path.dirname(item.manifest_path), ".cargo_vcs_info.json"))
  const commit = item.source!.startsWith("git+")
    ? item.source!.split("#")[1]
    : (await info.exists())
      ? (await info.json()).git.sha1
      : undefined
  const repository = item.repository?.match(/^https:\/\/github\.com\/([^/]+\/[^/]+?)(\.git)?(\/|$)/)?.[1]
  if (!commit || !repository) return []
  return fetched(names.map((name) => `https://raw.githubusercontent.com/${repository}/${commit}/${name}`))
}

/** The texts at those of `urls` that exist. */
async function fetched(urls: string[]) {
  const texts = await Promise.all(
    urls.map(async (url) => {
      for (let attempt = 1; ; attempt++) {
        const response = await fetch(url).catch(() => undefined)
        if (response?.ok) return [clean(await response.text())]
        if (response?.status === 404) return []
        if (attempt === 5) throw new Error(`notices: ${url}: ${response?.status ?? "no answer"}`)
        await Bun.sleep(attempt * 2000)
      }
    }),
  )
  return texts.flat()
}

function clean(text: string) {
  return text.replaceAll("\r\n", "\n").trim()
}

function cargo(...args: string[]) {
  const result = Bun.spawnSync(["cargo", ...args], { cwd: root, stderr: "inherit" })
  if (result.exitCode !== 0) process.exit(result.exitCode ?? 1)
  return result.stdout.toString()
}
