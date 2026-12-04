import fs from "node:fs/promises"
import path from "node:path"
import { describe, expect } from "bun:test"
import { Effect, Layer, Schema, Stream } from "effect"
import { ChildProcess } from "effect/process"
import type { ChildProcessHandle, ChildProcessSpawner } from "effect/process/ChildProcessSpawner"
import { ConfigSandbox } from "@opencode/schema/config/sandbox"
import { MxcSandbox } from "@opencode/core/sandbox/mxc"
import { withEnv } from "./fixture/env"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const it = testEffect(Layer.empty)

const encoder = new TextEncoder()

// The sandbox only needs a launcher to hand the `wxc-exec` command to, so a plain object stands in for it.
function fakeLauncher(
  options: { readonly stdout?: string; readonly stderr?: string; readonly exitCode?: number } = {},
) {
  const commands: ChildProcess.Command[] = []
  const kills: Array<ChildProcess.KillOptions | undefined> = []
  const spawn = (command: ChildProcess.Command) => {
    commands.push(command)
    const handle = {
      pid: 4242,
      exitCode: Effect.succeed(options.exitCode ?? 0),
      isRunning: Effect.succeed(false),
      kill: (opts?: ChildProcess.KillOptions) => Effect.sync(() => void kills.push(opts)),
      stdin: undefined,
      stdout: Stream.make(encoder.encode(options.stdout ?? "")),
      stderr: Stream.make(encoder.encode(options.stderr ?? "")),
      all: Stream.make(encoder.encode(`${options.stdout ?? ""}${options.stderr ?? ""}`)),
      getInputFd: () => undefined,
      getOutputFd: () => Stream.empty,
      unref: Effect.succeed(Effect.void),
    } as unknown as ChildProcessHandle
    return Effect.succeed(handle)
  }
  return { launcher: { spawn } as unknown as ChildProcessSpawner["Service"], commands, kills }
}

const windows = process.platform === "win32"
const directory = windows ? "C:\\fake\\project" : "/fake/project"
const guestDirectory = windows ? "/mnt/c/fake/project" : directory

const baseConfig = (overrides: Record<string, unknown> = {}) =>
  ({
    backend: "mxc",
    image: "mcr.microsoft.com/azurelinux/base/core:3.0",
    ...overrides,
  }) as ConfigSandbox.Mxc

const processContainer = (shell: string, overrides: Record<string, unknown> = {}) =>
  Schema.decodeUnknownSync(ConfigSandbox.Mxc)({ backend: "mxc", containment: "processcontainer", shell, ...overrides })

const launched = (commands: ChildProcess.Command[]) => {
  const command = commands.at(-1)
  if (!command || command._tag !== "StandardCommand") throw new Error("expected a standard command")
  return command
}

const decodeRequest = (commands: ChildProcess.Command[]) => {
  const command = launched(commands)
  const index = command.args.indexOf("--config-base64")
  return JSON.parse(Buffer.from(String(command.args[index + 1]), "base64").toString("utf8"))
}

// Stages an empty launcher under MXC_BIN_DIR, and empty host shells for process containers, so every platform resolves
// them. The shells sit in a directory with a space, as under Program Files.
const withLauncher = <A, E, R>(
  body: (staged: { launcher: string; powershell: string; cmd: string }) => Effect.Effect<A, E, R>,
) =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const launcher = path.join(
      tmp.path,
      process.arch === "arm64" ? "arm64" : "x64",
      windows ? "wxc-exec.exe" : "wxc-exec",
    )
    const shells = path.join(tmp.path, "Host Shells")
    const powershell = path.join(shells, windows ? "powershell.exe" : "powershell")
    const cmd = path.join(shells, windows ? "cmd.exe" : "cmd")
    yield* Effect.promise(() => fs.mkdir(path.dirname(launcher), { recursive: true }))
    yield* Effect.promise(() => fs.mkdir(shells, { recursive: true }))
    yield* Effect.forEach([launcher, powershell, cmd], (file) => Effect.promise(() => fs.writeFile(file, "")))
    return yield* withEnv({ MXC_BIN_DIR: tmp.path }, () => body({ launcher, powershell, cmd }))
  }).pipe(Effect.scoped)

const run = (
  config: ConfigSandbox.Mxc,
  command: ChildProcess.Command,
  launcher: ChildProcessSpawner["Service"],
  dir = directory,
) =>
  MxcSandbox.spawner({ config, directory: dir, launcher }).pipe(
    Effect.flatMap((sandbox) => sandbox.spawn(command)),
    Effect.scoped,
  )

const spawnWith = (...input: Parameters<typeof run>) => withLauncher(() => run(...input))

describe("MxcSandbox", () => {
  describe("inspect", () => {
    it.live("reports the effective policy with its defaults and withholds environment values", () =>
      withLauncher(({ launcher }) =>
        Effect.sync(() => {
          const result = MxcSandbox.inspect({
            config: new ConfigSandbox.Mxc({ backend: "mxc", pass_env: ["PATH"], environment: { TOKEN: "secret" } }),
            directory,
          })
          expect(result).toEqual({
            policy: {
              backend: "mxc",
              containment: "microvm",
              image: "public.ecr.aws/docker/library/alpine:3",
              shell: "/bin/sh",
              mount: { host: path.resolve(directory), guest: guestDirectory },
              readonly_paths: [],
              denied_paths: [],
              pass_env: ["PATH"],
              environment: ["TOKEN"],
              network: {
                egress: { default: "deny", allow: [], deny: [] },
                ingress: { default: "deny", host_loopback: "deny" },
              },
              launcher,
            },
            problems: [],
          })
        }),
      ),
    )

    it.live("reports every problem that fails commands before launch", () =>
      withEnv({ MXC_BIN_DIR: path.join(directory, "missing") }, () =>
        Effect.sync(() => {
          const result = MxcSandbox.inspect({
            config: baseConfig({ mount: path.join("..", "outside"), image: " " }),
            directory,
          })
          expect(result.policy.launcher).toBeUndefined()
          expect(result.problems).toEqual([
            expect.stringContaining("must contain the active directory"),
            "experimental.sandbox.image must not be blank",
            expect.stringContaining("MXC_BIN_DIR is set but"),
          ])
        }),
      ),
    )

    it.live("reports a process container's host-path policy with window access allowed by default", () =>
      withLauncher(({ launcher, powershell }) =>
        Effect.sync(() => {
          const result = MxcSandbox.inspect({
            config: processContainer(powershell, { pass_env: ["PATH"], environment: { TOKEN: "secret" } }),
            directory,
          })
          expect(result).toEqual({
            policy: {
              backend: "mxc",
              containment: "processcontainer",
              shell: powershell,
              mount: { host: path.resolve(directory), guest: path.resolve(directory) },
              readonly_paths: [],
              denied_paths: [],
              pass_env: ["PATH"],
              environment: ["TOKEN"],
              network: {
                egress: { default: "deny", allow: [], deny: [] },
                ingress: { default: "deny", host_loopback: "deny" },
              },
              ui: { disable: false, clipboard: "none", injection: false },
              launcher,
            },
            problems: [],
          })
        }),
      ),
    )

    it.live("reports settings that the selected containment cannot apply", () =>
      withLauncher(() =>
        Effect.sync(() => {
          expect(MxcSandbox.inspect({ config: baseConfig({ ui: { disable: true } }), directory }).problems).toEqual([
            "experimental.sandbox.ui applies only to processcontainer containment",
          ])
          const missing = path.resolve(directory, "missing", "pwsh.exe")
          expect(
            MxcSandbox.inspect({
              config: processContainer(missing, { image: "docker.io/library/alpine:3" }),
              directory,
            }).problems,
          ).toEqual([
            "experimental.sandbox.image applies only to microvm containment",
            `MXC processcontainer shell not found: ${missing}`,
          ])
        }),
      ),
    )
  })

  describe("shell", () => {
    it.live("defaults a process container to Windows PowerShell and a microVM to the guest's /bin/sh", () =>
      Effect.sync(() => {
        expect(MxcSandbox.shell(new ConfigSandbox.Mxc({ backend: "mxc", containment: "processcontainer" }))).toMatch(
          /[\\/]System32[\\/]WindowsPowerShell[\\/]v1\.0[\\/]powershell\.exe$/i,
        )
        expect(MxcSandbox.shell(new ConfigSandbox.Mxc({ backend: "mxc" }))).toBe("/bin/sh")
      }),
    )
  })

  describe("launcher", () => {
    it.live("opts microVM requests into experimental backends and forwards process-control options", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(
          baseConfig(),
          ChildProcess.make("echo", ["hi"], { detached: true, killSignal: "SIGINT", forceKillAfter: "3 seconds" }),
          launcher,
        )

        const command = launched(commands)
        expect(path.basename(command.command).replace(/\.exe$/, "")).toBe("wxc-exec")
        expect(command.args.slice(0, 2)).toEqual(["--experimental", "--config-base64"])
        expect(command.options).toMatchObject({
          stdin: "ignore",
          detached: true,
          killSignal: "SIGINT",
          forceKillAfter: "3 seconds",
        })
        // A launcher from MXC_BIN_DIR finds the NVX runtime beside itself.
        expect(command.options.env).toBeUndefined()
      }),
    )

    it.live("returns the launcher's pid, exit code, and output streams", () =>
      withLauncher(() =>
        Effect.gen(function* () {
          const { launcher } = fakeLauncher({ exitCode: 5, stdout: "out-chunk", stderr: "err-chunk" })
          const sandbox = yield* MxcSandbox.spawner({ config: baseConfig(), directory, launcher })
          const result = yield* Effect.scoped(
            Effect.gen(function* () {
              const handle = yield* sandbox.spawn(ChildProcess.make("echo", ["hi"], {}))
              return {
                pid: Number(handle.pid),
                exitCode: Number(yield* handle.exitCode),
                all: new TextDecoder().decode((yield* Stream.runCollect(handle.all))[0]),
              }
            }),
          )
          expect(result).toEqual({ pid: 4242, exitCode: 5, all: "out-chunkerr-chunk" })
        }),
      ),
    )

    it.live("stops a command by killing its launcher", () =>
      withLauncher(() =>
        Effect.gen(function* () {
          const { launcher, kills } = fakeLauncher()
          const sandbox = yield* MxcSandbox.spawner({ config: baseConfig(), directory, launcher })
          yield* Effect.scoped(
            sandbox
              .spawn(ChildProcess.make("sleep", ["600"], {}))
              .pipe(Effect.flatMap((handle) => handle.kill({ forceKillAfter: "3 seconds" }))),
          )
          expect(kills).toEqual([{ forceKillAfter: "3 seconds" }])
        }),
      ),
    )

    // The SDK bundles `wxc-exec` for Windows only, and its NVX runtime package installs only on x64.
    if (windows && process.arch === "x64") {
      it.live("runs the SDK's launcher and points it at the installed NVX runtime", () =>
        withEnv({ MXC_BIN_DIR: undefined, ACI_EDGE_SANDBOXES_AGENT_ARTIFACTS_DIR: undefined }, () =>
          Effect.gen(function* () {
            const { launcher, commands } = fakeLauncher()
            yield* run(baseConfig(), ChildProcess.make("true", [], {}), launcher)
            const command = launched(commands)
            expect(command.command).toMatch(/[\\/]@microsoft[\\/]mxc-sdk[\\/]bin[\\/]x64[\\/]wxc-exec\.exe$/)
            expect(command.options.extendEnv).toBe(true)
            const runtime = command.options.env?.ACI_EDGE_SANDBOXES_AGENT_ARTIFACTS_DIR
            expect(runtime).toMatch(/[\\/]@microsoft[\\/]mxc-sdk-nvx-runtime-win32-x64[\\/]aci-edge-sandboxes$/)
            expect(yield* Effect.promise(() => fs.stat(String(runtime)).then((stat) => stat.isDirectory()))).toBe(true)
          }),
        ),
      )

      it.live("leaves a configured NVX runtime alone and passes process containers none", () =>
        withEnv({ MXC_BIN_DIR: undefined, ACI_EDGE_SANDBOXES_AGENT_ARTIFACTS_DIR: "C:\\nvx" }, () =>
          Effect.gen(function* () {
            const { launcher, commands } = fakeLauncher()
            yield* run(baseConfig(), ChildProcess.make("true", [], {}), launcher)
            expect(launched(commands).options.env).toBeUndefined()
            yield* withEnv({ ACI_EDGE_SANDBOXES_AGENT_ARTIFACTS_DIR: undefined }, () =>
              run(
                new ConfigSandbox.Mxc({ backend: "mxc", containment: "processcontainer" }),
                ChildProcess.make("Get-Date", [], {}),
                launcher,
              ),
            )
            expect(launched(commands).options.env).toBeUndefined()
          }),
        ),
      )
    }
  })

  describe("request construction", () => {
    it.live("builds the microvm request with image, guest cwd mapping, and the fixed wire timeout", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(baseConfig(), ChildProcess.make("echo", ["hello world"], {}), launcher)

        const request = decodeRequest(commands)
        expect(request.version).toBe("1.1.0-alpha")
        expect(request.containment).toBe("microvm")
        expect(request.microvm.image).toBe("mcr.microsoft.com/azurelinux/base/core:3.0")
        expect(request.process.commandLine).toBe("echo 'hello world'")
        expect(request.process.cwd).toBe(guestDirectory)
        expect(request.process.timeout).toBe(MxcSandbox.WIRE_TIMEOUT_MS)
        expect(request.filesystem.readwritePaths).toEqual([path.resolve(directory)])
        expect(request.network.egress.default).toBe("deny")
        expect(request.network.ingress).toEqual({ default: "deny", hostLoopback: "deny" })
        expect(request.lifecycle).toEqual({ destroyOnExit: true, preservePolicy: false })
      }),
    )

    it.live("falls back to the default image when none is configured", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(new ConfigSandbox.Mxc({ backend: "mxc" }), ChildProcess.make("true", [], {}), launcher)
        expect(decodeRequest(commands).microvm.image).toBe("public.ecr.aws/docker/library/alpine:3")
      }),
    )

    it.live("passes command lines for the guest's default shell through unmodified", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(baseConfig(), ChildProcess.make("echo hi && echo there", [], { shell: "/bin/sh" }), launcher)
        expect(decodeRequest(commands).process.commandLine).toBe("echo hi && echo there")
      }),
    )

    it.live("runs command lines with another configured guest shell", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(baseConfig(), ChildProcess.make("echo it's", [], { shell: "/bin/bash" }), launcher)
        expect(decodeRequest(commands).process.commandLine).toBe(String.raw`/bin/bash -c 'echo it'\''s'`)
      }),
    )

    it.live("quotes argv into a POSIX command line when no shell is requested", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(
          baseConfig(),
          ChildProcess.make("cmd", ["simple", "with space", "with'quote", ""], {}),
          launcher,
        )
        expect(decodeRequest(commands).process.commandLine).toBe("cmd simple 'with space' 'with'\\''quote' ''")
      }),
    )

    it.live("maps pass_env and environment into process.env with inheritDefaultEnv", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(
          baseConfig({ pass_env: ["FOO"], environment: { BAR: "baz" } }),
          ChildProcess.make("echo", ["hi"], { env: { FOO: "val1", OTHER: "hidden" }, extendEnv: false }),
          launcher,
        )
        const request = decodeRequest(commands)
        expect(request.process.inheritDefaultEnv).toBe(true)
        expect(request.process.env).toEqual(["FOO=val1", "BAR=baz"])
      }),
    )

    it.live("passes the variables opencode sets for agent commands without passing other host variables", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(
          baseConfig(),
          ChildProcess.make("echo", ["hi"], {
            env: { AGENT: "1", AI_AGENT: "opencode", OPENCODE: "1", OPENCODE_SESSION_ID: "ses_1", TOKEN: "secret" },
            extendEnv: false,
          }),
          launcher,
        )
        expect(decodeRequest(commands).process.env).toEqual([
          "AGENT=1",
          "AI_AGENT=opencode",
          "OPENCODE=1",
          "OPENCODE_SESSION_ID=ses_1",
        ])
      }),
    )

    it.live("omits process.env when nothing is passed or set", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(baseConfig(), ChildProcess.make("echo", ["hi"], { env: {}, extendEnv: false }), launcher)
        const request = decodeRequest(commands)
        expect(request.process.env).toBeUndefined()
        expect(request.process.inheritDefaultEnv).toBeUndefined()
      }),
    )

    it.live("includes readonly_paths and denied_paths in the filesystem section", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(
          baseConfig({ readonly_paths: ["/ro"], denied_paths: ["/deny"] }),
          ChildProcess.make("echo", ["hi"], {}),
          launcher,
        )
        const request = decodeRequest(commands)
        expect(request.filesystem.readonlyPaths).toEqual(["/ro"])
        expect(request.filesystem.deniedPaths).toEqual(["/deny"])
      }),
    )

    it.live("maps network egress/ingress overrides onto the wire shape", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        yield* spawnWith(
          baseConfig({
            network: {
              egress: {
                default: "allow",
                allow: [
                  {
                    to: [{ cidr: "10.0.0.0/8", except: ["10.0.0.1/32"] }],
                    ports: [{ port: 443, protocol: "tcp" }],
                  },
                ],
              },
              ingress: { default: "allow", host_loopback: "allow" },
            },
          }),
          ChildProcess.make("echo", ["hi"], {}),
          launcher,
        )
        const request = decodeRequest(commands)
        expect(request.network.egress.default).toBe("allow")
        expect(request.network.egress.allow[0].to[0]).toEqual({ cidr: "10.0.0.0/8", except: ["10.0.0.1/32"] })
        expect(request.network.egress.allow[0].ports[0]).toEqual({ port: 443, protocol: "tcp" })
        expect(request.network.ingress).toEqual({ default: "allow", hostLoopback: "allow" })
      }),
    )

    if (windows)
      it.live("maps a non-C: Windows drive to its lowercase /mnt/<drive> guest path", () =>
        Effect.gen(function* () {
          const { launcher, commands } = fakeLauncher()
          yield* spawnWith(baseConfig(), ChildProcess.make("echo", ["hi"], {}), launcher, "D:\\sandbox\\work")
          expect(decodeRequest(commands).process.cwd).toBe("/mnt/d/sandbox/work")
        }),
      )

    if (windows)
      it.live("passes a host environment variable whatever the case of its name", () =>
        Effect.gen(function* () {
          const { launcher, commands } = fakeLauncher()
          yield* spawnWith(
            baseConfig({ pass_env: ["PATH"] }),
            ChildProcess.make("echo", ["hi"], { env: { Path: "C:\\tools" }, extendEnv: false }),
            launcher,
          )
          expect(decodeRequest(commands).process.env).toEqual(["PATH=C:\\tools"])
        }),
      )

    it.live("builds a process container request on the stable contract with host paths and no wire timeout", () =>
      withLauncher(({ powershell }) =>
        Effect.gen(function* () {
          const { launcher, commands } = fakeLauncher()
          yield* run(
            processContainer(powershell),
            ChildProcess.make("Get-Content 'a b.txt'", [], { shell: powershell, env: {}, extendEnv: false }),
            launcher,
          )

          // ProcessContainer is generally available, so the launcher needs no opt-in to experimental backends.
          expect(launched(commands).args[0]).toBe("--config-base64")
          expect(launched(commands).options.stdin).toBe("ignore")
          expect(decodeRequest(commands)).toEqual({
            version: "1.0.0",
            containment: "processcontainer",
            process: {
              commandLine: `"${powershell}" -NoLogo -NoProfile -NonInteractive -Command "Get-Content 'a b.txt'"`,
              cwd: path.resolve(directory),
              timeout: 0,
            },
            filesystem: { readwritePaths: [path.resolve(directory)] },
            network: { egress: { default: "deny" }, ingress: { default: "deny", hostLoopback: "deny" } },
            lifecycle: { destroyOnExit: true, preservePolicy: false },
            ui: { disable: false, clipboard: "none", injection: false },
          })
        }),
      ),
    )

    it.live("quotes process container command lines the way the C runtime parses them back", () =>
      withLauncher(({ powershell }) =>
        Effect.gen(function* () {
          const { launcher, commands } = fakeLauncher()
          yield* run(
            processContainer(powershell),
            ChildProcess.make('echo "a\\" b"', [], { shell: powershell }),
            launcher,
          )
          expect(decodeRequest(commands).process.commandLine).toBe(
            `"${powershell}" -NoLogo -NoProfile -NonInteractive -Command ${String.raw`"echo \"a\\\" b\""`}`,
          )
          yield* run(
            processContainer(powershell),
            ChildProcess.make("tool.exe", ["simple", "with space", 'say "hi"', "dir\\", "trailing dir\\", ""], {}),
            launcher,
          )
          expect(decodeRequest(commands).process.commandLine).toBe(
            String.raw`tool.exe simple "with space" "say \"hi\"" dir\ "trailing dir\\" ""`,
          )
        }),
      ),
    )

    it.live("hands cmd.exe its command verbatim between the quotes that /s strips", () =>
      withLauncher(({ cmd }) =>
        Effect.gen(function* () {
          const { launcher, commands } = fakeLauncher()
          yield* run(processContainer(cmd), ChildProcess.make('echo "hi" & ver', [], { shell: cmd }), launcher)
          expect(decodeRequest(commands).process.commandLine).toBe(`"${cmd}" /d /s /c "echo "hi" & ver"`)
        }),
      ),
    )

    it.live("sends the configured UI policy over the defaults", () =>
      withLauncher(({ powershell }) =>
        Effect.gen(function* () {
          const { launcher, commands } = fakeLauncher()
          const command = ChildProcess.make("Get-Date", [], { shell: powershell })
          yield* run(processContainer(powershell, { ui: { disable: true } }), command, launcher)
          expect(decodeRequest(commands).ui).toEqual({ disable: true, clipboard: "none", injection: false })
          yield* run(processContainer(powershell, { ui: { clipboard: "read", injection: true } }), command, launcher)
          expect(decodeRequest(commands).ui).toEqual({ disable: false, clipboard: "read", injection: true })
        }),
      ),
    )
  })

  describe("validation", () => {
    it.live("rejects a process container shell that does not exist without launching", () =>
      withLauncher(() =>
        Effect.gen(function* () {
          const { launcher, commands } = fakeLauncher()
          const error = yield* run(
            processContainer("no-such-shell-for-mxc"),
            ChildProcess.make("Get-Date", [], {}),
            launcher,
          ).pipe(Effect.flip)
          expect(error.message).toContain("MXC processcontainer shell not found: no-such-shell-for-mxc")
          expect(commands).toEqual([])
        }),
      ),
    )

    it.live("rejects a mount that does not contain the active directory", () =>
      Effect.gen(function* () {
        const { launcher } = fakeLauncher()
        const error = yield* MxcSandbox.spawner({
          config: baseConfig({ mount: path.join("..", "outside") }),
          directory,
          launcher,
        }).pipe(Effect.flip)
        expect(error.message).toContain("must contain the active directory")
      }),
    )

    it.live("rejects a blank image", () =>
      withLauncher(() =>
        Effect.gen(function* () {
          const { launcher } = fakeLauncher()
          const error = yield* MxcSandbox.spawner({ config: baseConfig({ image: " " }), directory, launcher }).pipe(
            Effect.flip,
          )
          expect(error.message).toContain("experimental.sandbox.image must not be blank")
        }),
      ),
    )

    it.live("rejects piped commands", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        const piped = { _tag: "PipedCommand" } as unknown as ChildProcess.Command
        const error = yield* spawnWith(baseConfig(), piped, launcher).pipe(Effect.flip)
        expect(error.message).toContain("piped commands are unsupported by MXC")
        expect(commands).toEqual([])
      }),
    )

    it.live("rejects additional file descriptors", () =>
      Effect.gen(function* () {
        const { launcher } = fakeLauncher()
        const command = ChildProcess.make("echo", ["hi"], { additionalFds: { fd3: { type: "output" } } })
        const error = yield* spawnWith(baseConfig(), command, launcher).pipe(Effect.flip)
        expect(error.message).toContain("additional file descriptors are unsupported by MXC")
      }),
    )

    it.live("rejects stdin configurations other than ignore", () =>
      Effect.gen(function* () {
        const { launcher } = fakeLauncher()
        const error = yield* spawnWith(
          baseConfig(),
          ChildProcess.make("echo", ["hi"], { stdin: "pipe" }),
          launcher,
        ).pipe(Effect.flip)
        expect(error.message).toContain("stdin is unsupported by the MXC one-shot exec contract")
      }),
    )

    it.live("rejects a working directory outside the configured mount without launching", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        const command = ChildProcess.make("echo", ["hi"], { cwd: path.resolve(directory, "..", "outside") })
        const error = yield* spawnWith(baseConfig(), command, launcher).pipe(Effect.flip)
        expect(error.message).toContain("is outside the configured mount")
        expect(commands).toEqual([])
      }),
    )

    it.live("rejects an invalid environment variable name without launching", () =>
      Effect.gen(function* () {
        const { launcher, commands } = fakeLauncher()
        const error = yield* spawnWith(
          baseConfig({ environment: { "BAD-NAME": "x" } }),
          ChildProcess.make("echo", ["hi"], {}),
          launcher,
        ).pipe(Effect.flip)
        expect(error.message).toContain("Invalid MXC environment variable name")
        expect(commands).toEqual([])
      }),
    )
  })
})
