import type { Api } from "./api.js"
import type { DecisionModelCompatibility } from "./decision.js"
import type { CompactionOperations } from "./route/client.js"
import type {
  Capabilities,
  Cost,
  LanguageModelCompatibility,
  Limits,
  Modalities,
  ModelID,
  NativeOptions,
  ProviderID,
  RequestOptions,
  TransportOptions,
} from "./schema/index.js"

/**
 * A model on one provider's API, as plain data: what it does (`kind`), its IDs, the API it is reached through with
 * its host's connection, and what is known about it. Copy one with a spread; there is no class to construct.
 */
export type Model<
  K extends Api.Kind = Api.Kind,
  Options extends NativeOptions = NativeOptions,
  Compact extends CompactionOperations | undefined = CompactionOperations | undefined,
> = K extends Api.Kind
  ? {
      readonly kind: K
      readonly id: ModelID
      readonly provider: ProviderID
      /** Type only: the provider options requests on this model take. */
      readonly "~options"?: Options
    } & Fields<Compact>[K]
  : never

/** What a model of each kind carries beside its kind and IDs. */
export interface Fields<Compact extends CompactionOperations | undefined> {
  readonly language: {
    // The body type is internal to the API's codec.
    // oxlint-disable-next-line typescript-eslint/no-explicit-any
    readonly api: Api.Http<string, Compact, any, any>
    readonly options?: RequestOptions
    readonly capabilities?: Capabilities
    readonly compatibility?: LanguageModelCompatibility
    readonly limits?: Limits
    readonly cost?: Cost
    readonly modalities?: Modalities
  }
  readonly image: Deployment<"image">
  readonly speech: Deployment<"speech">
  readonly transcription: Deployment<"transcription">
  readonly video: Deployment<"video">
  readonly decision: Deployment<"decision"> & {
    /** How the host takes media. */
    readonly compatibility?: DecisionModelCompatibility
  }
  readonly embedding: Deployment<"embedding">
}

/** What a media, decision or embedding model carries: its API and deployment defaults. */
export interface Deployment<K extends Exclude<Api.Kind, "language">> {
  readonly api: Api.KindMap[K]["api"]
  /** Deployment `http` settings, below each request's own. */
  readonly transport?: TransportOptions
  /** Defaults under each request's `native`, such as options a provider package reads from its settings. */
  readonly native?: NativeOptions
}

/** Whether `value` is a model of `kind`. */
export const isModel = <K extends Api.Kind>(value: unknown, kind: K): value is Model<K> =>
  typeof value === "object" && value !== null && "kind" in value && value.kind === kind
