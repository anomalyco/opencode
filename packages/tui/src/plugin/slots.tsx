import type { TuiPluginApi, TuiSlotContext, TuiSlotMap, TuiSlotProps } from "@opencode-ai/plugin/tui"
import { createSlot, createSolidSlotRegistry, type JSX, type SolidPlugin } from "@opentui/solid"
import { createSignal } from "solid-js"
import { isRecord } from "../util/record"

type RuntimeSlotMap = TuiSlotMap<Record<string, object>>
type SlotView = <Name extends string>(props: TuiSlotProps<Name>) => JSX.Element | null

export type HostSlotPlugin<Slots extends Record<string, object> = {}> = SolidPlugin<TuiSlotMap<Slots>, TuiSlotContext>
export type HostPluginApi = TuiPluginApi
export type HostSlots = {
  register: {
    (plugin: HostSlotPlugin): () => void
    <Slots extends Record<string, object>>(plugin: HostSlotPlugin<Slots>): () => void
  }
  dispose: () => void
}

function isHostSlotPlugin(value: unknown): value is HostSlotPlugin<Record<string, object>> {
  if (!isRecord(value)) return false
  if (typeof value.id !== "string") return false
  return isRecord(value.slots)
}

export function createSlots() {
  const empty: SlotView = () => null
  const [view, setView] = createSignal<SlotView>(empty)
  const [wrapper, setWrapper] = createSignal<SlotView>(empty)
  const [version, setVersion] = createSignal(0)
  const Slot: SlotView = (props) => view()(props)
  const Wrap: SlotView = (props) => wrapper()(props)

  return {
    Slot,
    Wrap,
    setup(api: HostPluginApi): HostSlots {
      const registry = createSolidSlotRegistry<RuntimeSlotMap, TuiSlotContext>(
        api.renderer,
        { theme: api.theme },
        {
          onPluginError(event) {
            console.error("[tui.slot] plugin error", {
              plugin: event.pluginId,
              slot: event.slot,
              phase: event.phase,
              source: event.source,
              message: event.error.message,
            })
          },
        },
      )
      const slot = createSlot<RuntimeSlotMap, TuiSlotContext>(registry)
      setView(() => (props: TuiSlotProps<string>) => slot(props))
      setWrapper(() => (props: TuiSlotProps<string>) => {
        version()
        const entry = registry.resolveEntries(props.name)[0]
        if (!entry) return props.children ?? null
        try {
          return entry.renderer(registry.context, props) ?? props.children ?? null
        } catch (cause) {
          registry.reportPluginError({
            pluginId: entry.id,
            slot: String(props.name),
            phase: "render",
            source: "solid",
            error: cause instanceof Error ? cause : new Error(String(cause)),
          })
          return props.children ?? null
        }
      })
      const unsubscribe = registry.subscribe(() => setVersion((current) => current + 1))

      return {
        register(plugin: HostSlotPlugin) {
          if (!isHostSlotPlugin(plugin)) return () => {}
          return registry.register(plugin)
        },
        dispose() {
          unsubscribe()
          setView(() => empty)
          setWrapper(() => empty)
        },
      }
    },
    clear() {
      setView(() => empty)
      setWrapper(() => empty)
    },
  }
}
