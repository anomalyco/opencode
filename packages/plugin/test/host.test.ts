import assert from "node:assert/strict"
import { mkdir, mkdtemp, realpath, rm, symlink, writeFile } from "node:fs/promises"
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

  it("prefers Psychoscript ./gui-rune when ./gui-experimental exports a legacy CommonJS bundle", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: {
            ".": "./dist/server.js",
            "./gui-experimental": "./dist/gui-experimental.cjs",
            "./gui-rune": "./gui/plugin.toml",
          },
        }),
        "dist/server.js": source,
        "dist/gui-experimental.cjs": source,
        "gui/plugin.toml": 'id = "dual-demo"\ncontract = "1.22"\n',
      },
      true,
    )
    const resolved = Host.resolve(plugin.target)
    assert.equal(resolved.server, plugin.url("dist/server.js"))
    assert.deepEqual(resolved.gui, { format: "psychoscript", manifest: plugin.url("gui/plugin.toml") })
    assert.equal(resolved.guiError, undefined)
  })

  it("resolves a Rune-only package exposing ./gui-rune without ./gui-experimental", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: { "./gui-rune": "./gui/plugin.toml" },
        }),
        "gui/plugin.toml": 'id = "rune-only"\ncontract = "1.22"\n',
      },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target).gui, {
      format: "psychoscript",
      manifest: plugin.url("gui/plugin.toml"),
    })
  })

  it("isolates invalid ./gui-rune targets without breaking server or TUI resolution", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: {
            ".": "./dist/server.js",
            "./tui": "./dist/tui.js",
            "./gui-rune": "./dist/bundle.cjs",
          },
        }),
        "dist/server.js": source,
        "dist/tui.js": source,
        "dist/bundle.cjs": source,
      },
      true,
    )
    const resolved = Host.resolve(plugin.target)
    assert.equal(resolved.server, plugin.url("dist/server.js"))
    assert.equal(resolved.tui, plugin.url("dist/tui.js"))
    assert.equal(resolved.gui, undefined)
    assert.match(resolved.guiError ?? "", /Unsupported \.\/gui-rune target/)
  })

  it("prefers gui/plugin.toml over gui-experimental.cjs in a local directory without exports", async () => {
    await using plugin = await fixture({
      "gui/plugin.toml": 'id = "local-dual"\ncontract = "1.22"\n',
      "gui-experimental.cjs": source,
    })
    assert.deepEqual(Host.resolve(plugin.target).gui, {
      format: "psychoscript",
      manifest: plugin.url("gui/plugin.toml"),
    })
  })

  it("prefers ./gui-experimental when both ./gui-experimental and ./gui-rune export plugin.toml", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: {
            "./gui-experimental": "./exp/plugin.toml",
            "./gui-rune": "./rune/plugin.toml",
          },
        }),
        "exp/plugin.toml": 'id = "exp"\ncontract = "1.22"\n',
        "rune/plugin.toml": 'id = "rune"\ncontract = "1.22"\n',
      },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target).gui, {
      format: "psychoscript",
      manifest: plugin.url("exp/plugin.toml"),
    })
  })

  it("reports guiError when ./gui-rune is declared in exports but its target file is missing", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: { ".": "./dist/server.js", "./gui-rune": "./gui/missing.toml" },
        }),
        "dist/server.js": source,
      },
      true,
    )
    const resolved = Host.resolve(plugin.target)
    assert.equal(resolved.server, plugin.url("dist/server.js"))
    assert.equal(resolved.gui, undefined)
    assert.equal(typeof resolved.guiError, "string")
  })

  it("resolves conditional exports pointing ./gui-rune at plugin.toml", async () => {
    await using plugin = await fixture(
      {
        "package.json": JSON.stringify({
          name,
          exports: {
            "./gui-rune": { default: "./gui/plugin.toml" },
          },
        }),
        "gui/plugin.toml": 'id = "cond"\ncontract = "1.22"\n',
      },
      true,
    )
    assert.deepEqual(Host.resolve(plugin.target).gui, {
      format: "psychoscript",
      manifest: plugin.url("gui/plugin.toml"),
    })
  })

  it("reports guiError when local gui/plugin.toml is a directory rather than a file", async () => {
    await using plugin = await fixture({
      "gui/plugin.toml/nested.txt": "not a manifest",
      "index.ts": source,
    })
    const resolved = Host.resolve(plugin.target)
    assert.equal(resolved.server, plugin.url("index.ts"))
    assert.equal(resolved.gui, undefined)
    assert.match(resolved.guiError ?? "", /plugin\.toml is not a file/)
  })
})
