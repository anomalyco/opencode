export * as CodeModeWarmup from "./warmup.js"

import { CodeMode } from "@opencode/codemode"
import { Effect, Layer } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Flag } from "../flag.js"

/**
 * Warms the Code Mode interpreter up in the background at boot, with full Code Mode on. It runs once per process and
 * only speeds later scripts up, so it never delays startup and its failures are ignored.
 */
export const node = makeLocationNode({
  name: "codemode-warmup",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      if (!(yield* Flag.enabled("full_codemode"))) return
      yield* CodeMode.warmup.pipe(Effect.ignoreCause, Effect.forkScoped)
    }),
  ),
  deps: [Flag.node],
})
