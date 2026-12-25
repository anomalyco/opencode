import assert from "node:assert/strict"
import { mkdir, mkdtemp, realpath, rm, symlink, unlink, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { describe, it } from "node:test"
import { pathToFileURL } from "node:url"
import { Host } from "../src/host.js"

// Every entrypoint throws if evaluated: resolution must never execute plugins.
const source = 'throw new Error("Plugin code must not run during resolution")'
const name = "@fixture/plugin"

async function fixture(files: Record<string, string>, installed = false) {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-host-")))
  const directory = installed ? path.join(root, "node_modules", name) : root
  await Promise.all(
    Object.entries(files).map(async ([file, content]) => {
      await mkdir(path.dirname(path.join(directory, file)), { recursive: true })
      await writeFile(path.join(directory, file), content)
    }),
  )
  return {
    target: { directory, ...(installed ? { name } : {}) },
    url: (file: string) => pathToFileURL(path.join(directory, file)).href,
    [Symbol.asyncDispose]: () => rm(root, { recursive: true, force: true }),
  }
}

describe("Host.resolve", () => {
  it("resolves conventional entrypoints without package.json", async () => {
    await using plugin = await fixture({ "index.ts": source, "tui.tsx": source, "rpc.ts": source })
    assert.deepEqual(Host.resolve(plugin.target), {
      server: plugin.url("index.ts"),
      tui: plugin.url("tui.tsx"),
      rpc: plugin.url("rpc.ts"),
      gui: undefined,
    })
  })

  it("resolves a TUI-only directory without an index or package.json", async () => {
    await using plugin = await fixture({ "tui.tsx": source })
    assert.deepEqual(Host.resolve(plugin.target), {
      server: undefined,
      tui: plugin.url("tui.tsx"),
      rpc: undefined,
      gui: undefined,
    })
  })

  for (const main of [undefined, "lib/backend.js"]) {
    it(`resolves packages without exports using ${main ?? "the default index"}`, async () => {
      await using plugin = await fixture(
        {
          "package.json": JSON.stringify({ name, main }),
          [main ?? "index.js"]: source,
          "tui.js": source,
          "rpc.js": source,
        },
        true,
      )
      assert.deepEqual(Host.resolve(plugin.target), {
        server: plugin.url(main ?? "index.js"),
        tui: plugin.url("tui.js"),
        rpc: plugin.url("rpc.js"),
        gui: undefined,
      })
    })
  }

  it("resolves local conventional entrypoints with package.json but no exports", async () => {
    await using plugin = await fixture({
      "package.json": JSON.stringify({ name, type: "module" }),
      "index.js": source,
      "tui.js": source,
      "rpc.js": source,
    })
    assert.deepEqual(Host.resolve(plugin.target), {
      server: plugin.url("index.js"),
      tui: plugin.url("tui.js"),
      rpc: plugin.url("rpc.js"),
      gui: undefined,
    })
  })

  it("honors exports and prefers the explicit server entrypoint over the root", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: {
            ".": "./dist/root.js",
            "./server": "./dist/backend.js",
            "./tui": "./dist/terminal.js",
            "./rpc": "./dist/contract.js",
          },
        }),
        "dist/root.js": source,
        "dist/backend.js": source,
        "dist/terminal.js": source,
        "dist/contract.js": source,
      },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target), {
      server: plugin.url("dist/backend.js"),
      tui: plugin.url("dist/terminal.js"),
      rpc: plugin.url("dist/contract.js"),
      gui: undefined,
    })
  })

  it("falls back to the root export and uses import rather than require conditions", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: {
            ".": { import: "./dist/server.mjs", require: "./dist/server.cjs" },
            "./tui": { import: "./dist/tui.mjs", require: "./dist/tui.cjs" },
          },
        }),
        "dist/server.mjs": source,
        "dist/server.cjs": source,
        "dist/tui.mjs": source,
        "dist/tui.cjs": source,
      },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target), {
      server: plugin.url("dist/server.mjs"),
      tui: plugin.url("dist/tui.mjs"),
      rpc: undefined,
      gui: undefined,
    })
  })

  it("supports TUI-only exports without falling back to unexported files", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({ name, exports: { "./tui": "./dist/terminal.js" } }),
        "dist/terminal.js": source,
        "index.js": source,
        "server.js": source,
        "rpc.js": source,
      },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target), {
      server: undefined,
      tui: plugin.url("dist/terminal.js"),
      rpc: undefined,
      gui: undefined,
    })
  })

  it("resolves a Psychoscript plugin.toml GUI entrypoint from exports beside server and TUI entrypoints", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: {
            ".": "./dist/server.js",
            "./tui": "./dist/tui.js",
            "./gui-experimental": "./gui/plugin.toml",
          },
        }),
        "dist/server.js": source,
        "dist/tui.js": source,
        "gui/plugin.toml": 'id = "fixture-gui"\n',
      },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target), {
      server: plugin.url("dist/server.js"),
      tui: plugin.url("dist/tui.js"),
      rpc: undefined,
      gui: { format: "psychoscript", manifest: plugin.url("gui/plugin.toml") },
    })
  })

  it("classifies a legacy CommonJS GUI export as legacy-cjs", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: {
            ".": "./dist/server.js",
            "./gui-experimental": "./dist/gui-experimental.cjs",
          },
        }),
        "dist/server.js": source,
        "dist/gui-experimental.cjs": source,
      },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target), {
      server: plugin.url("dist/server.js"),
      tui: undefined,
      rpc: undefined,
      gui: { format: "legacy-cjs", file: plugin.url("dist/gui-experimental.cjs") },
    })
  })

  it("resolves a local directory through its package.json exports, as the published package", async () => {
    await using plugin = await fixture({
      "package.json": JSON.stringify({
        name: "opencode-acme-plugin",
        exports: { ".": "./src/index.ts", "./gui-experimental": "./gui/plugin.toml" },
      }),
      "src/index.ts": source,
      "gui/plugin.toml": 'id = "acme-gui"\n',
      // Conventional root files are not part of the exports, so they do not load.
      "tui.tsx": source,
      "gui-experimental.cjs": source,
    })
    assert.deepEqual(Host.resolve(plugin.target), {
      server: plugin.url("src/index.ts"),
      tui: undefined,
      rpc: undefined,
      gui: { format: "psychoscript", manifest: plugin.url("gui/plugin.toml") },
    })
  })

  it("names a plugin without a server part after its package, or its local directory", async () => {
    await using named = await fixture({ "package.json": JSON.stringify({ name: "@acme/opencode-gui" }) })
    await using unnamed = await fixture({ "tui.tsx": source })
    await using published = await fixture({ "package.json": JSON.stringify({ name }) }, true)
    assert.equal(Host.packageID(named.target), "@acme/opencode-gui")
    assert.equal(Host.packageID(unnamed.target), path.basename(unnamed.target.directory))
    assert.equal(Host.packageID(published.target), name)
  })

  it("treats a package.json that does not parse as missing, so resolution falls back to root files", async () => {
    await using plugin = await fixture({ "package.json": '{ "name": "bad", ', "index.ts": source })
    assert.deepEqual(Host.resolve(plugin.target), {
      server: plugin.url("index.ts"),
      tui: undefined,
      rpc: undefined,
      gui: undefined,
    })
    assert.equal(Host.packageID(plugin.target), path.basename(plugin.target.directory))
  })

  it("prefers conventional plugin.toml over legacy gui-experimental.{cjs,js} in a local directory", async () => {
    await using toml = await fixture({
      "index.ts": source,
      "plugin.toml": 'id = "local-gui"\n',
      "gui-experimental.cjs": source,
    })
    assert.deepEqual(Host.resolve(toml.target), {
      server: toml.url("index.ts"),
      tui: undefined,
      rpc: undefined,
      gui: { format: "psychoscript", manifest: toml.url("plugin.toml") },
    })

    await using legacy = await fixture({ "index.ts": source, "gui-experimental.js": source })
    assert.deepEqual(Host.resolve(legacy.target), {
      server: legacy.url("index.ts"),
      tui: undefined,
      rpc: undefined,
      gui: { format: "legacy-cjs", file: legacy.url("gui-experimental.js") },
    })
  })

  it("ignores conventional contract 2.x plugin.toml manifests in local directories", async () => {
    for (const [manifest, expected] of [
      ['id = "native"\ncontract = "2.0"\n', false],
      ["id = 'native'\r\ncontract = '2.1' # native\r\n", false],
      ['id = "desktop"\ncontract = "1.19"\n', true],
      ['id = "desktop"\ncontract = "1.20" # "2.0"\n', true],
      ['id = "omitted"\n', true],
      ['id = "table"\n[meta]\ncontract = "2.0"\n', true],
      ['id = "bare"\ncontract = "2"\n', true],
      ['id = "bad"\ncontract = "2.bad"\n', true],
      ['id = "future"\ncontract = "3.0"\n', true],
    ] as const) {
      await using plugin = await fixture({ "plugin.toml": manifest, "init.js": source })
      const resolved = Host.resolve(plugin.target)
      assert.equal(resolved.guiError, undefined, manifest)
      assert.deepEqual(
        resolved.gui,
        expected ? { format: "psychoscript", manifest: plugin.url("plugin.toml") } : undefined,
        manifest,
      )
    }

    await using fallback = await fixture({
      "plugin.toml": 'id = "native"\ncontract = "2.0"\n',
      "gui-experimental.cjs": source,
    })
    assert.deepEqual(Host.resolve(fallback.target).gui, {
      format: "legacy-cjs",
      file: fallback.url("gui-experimental.cjs"),
    })

    await using exported = await fixture({
      "package.json": JSON.stringify({
        name: "opencode-explicit-v2",
        exports: { "./gui-experimental": "./gui/plugin.toml" },
      }),
      "gui/plugin.toml": 'id = "explicit"\ncontract = "2.0"\n',
    })
    assert.deepEqual(Host.resolve(exported.target).gui, {
      format: "psychoscript",
      manifest: exported.url("gui/plugin.toml"),
    })
  })

  it("rejects TypeScript, ES module, and non-manifest TOML GUI sources", async () => {
    await using local = await fixture({ "index.ts": source, "gui.tsx": source })
    await using mjs = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: { ".": "./dist/server.js", "./gui-experimental": "./dist/gui-experimental.mjs" },
        }),
        "dist/server.js": source,
        "dist/gui-experimental.mjs": source,
      },
      true,
    )
    await using ts = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: { ".": "./dist/server.js", "./gui-experimental": "./src/gui.ts" },
        }),
        "dist/server.js": source,
        "src/gui.ts": source,
      },
      true,
    )
    await using tsx = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: { ".": "./dist/server.js", "./gui-experimental": "./src/gui.tsx" },
        }),
        "dist/server.js": source,
        "src/gui.tsx": source,
      },
      true,
    )
    await using otherToml = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: { ".": "./dist/server.js", "./gui-experimental": "./gui/other.toml" },
        }),
        "dist/server.js": source,
        "gui/other.toml": 'id = "other"\n',
      },
      true,
    )
    assert.equal(Host.resolve(local.target).gui, undefined)
    assert.equal(Host.resolve(mjs.target).gui, undefined)
    assert.equal(Host.resolve(ts.target).gui, undefined)
    assert.equal(Host.resolve(tsx.target).gui, undefined)
    assert.equal(Host.resolve(otherToml.target).gui, undefined)
  })

  it("isolates invalid, missing, and non-file ./gui-experimental exports without breaking server or TUI resolution", async () => {
    for (const [guiTarget, extraFiles] of [
      ["../gui/plugin.toml", {}],
      ["./gui/missing.toml", {}],
      ["./gui", { "gui/plugin.toml": 'id = "dir-target"\n' }],
    ] as const) {
      await using plugin = await fixture(
        {
          "package.json": JSON.stringify({
            name,
            exports: { ".": "./dist/server.js", "./tui": "./dist/tui.js", "./gui-experimental": guiTarget },
          }),
          "dist/server.js": source,
          "dist/tui.js": source,
          ...extraFiles,
        },
        true,
      )
      const resolved = Host.resolve(plugin.target)
      assert.equal(resolved.server, plugin.url("dist/server.js"))
      assert.equal(resolved.tui, plugin.url("dist/tui.js"))
      assert.equal(resolved.gui, undefined)
      assert.equal(typeof resolved.guiError, "string")
    }
  })

  it("isolates a circular local plugin.toml symlink without breaking server or TUI resolution", async () => {
    await using plugin = await fixture({ "index.ts": source, "tui.tsx": source })
    const link = path.join(plugin.target.directory, "plugin.toml")
    try {
      await symlink(link, link)
    } catch (error) {
      // Unprivileged Windows environments without Developer Mode cannot create file symlinks; fall back to a
      // directory junction loop on a sibling directory so the ELOOP error path is still exercised everywhere.
      if (process.platform === "win32" && error instanceof Error && "code" in error && error.code === "EPERM") {
        await symlink(link, link, "junction")
      } else {
        throw error
      }
    }
    const resolved = Host.resolve(plugin.target)
    assert.equal(resolved.server, plugin.url("index.ts"))
    assert.equal(resolved.tui, plugin.url("tui.tsx"))
    assert.equal(resolved.gui, undefined)
    assert.equal(typeof resolved.guiError, "string")
  })

  it("does not return an exported entrypoint whose file is missing", async () => {
    await using plugin = await fixture(
      { "package.json": JSON.stringify({ name, exports: { "./tui": "./missing.js" } }) },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target), {
      server: undefined,
      tui: undefined,
      rpc: undefined,
      gui: undefined,
    })
  })

  it("resolves fresh entrypoints when a symlinked local directory is retargeted", async () => {
    const linkType = process.platform === "win32" ? "junction" : "dir"
    const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-host-link-")))
    try {
      await using v1 = await fixture({
        "index.ts": source,
        "tui.tsx": source,
        "plugin.toml": 'id = "demo-v1"\n',
      })
      await using v2 = await fixture({
        "server.ts": source,
        "tui.tsx": source,
        "plugin.toml": 'id = "demo-v2"\n',
      })
      const link = path.join(root, "demo")
      await symlink(v1.target.directory, link, linkType)
      assert.deepEqual(Host.resolve({ directory: link }), {
        server: v1.url("index.ts"),
        tui: v1.url("tui.tsx"),
        rpc: undefined,
        gui: { format: "psychoscript", manifest: v1.url("plugin.toml") },
      })
      assert.equal(Host.packageID({ directory: link }), "demo")

      await unlink(link)
      await symlink(v2.target.directory, link, linkType)
      await rm(v1.target.directory, { recursive: true, force: true })
      assert.deepEqual(Host.resolve({ directory: link }), {
        server: v2.url("server.ts"),
        tui: v2.url("tui.tsx"),
        rpc: undefined,
        gui: { format: "psychoscript", manifest: v2.url("plugin.toml") },
      })
    } finally {
      await rm(root, { recursive: true, force: true })
    }
  })

  it("resolves fresh package.json exports across symlink retargets and rollback", async () => {
    const linkType = process.platform === "win32" ? "junction" : "dir"
    const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-host-exports-")))
    try {
      await using v1 = await fixture({
        "package.json": JSON.stringify({
          name: "opencode-retarget",
          exports: { ".": "./dist/v1.js", "./tui": "./dist/tui-v1.js", "./gui-experimental": "./gui/plugin.toml" },
        }),
        "dist/v1.js": source,
        "dist/tui-v1.js": source,
        "gui/plugin.toml": 'id = "retarget-v1"\n',
      })
      await using v2 = await fixture({
        "package.json": JSON.stringify({
          name: "opencode-retarget",
          exports: { ".": "./dist/v2.js", "./tui": "./dist/tui-v2.js", "./gui-experimental": "./gui/plugin.toml" },
        }),
        "dist/v2.js": source,
        "dist/tui-v2.js": source,
        "gui/plugin.toml": 'id = "retarget-v2"\n',
      })
      const link = path.join(root, "demo")
      const point = async (target: string, replace = true) => {
        if (replace) await unlink(link)
        await symlink(target, link, linkType)
      }
      await point(v1.target.directory, false)
      assert.deepEqual(Host.resolve({ directory: link }), {
        server: v1.url("dist/v1.js"),
        tui: v1.url("dist/tui-v1.js"),
        rpc: undefined,
        gui: { format: "psychoscript", manifest: v1.url("gui/plugin.toml") },
      })

      await point(v2.target.directory)
      assert.deepEqual(Host.resolve({ directory: link }), {
        server: v2.url("dist/v2.js"),
        tui: v2.url("dist/tui-v2.js"),
        rpc: undefined,
        gui: { format: "psychoscript", manifest: v2.url("gui/plugin.toml") },
      })

      await point(v1.target.directory)
      assert.deepEqual(Host.resolve({ directory: link }), {
        server: v1.url("dist/v1.js"),
        tui: v1.url("dist/tui-v1.js"),
        rpc: undefined,
        gui: { format: "psychoscript", manifest: v1.url("gui/plugin.toml") },
      })
    } finally {
      await rm(root, { recursive: true, force: true })
    }
  })

  it("follows a retargeted two-hop symlink chain and symlinked parent directory", async () => {
    const linkType = process.platform === "win32" ? "junction" : "dir"
    const rawRoot = await mkdtemp(path.join(tmpdir(), "opencode-host-chain-"))
    const root = await realpath(rawRoot)
    try {
      const store1 = path.join(root, "store-1", "demo")
      const store2 = path.join(root, "store-2", "demo")
      await mkdir(store1, { recursive: true })
      await mkdir(store2, { recursive: true })
      await writeFile(path.join(store1, "index.ts"), source)
      await writeFile(path.join(store2, "index.ts"), source)

      // Two-hop chain (like Home Manager): link -> hop -> store.
      const hop = path.join(root, "hop")
      const link = path.join(root, "link")
      await symlink(store1, hop, linkType)
      await symlink(hop, link, linkType)
      assert.equal(Host.resolve({ directory: link }).server, pathToFileURL(path.join(store1, "index.ts")).href)

      await unlink(hop)
      await symlink(store2, hop, linkType)
      assert.equal(Host.resolve({ directory: link }).server, pathToFileURL(path.join(store2, "index.ts")).href)

      // Symlinked parent directory, accessed through the un-canonicalized tmpdir path (e.g. /var on macOS).
      const plugins = path.join(rawRoot, "plugins")
      await symlink(path.join(root, "store-1"), plugins, linkType)
      assert.equal(
        Host.resolve({ directory: path.join(plugins, "demo") }).server,
        pathToFileURL(path.join(store1, "index.ts")).href,
      )

      await unlink(plugins)
      await symlink(path.join(root, "store-2"), plugins, linkType)
      await rm(path.join(root, "store-1"), { recursive: true, force: true })
      assert.equal(
        Host.resolve({ directory: path.join(plugins, "demo") }).server,
        pathToFileURL(path.join(store2, "index.ts")).href,
      )
    } finally {
      await rm(root, { recursive: true, force: true })
    }
  })

  it("returns empty entrypoints for a missing directory or dangling symlink and recovers after retarget", async () => {
    const linkType = process.platform === "win32" ? "junction" : "dir"
    const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-host-missing-")))
    const empty = { server: undefined, tui: undefined, rpc: undefined, gui: undefined }
    try {
      const missing = path.join(root, "missing")
      assert.deepEqual(Host.resolve({ directory: missing }), empty)
      assert.deepEqual(Host.resolve({ directory: missing, name }), empty)

      const gone = path.join(root, "gone")
      const link = path.join(root, "link")
      await mkdir(gone)
      await symlink(gone, link, linkType)
      await rm(gone, { recursive: true, force: true })
      assert.deepEqual(Host.resolve({ directory: link }), empty)

      await using live = await fixture({ "index.ts": source })
      await unlink(link)
      await symlink(live.target.directory, link, linkType)
      assert.equal(Host.resolve({ directory: link }).server, live.url("index.ts"))
    } finally {
      await rm(root, { recursive: true, force: true })
    }
  })

  it("keeps resolving a symlinked node_modules package without exports and retargets one with exports", async () => {
    const linkType = process.platform === "win32" ? "junction" : "dir"
    const root = await realpath(await mkdtemp(path.join(tmpdir(), "opencode-host-nm-")))
    try {
      const scope = path.join(root, "app", "node_modules", "@fixture")
      await mkdir(scope, { recursive: true })

      await using noExports = await fixture({
        "package.json": JSON.stringify({ name: "@fixture/legacy", main: "lib/backend.js" }),
        "lib/backend.js": source,
      })
      const legacyLink = path.join(scope, "legacy")
      await symlink(noExports.target.directory, legacyLink, linkType)
      assert.equal(
        Host.resolve({ directory: legacyLink, name: "@fixture/legacy" }).server,
        noExports.url("lib/backend.js"),
      )

      await using expV1 = await fixture({
        "package.json": JSON.stringify({ name, exports: { ".": "./v1.js" } }),
        "v1.js": source,
      })
      await using expV2 = await fixture({
        "package.json": JSON.stringify({ name, exports: { ".": "./v2.js" } }),
        "v2.js": source,
      })
      const expLink = path.join(scope, "plugin")
      await symlink(expV1.target.directory, expLink, linkType)
      assert.equal(Host.resolve({ directory: expLink, name }).server, expV1.url("v1.js"))
      await unlink(expLink)
      await symlink(expV2.target.directory, expLink, linkType)
      assert.equal(Host.resolve({ directory: expLink, name }).server, expV2.url("v2.js"))
    } finally {
      await rm(root, { recursive: true, force: true })
    }
  })
})
