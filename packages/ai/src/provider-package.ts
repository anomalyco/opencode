import type { LanguageModel, NativeOptions } from "./schema/index.js"
import type { CompactionCapability } from "./api.js"

/**
 * Flat, serializable settings for `model(modelID, settings)`. Each entrypoint declares the connection keys it
 * reads; every other key is a request option for the route's protocol.
 */
export interface Settings extends Readonly<Record<string, unknown>> {
  readonly baseURL?: string
  readonly headers?: Readonly<Record<string, string>>
  readonly body?: Readonly<Record<string, unknown>>
}

/** A package path's settings argument: the provider's settings plus any other key, optional when every key is. */
export type Arguments<ProviderSettings> = {} extends ProviderSettings
  ? [settings?: ProviderSettings & Settings]
  : [settings: ProviderSettings & Settings]

export interface Definition<
  ProviderSettings extends object = Settings,
  Options extends NativeOptions = NativeOptions,
  Compact extends CompactionCapability | undefined = CompactionCapability | undefined,
> {
  readonly model: (modelID: string, settings: ProviderSettings & Settings) => LanguageModel<Options, Compact>
  /** Set by a package whose `provider` setting names the provider its models report, as a compatible host's does. */
  readonly namesProvider?: true
}

/** A provider's `model` export. */
export type Model<
  ProviderSettings extends object = Settings,
  Options extends NativeOptions = NativeOptions,
  Compact extends CompactionCapability | undefined = CompactionCapability | undefined,
> = (modelID: string, ...settings: Arguments<ProviderSettings>) => LanguageModel<Options, Compact>

export * as ProviderPackage from "./provider-package.js"
