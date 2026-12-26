import { describe, expect, test } from "bun:test"
import path from "path"
import { Cause, Clock, Context, Deferred, Duration, Effect, Exit, Fiber, Layer, Scope, Stream } from "effect"
import { TestClock } from "effect/testing"
import { Credential } from "@opencode/core/credential"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Node, makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Integration } from "@opencode/core/integration"
import { State } from "@opencode/core/state"
import { withEnv } from "./fixture/env"
import { tmpdirScoped } from "./fixture/tmpdir"
import { trackSleeps } from "./lib/clock"
import { eventually } from "./lib/eventually"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(LayerNode.group([Integration.node, Credential.node, Bus.node])))
const failingCredentialNode = makeGlobalNode({
  service: Credential.Service,
  layer: Layer.succeed(
    Credential.Service,
    Credential.Service.of({
      refresh: () => Effect.die("unused Credential.refresh"),
      all: () => Effect.succeed([]),
      list: () => Effect.succeed([]),
      get: () => Effect.undefined,
      create: () => Effect.die(new Error("credential persistence failed")),
      activate: () => Effect.void,
      update: () => Effect.void,
      remove: () => Effect.void,
    }),
  ),
  deps: [],
})
const failingIt = testEffect(
  AppNodeBuilder.build(LayerNode.group([Integration.node, Bus.node]), [Credential.node.replace(failingCredentialNode)]),
)

describe("Integration", () => {
  it.effect("registers integrations through the editor", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const scope = yield* Scope.fork(yield* Scope.Scope)
      const openai = Integration.ID.make("openai")

      yield* integrations
        .transform((editor) =>
          editor.update(openai, (integration) => {
            integration.name = "OpenAI"
            integration.metadata = { source: "plugin", featured: true }
          }),
        )
        .pipe(Scope.provide(scope))
      expect(yield* integrations.get(openai)).toEqual(
        Integration.Info.make({
          id: openai,
          name: "OpenAI",
          metadata: { source: "plugin", featured: true },
          methods: [],
          connections: [],
        }),
      )

      yield* Scope.close(scope, Exit.void)
      expect(yield* integrations.get(openai)).toBeUndefined()
    }),
  )

  it.effect("reveals the previous registration when an override closes", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const id = Integration.ID.make("openai")
      const first = yield* Scope.fork(yield* Scope.Scope)
      const second = yield* Scope.fork(yield* Scope.Scope)

      yield* integrations
        .transform((editor) => editor.update(id, (integration) => (integration.name = "OpenAI")))
        .pipe(Scope.provide(first))
      yield* integrations
        .transform((editor) => editor.update(id, (integration) => (integration.name = "OpenAI Override")))
        .pipe(Scope.provide(second))
      expect((yield* integrations.get(id))?.name).toBe("OpenAI Override")

      yield* Scope.close(second, Exit.void)
      expect((yield* integrations.get(id))?.name).toBe("OpenAI")
      expect((yield* integrations.list()).map((integration) => integration.id)).toEqual([id])
    }),
  )

  it.effect("registers and overrides methods independently", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const integrationID = Integration.ID.make("openai")
      const methodID = Integration.MethodID.make("chatgpt")
      const first = yield* Scope.fork(yield* Scope.Scope)
      const second = yield* Scope.fork(yield* Scope.Scope)
      const authorize = () =>
        Effect.succeed({
          mode: "auto" as const,
          url: "https://example.com/authorize",
          instructions: "Sign in",
          callback: Effect.never,
        })

      yield* integrations
        .transform((editor) =>
          editor.method.update({
            integrationID,
            method: { id: methodID, type: "oauth", label: "ChatGPT" },
            authorize,
          }),
        )
        .pipe(Scope.provide(first))
      yield* integrations
        .transform((editor) => {
          expect(editor.get(integrationID)).toEqual({ id: integrationID, name: "openai" })
          expect(editor.list()).toEqual([{ id: integrationID, name: "openai" }])
          expect(editor.method.list(integrationID)).toEqual([
            expect.objectContaining({ id: methodID, label: "ChatGPT" }),
          ])
          editor.method.update({
            integrationID,
            method: { id: methodID, type: "oauth", label: "ChatGPT Override" },
            authorize,
          })
        })
        .pipe(Scope.provide(second))

      expect((yield* integrations.get(integrationID))?.name).toBe("openai")
      expect((yield* integrations.get(integrationID))?.methods[0]).toMatchObject({ label: "ChatGPT Override" })

      yield* Scope.close(second, Exit.void)
      expect((yield* integrations.get(integrationID))?.methods[0]).toMatchObject({ label: "ChatGPT" })
      expect((yield* integrations.get(integrationID))?.methods).toEqual([expect.objectContaining({ id: methodID })])
    }),
  )

  it.effect("connects with a key and stores the credential", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const bus = yield* Bus.Service
      const integrationID = Integration.ID.make("openai")
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: {
            type: "key",
            label: "API key",
            form: [{ type: "string", key: "accountId", title: "Account ID", required: true }],
          },
        }),
      )
      const created = yield* bus
        .subscribe([Credential.Event.Updated, Credential.Event.Switched])
        .pipe(Stream.take(2), Stream.runCollect, Effect.forkScoped)
      yield* Effect.yieldNow

      expect(
        yield* integrations.connection.key({ integrationID, key: "secret" }).pipe(
          Effect.flip,
          Effect.map((error) => error.cause),
        ),
      ).toEqual(expect.objectContaining({ message: "Missing required form field: accountId" }))

      yield* integrations.connection.key({
        integrationID,
        key: "secret",
        answer: { accountId: "account" },
        label: "Work",
      })

      const stored = yield* credentials.list(integrationID)
      expect(stored).toEqual([
        expect.objectContaining({
          integrationID,
          label: "Work",
          value: Credential.Key.make({ type: "key", key: "secret", metadata: { accountId: "account" } }),
        }),
      ])
      expect((yield* Fiber.join(created)).map((event) => ({ type: event.type, data: event.data }))).toEqual([
        { type: Credential.Event.Updated.type, data: { integrationID, credentialID: stored[0]?.id } },
        { type: Credential.Event.Switched.type, data: { credentialID: stored[0]?.id, integrationID } },
      ])
    }),
  )

  it.effect("names unlabeled credentials after the integration", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("openai")
      yield* integrations.transform((editor) => {
        editor.update(integrationID, (integration) => (integration.name = "OpenAI"))
        editor.method.update({ integrationID, method: { type: "key", label: "API key" } })
      })

      yield* integrations.connection.key({ integrationID, key: "first" })
      yield* integrations.connection.key({ integrationID, key: "second" })
      yield* integrations.connection.key({ integrationID, key: "work", label: "Work" })
      yield* integrations.connection.key({ integrationID, key: "third" })

      expect((yield* credentials.list(integrationID)).map((credential) => credential.label)).toEqual([
        "OpenAI",
        "OpenAI 2",
        "Work",
        "OpenAI 3",
      ])
    }),
  )

  it.live("runs command authentication and stores the final output line", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("company")
      const methodID = Integration.MethodID.make("login")
      // The command prints its secret only after the test has seen it pending, however slow the machine is.
      const release = path.join((yield* tmpdirScoped()).path, "release")
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: {
            id: methodID,
            type: "command",
            label: "Log in",
            command: [
              process.execPath,
              "-e",
              `console.error("https://example.com/login"); while (!(await Bun.file(${JSON.stringify(release)}).exists())) await Bun.sleep(10); console.log("secret")`,
            ],
          },
        }),
      )

      const attempt = yield* integrations.command.connect({ integrationID, methodID, label: "Work" })
      const pending = yield* eventually(
        integrations.command.status({ integrationID, attemptID: attempt.attemptID }),
        (status) => status.status === "pending" && status.message?.includes("https://example.com/login") === true,
      )
      expect(pending).toMatchObject({ status: "pending", message: "https://example.com/login\n" })
      yield* Effect.promise(() => Bun.write(release, ""))

      expect(
        yield* eventually(
          integrations.command.status({ integrationID, attemptID: attempt.attemptID }),
          (status) => status.status === "complete",
        ),
      ).toEqual({ status: "complete", time: attempt.time })
      expect(yield* credentials.list(integrationID)).toEqual([
        expect.objectContaining({
          integrationID,
          label: "Work",
          value: Credential.Key.make({ type: "key", key: "secret" }),
        }),
      ])
    }),
  )

  it.effect("completes code OAuth once and stores the credential", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("openai")
      const methodID = Integration.MethodID.make("chatgpt")
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "ChatGPT" },
          authorize: () =>
            Effect.succeed({
              mode: "code" as const,
              url: "https://example.com/authorize",
              instructions: "Paste the code",
              callback: (code: string) =>
                Effect.succeed(
                  Credential.OAuth.make({
                    type: "oauth",
                    methodID,
                    access: "access",
                    refresh: "refresh",
                    expires: 1,
                    metadata: { code },
                  }),
                ),
            }),
        }),
      )

      const attempt = yield* integrations.oauth.connect({
        integrationID,
        methodID,
        label: "Personal",
      })
      expect(attempt.mode).toBe("code")
      yield* integrations.oauth.complete({ integrationID, attemptID: attempt.attemptID, code: "1234" })

      expect((yield* credentials.list(integrationID))[0]).toEqual(
        expect.objectContaining({
          integrationID,
          label: "Personal",
          value: Credential.OAuth.make({
            type: "oauth",
            methodID,
            access: "access",
            refresh: "refresh",
            expires: 1,
            metadata: { code: "1234" },
          }),
        }),
      )
    }),
  )

  it.effect("revokes an OAuth credential before removing it, even when revocation fails", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("openai")
      const methodID = Integration.MethodID.make("chatgpt")
      const revoked = new Array<string>()
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "ChatGPT" },
          authorize: () => Effect.die("unused authorize"),
          revoke: (credential) =>
            Effect.sync(() => revoked.push(credential.refresh)).pipe(
              Effect.andThen(credential.refresh === "broken" ? Effect.fail(new Error("offline")) : Effect.void),
            ),
        }),
      )
      const create = (refresh: string) =>
        credentials.create({
          integrationID,
          value: Credential.OAuth.make({ type: "oauth", methodID, access: "access", refresh, expires: 1 }),
        })
      const working = yield* create("working")
      const broken = yield* create("broken")
      const key = yield* credentials.create({
        integrationID,
        value: Credential.Key.make({ type: "key", key: "sk-test" }),
      })

      yield* integrations.connection.remove(working.id)
      yield* integrations.connection.remove(broken.id)
      yield* integrations.connection.remove(key.id)

      expect(revoked).toEqual(["working", "broken"])
      expect(yield* credentials.list(integrationID)).toEqual([])
    }),
  )

  it.effect("keeps code attempts open when the code is missing and closes them on cancel", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("openai")
      const methodID = Integration.MethodID.make("chatgpt")
      let closed = false
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "ChatGPT" },
          authorize: () =>
            Effect.addFinalizer(() => Effect.sync(() => (closed = true))).pipe(
              Effect.as({
                mode: "code" as const,
                url: "https://example.com/authorize",
                instructions: "Paste the code",
                callback: () => Effect.die("unexpected callback"),
              }),
            ),
        }),
      )

      const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
      expect(
        yield* integrations.oauth.complete({ integrationID, attemptID: attempt.attemptID }).pipe(Effect.flip),
      ).toBeInstanceOf(Integration.CodeRequiredError)
      expect(closed).toBe(false)
      yield* integrations.oauth.cancel({
        integrationID: Integration.ID.make("other"),
        attemptID: attempt.attemptID,
      })
      expect(closed).toBe(false)
      yield* integrations.oauth.cancel({ integrationID, attemptID: attempt.attemptID })
      expect(closed).toBe(true)
      expect(yield* credentials.list(integrationID)).toEqual([])
    }),
  )

  it.effect("completes auto OAuth in the background", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("openai")
      const methodID = Integration.MethodID.make("browser")
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "Browser" },
          authorize: () =>
            Effect.succeed({
              mode: "auto" as const,
              url: "https://example.com/authorize",
              instructions: "Sign in",
              callback: Effect.succeed(
                Credential.OAuth.make({ type: "oauth", methodID, access: "access", refresh: "refresh", expires: 1 }),
              ),
            }),
        }),
      )

      const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
      yield* Effect.yieldNow
      expect(yield* integrations.oauth.status({ integrationID, attemptID: attempt.attemptID })).toEqual({
        status: "complete",
        time: attempt.time,
      })
      expect(yield* credentials.list(integrationID)).toHaveLength(1)
    }),
  )

  it.effect("replaces a credential a refused refresh invalidated with the next sign-in, keeping its name", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("mcp_docs")
      const methodID = Integration.MethodID.make("oauth")
      const signedIn = Credential.OAuth.make({
        type: "oauth",
        methodID,
        access: "access",
        refresh: "refresh",
        expires: 1,
      })
      const other = yield* credentials.create({ integrationID, label: "Production", value: signedIn })
      const refused = yield* credentials.create({
        integrationID,
        label: "Personal",
        value: Credential.invalidated(signedIn),
      })
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "Browser" },
          authorize: () =>
            Effect.succeed({
              mode: "auto" as const,
              url: "https://example.com/authorize",
              instructions: "Sign in",
              callback: Effect.succeed(signedIn),
            }),
        }),
      )

      yield* integrations.oauth.connect({ integrationID, methodID })
      yield* Effect.yieldNow
      const saved = yield* credentials.list(integrationID)
      expect(saved.map((credential) => credential.label)).toEqual(["Production", "Personal"])
      expect(saved.map((credential) => credential.id)).not.toContain(refused.id)
      expect(saved[0]?.id).toBe(other.id)
      expect(saved.some((credential) => Credential.isInvalidated(credential.value))).toBe(false)
    }),
  )

  failingIt.effect("fails the attempt when credential persistence fails", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const integrationID = Integration.ID.make("openai")
      const methodID = Integration.MethodID.make("chatgpt")
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "ChatGPT" },
          authorize: () =>
            Effect.succeed({
              mode: "code" as const,
              url: "https://example.com/authorize",
              instructions: "Paste the code",
              callback: () =>
                Effect.succeed(
                  Credential.OAuth.make({
                    type: "oauth",
                    methodID,
                    access: "access",
                    refresh: "refresh",
                    expires: 1,
                  }),
                ),
            }),
        }),
      )

      const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
      const exit = yield* integrations.oauth
        .complete({ integrationID, attemptID: attempt.attemptID, code: "1234" })
        .pipe(Effect.exit)
      expect(Exit.isFailure(exit) && Cause.hasDies(exit.cause)).toBe(true)
      expect(yield* integrations.oauth.status({ integrationID, attemptID: attempt.attemptID })).toEqual({
        status: "failed",
        message: "credential persistence failed",
        time: attempt.time,
      })
    }),
  )

  it.effect("fails and closes OAuth attempts when a pending transform throws during persistence", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("replay-fixture")
      const methodID = Integration.MethodID.make("code")
      let closed = false
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "Fixture" },
          authorize: () =>
            Effect.addFinalizer(() => Effect.sync(() => (closed = true))).pipe(
              Effect.as({
                mode: "code" as const,
                url: "https://example.com/authorize",
                instructions: "Enter the fixture code",
                callback: () =>
                  Effect.succeed(
                    Credential.OAuth.make({
                      type: "oauth",
                      methodID,
                      access: "fixture-access",
                      refresh: "fixture-refresh",
                      expires: 1,
                    }),
                  ),
              }),
            ),
        }),
      )
      const attempt = yield* integrations.oauth.connect({ integrationID, methodID })

      yield* State.batch(
        Effect.gen(function* () {
          const failure = new Error("integration transform failed")
          yield* integrations.transform(() => {
            throw failure
          })
          const exit = yield* integrations.oauth
            .complete({ integrationID, attemptID: attempt.attemptID, code: "fixture-code" })
            .pipe(Effect.exit)

          expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toBe(failure)
          expect(yield* integrations.oauth.status({ integrationID, attemptID: attempt.attemptID })).toEqual({
            status: "failed",
            message: failure.message,
            time: attempt.time,
          })
          expect(closed).toBe(true)
          expect(yield* credentials.list(integrationID)).toEqual([])
        }).pipe(Effect.scoped),
      )
    }),
  )

  it.effect("expires abandoned OAuth attempts", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("openai")
      const methodID = Integration.MethodID.make("browser")
      let closed = false
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "Browser" },
          authorize: () =>
            Effect.addFinalizer(() => Effect.sync(() => (closed = true))).pipe(
              Effect.as({
                mode: "auto" as const,
                url: "https://example.com/authorize",
                instructions: "Sign in",
                callback: Effect.never,
              }),
            ),
        }),
      )

      const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
      expect(attempt.time.expires - attempt.time.created).toBe(Duration.toMillis(Duration.minutes(10)))
      yield* TestClock.adjust(Duration.minutes(10))
      yield* Effect.yieldNow
      expect(yield* integrations.oauth.status({ integrationID, attemptID: attempt.attemptID })).toEqual({
        status: "expired",
        time: attempt.time,
      })
      expect(closed).toBe(true)
      expect(yield* credentials.list(integrationID)).toEqual([])
    }),
  )

  testEffect(Layer.empty).effect("stops scrubbing once OAuth attempts drain", () =>
    Effect.gen(function* () {
      const sleeps = yield* trackSleeps
      const layer = AppNodeBuilder.build(LayerNode.group([Integration.node, Credential.node, Bus.node]))
      yield* Effect.gen(function* () {
        const integrations = yield* Integration.Service
        const integrationID = Integration.ID.make("openai")
        const methodID = Integration.MethodID.make("browser")
        yield* Effect.yieldNow
        expect(sleeps.pending()).toBe(0)
        expect(sleeps.total()).toBe(0)

        yield* TestClock.adjust("2 minutes")
        expect(sleeps.total()).toBe(0)

        yield* integrations.transform((editor) =>
          editor.method.update({
            integrationID,
            method: { id: methodID, type: "oauth", label: "Browser" },
            authorize: () =>
              Effect.succeed({
                mode: "auto" as const,
                url: "https://example.com/authorize",
                instructions: "Sign in",
                callback: Effect.never,
              }),
          }),
        )

        const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
        yield* Effect.yieldNow
        expect(sleeps.pending()).toBe(1)

        yield* TestClock.adjust(Duration.minutes(10))
        yield* Effect.yieldNow
        expect(yield* integrations.oauth.status({ integrationID, attemptID: attempt.attemptID })).toEqual({
          status: "expired",
          time: attempt.time,
        })

        // After terminal retention (1m), the scrubber removes the entry and parks with zero pending timers.
        yield* TestClock.adjust(Duration.minutes(1))
        yield* Effect.yieldNow
        expect(
          yield* integrations.oauth.status({ integrationID, attemptID: attempt.attemptID }).pipe(Effect.flip),
        ).toBeInstanceOf(Integration.AttemptNotFoundError)
        expect(sleeps.pending()).toBe(0)

        const before = sleeps.total()
        yield* TestClock.adjust(Duration.minutes(5))
        expect(sleeps.pending()).toBe(0)
        expect(sleeps.total()).toBe(before)
      }).pipe(Effect.provide(layer), Effect.provideService(Clock.Clock, sleeps.clock))
    }),
  )

  it.effect("uses provider-defined OAuth attempt expirations", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const integrationID = Integration.ID.make("openai")
      const created = yield* Clock.currentTimeMillis
      const expirations = [
        created + Duration.toMillis(Duration.minutes(5)),
        created + Duration.toMillis(Duration.minutes(20)),
      ]

      yield* Effect.forEach(expirations, (expiresAt, index) => {
        const methodID = Integration.MethodID.make(`browser-${index}`)
        return Effect.gen(function* () {
          yield* integrations.transform((editor) =>
            editor.method.update({
              integrationID,
              method: { id: methodID, type: "oauth", label: "Browser" },
              authorize: () =>
                Effect.succeed({
                  mode: "auto" as const,
                  url: "https://example.com/authorize",
                  instructions: "Sign in",
                  expiresAt,
                  callback: Effect.never,
                }),
            }),
          )

          const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
          expect(attempt.time).toEqual({ created, expires: expiresAt })
        })
      })
    }),
  )

  it.effect("supersedes an existing pending OAuth attempt before authorizing a new one", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("mcp_gmail")
      const methodID = Integration.MethodID.make("oauth")
      const secondCallback = yield* Deferred.make<Credential.OAuth>()
      let held = false
      let attemptNumber = 0
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: {
            id: methodID,
            type: "oauth",
            label: "Gmail",
            form: [{ type: "string", key: "account", title: "Account", required: true }],
          },
          authorize: () =>
            Effect.gen(function* () {
              if (held) return yield* Effect.fail(new Error("Port already in use"))
              held = true
              const current = ++attemptNumber
              yield* Effect.addFinalizer(() =>
                Effect.sleep("10 millis").pipe(
                  Effect.andThen(
                    Effect.sync(() => {
                      held = false
                    }),
                  ),
                ),
              )
              return {
                mode: "auto" as const,
                url: `https://example.com/authorize/${current}`,
                instructions: "Sign in",
                callback: current === 1 ? Effect.never : Deferred.await(secondCallback),
              }
            }),
        }),
      )

      const first = yield* integrations.oauth.connect({
        integrationID,
        methodID,
        answer: { account: "a@example.com" },
      })
      expect(held).toBe(true)

      // An invalid form answer fails before disturbing the active attempt.
      expect(
        yield* integrations.oauth.connect({ integrationID, methodID, answer: {} }).pipe(Effect.flip),
      ).toBeInstanceOf(Integration.AuthorizationError)
      expect(held).toBe(true)
      expect(yield* integrations.oauth.status({ integrationID, attemptID: first.attemptID })).toEqual({
        status: "pending",
        time: first.time,
      })

      // Starting a new attempt waits for the first attempt's async finalizer before calling authorize.
      const pendingSecond = yield* integrations.oauth
        .connect({ integrationID, methodID, answer: { account: "b@example.com" } })
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.yieldNow
      expect(yield* integrations.oauth.status({ integrationID, attemptID: first.attemptID })).toEqual({
        status: "failed",
        message: "Replaced by a newer sign-in attempt",
        time: first.time,
      })
      expect(attemptNumber).toBe(1)

      yield* TestClock.adjust("10 millis")
      const second = yield* Fiber.join(pendingSecond)
      expect(second.url).toBe("https://example.com/authorize/2")
      expect(held).toBe(true)

      // The superseded terminal status expires after retention while the active attempt stays pending.
      yield* TestClock.adjust(Duration.minutes(1))
      yield* Effect.yieldNow
      expect(
        yield* integrations.oauth.status({ integrationID, attemptID: first.attemptID }).pipe(Effect.flip),
      ).toBeInstanceOf(Integration.AttemptNotFoundError)
      expect(yield* integrations.oauth.status({ integrationID, attemptID: second.attemptID })).toEqual({
        status: "pending",
        time: second.time,
      })

      yield* Deferred.succeed(
        secondCallback,
        Credential.OAuth.make({ type: "oauth", methodID, access: "access-2", refresh: "refresh-2", expires: 1 }),
      )
      yield* Effect.yieldNow
      yield* TestClock.adjust("10 millis")
      yield* Effect.yieldNow
      expect(yield* integrations.oauth.status({ integrationID, attemptID: second.attemptID })).toEqual({
        status: "complete",
        time: second.time,
      })
      expect(held).toBe(false)
      expect(yield* credentials.list(integrationID)).toHaveLength(1)
    }),
  )

  it.effect("serializes concurrent OAuth connect calls for the same method", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      const integrationID = Integration.ID.make("mcp_gmail")
      const methodID = Integration.MethodID.make("oauth")
      const enteredFirst = yield* Deferred.make<void>()
      const releaseFirst = yield* Deferred.make<void>()
      let held = false
      let calls = 0
      yield* integrations.transform((editor) =>
        editor.method.update({
          integrationID,
          method: { id: methodID, type: "oauth", label: "Gmail" },
          authorize: () =>
            Effect.gen(function* () {
              if (held) return yield* Effect.fail(new Error("Port already in use"))
              held = true
              const current = ++calls
              yield* Effect.addFinalizer(() =>
                Effect.sync(() => {
                  held = false
                }),
              )
              if (current === 1) {
                yield* Deferred.succeed(enteredFirst, undefined)
                yield* Deferred.await(releaseFirst)
              }
              return {
                mode: "auto" as const,
                url: `https://example.com/authorize/${current}`,
                instructions: "Sign in",
                callback: Effect.never,
              }
            }),
        }),
      )

      const firstFiber = yield* integrations.oauth
        .connect({ integrationID, methodID })
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(enteredFirst)
      const secondFiber = yield* integrations.oauth
        .connect({ integrationID, methodID })
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.yieldNow
      expect(calls).toBe(1)

      yield* Deferred.succeed(releaseFirst, undefined)
      const first = yield* Fiber.join(firstFiber)
      const second = yield* Fiber.join(secondFiber)

      expect(calls).toBe(2)
      expect(held).toBe(true)
      expect(yield* integrations.oauth.status({ integrationID, attemptID: first.attemptID })).toEqual({
        status: "failed",
        message: "Replaced by a newer sign-in attempt",
        time: first.time,
      })
      expect(yield* integrations.oauth.status({ integrationID, attemptID: second.attemptID })).toEqual({
        status: "pending",
        time: second.time,
      })
    }),
  )

  testEffect(Layer.empty).effect("waits for a persisting OAuth attempt instead of superseding it", () =>
    Effect.gen(function* () {
      const enteredPersist = yield* Deferred.make<void>()
      const releasePersist = yield* Deferred.make<void>()
      const saved = new Array<Credential.Info>()
      const blockingCredentialNode = makeGlobalNode({
        service: Credential.Service,
        layer: Layer.succeed(
          Credential.Service,
          Credential.Service.of({
            refresh: () => Effect.die("unused Credential.refresh"),
            all: () => Effect.succeed([...saved]),
            list: (id) => Effect.succeed(saved.filter((item) => item.integrationID === id)),
            get: (id) => Effect.succeed(saved.find((item) => item.id === id)),
            create: (input) =>
              Effect.gen(function* () {
                yield* Deferred.succeed(enteredPersist, undefined)
                yield* Deferred.await(releasePersist)
                const created = new Credential.Info({
                  id: Credential.ID.make(`cred_${saved.length + 1}`),
                  integrationID: input.integrationID,
                  label: input.label ?? "Test",
                  value: input.value,
                })
                saved.push(created)
                return created
              }),
            activate: () => Effect.void,
            update: () => Effect.void,
            remove: () => Effect.void,
          }),
        ),
        deps: [],
      })
      const layer = AppNodeBuilder.build(LayerNode.group([Integration.node, Bus.node]), [
        Credential.node.replace(blockingCredentialNode),
      ])

      yield* Effect.gen(function* () {
        const integrations = yield* Integration.Service
        const integrationID = Integration.ID.make("mcp_gmail")
        const methodID = Integration.MethodID.make("oauth")
        const firstCallback = yield* Deferred.make<Credential.OAuth>()
        let held = false
        let calls = 0
        yield* integrations.transform((editor) =>
          editor.method.update({
            integrationID,
            method: { id: methodID, type: "oauth", label: "Gmail" },
            authorize: () =>
              Effect.gen(function* () {
                if (held) return yield* Effect.fail(new Error("Port already in use"))
                held = true
                const current = ++calls
                yield* Effect.addFinalizer(() =>
                  Effect.sync(() => {
                    held = false
                  }),
                )
                return {
                  mode: "auto" as const,
                  url: `https://example.com/authorize/${current}`,
                  instructions: "Sign in",
                  callback: current === 1 ? Deferred.await(firstCallback) : Effect.never,
                }
              }),
          }),
        )

        const first = yield* integrations.oauth.connect({ integrationID, methodID })
        yield* Deferred.succeed(
          firstCallback,
          Credential.OAuth.make({ type: "oauth", methodID, access: "access-1", refresh: "refresh-1", expires: 1 }),
        )
        yield* Deferred.await(enteredPersist)

        const secondFiber = yield* integrations.oauth
          .connect({ integrationID, methodID })
          .pipe(Effect.forkChild({ startImmediately: true }))
        yield* Effect.yieldNow
        expect(calls).toBe(1)
        expect(yield* integrations.oauth.status({ integrationID, attemptID: first.attemptID })).toEqual({
          status: "pending",
          time: first.time,
        })

        yield* Deferred.succeed(releasePersist, undefined)
        const second = yield* Fiber.join(secondFiber)
        expect(calls).toBe(2)
        expect(saved).toHaveLength(1)
        expect(yield* integrations.oauth.status({ integrationID, attemptID: first.attemptID })).toEqual({
          status: "complete",
          time: first.time,
        })
        expect(yield* integrations.oauth.status({ integrationID, attemptID: second.attemptID })).toEqual({
          status: "pending",
          time: second.time,
        })
      }).pipe(Effect.provide(layer))
    }),
  )

  testEffect(Layer.empty).effect("supersedes pending OAuth attempts across Locations in the same runtime", () =>
    Effect.gen(function* () {
      const layer = LayerNode.compile(LayerNode.group([Integration.node, Credential.node]), {
        shared: Node.tags.values.global,
      })
      const memo = yield* Layer.makeMemoMap
      const scope = yield* Effect.scope
      const firstContext = yield* Layer.buildWithMemoMap(layer, memo, scope)
      const secondContext = yield* Layer.buildWithMemoMap(layer, memo, scope)
      const locationA = Context.get(firstContext, Integration.Service)
      const locationB = Context.get(secondContext, Integration.Service)

      const integrationID = Integration.ID.make("mcp_gmail")
      const methodID = Integration.MethodID.make("oauth")
      const otherMethodID = Integration.MethodID.make("device")
      let held = false
      const register = (target: Integration.Interface) =>
        target.transform((editor) => {
          editor.method.update({
            integrationID,
            method: { id: methodID, type: "oauth", label: "Gmail" },
            authorize: () =>
              Effect.gen(function* () {
                if (held) return yield* Effect.fail(new Error("Port already in use"))
                held = true
                yield* Effect.addFinalizer(() =>
                  Effect.sync(() => {
                    held = false
                  }),
                )
                return {
                  mode: "auto" as const,
                  url: "https://example.com/authorize",
                  instructions: "Sign in",
                  callback: Effect.never,
                }
              }),
          })
          editor.method.update({
            integrationID,
            method: { id: otherMethodID, type: "oauth", label: "Other" },
            authorize: () =>
              Effect.succeed({
                mode: "auto" as const,
                url: "https://example.com/device",
                instructions: "Sign in",
                callback: Effect.never,
              }),
          })
        })

      yield* register(locationA)
      yield* register(locationB)

      const first = yield* locationA.oauth.connect({ integrationID, methodID })
      const other = yield* locationA.oauth.connect({ integrationID, methodID: otherMethodID })
      expect(held).toBe(true)

      const second = yield* locationB.oauth.connect({ integrationID, methodID })
      expect(held).toBe(true)
      expect(yield* locationA.oauth.status({ integrationID, attemptID: first.attemptID })).toEqual({
        status: "failed",
        message: "Replaced by a newer sign-in attempt",
        time: first.time,
      })
      // Different methods on the same integration stay independent.
      expect(yield* locationA.oauth.status({ integrationID, attemptID: other.attemptID })).toEqual({
        status: "pending",
        time: other.time,
      })
      expect(yield* locationB.oauth.status({ integrationID, attemptID: second.attemptID })).toEqual({
        status: "pending",
        time: second.time,
      })
    }),
  )

  it.effect("projects credential and env connections", () => {
    const integrationID = Integration.ID.make("acme")
    return withEnv({ INTEGRATION_TEST_ACME_KEY: "secret", INTEGRATION_TEST_ACME_MISSING: undefined }, () =>
      Effect.gen(function* () {
        const integrations = yield* Integration.Service
        const credentials = yield* Credential.Service
        yield* integrations.transform((editor) =>
          editor.method.update({
            integrationID,
            method: {
              type: "env",
              names: ["INTEGRATION_TEST_ACME_KEY", "INTEGRATION_TEST_ACME_MISSING"],
            },
          }),
        )
        const archived = yield* credentials.create({
          integrationID,
          label: "Archived",
          value: Credential.Key.make({ type: "key", key: "c" }),
        })
        const work = yield* credentials.create({
          integrationID,
          label: "Work",
          value: Credential.Key.make({ type: "key", key: "a" }),
        })
        const personal = yield* credentials.create({
          integrationID,
          label: "Personal",
          value: Credential.Key.make({ type: "key", key: "b" }),
        })

        // Stored credentials and detected env vars appear as connections.
        expect((yield* integrations.get(integrationID))?.connections).toEqual([
          {
            type: "credential",
            method: "key",
            id: personal.id,
            label: "Personal",
          },
          {
            type: "credential",
            method: "key",
            id: work.id,
            label: "Work",
          },
          {
            type: "credential",
            method: "key",
            id: archived.id,
            label: "Archived",
          },
          { type: "env", name: "INTEGRATION_TEST_ACME_KEY" },
        ])
        expect(yield* integrations.connection.active(integrationID)).toEqual({
          type: "credential",
          method: "key",
          id: personal.id,
          label: "Personal",
        })

        const bus = yield* Bus.Service
        const events = new Array<{ type: string; data: unknown }>()
        yield* bus.listen((event) => Effect.sync(() => events.push({ type: event.type, data: event.data })))
        yield* integrations.connection.activate(work.id)

        expect(yield* integrations.connection.active(integrationID)).toEqual({
          type: "credential",
          method: "key",
          id: work.id,
          label: "Work",
        })
        expect((yield* integrations.get(integrationID))?.connections.map((connection) => connection.type)).toEqual([
          "credential",
          "credential",
          "credential",
          "env",
        ])
        expect(events).toEqual([
          { type: Credential.Event.Switched.type, data: { credentialID: work.id, integrationID } },
        ])

        yield* integrations.connection.remove(archived.id)
        expect(events).toEqual([
          { type: Credential.Event.Switched.type, data: { credentialID: work.id, integrationID } },
          { type: Credential.Event.Updated.type, data: { integrationID, credentialID: archived.id } },
        ])

        yield* integrations.connection.remove(work.id)
        expect(yield* integrations.connection.active(integrationID)).toEqual({
          type: "credential",
          method: "key",
          id: personal.id,
          label: "Personal",
        })
        yield* integrations.connection.remove(personal.id)
        expect(yield* integrations.connection.active(integrationID)).toEqual({
          type: "env",
          name: "INTEGRATION_TEST_ACME_KEY",
        })
        expect(events).toEqual([
          { type: Credential.Event.Switched.type, data: { credentialID: work.id, integrationID } },
          { type: Credential.Event.Updated.type, data: { integrationID, credentialID: archived.id } },
          { type: Credential.Event.Updated.type, data: { integrationID, credentialID: work.id } },
          { type: Credential.Event.Switched.type, data: { credentialID: personal.id, integrationID } },
          { type: Credential.Event.Updated.type, data: { integrationID, credentialID: personal.id } },
          { type: Credential.Event.Switched.type, data: { credentialID: null, integrationID } },
        ])
      }),
    )
  })
})

describe("AuthorizationError", () => {
  test("reports the underlying cause message", () => {
    expect(new Integration.AuthorizationError({ cause: new Error("Request failed: 401") }).message).toBe(
      "Request failed: 401",
    )
  })

  test("falls back when the cause carries no message", () => {
    expect(new Integration.AuthorizationError({ cause: new Error() }).message).toBe("Authorization failed")
    expect(new Integration.AuthorizationError({ cause: undefined }).message).toBe("Authorization failed")
  })
})
