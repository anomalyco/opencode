import type { Types } from "effect"
import type { GenerationOptionsFields } from "../src/effect.js"

// The shape before `GenerationOptionsFields` was derived from the `GenerationOptions` schema. Plugins see it.
interface PreviousGenerationOptionsFields {
  readonly maxTokens?: number
  readonly temperature?: number
  readonly topP?: number
  readonly topK?: number
  readonly frequencyPenalty?: number
  readonly presencePenalty?: number
  readonly seed?: number
  readonly stop?: ReadonlyArray<string>
}

// Unlike mutual assignability, this also tells readonly and optional modifiers apart.
type Exact<A, B> = (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false
type Assert<T extends true> = T

export type SameShape = Assert<Exact<GenerationOptionsFields, PreviousGenerationOptionsFields>>
export type SameMutableShape = Assert<
  Exact<Types.DeepMutable<GenerationOptionsFields>, Types.DeepMutable<PreviousGenerationOptionsFields>>
>
