import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Flag } from "@opencode/core/flag"
import { Effect, Schedule } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { startServer } from "./fixture/server"

function readOctal(buf: Uint8Array, start: number, len: number) {
  const raw = new TextDecoder().decode(buf.subarray(start, start + len)).replace(/\0.*$/, "").trim()
  return raw ? Number.parseInt(raw, 8) : 0
}

function readCstr(buf: Uint8Array, start: number, len: number) {
  const slice = buf.subarray(start, start + len)
  const end = slice.indexOf(0)
  return new TextDecoder().decode(end === -1 ? slice : slice.subarray(0, end))
}

function parseUstar(buf: Uint8Array) {
  const files = new Map<string, Uint8Array>()
  for (let offset = 0; offset + 512 <= buf.byteLength; ) {
    const header = buf.subarray(offset, offset + 512)
    if (header.every((b) => b === 0)) break
    expect(readCstr(header, 257, 6)).toBe("ustar")
    const name = readCstr(header, 0, 100)
    const prefix = readCstr(header, 345, 155)
    const size = readOctal(header, 124, 12)
    const rel = prefix ? `${prefix}/${name}` : name
    files.set(rel, buf.slice(offset + 512, offset + 512 + size))
    offset += 512 + Math.ceil(size / 512) * 512
  }
  return files
}

// Boots one live HTTP server to verify flag gating, real gzip middleware, tar packing, and ETag/304.
it.live(
  "gates and serves experimental plugin GUI tar bundles with ETag, 304, gzip, and kept-file exclusions",
  () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const projectOff = path.join(tmp.path, "project-off")
      const projectOn = path.join(tmp.path, "project-on")
      const pluginDir = path.join(tmp.path, "my-gui")
      const pluginID = "@acme/my-gui"
      const encodedID = encodeURIComponent(pluginID)
      const manifest = 'id = "my-gui"\nname = "My GUI"\nversion = "1.0.0"\ncontract = "1.22"\n'
      const initBody = `// ${"x".repeat(2048)}\nconsole.log('hi')\n`
      const iconSvg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"/>\n'
      const longDir = path.join("a".repeat(45), "b".repeat(45))
      const longRel = `${"a".repeat(45)}/${"b".repeat(45)}/deep-module-file.js`

      yield* Effect.promise(async () => {
        await fs.mkdir(projectOff, { recursive: true })
        await fs.mkdir(projectOn, { recursive: true })
        await fs.mkdir(path.join(pluginDir, "nested"), { recursive: true })
        await fs.mkdir(path.join(pluginDir, "icons"), { recursive: true })
        await fs.mkdir(path.join(pluginDir, longDir), { recursive: true })
        await fs.mkdir(path.join(pluginDir, "node_modules"), { recursive: true })
        await fs.mkdir(path.join(pluginDir, ".hidden"), { recursive: true })
        await fs.mkdir(path.join(pluginDir, "target"), { recursive: true })
        await fs.writeFile(
          path.join(pluginDir, "package.json"),
          JSON.stringify({ name: pluginID, version: "1.0.0", exports: { "./gui-experimental": "./plugin.toml" } }),
        )
        await fs.writeFile(path.join(pluginDir, "plugin.toml"), manifest)
        await fs.writeFile(path.join(pluginDir, "nested", "init.js"), initBody)
        await fs.writeFile(path.join(pluginDir, "icons", "gpu.svg"), iconSvg)
        await fs.writeFile(path.join(pluginDir, longDir, "deep-module-file.js"), "module.exports = 1\n")
        // Non-GUI files (including a >2 MiB sourcemap and .pem) must be skipped, matching readGuiFiles.
        await fs.writeFile(path.join(pluginDir, "notes.txt"), "plain note")
        await fs.writeFile(path.join(pluginDir, "cert.pem"), "not-a-gui-file")
        await fs.writeFile(path.join(pluginDir, "types.d.ts"), "export type X = string\n")
        await fs.writeFile(path.join(pluginDir, "bin.dat"), new Uint8Array([0xff, 0x00, 0xfe, 0x42]))
        await fs.writeFile(path.join(pluginDir, "bundle.js.map"), "x".repeat(2 * 1024 * 1024 + 10))
        await fs.writeFile(path.join(pluginDir, ".env.json"), '{"secret":true}')
        await fs.writeFile(path.join(pluginDir, "node_modules", "dep.js"), "ignored")
        await fs.writeFile(path.join(pluginDir, ".hidden", "secret.js"), "ignored")
        await fs.writeFile(path.join(pluginDir, "target", "out.js"), "ignored")
        if (process.platform !== "win32") {
          const outside = path.join(tmp.path, "outside.js")
          await fs.writeFile(outside, "nope")
          await fs.symlink(outside, path.join(pluginDir, "escape.js"))
          await fs.symlink(path.join(pluginDir, ".hidden", "secret.js"), path.join(pluginDir, "leak.js"))
        }
        await fs.writeFile(path.join(projectOff, "opencode.json"), JSON.stringify({ plugin: [pluginDir] }))
        await fs.writeFile(
          path.join(projectOn, "opencode.json"),
          JSON.stringify({ plugin: [pluginDir], experimental: { remote_gui_plugins: true } }),
        )
      })

      const server = yield* startServer(path.join(tmp.path, "config")).pipe(
        Effect.provideService(Flag.Overrides, "all"),
      )
      const get = (
        project: string,
        route: string,
        params: Record<string, string> = {},
        extra?: Record<string, string>,
      ) =>
        Effect.promise(() => {
          const url = new URL(route, server.base)
          url.searchParams.set("location[directory]", project)
          for (const [k, v] of Object.entries(params)) url.searchParams.set(k, v)
          return fetch(url, { headers: { ...server.headers, ...extra } })
        })

      const waitActive = (project: string) =>
        Effect.gen(function* () {
          const res = yield* get(project, "/api/plugin")
          const body = (yield* Effect.promise(() => res.json())) as {
            data: Array<{ id?: string; state: { status: string } }>
          }
          if (!body.data.some((p) => p.id === pluginID && p.state.status === "active")) {
            return yield* Effect.fail("pending")
          }
        }).pipe(
          Effect.retry({ schedule: Schedule.spaced("50 millis") }),
          Effect.timeout("10 seconds"),
        )

      yield* waitActive(projectOff)
      const desc = yield* get(projectOff, "/api/plugin/gui", { id: pluginID })
      expect(desc.status).toBe(200)
      const descBody = (yield* Effect.promise(() => desc.json())) as { data: Record<string, unknown> }
      expect(Object.keys(descBody.data).sort()).toEqual(["directory", "manifest", "options", "revision"])

      // Opt-in-only: stays off even with OPENCODE_FLAGS=all.
      const gated = yield* get(projectOff, `/api/experimental/plugin/${encodedID}/gui/bundle`)
      expect(gated.status).toBe(404)
      expect(((yield* Effect.promise(() => gated.json())) as { _tag?: string })._tag).toBe("PluginNotFoundError")

      yield* waitActive(projectOn)
      const bundleRes = yield* get(projectOn, `/api/experimental/plugin/${encodedID}/gui/bundle`, {}, {
        "accept-encoding": "gzip",
      })
      expect(bundleRes.status).toBe(200)
      expect(bundleRes.headers.get("content-type")).toBe("application/x-tar")
      expect(bundleRes.headers.get("cache-control")).toBe("private, no-cache")
      expect(bundleRes.headers.get("x-content-type-options")).toBe("nosniff")
      expect(bundleRes.headers.get("content-encoding")).toBe("gzip")
      const etag = bundleRes.headers.get("etag")
      // HttpMiddleware.compression() weakens strong ETags to W/"..." when gzipping (RFC 9110).
      expect(etag).toMatch(/^W\/"[0-9a-f]{64}"$/)

      const files = parseUstar(new Uint8Array(yield* Effect.promise(() => bundleRes.arrayBuffer())))
      expect(new TextDecoder().decode(files.get("plugin.toml"))).toBe(manifest)
      expect(new TextDecoder().decode(files.get("nested/init.js"))).toBe(initBody)
      expect(new TextDecoder().decode(files.get("icons/gpu.svg"))).toBe(iconSvg)
      expect(new TextDecoder().decode(files.get(longRel))).toBe("module.exports = 1\n")
      for (const skipped of [
        "notes.txt",
        "cert.pem",
        "types.d.ts",
        "bin.dat",
        "bundle.js.map",
        ".env.json",
        "node_modules/dep.js",
        ".hidden/secret.js",
        "target/out.js",
        "escape.js",
        "leak.js",
      ]) {
        expect(files.has(skipped)).toBe(false)
      }

      // Editing a non-GUI file leaves the ETag unchanged.
      yield* Effect.promise(() => fs.writeFile(path.join(pluginDir, "notes.txt"), "edited note"))
      const notModified = yield* get(projectOn, `/api/experimental/plugin/${encodedID}/gui/bundle`, {}, {
        "if-none-match": etag!,
      })
      expect(notModified.status).toBe(304)

      yield* Effect.promise(() => fs.writeFile(path.join(pluginDir, "nested", "init.js"), `${initBody}// v2\n`))
      const updated = yield* get(projectOn, `/api/experimental/plugin/${encodedID}/gui/bundle`, {}, {
        "if-none-match": etag!,
      })
      expect(updated.status).toBe(200)
      expect(updated.headers.get("etag")).not.toBe(etag)

      expect((yield* get(projectOn, "/api/experimental/plugin/missing/gui/bundle")).status).toBe(404)

      const huge = path.join(pluginDir, "huge.js")
      yield* Effect.promise(() => fs.writeFile(huge, "x".repeat(2 * 1024 * 1024 + 1)))
      const overflow = yield* get(projectOn, `/api/experimental/plugin/${encodedID}/gui/bundle`).pipe(
        Effect.ensuring(Effect.promise(() => fs.rm(huge, { force: true }))),
      )
      expect(overflow.status).toBe(400)
    }),
  15_000,
)