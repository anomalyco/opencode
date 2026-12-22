import type { Model } from "../model.js"
import type { Provider } from "../provider.js"

// Only lists filtered by ModelsDevPlugin are eligible for lazy indexing.
export const catalogModels = new WeakSet<readonly Model.Info[]>()

// Keep the reader private to Core. Built-in transforms that only mutate active models use it
// to skip inactive providers without materializing their lazy model indexes.
export const availableProviders = new WeakMap<() => readonly unknown[], () => readonly Provider.Definition[]>()
