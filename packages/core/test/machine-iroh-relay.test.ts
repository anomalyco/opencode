import { expect } from "bun:test"
import type { EndpointBuilder } from "@number0/iroh"
import { Effect } from "effect"
import { Iroh } from "@opencode/core/machine/iroh"
import { it } from "./lib/effect"

it.effect("chooses relays or direct paths for the Iroh binding", () =>
  Effect.sync(() => {
    const calls: Array<string> = []
    // SAFETY: the policy calls only these two builder methods; the rest of the native binding is absent in this test.
    const builder = {
      applyN0: () => calls.push("applyN0"),
      applyN0DisableRelay: () => calls.push("applyN0DisableRelay"),
    } as unknown as EndpointBuilder
    Iroh.applyRelayPolicy(builder, true)
    Iroh.applyRelayPolicy(builder, false)
    expect(calls).toEqual(["applyN0DisableRelay", "applyN0"])
  }),
)
