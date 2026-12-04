/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { RGBA } from "@opentui/core"
import { testRender } from "@opentui/solid"
import type { SandboxPolicy, SandboxStatus } from "@opencode/client"
import type { Context, ToastOptions } from "@opencode/plugin/tui/context"
import { createSandbox, SandboxIndicator, sandboxRows } from "../../src/feature-plugins/system/sandbox"
import { createAppFixture } from "../fixture/app"
import { tmpdir } from "../fixture/fixture"
import { directory, json } from "../fixture/tui-client"

const policy: SandboxPolicy = {
  backend: "mxc",
  containment: "microvm",
  image: "mcr.microsoft.com/azurelinux/base/core:3.0",
  shell: "/bin/sh",
  mount: { host: "/home/me/project", guest: "/home/me/project" },
  readonly_paths: [],
  denied_paths: ["/home/me/project/.env"],
  pass_env: ["PATH"],
  environment: ["CI"],
  network: {
    egress: {
      default: "deny",
      allow: [
        {
          to: [{ cidr: "10.0.0.0/8", except: ["10.0.0.1/32"] }],
          ports: [{ port: 8000, end_port: 8080, protocol: "tcp" }],
        },
      ],
      deny: [],
    },
    ingress: { default: "deny", host_loopback: "deny" },
  },
  launcher: "/opt/mxc/x64/wxc-exec",
}

test("the prompt footer shows the sandbox while it is enabled and follows config changes", async () => {
  const color = RGBA.fromInts(200, 200, 200)
  let status: SandboxStatus = {
    enabled: true,
    source: "/home/me/.config/opencode/opencode.jsonc",
    policy,
    problems: [],
  }
  let fetched = Promise.resolve()
  const listeners: Record<string, (event: { location?: { directory: string } }) => void> = {}
  const context = {
    location: { directory: "/workspace" },
    theme: { text: { base: color, muted: color, feedback: { success: { base: color }, warning: { base: color } } } },
    client: {
      experimental: {
        sandbox: {
          get: (input: { location: { directory: string } }) => {
            const response = Promise.resolve({ location: input.location, data: status })
            fetched = response.then(() => undefined)
            return response
          },
        },
      },
    },
    data: {
      on: (type: string, listener: (typeof listeners)[string]) => ((listeners[type] = listener), () => {}),
      session: { get: () => ({ id: "session", location: { directory: "/workspace" } }) },
    },
  } as unknown as Context
  const sandbox = createSandbox(context)
  const app = await testRender(() => <SandboxIndicator context={context} sandbox={sandbox} sessionID="session" />, {
    width: 40,
    height: 1,
  })

  try {
    await fetched
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("⊙ sandbox")

    status = { enabled: false, source: "/workspace/opencode.json", problems: [] }
    listeners["config.updated"]?.({ location: { directory: "/workspace" } })
    await fetched
    await app.renderOnce()
    expect(app.captureCharFrame()).not.toContain("sandbox")
  } finally {
    app.renderer.destroy()
    sandbox.dispose()
  }
})

test("/sandbox disable writes the session's location and reports a config that keeps it enabled", async () => {
  const updates: unknown[] = []
  const toasts: ToastOptions[] = []
  const context = {
    location: { directory: "/workspace" },
    client: {
      experimental: {
        config: { update: (input: unknown) => (updates.push(input), Promise.resolve()) },
        sandbox: {
          get: (input: { location: { directory: string } }) =>
            Promise.resolve({
              location: input.location,
              data: { enabled: true, source: "/workspace/app/opencode.json", policy, problems: [] },
            }),
        },
      },
    },
    data: {
      on: () => () => {},
      session: { get: () => ({ id: "session", location: { directory: "/workspace/app" } }) },
    },
    ui: { toast: { show: (toast: ToastOptions) => toasts.push(toast) }, format: { path: (path: string) => path } },
  } as unknown as Context
  const sandbox = createSandbox(context)

  await sandbox.run("disable", "session")
  expect(updates).toEqual([
    { experimental: { sandbox: { enabled: false } }, location: { directory: "/workspace/app" } },
  ])
  expect(toasts).toEqual([
    {
      title: "Sandbox still enabled",
      message: "/workspace/app/opencode.json overrides the global setting.",
      variant: "warning",
    },
  ])

  await sandbox.run("reset", "session")
  expect(toasts.at(-1)).toMatchObject({ message: "Usage: /sandbox [status | policy | enable | disable]" })
})

test("the policy lists the mount mapping, environment names and network rules", () => {
  const rows = sandboxRows({ enabled: true, policy, problems: [] }, (path) => path.replace("/home/me", "~"))
  expect(rows).toContainEqual({ label: "Containment", values: ["microvm"] })
  expect(rows).toContainEqual({ label: "Image", values: ["mcr.microsoft.com/azurelinux/base/core:3.0"] })
  expect(rows).toContainEqual({ label: "Read/write", values: ["~/project → /home/me/project"] })
  expect(rows).toContainEqual({ label: "Env", values: ["passes PATH; sets CI"] })
  expect(rows).toContainEqual({
    label: "Egress",
    values: ["deny by default", "allow 10.0.0.0/8 except 10.0.0.1/32 on tcp/8000-8080"],
  })
  expect(rows).toContainEqual({ label: "Denied", values: ["~/project/.env"] })
})

test("a process container's policy lists its host shell and UI policy without an image or guest mapping", () => {
  const container: SandboxPolicy = {
    backend: "mxc",
    containment: "processcontainer",
    shell: "C:\\Users\\me\\tools\\pwsh.exe",
    mount: { host: "C:\\Users\\me\\project", guest: "C:\\Users\\me\\project" },
    readonly_paths: [],
    denied_paths: [],
    pass_env: [],
    environment: [],
    network: { egress: { default: "deny", allow: [], deny: [] }, ingress: { default: "deny", host_loopback: "deny" } },
    ui: { disable: false, clipboard: "none", injection: false },
    launcher: "C:\\mxc\\x64\\wxc-exec.exe",
  }
  const format = (path: string) => path.replace("C:\\Users\\me", "~")
  const rows = sandboxRows({ enabled: true, policy: container, problems: [] }, format)
  expect(rows.map((row) => row.label)).not.toContain("Image")
  expect(rows).toContainEqual({ label: "Containment", values: ["processcontainer"] })
  expect(rows).toContainEqual({ label: "Shell", values: ["~\\tools\\pwsh.exe"] })
  expect(rows).toContainEqual({ label: "Read/write", values: ["~\\project"] })
  expect(rows).toContainEqual({ label: "UI", values: ["windows allowed; clipboard none; input injection denied"] })
  const locked = sandboxRows(
    { enabled: true, policy: { ...container, ui: { disable: true, clipboard: "all", injection: true } }, problems: [] },
    format,
  )
  expect(locked).toContainEqual({ label: "UI", values: ["denied"] })
})

test("a sandboxed session marks the prompt and every command that ran in the microVM", async () => {
  await using state = await tmpdir()
  const session = {
    id: "ses_sandbox",
    title: "Sandbox fixture",
    projectID: "proj_test",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
  const tool = (id: string, command: string, metadata: Record<string, unknown>) => ({
    type: "tool",
    id,
    name: "shell",
    state: {
      status: "completed",
      input: { command },
      content: [{ type: "text", text: `${command} output` }],
      metadata,
    },
    time: { created: 1, completed: 2 },
  })
  const messages = [
    { id: "msg_user", type: "user", text: "Check the guest", time: { created: 0 } },
    {
      id: "msg_assistant",
      type: "assistant",
      agent: "build",
      model: { providerID: "test", id: "test" },
      content: [
        tool("call_guest", "uname -sr", { exit: 0, sandbox: "mxc" }),
        tool("call_host", "hostname", { exit: 0 }),
      ],
      time: { created: 1, completed: 2 },
    },
    {
      id: "msg_shell",
      type: "shell",
      shellID: "sh_guest",
      command: "id -u",
      status: "exited",
      exit: 0,
      output: { output: "0", cursor: 1, size: 1, truncated: false },
      sandbox: "mxc",
      time: { created: 3, completed: 4 },
    },
  ]
  const served = Promise.withResolvers<void>()
  const patches: unknown[] = []
  let enabled = true
  await using setup = await createAppFixture({
    state: state.path,
    height: 40,
    config: { animations: false, tabs: { mode: "off" }, session: { sidebar: "hide", verbosity: "medium" } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({ data: messages.toReversed(), cursor: {} })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === "/api/experimental/config" && request.method === "PATCH") {
        patches.push({ body: await request.json(), directory: url.searchParams.get("location[directory]") })
        enabled = false
        return new Response(null, { status: 204 })
      }
      if (url.pathname === "/api/experimental/sandbox") {
        served.resolve()
        return json({
          location: { directory },
          data: enabled ? { enabled: true, policy, problems: [] } : { enabled: false, problems: [] },
        })
      }
      return undefined
    },
  })

  await setup.ready
  await served.promise
  const frame = await setup.waitForFrame(
    (frame) => frame.includes("$ id -u") && frame.includes("hostname") && frame.includes("⊙ sandbox"),
  )
  // The guest tool call and the guest user command are badged; the host tool call is not.
  expect(frame.split("Sandboxed").length - 1).toBe(2)

  await setup.mockInput.typeText("/sandbox")
  setup.mockInput.pressEscape()
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("⊙ enabled") && frame.includes("Read/write"))
  setup.mockInput.pressKey("d")
  await setup.waitForFrame((frame) => frame.includes("⊙ disabled"))
  expect(patches).toEqual([{ body: { experimental: { sandbox: { enabled: false } } }, directory }])
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => frame.includes("$ id -u") && !frame.includes("⊙ sandbox"))
})
