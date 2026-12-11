import { pluginAI } from "@opencode/plugin/runtime-ai"

// Plugins' `@opencode/ai` imports resolve to these through the prelude's module hooks. They load on a plugin's first
// import, since `@opencode/ai` isn't initialized yet while this module runs.
const key = Symbol.for("opencode.ai")
let loaded: ReturnType<typeof pluginAI> | undefined
;(globalThis as typeof globalThis & { [key]?: unknown })[key] = () => (loaded ??= pluginAI())
