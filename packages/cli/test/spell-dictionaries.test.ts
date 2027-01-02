import { afterAll, describe, expect, test } from "bun:test"
import { createHash } from "node:crypto"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { Effect } from "effect"
import { SpellDictionaries, type Catalog } from "../src/services/spell-dictionaries"

const root = await mkdtemp(path.join(tmpdir(), "opencode-spell-"))
afterAll(() => rm(root, { recursive: true, force: true }))

function asset(file: string, bytes: Uint8Array) {
  return { path: file, sha256: createHash("sha256").update(bytes).digest("hex"), bytes: bytes.byteLength }
}

const aff = Buffer.from("SET UTF-8\n")
const dic = Buffer.from("2\nbonjour\nmonde\n")
const notice = Buffer.from("French dictionary notice\n")
const catalog: Catalog = {
  source: "https://example.test/dictionaries",
  commit: "abc123",
  dictionaries: [
    {
      tag: "fr",
      aff: asset("fr_FR/fr.aff", aff),
      dic: asset("fr_FR/fr.dic", dic),
      notices: [asset("fr_FR/README_fr.txt", notice)],
    },
  ],
}

describe("spell dictionaries", () => {
  test("fetches, verifies and caches a dictionary on demand", async () => {
    const cache = path.join(root, "cache")
    const requests: string[] = []
    const files = new Map([
      ["/dictionaries/abc123/fr_FR/fr.aff", aff],
      ["/dictionaries/abc123/fr_FR/fr.dic", dic],
      ["/dictionaries/abc123/fr_FR/README_fr.txt", notice],
    ])
    const resolve = SpellDictionaries.make(
      {
        base: "https://example.test/dictionaries",
        cache,
        fetch: async (input) => {
          requests.push(input)
          const body = files.get(new URL(input).pathname)
          return body ? new Response(body) : new Response("missing", { status: 404 })
        },
      },
      catalog,
    )

    expect(await Effect.runPromise(resolve("spell/fr.aff"))).toEqual(new Uint8Array(aff))
    expect(await Effect.runPromise(resolve("spell/fr.aff"))).toEqual(new Uint8Array(aff))
    expect(requests).toEqual(["https://example.test/dictionaries/abc123/fr_FR/fr.aff"])

    const license = await Effect.runPromise(resolve("spell/fr.LICENSE.txt"))
    expect(typeof license).toBe("string")
    expect(license).toContain("fr Hunspell dictionary")
    expect(license).toContain("https://example.test/dictionaries/tree/abc123")
    expect(license).toContain(notice.toString().trim())

    expect(await Effect.runPromise(resolve("spell/de.aff"))).toBeUndefined()
    expect(await Effect.runPromise(resolve("spell/../fr.aff"))).toBeUndefined()
    expect(requests).toHaveLength(2)
  })

  test("rejects corrupt downloads and failed fetches", async () => {
    const cache = path.join(root, "corrupt")
    const resolve = SpellDictionaries.make(
      {
        base: "https://example.test/dictionaries",
        cache,
        fetch: async () => new Response("wrong bytes"),
      },
      catalog,
    )
    expect(await Effect.runPromise(resolve("spell/fr.aff"))).toBeUndefined()

    const failing = SpellDictionaries.make(
      {
        base: "https://example.test/dictionaries",
        cache: path.join(root, "failing"),
        fetch: async () => Promise.reject(new Error("offline")),
      },
      catalog,
    )
    expect(await Effect.runPromise(failing("spell/fr.dic"))).toBeUndefined()
  })
})
