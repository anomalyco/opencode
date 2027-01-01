import { expect } from "bun:test"
import { Automation } from "@opencode/core/automation"
import { Bus } from "@opencode/core/bus"
import { Credential } from "@opencode/core/credential"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Instance } from "@opencode/core/instance/service"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { AbsolutePath } from "@opencode/schema/schema"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Layer, Schedule } from "effect"
import { chmod, mkdir } from "node:fs/promises"
import path from "node:path"
import { offlineModels } from "./fixture/models"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { withEnv } from "./fixture/env"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const appLayer = AppNodeBuilder.build(
  LayerNode.group([Automation.node, Credential.node, Bus.node, Database.node, Instance.node, Session.node]),
  [
    offlineModels,
    PersistentPty.node.replace(disabledPersistentPtyLayer),
    SessionExecution.node.replace(
      Layer.mock(SessionExecution.Service, { wake: () => Effect.die("SSH actions must not wake a session") }),
    ),
  ],
)
const it = testEffect(appLayer.pipe(Layer.provide(Layer.succeed(Flag.Overrides, "agent_automations"))))
// The fake SSH executables are POSIX shell scripts; Windows has no equivalent PATH fixture here.
const posix = process.platform === "win32" ? it.live.skip : it.live

posix("runs SSH with a stored password and redacts the captured output", () =>
  withEnv(
    { PATH: undefined, SSH_CAPTURE: undefined, SSH_ARGS: undefined },
    () =>
      Effect.gen(function* () {
        const root = (yield* tmpdirScoped()).path
        const bin = path.join(root, "bin")
        yield* Effect.promise(() => mkdir(bin, { recursive: true }))
        const capture = path.join(root, "password")
        const args = path.join(root, "args")
        const write = async (name: string, contents: string) => {
          const file = path.join(bin, name)
          await Bun.write(file, contents)
          await chmod(file, 0o755)
        }
        yield* Effect.promise(() =>
          Promise.all([
            write(
              "sshpass",
              "#!/bin/sh\nif [ \"$1\" = \"-e\" ]; then shift; fi\nprintf '%s' \"$SSHPASS\" > \"$SSH_CAPTURE\"\nexec \"$@\"\n",
            ),
            write("ssh", "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$SSH_ARGS\"\nprintf 'remote:%s\\n' \"$SSHPASS\"\n"),
          ]),
        )
        return yield* withEnv(
          { PATH: `${bin}:${process.env.PATH ?? ""}`, SSH_CAPTURE: capture, SSH_ARGS: args },
          () =>
            Effect.gen(function* () {
              const directory = AbsolutePath.make(root)
              yield* Effect.promise(() =>
                Bun.write(path.join(root, "opencode.json"), JSON.stringify({ experimental: { agent_automations: true } })),
              )
              const sessions = yield* Session.Service
              const session = yield* sessions.create({
                location: { directory },
                permissions: [{ action: "shell", resource: "*", effect: "allow" }],
              })
              const credentials = yield* Credential.Service
              const name = Credential.SecretName.make("SSH_PASSWORD")
              yield* credentials.setSecret({ name, scope: "global", value: "super-secret" })
              const automations = yield* Automation.Service
              const created = yield* automations.create({
                name: "ssh test",
                sessionID: session.id,
                trigger: { type: "every", every: "1 hour" },
                action: { type: "ssh", target: "user@example.com", command: "printf remote", secret: name },
              })
              yield* automations.runNow(created.id)
              const ran = yield* automations
                .get(created.id)
                .pipe(
                  Effect.repeat({
                    until: (row) => row.running === undefined && row.lastOutput !== undefined,
                    schedule: Schedule.spaced("10 millis"),
                  }),
                  Effect.timeout("10 seconds"),
                )
              expect(ran).toMatchObject({ lastOutcome: "fired" })
              expect(ran.lastOutput).toContain("[REDACTED:SSH_PASSWORD]")
              expect(ran.lastOutput).not.toContain("super-secret")
              expect(yield* Effect.promise(() => Bun.file(capture).text())).toBe("super-secret")
              expect(yield* Effect.promise(() => Bun.file(args).text())).toContain("user@example.com")
            }),
        )
      }),
  ),
)
