export * as CodeModeWarmup from "./warmup.js"

import { CodeMode } from "@opencode/codemode"
import { Effect, Layer } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Flag } from "../flag.js"

/**
 * Warms the Code Mode interpreter up once per process, with full Code Mode on. It runs in a background fiber after the
 * Location boots, but its first ~50 ms are synchronous, so it holds this thread that long once it starts. It only speeds
 * later scripts up, so its failures are ignored.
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
