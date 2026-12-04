import { expect } from "bun:test"
import { EnvironmentHost } from "@opencode/core/environment/host"
import { makeLocalDriver } from "@opencode/core/environment/index"
import { Workspace } from "@opencode/core/workspace"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import { Context, Effect } from "effect"
import fs from "node:fs/promises"
import path from "node:path"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { serveRoutes } from "./fixture/routes"

const authorization = `Basic ${btoa("opencode:secret")}`

// A workspace provider over a real directory: its home is `home`, and `broken` fails to connect.
const start = Effect.fnUntraced(function* () {
  const directory = (yield* tmpdirScoped("opencode-machine-workspace-")).path
  const home = path.join(directory, "home")
  yield* Effect.promise(async () => {
    await fs.mkdir(path.join(home, "dir", "sub"), { recursive: true })
    await fs.writeFile(path.join(home, "a.txt"), "hello workspace")
    await fs.writeFile(path.join(home, "dir", "b.txt"), "b")
  })
  const provider = (connect: WorkspaceDriver.Interface["connect"]) =>
    WorkspaceDriver.make({
      options: { home: Effect.succeed(home) },
      create: () => Effect.succeed({ binding: {} }),
      connect,
      suspendForIdle: () => Effect.void,
      destroy: () => Effect.void,
    })
  const server = yield* serveRoutes(
    {
      password: "secret",
      database: { path: ":memory:" },
      models: { fetch: false },
      config: {
        directory: path.join(directory, "config"),
        project: false,
        content: JSON.stringify({ experimental: { machines: true } }),
      },
      fs: { filewatcher: false },
    },
    [
      WorkspaceDriver.node.replace(
        WorkspaceDriver.registryNode({
          disk: provider(() => Effect.succeed(makeLocalDriver(EnvironmentHost.unavailableSpawner))),
          broken: provider(() => Effect.fail(new WorkspaceDriver.Error({ message: "sandbox is down" }))),
        }),
      ),
    ],
  )
  const workspaces = Context.get(server.context, Workspace.Service)
  const request = (action: "read" | "list", file: string, headers?: Record<string, string>) =>
    Effect.promise(() =>
      server.fetch(
        `http://opencode.local/api/experimental/machine/file/${action}?${new URLSearchParams({ path: file })}`,
        {
          headers: { authorization, ...headers },
        },
      ),
    )
  return { home, workspaces, request }
})

it.live("reads and lists a workspace's files through the machine file routes", () =>
  Effect.gen(function* () {
    const { home, workspaces, request } = yield* start()
    const id = yield* workspaces.create({ provider: "disk" })

    const read = yield* request("read", `${id}:${home}/a.txt`)
    expect(read.status).toBe(200)
    expect(yield* Effect.promise(() => read.text())).toBe("hello workspace")

    const ranged = yield* request("read", `${id}:~/a.txt`, { range: "bytes=6-14" })
    expect(ranged.status).toBe(206)
    expect(ranged.headers.get("content-range")).toBe("bytes 6-14/15")
    expect(yield* Effect.promise(() => ranged.text())).toBe("workspace")

    const list = yield* request("list", `${id}:~/dir`)
    expect(list.status).toBe(200)
    expect(yield* Effect.promise(() => list.json())).toEqual({
      data: [
        { path: `${id}:${home}/dir/sub`, type: "directory" },
        { path: `${id}:${home}/dir/b.txt`, type: "file" },
      ],
    })

    const missing = yield* request("read", `${id}:~/missing.txt`)
    expect(missing.status).toBe(404)
    expect(yield* Effect.promise(() => missing.json())).toMatchObject({ _tag: "FileNotFoundError" })
  }),
)

it.live("refuses unknown workspaces, relative paths and a provider that cannot connect with declared errors", () =>
  Effect.gen(function* () {
    const { workspaces, request } = yield* start()
    const respond = (action: "read" | "list", file: string) =>
      request(action, file).pipe(
        Effect.flatMap((response) =>
          Effect.promise(async () => ({ status: response.status, body: await response.json() })),
        ),
      )

    const unknown = yield* respond("read", "wrk_nope:/a.txt")
    expect(unknown.status).toBe(404)
    expect(unknown.body).toMatchObject({ _tag: "MachineNotFoundError", machine: "wrk_nope" })
    expect(unknown.body.message).toBe('No workspace named "wrk_nope".')

    const disk = yield* workspaces.create({ provider: "disk" })
    for (const file of [`${disk}:a.txt`, `${disk}:./a.txt`, `${disk}:C:\\a.txt`]) {
      const relative = yield* respond("read", file)
      expect(relative.status).toBe(400)
      expect(relative.body).toMatchObject({ _tag: "InvalidRequestError", field: "path" })
    }

    const broken = yield* workspaces.create({ provider: "broken" })
    for (const action of ["read", "list"] as const) {
      const down = yield* respond(action, `${broken}:~/a.txt`)
      expect(down.status).toBe(503)
      expect(down.body).toMatchObject({ _tag: "ServiceUnavailableError", service: broken })
      expect(down.body.message).toContain("sandbox is down")
    }
  }),
)
