export * as LocalModel from "./local-model.js"

import { Schema } from "effect"
import { Model } from "./model.js"
import { Provider } from "./provider.js"
import { optional } from "./schema.js"

const Size = Schema.Finite.annotate({ description: "Bytes a pull downloads" })
const Fit = Schema.Finite.annotate({
  description: "Percent of the runtime machine's model memory the download takes; over 100 does not fit",
})

/** A local model runtime that can pull models. */
export interface Runtime extends Schema.Schema.Type<typeof Runtime> {}
export const Runtime = Schema.Struct({
  providerID: Provider.ID,
  name: Schema.String,
  /** Whether its last model discovery reached it. */
  available: Schema.Boolean,
  search: Schema.Boolean,
  /** Whether cancelling a pull stops the download, or only stops reporting on it while the runtime carries on. */
  cancel: Schema.Literals(["stops", "continues"]),
}).annotate({ identifier: "LocalModel.Runtime" })

/** A repository found on a model registry. `size` and `fit` are those of its default variant. */
export interface Result extends Schema.Schema.Type<typeof Result> {}
export const Result = Schema.Struct({
  name: Schema.String,
  size: Size.pipe(optional),
  fit: Fit.pipe(optional),
  pulls: Schema.Finite.pipe(optional),
}).annotate({ identifier: "LocalModel.Result" })

/** One pullable tag of a repository, such as a quantization. */
export interface Variant extends Schema.Schema.Type<typeof Variant> {}
export const Variant = Schema.Struct({
  /** The full reference to pull. */
  name: Schema.String,
  tag: Schema.String,
  size: Size.pipe(optional),
  fit: Fit.pipe(optional),
  /** What a pull of the repository without a tag takes. */
  default: Schema.Boolean,
  /** The runtime's machine cannot run it. */
  unsupported: Schema.Boolean,
}).annotate({ identifier: "LocalModel.Variant" })

export const PullEvent = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("progress"),
    status: Schema.String,
    completed: Schema.Finite.pipe(optional),
    total: Schema.Finite.pipe(optional),
  }),
  Schema.Struct({
    type: Schema.Literal("success"),
    /** The provider's ID for the pulled model; absent when it is not listed, such as an embedding model. */
    modelID: Model.ID.pipe(optional),
  }),
  Schema.Struct({ type: Schema.Literal("error"), message: Schema.String }),
]).annotate({ identifier: "LocalModel.PullEvent" })
export type PullEvent = typeof PullEvent.Type
