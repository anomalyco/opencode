import { expect } from "bun:test"
import type { EndpointBuilder } from "@number0/iroh"
import { Effect } from "effect"
import { Iroh } from "@opencode/core/machine/iroh"
import { it } from "./lib/effect"

it.effect("allows relays only when the policy opts in", () =>
  Effect.sync(() => {
    const calls: Array<string> = []
    // SAFETY: the policy calls only these two builder methods; the rest of the native binding is absent in this test.
    const builder = {
      applyN0: () => calls.push("applyN0"),
      applyN0DisableRelay: () => calls.push("applyN0DisableRelay"),
    } as unknown as EndpointBuilder
    Iroh.applyRelayPolicy(builder, false)
    Iroh.applyRelayPolicy(builder, true)
    expect(calls).toEqual(["applyN0DisableRelay", "applyN0"])
  }),
)
