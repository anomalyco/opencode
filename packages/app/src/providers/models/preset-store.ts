import { createRoot } from "solid-js"
import { Schema } from "effect"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { usePlatform, type Platform } from "@/runtime/platform/platform"
import type { Preset } from "./presets"

export const ModelPresetsSchema = Persistence.struct({
  // Absent until the first edit: until then the presets follow the favorite and recent models.
  items: Persistence.optional(
    Persistence.array(
      Persistence.struct({
        providerID: Schema.String,
        modelID: Schema.String,
        variant: Persistence.optional(Schema.String),
        speed: Persistence.optional(Schema.String),
      }),
    ),
  ),
  // Set once the note that speeds moved onto their models has been dismissed.
  speedsNoted: Persistence.optional(Schema.Boolean),
})

type Store = ReturnType<typeof open>

// One list for the window: the composer's menu and the preset commands edit and read the same presets.
let shared: Store | undefined

/** The saved model presets, shared by every composer. */
export function useModelPresets() {
  const platform = usePlatform()

  return (shared ??= createRoot(() => open(platform)))
}

function open(platform: Platform) {
  const [store, setStore] = persisted(
    { ...Persist.global("model.presets"), sync: true },
    ModelPresetsSchema,
    {},
    platform,
  )

  return {
    /** The saved list, or nothing while the presets still follow favorites and recent models. */
    saved: (): readonly Preset[] | undefined => store.items,
    speedsNoted: () => !!store.speedsNoted,
    noteSpeeds: () => setStore("speedsNoted", true),
    // A fresh object per preset: the store merges into what it holds, so callers' objects never enter it.
    save: (presets: readonly Preset[]) =>
      setStore(
        "items",
        presets.map((preset) => ({ ...preset })),
      ),
  }
}
