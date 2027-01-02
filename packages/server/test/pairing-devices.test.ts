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

describe("128-bit pairing token helpers", () => {
  test("encodePairToken matches blood-p2p opencode-pair-token/1 golden vectors", () => {
    const vectors: ReadonlyArray<readonly [string, string]> = [
      ["00112233445566778899aabbccddeeff", "ABEiM0RVZneImaq7zN3u_w"],
      ["fbfefdfcfbfaf9f8f7f6f5f4f3f2f1f2", "-_79_Pv6-fj39vX08_Lx8g"],
      ["00000000000000000000000000000000", "AAAAAAAAAAAAAAAAAAAAAA"],
      ["ffffffffffffffffffffffffffffffff", "_____________________w"],
    ]
    for (const [hex, expected] of vectors) {
      expect(ServerPairing.encodePairToken(Buffer.from(hex, "hex"))).toBe(expected)
    }
    expect(ServerPairing.encodePairToken()).toMatch(/^[A-Za-z0-9_-]{21}[AQgw]$/)
    expect(() => ServerPairing.encodePairToken(new Uint8Array(15))).toThrow(RangeError)
    expect(() => ServerPairing.encodePairToken(new Uint8Array(17))).toThrow(RangeError)
  })

  test("parsePairToken matches blood-p2p valid and invalid vectors and stays case-sensitive", () => {
    const valid: ReadonlyArray<readonly [string, string]> = [
      ["ABEiM0RVZneImaq7zN3u_w", "00112233445566778899aabbccddeeff"],
      ["  \tABEiM0RVZneImaq7zN3u_w\r\n ", "00112233445566778899aabbccddeeff"],
      ["https://opencode.ai/pair#ABEiM0RVZneImaq7zN3u_w", "00112233445566778899aabbccddeeff"],
      ["https://opencode.ai#ABEiM0RVZneImaq7zN3u_w", "00112233445566778899aabbccddeeff"],
      ["https://opencode.ai/pair/ignored?x=1#ABEiM0RVZneImaq7zN3u_w", "00112233445566778899aabbccddeeff"],
      ["https://host.example/auth/connect/ABEiM0RVZneImaq7zN3u_w?x=1", "00112233445566778899aabbccddeeff"],
      ["https://host.example/auth/connect/ABEiM0RVZneImaq7zN3u_w/", "00112233445566778899aabbccddeeff"],
      ["https://host.example/auth/connect/ABEiM0RVZneImaq7zN3u_w#", "00112233445566778899aabbccddeeff"],
      ["/auth/connect/-_79_Pv6-fj39vX08_Lx8g?a=b", "fbfefdfcfbfaf9f8f7f6f5f4f3f2f1f2"],
    ]
    for (const [input, expectedHex] of valid) {
      const parsed = ServerPairing.parsePairToken(input)
      expect(parsed.ok).toBe(true)
      if (parsed.ok) {
        expect(Buffer.from(parsed.bytes).toString("hex")).toBe(expectedHex)
      }
    }

    // allowUrl: false rejects URLs and paths.
    expect(
      ServerPairing.parsePairToken("https://opencode.ai/pair#ABEiM0RVZneImaq7zN3u_w", { allowUrl: false }),
    ).toEqual({ ok: false, reason: "invalid_token" })
    expect(ServerPairing.parsePairToken("/auth/connect/ABEiM0RVZneImaq7zN3u_w", { allowUrl: false })).toEqual({
      ok: false,
      reason: "invalid_token",
    })

    // Case is preserved (never lowercased).
    const lower = ServerPairing.parsePairToken("abeim0rvzneimaq7zn3u_w")
    expect(lower.ok).toBe(true)
    if (lower.ok) expect(lower.code).toBe("abeim0rvzneimaq7zn3u_w")

    const invalid = [
      "",
      "   ",
      "ABEiM0RVZneImaq7zN3u_",
      "ABEiM0RVZneImaq7zN3u_wA",
      "ABEiM0RVZneImaq7zN3u_w==",
      "ABEiM0RVZneImaq7zN3u_B",
      "AAAAAAAAAAAAAAAAAAAAAB",
      "AAAAAAAAAAAAAAAAAAAAAP",
      "AAAAAAAAAAAAAAAAAAAAAR",
      "AAAAAAAAAAAAAAAAAAAAA+",
      "AAAAAAAAAAAAAAAAAAAAA/",
      "https://ABEiM0RVZneImaq7zN3u_w",
      "https://opencode.ai/pair#short",
      "#ABEiM0RVZneImaq7zN3u_w",
    ]
    for (const input of invalid) {
      expect(ServerPairing.parsePairToken(input)).toEqual({ ok: false, reason: "invalid_token" })
    }

    expect(ServerPairing.parsePairToken("AAAAAAAAAAAAAAAAAAAAAé")).toEqual({
      ok: false,
      reason: "non_ascii",
    })
  })

  test("hashPairToken uses opencode-pair-token.v1.code-hash domain separation", () => {
    const token = "ABEiM0RVZneImaq7zN3u_w"
    const expected = createHash("sha256")
      .update("opencode-pair-token.v1.code-hash")
      .update(Buffer.from([0]))
      .update(token)
      .digest("hex")
    expect(ServerPairing.hashPairToken(token)).toBe(expected)
    expect(ServerPairing.hashPairToken(token.toLowerCase())).not.toBe(expected)
  })

  test("normalizeCodeForRedirect trims ASCII whitespace only and preserves case", () => {
    expect(ServerPairing.normalizeCodeForRedirect("ABEiM0RVZneImaq7zN3u_w")).toBe("ABEiM0RVZneImaq7zN3u_w")
    expect(ServerPairing.normalizeCodeForRedirect("  \tABEiM0RVZneImaq7zN3u_w\r\n ")).toBe("ABEiM0RVZneImaq7zN3u_w")
    expect(ServerPairing.normalizeCodeForRedirect("AbCdEf0123456789_-legacy")).toBe("AbCdEf0123456789_-legacy")
    expect(ServerPairing.normalizeCodeForRedirect("foo/ABEiM0RVZneImaq7zN3u_w")).toBe("foo/ABEiM0RVZneImaq7zN3u_w")
  })
})

describe("ServerPairing legacy compatibility and Devices token lifecycle", () => {
  test("legacy issue/issueLegacy/consume preserves 16-byte base64url codes without an id", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const legacy = yield* pairing.issueLegacy()
        expect(legacy.expires_in).toBe(300)
        expect(legacy.code).toMatch(/^[A-Za-z0-9_-]{22}$/)
        expect("id" in legacy).toBe(false)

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

  test("issueToken caps active codes at 8 and evicts the oldest with onClose('cancelled')", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const closed: Array<{ id: string; reason: ServerPairing.CloseReason }> = []
        const issued: Array<ServerPairing.IssuedTokenInvitation> = []

        for (let i = 0; i < 8; i++) {
          const inv = yield* pairing.issueToken({
            publishHook: {
              onClose: (reason, ctx) => {
                closed.push({ id: ctx.id, reason })
              },
            },
          })
          expect(inv.id.startsWith("pair_")).toBe(true)
          expect(inv.expires_in).toBe(300)
          expect(inv.workerOnly).toBe(false)
          expect(ServerPairing.parsePairToken(inv.code, { allowUrl: false }).ok).toBe(true)
          issued.push(inv)
        }
        expect(yield* pairing.activeCount()).toBe(8)
        expect(closed).toEqual([])

        // 9th invitation evicts the 1st.
        const ninth = yield* pairing.issueToken()
        expect(yield* pairing.activeCount()).toBe(8)
        expect(closed).toEqual([{ id: issued[0].id, reason: "cancelled" }])
        expect(yield* pairing.status(issued[0].id)).toEqual({ state: "cancelled" })
        expect(yield* pairing.status(ninth.id)).toEqual({ state: "pending" })

        // Evicted 1st code cannot be redeemed; 2nd code works with surrounding ASCII whitespace.
        const evictedRes = yield* pairing.consumeHttp(issued[0].code)
        expect(evictedRes).toEqual({ ok: false, reason: "invalid_code" })

        const secondRes = yield* pairing.consumeHttp(`  ${issued[1].code}\n`)
        expect(secondRes.ok).toBe(true)
        expect(yield* pairing.status(issued[1].id)).toEqual({ state: "paired" })
      }),
    ))

  test("invalid guesses and wrong case never burn active 128-bit pairing tokens", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service

        // With 0 active codes, misses fail with no_active_codes.
        for (let i = 0; i < 15; i++) {
          expect(yield* pairing.consumeHttp("AAAAAAAAAAAAAAAAAAAAAA")).toEqual({
            ok: false,
            reason: "no_active_codes",
          })
        }

        const closed: Array<{ id: string; reason: ServerPairing.CloseReason }> = []
        const a = yield* pairing.issueToken({
          onClose: (reason, ctx) => {
            closed.push({ id: ctx.id, reason })
          },
        })
        const b = yield* pairing.issueToken({
          onClose: (reason, ctx) => {
            closed.push({ id: ctx.id, reason })
          },
        })

        // More than 10 wrong guesses must not burn active invitations.
        for (let i = 0; i < 25; i++) {
          expect(yield* pairing.consumeHttp(`not-a-valid-code-${i}`)).toEqual({
            ok: false,
            reason: "invalid_code",
          })
        }
        // Flipping case must fail (tokens are case-sensitive).
        const flipped = a.code === a.code.toLowerCase() ? a.code.toUpperCase() : a.code.toLowerCase()
        expect(yield* pairing.consumeHttp(flipped)).toEqual({ ok: false, reason: "invalid_code" })
        expect(yield* pairing.activeCount()).toBe(2)
        expect(closed).toEqual([])

        const okA = yield* pairing.consumeHttp(a.code, { id: "dev_1", name: "Phone", role: "client" })
        expect(okA.ok).toBe(true)
        expect(yield* pairing.status(a.id)).toEqual({
          state: "paired",
          device: { id: "dev_1", name: "Phone", role: "client" },
        })
        expect(yield* pairing.status(b.id)).toEqual({ state: "pending" })
        expect((yield* pairing.consumeHttp(b.code)).ok).toBe(true)
      }),
    ))

  test("60-second just-redeemed set distinguishes racing mobile QR requests (HTTP and P2P)", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const used: Array<{ id: string; device?: ServerPairing.DeviceSummary }> = []

        const inv1 = yield* pairing.issueToken({
          onUsed: (device, ctx) => {
            used.push({ id: ctx.id, device })
          },
        })
        const inv2 = yield* pairing.issueToken({
          onUsed: (device, ctx) => {
            used.push({ id: ctx.id, device })
          },
        })
        const inv3 = yield* pairing.issueToken()

        // HTTP redemption: racing URLs hit just-redeemed.
        const win = yield* pairing.consumeHttp(inv1.code, { id: "dev_ios", name: "iPhone", role: "client" })
        expect(win.ok).toBe(true)
        expect(used).toEqual([{ id: inv1.id, device: { id: "dev_ios", name: "iPhone", role: "client" } }])

        for (let i = 0; i < 12; i++) {
          const race = yield* pairing.consumeHttp(` ${inv1.code} `)
          expect(race).toEqual({ ok: false, reason: "just_redeemed" })
        }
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

        // Racing HTTP request for inv2 hits just-redeemed.
        expect(yield* pairing.consumeHttp(inv2.code)).toEqual({ ok: false, reason: "just_redeemed" })

        // At 59s, still in just-redeemed.
        yield* TestClock.adjust("59 seconds")
        expect(yield* pairing.consumeHttp(inv1.code)).toEqual({ ok: false, reason: "just_redeemed" })

        // At 60s, just-redeemed expires; retrying inv1 while inv3 is active returns invalid_code.
        yield* TestClock.adjust("1 seconds")
        expect(yield* pairing.consumeHttp(inv1.code)).toEqual({ ok: false, reason: "invalid_code" })
        expect(yield* pairing.status(inv3.id)).toEqual({ state: "pending" })
      }),
    ))

  test("workerOnly invitations are refused at /auth/connect without consuming them", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const worker = yield* pairing.issueToken({ workerName: "gpu-1" })
        expect(worker.workerOnly).toBe(true)
        expect(worker.workerName).toBe("gpu-1")

        const meta = yield* pairing.get(worker.id)
        expect(meta?.workerOnly).toBe(true)
        expect(meta?.workerName).toBe("gpu-1")

        for (let i = 0; i < 12; i++) {
          expect(yield* pairing.consumeHttp(worker.code)).toEqual({ ok: false, reason: "worker_only" })
        }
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

  test("reserveP2p blocks concurrent HTTP redemption and duplicate claims while honoring cancel and expiry", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service

        // 1. P2P reservation blocks HTTP, duplicate reserveP2p, and wrong/missing claimId; matching claimId commits.
        const inv1 = yield* pairing.issueToken()
        const claim1 = yield* pairing.reserveP2p(inv1.id)
        expect(claim1).toBeDefined()
        expect(yield* pairing.reserveP2p(inv1.id)).toBeUndefined()
        expect(yield* pairing.consumeHttp(inv1.code)).toEqual({ ok: false, reason: "just_redeemed" })
        expect(yield* pairing.status(inv1.id)).toEqual({ state: "pending" })
        expect(yield* pairing.consumeP2p(inv1.id, { id: "dev_1", role: "client" })).toBe(false)
        expect(yield* pairing.consumeP2p(inv1.id, { id: "dev_1", role: "client" }, "claim_wrong")).toBe(false)
        expect(yield* pairing.consumeP2p(inv1.id, { id: "dev_1", name: "Phone", role: "client" }, claim1)).toBe(true)
        expect(yield* pairing.consumeP2p(inv1.id, { id: "dev_1", role: "client" }, claim1)).toBe(false)
        expect(yield* pairing.status(inv1.id)).toEqual({
          state: "paired",
          device: { id: "dev_1", name: "Phone", role: "client" },
        })

        // 2. HTTP redemption first prevents P2P reservation.
        const inv2 = yield* pairing.issueToken()
        expect((yield* pairing.consumeHttp(inv2.code)).ok).toBe(true)
        expect(yield* pairing.reserveP2p(inv2.id)).toBeUndefined()

        // 3. Cancellation and policy cancelAll invalidate an in-flight reservation.
        const inv3 = yield* pairing.issueToken()
        const claim3 = yield* pairing.reserveP2p(inv3.id)
        expect(claim3).toBeDefined()
        expect(yield* pairing.cancel(inv3.id, "cancelled")).toBe(true)
        expect(yield* pairing.consumeP2p(inv3.id, { id: "dev_3", role: "client" }, claim3)).toBe(false)
        expect(yield* pairing.status(inv3.id)).toEqual({ state: "cancelled" })

        const inv4 = yield* pairing.issueToken()
        const claim4 = yield* pairing.reserveP2p(inv4.id)
        expect(claim4).toBeDefined()
        expect(yield* pairing.cancelAll("policy")).toBe(1)
        expect(yield* pairing.consumeP2p(inv4.id, { id: "dev_4", role: "client" }, claim4)).toBe(false)
        expect(yield* pairing.status(inv4.id)).toEqual({ state: "policy" })

        // 4. Expiry invalidates an in-flight reservation.
        const inv5 = yield* pairing.issueToken()
        const claim5 = yield* pairing.reserveP2p(inv5.id)
        expect(claim5).toBeDefined()
        yield* TestClock.adjust(ServerPairing.TTL)
        expect(yield* pairing.consumeP2p(inv5.id, { id: "dev_5", role: "client" }, claim5)).toBe(false)
        expect(yield* pairing.status(inv5.id)).toEqual({ state: "expired" })
      }),
    ))

  test("cancel, cancelAll, expiry, setPairedDevice, terminal retention, and fault-isolated hooks", () =>
    runWithPairing(
      Effect.gen(function* () {
        const pairing = yield* ServerPairing.Service
        const events: Array<string> = []

        const inv1 = yield* pairing.issueToken({
          onClose: (reason) => {
            events.push(`inv1:${reason}`)
            throw new Error("boom in hook")
          },
        })
        const inv2 = yield* pairing.issueToken({
          onClose: (reason) =>
            Effect.sync(() => {
              events.push(`inv2:${reason}`)
            }),
        })
        const inv3 = yield* pairing.issueToken({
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

        // cancelAll("policy") clears remaining active codes.
        expect(yield* pairing.cancelAll("policy")).toBe(1)
        expect(yield* pairing.status(inv2.id)).toEqual({ state: "policy" })
        expect(events).toEqual(["inv1:cancelled", "inv2:policy"])

        // Passive TTL expiry after 5 minutes fires onClose("expired").
        const inv4 = yield* pairing.issueToken({
          onClose: (reason) => {
            events.push(`inv4:${reason}`)
          },
        })

        yield* TestClock.adjust("5 minutes")
        expect(yield* pairing.status(inv4.id)).toEqual({ state: "expired" })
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

  test("revokeMatching(isDevicePrincipal) closes device and worker handles (including worker:password) without closing password or legacy sessions", () => {
    const tracker = DeviceStreamTracker.make()
    const closed: string[] = []
    const legacyHash = "a".repeat(64)
    for (const id of [
      DeviceStreamTracker.PASSWORD_PRINCIPAL_ID,
      "old_legacy1",
      legacyHash,
      "dev_client1",
      "gpu-1",
      DeviceStreamTracker.workerPrincipalId("password"),
      "worker::handshake",
    ]) {
      tracker.register(id, { close: () => closed.push(id) })
    }

    expect(tracker.revokeMatching(DeviceStreamTracker.isDevicePrincipal)).toBe(4)
    expect(closed.sort()).toEqual(["dev_client1", "gpu-1", "worker::handshake", "worker:password"])
    expect(tracker.activeCount(DeviceStreamTracker.PASSWORD_PRINCIPAL_ID)).toBe(1)
    expect(tracker.activeCount("old_legacy1")).toBe(1)
    expect(tracker.activeCount(legacyHash)).toBe(1)

    // Policy deny (revokeAllPaired) also closes legacy sessions while still leaving password open.
    expect(tracker.revokeAllPaired()).toBe(2)
    expect(tracker.activeCount(DeviceStreamTracker.PASSWORD_PRINCIPAL_ID)).toBe(1)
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