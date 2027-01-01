import { describe, expect, test } from "bun:test"
import { createHash } from "node:crypto"
import { PassThrough } from "node:stream"
import { Context, Deferred, Effect, Exit, Layer, Option, Redacted, Scope } from "effect"
import { TestClock } from "effect/testing"
import { ServerAuth } from "@opencode/server/auth"
import { ServerPairing } from "@opencode/server/pairing"
import { DeviceStreamTracker } from "@opencode/server/stream-tracker"

const runWithPairing = <A, E>(eff: Effect.Effect<A, E, ServerPairing.Service | TestClock.TestClock>) =>
  Effect.runPromise(eff.pipe(Effect.provide(Layer.mergeAll(ServerPairing.layer, TestClock.layer()))))

describe("BIP-39 wordlist and four-word code helpers", () => {
  test("official English BIP-39 wordlist has 2048 sorted words and matches canonical SHA-256", () => {
    expect(ServerPairing.BIP39_WORDLIST.length).toBe(2048)
    expect(ServerPairing.BIP39_WORDLIST[0]).toBe("abandon")
    expect(ServerPairing.BIP39_WORDLIST[2047]).toBe("zoo")

    for (let i = 1; i < ServerPairing.BIP39_WORDLIST.length; i++) {
      expect(ServerPairing.BIP39_WORDLIST[i - 1] < ServerPairing.BIP39_WORDLIST[i]).toBe(true)
    }

    const canonicalText = ServerPairing.BIP39_WORDLIST.join("\n") + "\n"
    const digest = createHash("sha256").update(canonicalText, "utf8").digest("hex")
    expect(digest).toBe("2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda")
    expect(digest).toBe(ServerPairing.BIP39_WORDLIST_SHA256)
  })

  test("encodeWordCode matches blood-p2p opencode-pair/1 golden vectors", () => {
    const vectors: ReadonlyArray<readonly [string, string]> = [
      ["000000000000", "abandon-abandon-abandon-abandon"],
      ["ffffffffffff", "zoo-zoo-zoo-zoo"],
      ["f44bf787be60", "violin-garden-tiger-lamp"],
      ["f44bf787be6f", "violin-garden-tiger-lamp"],
      ["000004017ff0", "abandon-ability-able-zoo"],
    ]
    for (const [hex, expected] of vectors) {
      expect(ServerPairing.encodeWordCode(Buffer.from(hex, "hex"))).toBe(expected)
    }
    expect(() => ServerPairing.encodeWordCode(new Uint8Array(5))).toThrow(RangeError)
  })

  test("parseWordCode matches blood-p2p valid and invalid vectors", () => {
    const valid = [
      "violin-garden-tiger-lamp",
      "  VIOLIN  Garden\tTiGeR\nLAMP  ",
      "Violin-Garden Tiger-Lamp",
      "https://host.example/auth/connect/violin-garden-tiger-lamp",
      "https://host.example:8443/auth/connect/VIOLIN-GARDEN-TIGER-LAMP/?foo=1&bar=2#frag",
      "http://127.0.0.1:4096/auth/connect/violin-garden-tiger-lamp#section",
      "/auth/connect/violin-garden-tiger-lamp?x=1",
    ]
    for (const input of valid) {
      const parsed = ServerPairing.parseWordCode(input)
      expect(parsed.ok).toBe(true)
      if (parsed.ok) expect(parsed.code).toBe("violin-garden-tiger-lamp")
    }

    const wrongCount = [
      "",
      "violin-garden-tiger",
      "violin-garden-tiger-lamp-zoo",
      "violin--garden-tiger-lamp",
      "-violin-garden-tiger-lamp",
      "violin-garden-tiger-lamp-",
      "https://violin-garden-tiger-lamp",
    ]
    for (const input of wrongCount) {
      expect(ServerPairing.parseWordCode(input)).toEqual({ ok: false, reason: "wrong_word_count" })
    }

    expect(ServerPairing.parseWordCode("violin-garden-tiger-notaword")).toEqual({
      ok: false,
      reason: "unknown_word",
      pos: 3,
    })
    expect(ServerPairing.parseWordCode("notaword-garden-tiger-lamp")).toEqual({
      ok: false,
      reason: "unknown_word",
      pos: 0,
    })
    expect(ServerPairing.parseWordCode("violin-g4rden-tiger-lamp")).toEqual({
      ok: false,
      reason: "unknown_word",
      pos: 1,
    })
    expect(ServerPairing.parseWordCode("violin-garden-tiger-lämp")).toEqual({
      ok: false,
      reason: "non_ascii",
    })
  })

  test("hashWordCode uses opencode-pair.v1.code-hash domain separation", () => {
    const code = "violin-garden-tiger-lamp"
    const expected = createHash("sha256")
      .update("opencode-pair.v1.code-hash")
      .update(Buffer.from([0]))
      .update(code)
      .digest("hex")
    expect(ServerPairing.hashWordCode(code)).toBe(expected)
  })

  test("normalizeCodeForRedirect canonicalizes valid 4-word codes and passes non-word codes through", () => {
    expect(ServerPairing.normalizeCodeForRedirect("Violin Garden Tiger Lamp")).toBe("violin-garden-tiger-lamp")
    expect(ServerPairing.normalizeCodeForRedirect("  VIOLIN\tGARDEN\nTIGER-LAMP  ")).toBe("violin-garden-tiger-lamp")
    expect(ServerPairing.normalizeCodeForRedirect("violin-garden-tiger-lamp")).toBe("violin-garden-tiger-lamp")
    expect(ServerPairing.normalizeCodeForRedirect("AbCdEf0123456789_-legacy")).toBe("AbCdEf0123456789_-legacy")
    expect(ServerPairing.normalizeCodeForRedirect("not-four-words")).toBe("not-four-words")
    // Path-like inputs are not unwrapped for redirect canonicalization.
    expect(ServerPairing.normalizeCodeForRedirect("foo/violin-garden-tiger-lamp")).toBe("foo/violin-garden-tiger-lamp")
  })
})

describe("ServerPairing legacy compatibility and Devices Phase 1 lifecycle", () => {
  test("legacy issue/issueLegacy/consume preserves 16-byte base64url codes with no guess limits", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const legacy = yield* pairing.issueLegacy()
        expect(legacy.expires_in).toBe(300)
        expect(legacy.code).toMatch(/^[A-Za-z0-9_-]{22}$/)

        // Legacy consumption has no guess limits and never burns the code.
        for (let i = 0; i < 15; i++) {
          expect(yield* pairing.consume(`wrong-${i}`)).toBe(false)
        }
        expect(yield* pairing.consume(legacy.code)).toBe(true)
        expect(yield* pairing.consume(legacy.code)).toBe(false)

        // Existing issue() alias works identically.
        const legacy2 = yield* pairing.issue()
        expect(legacy2.code).toMatch(/^[A-Za-z0-9_-]{22}$/)
        expect(yield* pairing.consume(legacy2.code)).toBe(true)
      }),
    ))

  test("issueWords caps active codes at 8 and evicts the oldest with onClose('cancelled')", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const closed: Array<{ id: string; reason: ServerPairing.CloseReason }> = []
        const issued: Array<ServerPairing.IssuedWordInvitation> = []

        for (let i = 0; i < 8; i++) {
          const inv = yield* pairing.issueWords({
            publishHook: {
              onClose: (reason, ctx) => {
                closed.push({ id: ctx.id, reason })
              },
            },
          })
          expect(inv.id.startsWith("pair_")).toBe(true)
          expect(inv.expires_in).toBe(300)
          expect(inv.workerOnly).toBe(false)
          expect(ServerPairing.parseWordCode(inv.code).ok).toBe(true)
          issued.push(inv)
        }
        expect(yield* pairing.activeCount()).toBe(8)
        expect(closed).toEqual([])

        // 9th invitation evicts the 1st.
        const ninth = yield* pairing.issueWords()
        expect(yield* pairing.activeCount()).toBe(8)
        expect(closed).toEqual([{ id: issued[0].id, reason: "cancelled" }])
        expect(yield* pairing.status(issued[0].id)).toEqual({ state: "cancelled" })
        expect(yield* pairing.status(ninth.id)).toEqual({ state: "pending" })

        // Evicted 1st code cannot be redeemed; 2nd code still works.
        const evictedRes = yield* pairing.consumeHttp(issued[0].code)
        expect(evictedRes).toEqual({ ok: false, reason: "invalid_code" })

        const secondRes = yield* pairing.consumeHttp(issued[1].code.toUpperCase().replaceAll("-", "   "))
        expect(secondRes.ok).toBe(true)
        expect(yield* pairing.status(issued[1].id)).toEqual({ state: "paired" })
      }),
    ))

  test("server-wide 10-miss burn, zero-active no-op, and miss reset on success", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service

        // With 0 active codes, misses fail immediately without incrementing the counter.
        for (let i = 0; i < 15; i++) {
          expect(yield* pairing.consumeHttp("abandon-ability-able-about")).toEqual({
            ok: false,
            reason: "no_active_codes",
          })
        }
        expect(yield* pairing.missCount()).toBe(0)

        const closed: Array<{ id: string; reason: ServerPairing.CloseReason }> = []
        const a = yield* pairing.issueWords({
          onClose: (reason, ctx) => {
            closed.push({ id: ctx.id, reason })
          },
        })
        const b = yield* pairing.issueWords({
          onClose: (reason, ctx) => {
            closed.push({ id: ctx.id, reason })
          },
        })
        const c = yield* pairing.issueWords({
          onClose: (reason, ctx) => {
            closed.push({ id: ctx.id, reason })
          },
        })

        // normalizeCodeForRedirect never touches miss count.
        expect(pairing.normalizeCodeForRedirect("Violin Garden Tiger Lamp")).toBe("violin-garden-tiger-lamp")
        expect(yield* pairing.missCount()).toBe(0)

        // 9 wrong guesses do not burn active invitations.
        for (let i = 0; i < 9; i++) {
          expect(yield* pairing.consumeHttp("not-a-valid-code")).toEqual({
            ok: false,
            reason: "invalid_code",
          })
        }
        expect(yield* pairing.missCount()).toBe(9)
        expect(yield* pairing.activeCount()).toBe(3)
        expect(closed).toEqual([])

        // Redeeming `a` resets misses back to 0.
        const ok = yield* pairing.consumeHttp(a.code, { id: "dev_1", name: "Phone", role: "client" })
        expect(ok.ok).toBe(true)
        expect(yield* pairing.missCount()).toBe(0)
        expect(yield* pairing.status(a.id)).toEqual({
          state: "paired",
          device: { id: "dev_1", name: "Phone", role: "client" },
        })

        // Now 9 more misses are tolerated; the 10th burns ALL remaining active invitations (b and c).
        for (let i = 0; i < 9; i++) {
          expect(yield* pairing.consumeHttp("garbage")).toEqual({ ok: false, reason: "invalid_code" })
        }
        expect(yield* pairing.missCount()).toBe(9)
        expect(yield* pairing.activeCount()).toBe(2)

        expect(yield* pairing.consumeHttp("garbage-10")).toEqual({ ok: false, reason: "guess_limit" })
        expect(yield* pairing.missCount()).toBe(0)
        expect(yield* pairing.activeCount()).toBe(0)
        expect(closed).toEqual([
          { id: b.id, reason: "guess_limit" },
          { id: c.id, reason: "guess_limit" },
        ])
        expect(yield* pairing.status(b.id)).toEqual({ state: "guess_limit" })
        expect(yield* pairing.status(c.id)).toEqual({ state: "guess_limit" })

        // Burned codes now see zero active codes.
        expect(yield* pairing.consumeHttp(b.code)).toEqual({ ok: false, reason: "no_active_codes" })
      }),
    ))

  test("60-second just-redeemed set protects racing mobile QR requests (HTTP and P2P) from counting misses", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const used: Array<{ id: string; device?: ServerPairing.DeviceSummary }> = []

        const inv1 = yield* pairing.issueWords({
          onUsed: (device, ctx) => {
            used.push({ id: ctx.id, device })
          },
        })
        const inv2 = yield* pairing.issueWords({
          onUsed: (device, ctx) => {
            used.push({ id: ctx.id, device })
          },
        })
        const inv3 = yield* pairing.issueWords()

        // HTTP redemption: racing URLs hit just-redeemed without incrementing misses.
        const win = yield* pairing.consumeHttp(inv1.code, { id: "dev_ios", name: "iPhone", role: "client" })
        expect(win.ok).toBe(true)
        expect(used).toEqual([{ id: inv1.id, device: { id: "dev_ios", name: "iPhone", role: "client" } }])

        for (let i = 0; i < 12; i++) {
          const race = yield* pairing.consumeHttp(inv1.code.toUpperCase().replaceAll("-", " "))
          expect(race).toEqual({ ok: false, reason: "just_redeemed" })
        }
        expect(yield* pairing.missCount()).toBe(0)
        expect(yield* pairing.activeCount()).toBe(2)

        // P2P redemption also marks the code used and inserts into just-redeemed.
        const p2pOk = yield* pairing.consumeP2p(inv2.id, { id: "gpu-1", name: "gpu-1", role: "worker" })
        expect(p2pOk).toBe(true)
        expect(yield* pairing.consumeP2p(inv2.id, { id: "gpu-1", name: "gpu-1", role: "worker" })).toBe(false)
        expect(yield* pairing.status(inv2.id)).toEqual({
          state: "paired",
          device: { id: "gpu-1", name: "gpu-1", role: "worker" },
        })
        expect(used[1]).toEqual({ id: inv2.id, device: { id: "gpu-1", name: "gpu-1", role: "worker" } })

        // Racing HTTP request for inv2 hits just-redeemed and does NOT increment misses.
        expect(yield* pairing.consumeHttp(inv2.code)).toEqual({ ok: false, reason: "just_redeemed" })
        expect(yield* pairing.missCount()).toBe(0)

        // At 59s, still in just-redeemed.
        yield* TestClock.adjust("59 seconds")
        expect(yield* pairing.consumeHttp(inv1.code)).toEqual({ ok: false, reason: "just_redeemed" })
        expect(yield* pairing.missCount()).toBe(0)

        // At 60s, just-redeemed expires; retrying inv1 while inv3 is active counts as a miss.
        yield* TestClock.adjust("1 seconds")
        expect(yield* pairing.consumeHttp(inv1.code)).toEqual({ ok: false, reason: "invalid_code" })
        expect(yield* pairing.missCount()).toBe(1)
        expect(yield* pairing.status(inv3.id)).toEqual({ state: "pending" })
      }),
    ))

  test("workerOnly invitations are refused at /auth/connect without consuming or counting misses", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const worker = yield* pairing.issueWords({ workerName: "gpu-1" })
        expect(worker.workerOnly).toBe(true)
        expect(worker.workerName).toBe("gpu-1")

        const meta = yield* pairing.get(worker.id)
        expect(meta?.workerOnly).toBe(true)
        expect(meta?.workerName).toBe("gpu-1")

        for (let i = 0; i < 12; i++) {
          expect(yield* pairing.consumeHttp(worker.code)).toEqual({ ok: false, reason: "worker_only" })
        }
        expect(yield* pairing.missCount()).toBe(0)
        expect(yield* pairing.activeCount()).toBe(1)
        expect(yield* pairing.status(worker.id)).toEqual({ state: "pending" })

        // P2P enrollment still redeems the workerOnly invitation cleanly.
        expect(yield* pairing.consumeP2p(worker.id, { id: "gpu-1", name: "gpu-1", role: "worker" })).toBe(true)
        expect(yield* pairing.status(worker.id)).toEqual({
          state: "paired",
          device: { id: "gpu-1", name: "gpu-1", role: "worker" },
        })
      }),
    ))

  test("cancel, cancelAll, expiry, setPairedDevice, terminal retention, and fault-isolated hooks", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const events: Array<string> = []

        const inv1 = yield* pairing.issueWords({
          onClose: (reason) => {
            events.push(`inv1:${reason}`)
            throw new Error("boom in hook")
          },
        })
        const inv2 = yield* pairing.issueWords({
          onClose: (reason) =>
            Effect.sync(() => {
              events.push(`inv2:${reason}`)
            }),
        })
        const inv3 = yield* pairing.issueWords({
          onClose: (reason) => {
            events.push(`inv3:${reason}`)
          },
        })

        // Cancel inv1 explicitly; throwing hook must not break cancellation.
        expect(yield* pairing.cancel(inv1.id, "cancelled")).toBe(true)
        expect(yield* pairing.cancel(inv1.id, "cancelled")).toBe(false)
        expect(yield* pairing.status(inv1.id)).toEqual({ state: "cancelled" })

        // Consume inv3 then attach device summary via setPairedDevice.
        expect((yield* pairing.consumeHttp(inv3.code)).ok).toBe(true)
        expect(yield* pairing.status(inv3.id)).toEqual({ state: "paired" })
        yield* pairing.setPairedDevice(inv3.id, { id: "dev_web", name: "Web", role: "client" })
        expect(yield* pairing.status(inv3.id)).toEqual({
          state: "paired",
          device: { id: "dev_web", name: "Web", role: "client" },
        })

        // cancelAll("policy") clears remaining active codes and resets misses.
        yield* pairing.consumeHttp("bad-code")
        expect(yield* pairing.missCount()).toBe(1)
        expect(yield* pairing.cancelAll("policy")).toBe(1)
        expect(yield* pairing.missCount()).toBe(0)
        expect(yield* pairing.status(inv2.id)).toEqual({ state: "policy" })
        expect(events).toEqual(["inv1:cancelled", "inv2:policy"])

        // Passive TTL expiry after 5 minutes fires onClose("expired") and clears misses.
        const inv4 = yield* pairing.issueWords({
          onClose: (reason) => {
            events.push(`inv4:${reason}`)
          },
        })
        yield* pairing.consumeHttp("bad-code-again")
        expect(yield* pairing.missCount()).toBe(1)

        yield* TestClock.adjust("5 minutes")
        expect(yield* pairing.status(inv4.id)).toEqual({ state: "expired" })
        expect(yield* pairing.missCount()).toBe(0)
        expect(events).toEqual(["inv1:cancelled", "inv2:policy", "inv4:expired"])
        // Earlier terminal statuses have now passed their 5-minute retention.
        expect(yield* pairing.status(inv1.id)).toBeUndefined()
        expect(yield* pairing.status(inv2.id)).toBeUndefined()
        expect(yield* pairing.status(inv3.id)).toBeUndefined()

        // After another 5 minutes, inv4's terminal status is evicted too.
        yield* TestClock.adjust("5 minutes")
        expect(yield* pairing.status(inv4.id)).toBeUndefined()
      }),
    ))
})

describe("DeviceStreamTracker", () => {
  test("tracks Duplex streams, WebSockets, Effect fibers, and callbacks with immediate revoke / revokeAllPaired / closeAll", async () => {
    const tracker = DeviceStreamTracker.make()

    const duplex = new PassThrough()
    let wsTerminated = 0
    let wsClosedCode: number | undefined
    let rawClosed = 0
    let passwordClosed = 0

    const fiberInterrupted = await Effect.runPromise(Deferred.make<void>())
    const fiber = Effect.runFork(
      Effect.never.pipe(Effect.onInterrupt(() => Deferred.succeed(fiberInterrupted, undefined))),
    )

    // Register multiple handles for dev_a, including one that throws on close.
    tracker.register("dev_a", DeviceStreamTracker.fromStream(duplex))
    tracker.register("dev_a", {
      close: () => {
        throw new Error("socket already broken")
      },
    })
    tracker.register(
      "dev_a",
      DeviceStreamTracker.fromWebSocket({
        terminate: () => {
          wsTerminated += 1
        },
      }),
    )
    tracker.register("dev_a", DeviceStreamTracker.fromFiber(fiber))

    // Unregistered handle must NOT be closed on revoke.
    const unregisterEarly = tracker.register("dev_a", {
      close: () => {
        rawClosed += 1
      },
    })
    unregisterEarly()
    unregisterEarly() // idempotent

    // Register handles for another paired device (old_1), a worker (gpu-1), and password principal.
    tracker.register(
      "old_1",
      DeviceStreamTracker.fromWebSocket(
        {
          close: (code) => {
            wsClosedCode = code
          },
        },
        4001,
      ),
    )
    let workerClosed = 0
    tracker.register("gpu-1", {
      close: () => {
        workerClosed += 1
      },
    })
    tracker.register(DeviceStreamTracker.PASSWORD_PRINCIPAL_ID, {
      close: () => {
        passwordClosed += 1
      },
    })

    expect(tracker.activeCount("dev_a")).toBe(4)
    expect(tracker.activeCount()).toBe(7)

    // Revoke dev_a: all 4 handles close immediately; others stay open.
    expect(tracker.revoke("dev_a")).toBe(4)
    expect(tracker.activeCount("dev_a")).toBe(0)
    expect(duplex.destroyed).toBe(true)
    expect(wsTerminated).toBe(1)
    expect(rawClosed).toBe(0)
    await Effect.runPromise(Deferred.await(fiberInterrupted))
    expect(workerClosed).toBe(0)
    expect(wsClosedCode).toBeUndefined()
    expect(passwordClosed).toBe(0)

    // revokeAllPaired closes old_1 and gpu-1, leaving password untouched.
    expect(tracker.revokeAllPaired()).toBe(2)
    expect(wsClosedCode).toBe(4001)
    expect(workerClosed).toBe(1)
    expect(passwordClosed).toBe(0)
    expect(tracker.activeCount(DeviceStreamTracker.PASSWORD_PRINCIPAL_ID)).toBe(1)

    // closeAll tears down everything including password handles.
    expect(tracker.closeAll()).toBe(1)
    expect(passwordClosed).toBe(1)
    expect(tracker.activeCount()).toBe(0)
  })

  test("scoped track helper unregisters automatically and layer finalizer closes remaining handles", async () => {
    let closed = 0
    const scope = await Effect.runPromise(Scope.make())
    const ctx = await Effect.runPromise(Layer.buildWithScope(DeviceStreamTracker.layer, scope))
    const tracker = Context.get(ctx, DeviceStreamTracker.Service)

    // Scoped track registers while inner scope is open and unregisters when it closes.
    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          yield* tracker.track("dev_scoped", {
            close: () => {
              closed += 1
            },
          })
          expect(tracker.activeCount("dev_scoped")).toBe(1)
        }),
      ),
    )
    expect(tracker.activeCount("dev_scoped")).toBe(0)
    expect(closed).toBe(0)

    // Register a lingering handle and close the layer scope: finalizer must close it.
    tracker.register("dev_lingering", {
      close: () => {
        closed += 1
      },
    })
    expect(tracker.activeCount()).toBe(1)
    await Effect.runPromise(Scope.close(scope, Exit.void))
    expect(closed).toBe(1)
    expect(tracker.activeCount()).toBe(0)
  })
})

describe("ServerAuth Principal, principal-bound file tickets, and URL redaction", () => {
  test("Principal helpers identify principal IDs and paired status", () => {
    const pw: ServerAuth.Principal = { kind: "password" }
    const client: ServerAuth.Principal = { kind: "client_token", deviceId: "dev_123", tokenHash: "h1" }
    const legacy: ServerAuth.Principal = { kind: "legacy_session", tokenHash: "old_abc" }
    const p2p: ServerAuth.Principal = { kind: "p2p_client", deviceId: "dev_p2p", key: "k1" }
    const worker: ServerAuth.Principal = { kind: "worker", machineId: "gpu-1", key: "k2" }

    expect(ServerAuth.principalId(pw)).toBe("password")
    expect(ServerAuth.isPairedPrincipal(pw)).toBe(false)
    expect(ServerAuth.principalId(client)).toBe("dev_123")
    expect(ServerAuth.isPairedPrincipal(client)).toBe(true)
    expect(ServerAuth.principalId(legacy)).toBe("old_abc")
    expect(ServerAuth.isPairedPrincipal(legacy)).toBe(true)
    expect(ServerAuth.principalId(p2p)).toBe("dev_p2p")
    expect(ServerAuth.isPairedPrincipal(p2p)).toBe(true)
    expect(ServerAuth.principalId(worker)).toBe("gpu-1")
    expect(ServerAuth.isPairedPrincipal(worker)).toBe(true)
    expect(ServerAuth.hashToken("hello")).toBe(createHash("sha256").update("hello").digest("hex"))
  })

  test("principal-bound file tickets bind to principalId, fail immediately on revocation, and stay domain-isolated", () => {
    const config: ServerAuth.Info = { password: Option.some("secret"), username: "opencode" }
    const now = 1_700_000_000_000
    const path = "gpu:~/clip.mp4"
    const revoked = new Set<string>()

    const issued = ServerAuth.issuePrincipalFileTicket(config, path, "dev_phone:1.2", now)
    if (!issued) throw new Error("Expected principal file ticket")
    expect(issued.expires).toBe((Math.floor(now / 1000) + ServerAuth.FILE_TICKET_TTL_SECONDS) * 1000)

    const decoded = ServerAuth.decodePrincipalFileTicket(issued.ticket, path, config, now)
    expect(decoded).toEqual({ principalId: "dev_phone:1.2", expires: issued.expires })
    expect(ServerAuth.verifyPrincipalFileTicket(issued.ticket, path, config, (id) => revoked.has(id), now)).toBe(true)

    // Immediate revocation invalidates the ticket right away.
    revoked.add("dev_phone:1.2")
    expect(ServerAuth.verifyPrincipalFileTicket(issued.ticket, path, config, (id) => revoked.has(id), now)).toBe(false)
    revoked.delete("dev_phone:1.2")
    expect(ServerAuth.verifyPrincipalFileTicket(issued.ticket, path, config, (id) => revoked.has(id), now)).toBe(true)

    // Path scoping, expiry, password rotation, and tampering checks.
    expect(ServerAuth.verifyPrincipalFileTicket(issued.ticket, "gpu:~/other.mp4", config, () => false, now)).toBe(false)
    expect(ServerAuth.verifyPrincipalFileTicket(issued.ticket, path, config, () => false, issued.expires)).toBe(false)
    expect(
      ServerAuth.verifyPrincipalFileTicket(
        issued.ticket,
        path,
        { ...config, password: Option.some("rotated") },
        () => false,
        now,
      ),
    ).toBe(false)

    // Tampered principalId must fail BEFORE calling isRevoked.
    const parts = issued.ticket.split(".")
    const forgedPrincipal = Buffer.from("dev_other", "utf8").toString("base64url")
    let checkedRevoked = false
    expect(
      ServerAuth.verifyPrincipalFileTicket(
        `${parts[0]}.${forgedPrincipal}.${parts[2]}`,
        path,
        config,
        () => {
          checkedRevoked = true
          return false
        },
        now,
      ),
    ).toBe(false)
    expect(checkedRevoked).toBe(false)

    // Cross-domain isolation: principal ticket cannot pass legacy file ticket, session, or Basic auth.
    expect(ServerAuth.verifyFileTicket(issued.ticket, path, config, now)).toBe(false)
    expect(ServerAuth.verifySession(issued.ticket, config)).toBe(false)
    expect(
      ServerAuth.authorized({ username: "opencode", password: Redacted.make(issued.ticket) }, config),
    ).toBe(false)

    // Legacy file ticket & session token cannot pass verifyPrincipalFileTicket.
    const legacyFile = ServerAuth.issueFileTicket(config, path, now)
    const session = ServerAuth.issueSession(config, now)
    if (!legacyFile || !session) throw new Error("Expected legacy tokens")
    expect(ServerAuth.verifyFileTicket(legacyFile.ticket, path, config, now)).toBe(true)
    expect(ServerAuth.verifyPrincipalFileTicket(legacyFile.ticket, path, config, () => false, now)).toBe(false)
    expect(ServerAuth.verifyPrincipalFileTicket(session, path, config, () => false, now)).toBe(false)

    // Missing password or empty principalId refuses issuance.
    expect(ServerAuth.issuePrincipalFileTicket(config, path, "", now)).toBeUndefined()
    expect(ServerAuth.issuePrincipalFileTicket({ ...config, password: Option.none() }, path, "dev_1", now)).toBeUndefined()
  })

  test("redactPairingUrl redacts /auth/connect/<anything> while keeping query/fragment and other URLs intact", () => {
    expect(ServerAuth.redactPairingUrl("/auth/connect/violin-garden-tiger-lamp")).toBe("/auth/connect/<redacted>")
    expect(ServerAuth.redactPairingUrl("/auth/connect/violin-garden-tiger-lamp?foo=bar#baz")).toBe(
      "/auth/connect/<redacted>?foo=bar#baz",
    )
    expect(ServerAuth.redactPairingUrl("https://127.0.0.1:4096/auth/connect/Violin%20Garden%20Tiger%20Lamp")).toBe(
      "https://127.0.0.1:4096/auth/connect/<redacted>",
    )
    expect(ServerAuth.redactPairingUrl("/auth/connect/a/b/c?x=1")).toBe("/auth/connect/<redacted>?x=1")
    expect(ServerAuth.redactPairingUrl("/AUTH/CONNECT/secret-code")).toBe("/AUTH/CONNECT/<redacted>")
    expect(ServerAuth.redactPairingUrl("/auth/connect/")).toBe("/auth/connect/")
    expect(ServerAuth.redactPairingUrl("/auth/connect")).toBe("/auth/connect")
    expect(ServerAuth.redactPairingUrl("/api/info?a=1")).toBe("/api/info?a=1")
  })
})