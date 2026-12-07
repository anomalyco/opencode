import { expect, test } from "bun:test"
import FastCheck from "fast-check"
import { mkdir, readdir, stat, utimes } from "node:fs/promises"
import path from "node:path"
import { pathToFileURL } from "node:url"
import {
  createMediaFiles,
  resolveImageSource,
  resolveVideoFile,
  serverFileExists,
} from "../../src/component/media/file"
import { tmpdir } from "../fixture/fixture"

const sha256 = (bytes: Uint8Array) => new Bun.CryptoHasher("sha256").update(bytes).digest("hex")
const flag = FastCheck.boolean()
const holds = <T>(input: FastCheck.Arbitrary<T>, predicate: (value: T) => Promise<void>) =>
  FastCheck.assert(FastCheck.asyncProperty(input, predicate), { numRuns: 100 })

test("each file is written once, named by its content's hash, however many ask at once, and never seen partial", async () => {
  await using temporary = await tmpdir()
  const contents = ["clip", "other", ""].map((text) => new TextEncoder().encode(text))
  const extension = FastCheck.constantFrom(".mp4", "")
  const request = FastCheck.record({ content: FastCheck.nat(2), extension, write: flag, fails: flag })
  const batches = FastCheck.array(FastCheck.array(request, { minLength: 1, maxLength: 5 }), { maxLength: 4 })
  let run = 0
  await holds(batches, async (batches) => {
    const directory = path.join(temporary.path, String(run++))
    const files = createMediaFiles(directory)
    const present = new Set<string>()
    for (const batch of batches) {
      const target = (input: (typeof batch)[number]) =>
        path.join(directory, sha256(contents[input.content]!) + input.extension)
      // The first request for a file decides it: a file present is a hit, else its read writes it or fails.
      const first = new Map(batch.toReversed().map((input) => [target(input), input]))
      const reading = [...first].filter(([file, input]) => !present.has(file) && !input.write).map(([file]) => file)
      const reads: string[] = []
      const started = Promise.withResolvers<void>()
      const release = Promise.withResolvers<void>()
      const pending = batch.map((input) => {
        const bytes = contents[input.content]!
        if (input.write) return files.write(bytes, input.extension)
        return files.ensure(sha256(bytes), input.extension, async () => {
          if (reads.push(target(input)) === reading.length) started.resolve()
          await release.promise
          if (input.fails) throw new Error("offline")
          return bytes
        })
      })
      if (reading.length) await started.promise
      for (const file of reading) expect(await Bun.file(file).exists()).toBe(false)
      release.resolve()
      const results = (await Promise.allSettled(pending)).map((result) => result.status === "fulfilled" && result.value)
      const failed = reading.filter((file) => first.get(file)!.fails)
      for (const file of first.keys()) if (!failed.includes(file)) present.add(file)
      const names = (await readdir(directory).catch(() => [])).toSorted()
      const expected = batch.map((input) => !failed.includes(target(input)) && target(input))
      const stored = [...present].map((file) => path.basename(file)).toSorted()
      const actual = { results, reads: reads.toSorted(), names }
      expect(actual).toEqual({ results: expected, reads: reading.toSorted(), names: stored })
    }
    for (const file of present) expect(sha256(await Bun.file(file).bytes())).toBe(path.basename(file).slice(0, 64))
  })
})

test("creating the files prunes them to the temporary ones young enough to be still written and the most recently used that fit; a hit is a use", async () => {
  await using temporary = await tmpdir()
  const hour = 60 * 60 * 1000
  // Ages a whole number of hours and a half, so none is within a moment of a limit and no two tie.
  const entry = FastCheck.record({ age: FastCheck.nat(400), size: FastCheck.nat(30), temporary: FastCheck.boolean() })
  const entries = FastCheck.uniqueArray(entry, { selector: (file) => file.age, maxLength: 10 })
  const limits = FastCheck.tuple(FastCheck.nat(400), FastCheck.nat(100), FastCheck.nat(100))
  let run = 0
  await holds(FastCheck.tuple(entries, limits, FastCheck.nat()), async ([entries, [unused, bytes, young], pick]) => {
    const directory = path.join(temporary.path, String(run++))
    await mkdir(path.join(directory, "directory"), { recursive: true })
    const now = Date.now()
    const named = entries.map((file, at) => ({ ...file, name: "f" + at + (file.temporary ? ".tmp" : "") }))
    const files = named.map((file) => ({ ...file, ms: (file.age + 0.5) * hour }))
    for (const file of files) {
      await Bun.write(path.join(directory, file.name), "x".repeat(file.size))
      await utimes(path.join(directory, file.name), new Date(now - file.ms), new Date(now - file.ms))
    }
    // A hit waits for the pruning, reads only a file pruned, and becomes the most recently used.
    const hit = files.filter((file) => !file.temporary)[pick % files.length]?.name ?? "f"
    let reads = 0
    const media = createMediaFiles(directory, { unusedMs: unused * hour, bytes, temporaryMs: young * hour })
    await media.ensure(hit, "", async () => (reads++, new Uint8Array()))
    const fresh = files.filter((file) => !file.temporary && file.ms < unused * hour).toSorted((a, b) => a.ms - b.ms)
    const fits = fresh.filter((_, at) => fresh.slice(0, at + 1).reduce((sum, file) => sum + file.size, 0) <= bytes)
    const left = [...files.filter((file) => file.temporary && file.ms < young * hour), ...fits].map((file) => file.name)
    const names = (await readdir(directory)).filter((name) => name !== "directory")
    const times = await Promise.all(names.map(async (name) => (await stat(path.join(directory, name))).mtimeMs))
    const newest = names[times.indexOf(Math.max(...times))]
    const expected = { names: new Set([...left, hit]), reads: left.includes(hit) ? 0 : 1, newest: hit }
    expect({ names: new Set(names), reads, newest }).toEqual(expected)
  })
})

// A session's directory on a POSIX or Windows server, and others beside it; names that stay inside, or climb out raw,
// %-escaped, or behind an escaped separator. On a POSIX server, a backslash is part of a name.
const locations = ["/work|/work2", "/srv/my proj|/srv", "C:\\work|D:\\work"].map((roots) => roots.split("|"))
const NAMES = ["a", "my clip", "100%", "b.png", "..", "a\\..\\..\\b.png", "%2e%2e", "a%2F..%2F..", "a%5C..%5C.."]

// The "/"-separated path of a server file inside a directory, by a prefix test on its normalized path. A URL's path
// ending in "/" names the directory.
function within(file: string, directory: string) {
  const flavor = directory.includes("\\") ? path.win32 : path.posix
  const normal = flavor.normalize(file).replace(/(.)[\\/]$/, "$1")
  if (!normal.startsWith(directory + flavor.sep)) return undefined
  return normal.slice(directory.length + 1).replaceAll(flavor.sep, "/")
}

test("an item resolves to its own file on this machine, else to bytes from its URI, read from a remote server only inside the session's location", async () => {
  await using temporary = await tmpdir()
  const store = path.join(temporary.path, "media")
  const files = createMediaFiles(store)
  const here = path.join(temporary.path, "here.mp4")
  await Bun.write(here, "here")
  const local = [here, path.join(temporary.path, "gone.mp4")].map((file) => pathToFileURL(file).href)
  const names = FastCheck.array(FastCheck.constantFrom(...NAMES), { minLength: 1, maxLength: 4 })
  const host = FastCheck.constantFrom("", "", "host")
  const server = FastCheck.tuple(FastCheck.constantFrom(...locations), flag, names, host)
  const item = FastCheck.record({
    kind: FastCheck.constantFrom("image" as const, "video" as const),
    mime: FastCheck.constantFrom("video/mp4", "video/quicktime", "VIDEO/X-M4V", "", "application/octet-stream"),
    name: FastCheck.constantFrom("clip.mp4", "clip.MOV", "clip", undefined),
    path: FastCheck.constantFrom(here, path.join(temporary.path, "gone.mov"), undefined),
    uri: FastCheck.constantFrom("data", "media", "server", ...local),
    source: FastCheck.constantFrom(...local, undefined),
    located: flag,
    localServer: flag,
  })
  const bytes = FastCheck.uint8Array({ minLength: 1, maxLength: 32 })
  await holds(FastCheck.tuple(item, bytes, server), async ([input, bytes, [roots, other, names, host]]) => {
    const directory = roots[0]!
    const start = roots[other ? 1 : 0]!.replace(/^([A-Z]):\\/, "/$1:/").replaceAll(" ", "%20")
    const escaped = names.map((name) => (/%[25]/.test(name) ? name : encodeURIComponent(name)))
    const server = "file://" + host + start.replace(/\/$/, "") + "/" + escaped.join("/")
    const data = "data:" + input.mime + ";base64," + Buffer.from(bytes).toString("base64")
    const uri = { data, media: "media:" + sha256(bytes), server }[input.uri] ?? input.uri
    const location = input.located ? { directory } : undefined
    const reads: unknown[] = []
    const media = { read: async (ref: string) => (reads.push(ref), bytes) }
    const readFile = async (request: unknown) => (reads.push(request), bytes)
    const sources = { files, localServer: input.localServer, media, readFile }
    const resolve = input.kind === "video" ? resolveVideoFile : resolveImageSource
    const copied = async (value: string | Uint8Array) =>
      typeof value !== "string" || path.dirname(value) !== store
        ? value
        : { name: path.basename(value), bytes: await Bun.file(value).bytes() }
    const outcome = await resolve({ ...input, id: "x", uri, location }, sources).then(copied, () => "rejected")
    // The file itself: a draft's, or on a local server the uri's or the source's a copy was read from.
    const own =
      input.path === here || (input.localServer && (uri.startsWith("file:") ? uri : input.source) === local[0])
    const url = URL.parse(uri)!
    const file = decodeURIComponent(url.pathname).replace(/^\/(?=[a-z]:)/i, "")
    const relative = url.protocol !== "file:" || url.host || !location ? undefined : within(file, directory)
    const read = uri.startsWith("media:") ? uri : relative !== undefined ? { path: relative, location } : undefined
    // The extension of its mime type, else of its path or name, else MP4's.
    const types: Record<string, string> = { "video/mp4": ".mp4", "video/quicktime": ".mov", "video/x-m4v": ".m4v" }
    const named = /\.(mp4|mov)$/i.exec(input.path ?? input.name ?? "")?.[0].toLowerCase()
    const extension = types[input.mime.toLowerCase()] ?? named ?? ".mp4"
    const copy =
      input.kind === "video" ? { name: sha256(bytes) + extension, bytes } : uri.startsWith("data:") ? uri : bytes
    const expected = own ? { outcome: here, reads: [] } : { outcome: copy, reads: read ? [read] : [] }
    const resolves = own || read || uri.startsWith("data:")
    expect({ outcome, reads }).toEqual(resolves ? expected : { outcome: "rejected", reads: [] })
  })
})

test("a remote server's file is looked for only inside the location, in its directory's listing", async () => {
  const files = createMediaFiles("/work")
  const names = FastCheck.array(FastCheck.constantFrom(...NAMES.slice(0, 6)), { minLength: 1, maxLength: 4 })
  const listing = FastCheck.subarray(["a", "b.png", "my clip"])
  const answer = FastCheck.constantFrom("file", "directory", "missing", "offline")
  const input = FastCheck.tuple(FastCheck.constantFrom(...locations), FastCheck.boolean(), names, listing, answer)
  await holds(input, async ([roots, other, parts, entries, type]) => {
    const location = { directory: roots[0]! }
    const separator = location.directory.includes("\\") ? "\\" : "/"
    const file = (other ? roots[1]! : location.directory) + separator + parts.join(separator)
    const listed: unknown[] = []
    const listFiles = async (request: { path: string }) => {
      listed.push(request)
      // A missing directory holds no file; another failure leaves the answer unknown.
      if (type === "missing") throw Object.assign(new Error("gone"), { _tag: "FileNotFoundError" })
      if (type === "offline") throw new Error("offline")
      return entries.map((name) => ({ path: request.path + "/" + name, type }))
    }
    const sources = { files, localServer: false, listFiles }
    const found = await serverFileExists(file, location, sources).catch(() => "unknown")
    const relative = within(file, location.directory)
    const named = type === "file" && entries.includes(path.posix.basename(relative ?? ""))
    const listing = [{ path: path.posix.dirname(relative ?? ""), location }]
    const expected = { found: type === "offline" ? "unknown" : named, listed: listing }
    expect({ found, listed }).toEqual(relative === undefined ? { found: false, listed: [] } : expected)
  })
})
