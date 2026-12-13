import { afterEach, describe, expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { NodeFileSystem } from "@effect/platform-node"
import { Service } from "@opencode/client/service"
import { Effect } from "effect"
import { ServiceOptions } from "./service-options"

const dirs: string[] = []

afterEach(() => dirs.splice(0).forEach((dir) => rmSync(dir, { recursive: true, force: true })))

function setup(name: string, text: string) {
  const root = mkdtempSync(path.join(tmpdir(), "opencode-service-options-"))
  dirs.push(root)
  const config = path.join(root, "config", "opencode")
  const state = path.join(root, "state", "opencode")
  mkdirSync(config, { recursive: true })
  mkdirSync(state, { recursive: true })
  writeFileSync(path.join(config, name), text)

  return { root, config, registration: path.join(state, name) }
}

const read = (registration: string, config: string) =>
  Effect.runPromise(ServiceOptions.env(registration, config).pipe(Effect.provide(NodeFileSystem.layer)))

const saved = {
  password: "secret",
  env: {
    NODE_EXTRA_CA_CERTS: "/etc/corp/ca.pem",
    NODE_USE_SYSTEM_CA: "0",
    HTTPS_PROXY: "http://proxy.corp:8080",
    XDG_STATE_HOME: "/elsewhere",
  },
}

describe("service options", () => {
  test("reads the saved service environment beside the registration's name, without the state directory", async () => {
    const service = setup("service.json", JSON.stringify(saved))
    const local = setup("service-local.json", JSON.stringify({ env: { NODE_EXTRA_CA_CERTS: "/local.pem" } }))

    expect(await read(service.registration, service.config)).toEqual({
      NODE_EXTRA_CA_CERTS: "/etc/corp/ca.pem",
      NODE_USE_SYSTEM_CA: "0",
      HTTPS_PROXY: "http://proxy.corp:8080",
    })
    expect(await read(local.registration, local.config)).toEqual({ NODE_EXTRA_CA_CERTS: "/local.pem" })
  })

  test("has no saved environment when the config is missing, has none or is invalid", async () => {
    const empty = setup("service.json", JSON.stringify({ password: "secret" }))
    const invalid = setup("service.json", "{ not json")

    expect(await read(path.join(empty.root, "missing.json"), empty.config)).toBeUndefined()
    expect(await read(empty.registration, empty.config)).toBeUndefined()
    expect(await read(invalid.registration, invalid.config)).toBeUndefined()
  })

  test("finds the CLI's config directory", () => {
    expect(ServiceOptions.configDirectory({ OPENCODE_CONFIG_DIR: "/custom", XDG_CONFIG_HOME: "/xdg" }, "/home/u")).toBe(
      "/custom",
    )
    expect(ServiceOptions.configDirectory({ XDG_CONFIG_HOME: "/xdg" }, "/home/u")).toBe(path.join("/xdg", "opencode"))
    expect(ServiceOptions.configDirectory({ XDG_CONFIG_HOME: "" }, "/home/u")).toBe(
      path.join("/home/u", ".config", "opencode"),
    )
  })

  test("the spawned service starts with the saved environment", async () => {
    const service = setup("service.json", JSON.stringify(saved))
    const output = path.join(service.root, "started.json")
    const script = path.join(service.root, "service.js")
    // Records what the process had at startup, then fails so ensure gives up at once.
    writeFileSync(
      script,
      `require("node:fs").writeFileSync(${JSON.stringify(output)}, JSON.stringify({ argv: process.argv.slice(2), env: process.env }))\nprocess.exit(1)\n`,
    )

    const options = ServiceOptions.ensure({
      cli: { command: [process.execPath, script] },
      file: service.registration,
      isolated: false,
      env: await read(service.registration, service.config),
      onStart: () => undefined,
    })

    await expect(Service.ensure(options)).rejects.toThrow("Server process exited with code 1")
    const started = JSON.parse(readFileSync(output, "utf8"))
    expect(started.argv).toEqual(["serve", "--service"])
    expect(started.env.NODE_EXTRA_CA_CERTS).toBe("/etc/corp/ca.pem")
    expect(started.env.NODE_USE_SYSTEM_CA).toBe("0")
    expect(started.env.HTTPS_PROXY).toBe("http://proxy.corp:8080")
    expect(started.env.XDG_STATE_HOME).toBe(process.env.XDG_STATE_HOME)
  })
})
