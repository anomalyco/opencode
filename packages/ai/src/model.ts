import type { Api } from "./api.js"
import type { AuthSource } from "./auth-source.js"
import { isRecord } from "./utils/record.js"
import type { DecisionModelCompatibility } from "./decision.js"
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
  Compact extends Api.CompactionCapability | undefined = Api.CompactionCapability | undefined,
> = K extends Api.Kind
  ? {
      readonly kind: K
      readonly id: ModelID
      readonly provider: ProviderID
      /** The provider's credential, shared by every model it builds. A request's own `apiKey` wins. */
      readonly auth: AuthSource
      /** Type only: the provider options requests on this model take. */
      readonly "~options"?: Options
    } & Fields<Compact>[K]
  : never

/** What a model of each kind carries beside its kind and IDs. */
export interface Fields<Compact extends Api.CompactionCapability | undefined> {
  readonly language: {
    /** The API the model is reached through: its name, kind and host facts. */
    readonly api: Api.LanguageApi<string, NativeOptions, Compact> & Api.Host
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
  /** The API the model is reached through: its name, kind and host facts. */
  readonly api: Api.KindMap[K]["view"] & Api.Host
  /** Deployment `http` settings, below each request's own. */
  readonly transport?: TransportOptions
  /** Defaults under each request's `native`, such as options a provider package reads from its settings. */
  readonly native?: NativeOptions
}

/** Whether `value` is a model of `kind`. */
export const isModel = <K extends Api.Kind>(value: unknown, kind: K): value is Model<K> =>
  isRecord(value) &&
  value.kind === kind &&
  typeof value.id === "string" &&
  typeof value.provider === "string" &&
  isRecord(value.api) &&
  typeof value.api.name === "string"
