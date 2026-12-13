import { Popover } from "@kobalte/core/popover"
import { batch, createEffect, createMemo, For, Match, on, onCleanup, onMount, Show, Switch } from "solid-js"
import { createStore } from "solid-js/store"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Keybind } from "@opencode/ui/keybind"
import { MenuScroll } from "@opencode/ui/menu-scroll"
import { Tooltip } from "@opencode/ui/tooltip"
import { popularProviders } from "@/providers/catalog/providers"
import { useLanguage } from "@/runtime/i18n/language"
import { formatKeybind, useCommand } from "@/shell/commands/command"
import { IS_MAC } from "@/shell/commands/keymap"
import { useModelPresets } from "./preset-store"
import {
  accountOf,
  boltsOf,
  effortScale,
  makerOf,
  movePreset,
  offerOf,
  offerQuery,
  PRESET_SLOTS,
  sameModels,
  samePreset,
  speedFor,
  speedQuery,
  stepEffort,
  toggleSpeed,
  type Offer,
  type Preset,
  type Speed,
} from "./presets"
import { ProviderModelIcon } from "./provider-group"
import { matchesModelSearch } from "./search"
import type { ModelSelection } from "./selection"
import { orderedSpeeds } from "./speed"
import "./preset-menu.css"

type Item = ReturnType<ModelSelection["list"]>[number]

type Row =
  | {
      readonly kind: "preset"
      readonly id: string
      readonly preset: Preset
      readonly item: Item
      readonly index: number
    }
  | { readonly kind: "model"; readonly id: string; readonly preset: Preset; readonly item: Item }

/** One line of the list: a row to pick, a provider's heading, or a note about speeds. */
type Entry =
  | { readonly type: "row"; readonly row: Row; readonly number?: number; readonly host?: string }
  | { readonly type: "heading"; readonly label: string; readonly count: number | undefined }
  | { readonly type: "moved" }
  | { readonly type: "found"; readonly speed: string; readonly count: number }
  | { readonly type: "offered"; readonly free: boolean; readonly count: number }

// A press on the composer's model command opens the menu of the composer in use.
const [request, setRequest] = createStore({ count: 0, handled: 0 })

/** Opens or closes the preset menu of the composer in use, as the model command does. */
export function toggleModelPresetMenu() {
  setRequest("count", (count) => count + 1)
}

const keyOf = (item: Item) => ({ providerID: item.provider.id, modelID: item.id })

const sortByProvider = (a: Item, b: Item) => {
  const left = popularProviders.indexOf(a.provider.id)
  const right = popularProviders.indexOf(b.provider.id)

  if (left !== right) return (left < 0 ? Infinity : left) - (right < 0 ? Infinity : right)

  return a.provider.name.localeCompare(b.provider.name) || a.name.localeCompare(b.name)
}

// A Console workspace's providers are named "Workspace / Provider".
const providerName = (item: Item) =>
  item.provider.integrationID === "opencode"
    ? (item.provider.name.split(" / ").at(-1) ?? item.provider.name)
    : item.provider.name

const KNOWN_SPEEDS = ["fast", "priority", "ultrafast", "flex", "standby"] as const

// Effort names that crowd the row once a model has many levels and a speed beside them.
const SHORT_EFFORTS = new Map([
  ["minimal", "min"],
  ["medium", "med"],
  ["xhigh", "xhigh"],
])

function useSpeedName() {
  const language = useLanguage()

  return (speed: string | undefined) => {
    if (speed === undefined) return language.t("model.speed.standard")
    const known = KNOWN_SPEEDS.find((item) => item === speed)

    return known ? language.t(`model.speed.${known}`) : speed.charAt(0).toUpperCase() + speed.slice(1)
  }
}

/** Keys as one label: "⌘1" on macOS, "Ctrl+1" elsewhere. */
const keysLabel = (keys: readonly string[]) => keys.join(IS_MAC ? "" : "+")

/** A footer hint: its keys in one chip, then what they do. */
function Hint(props: { keys: string; label: string }) {
  return (
    <span data-slot="model-presets-hint">
      <kbd>{props.keys}</kbd>
      {props.label}
    </span>
  )
}

// Rows the "On offer" group shows before a search for "free" or "deals" is needed for the rest.
const OFFER_ROWS = 6

// A model's own row, where the changes made to it while the menu is open are kept, wherever it shows.
const tweakID = (row: { readonly id: string }) => row.id.replace(/^offer:/, "")

const formatFactor = (factor: number) => (factor === 0.5 ? "½×" : `${Number(factor.toFixed(1))}×`)

/**
 * The presets and what the menu and the preset commands do with them. A preset is a model with its effort and speed,
 * so switching between a few of them takes one action.
 */
export function createModelPresets(input: { model: ModelSelection }) {
  const store = useModelPresets()
  const speedsOf = (item: Item): readonly Speed[] => input.model.speed?.available(keyOf(item)) ?? []

  const listed = createMemo(() => input.model.list().filter((item) => input.model.visible(keyOf(item))))

  const catalog = createMemo(
    () => new Map(input.model.list().map((item) => [`${item.provider.id}:${item.id}`, item] as const)),
  )

  const find = (preset: Preset) => catalog().get(`${preset.providerID}:${preset.modelID}`)
  const variantsOf = (item: Item) => Object.keys(item.variants ?? {})
  // The effort a model runs at when nothing names one: the one last used with it.
  const variantOf = (item: Item) => input.model.variant.current(keyOf(item))

  const currentItem = () => input.model.standard?.() ?? input.model.current()

  const current = createMemo((): Preset | undefined => {
    const item = currentItem()

    return item && { ...keyOf(item), variant: input.model.variant.current(), speed: input.model.speed?.current() }
  })

  // A preset saved for a model's own speed entry ("gpt-5.5-fast") is that model at that speed.
  const resolve = (preset: Preset): Preset => {
    if (find(preset)) return preset
    const model = input.model.speed?.resolve(preset)

    return model?.speed ? { ...preset, modelID: model.modelID, speed: model.speed } : preset
  }

  const sameModel = (a: Preset, b: Preset) => a.providerID === b.providerID && a.modelID === b.modelID
  const isFavorite = (preset: Preset) => input.model.favorite.list().some((item) => sameModel(keyOf(item), preset))

  // The favorites: the models starred anywhere in the app, each at the effort and speed saved for it here, in the
  // order saved here. A model starred elsewhere joins at the effort last used with it and the speed it was starred at.
  const presets = createMemo((): Preset[] => {
    const saved = (store.saved() ?? []).map(resolve).filter(isFavorite)

    const added = input.model.favorite
      .list()
      .filter((item) => !saved.some((preset) => sameModel(preset, keyOf(item))))
      .map(
        (item): Preset => ({
          ...keyOf(item),
          variant: variantOf(item),
          speed: input.model.speed?.favorite(keyOf(item)),
        }),
      )

    return [...saved, ...added]
  })

  // Presets whose model the catalog still offers, with their place in the saved list, in the order the menu lists
  // them: one provider's presets sit together, in the order their providers first appear. Their numbers and the
  // number keys follow this order, so they always count down the list.
  const valid = createMemo(() => {
    const entries = presets().flatMap((saved, index) => {
      const preset = resolve(saved)
      const item = find(preset)

      return item ? [{ preset, item, index }] : []
    })

    return [...new Set(entries.map((entry) => accountOf(entry.item)))].flatMap((account) =>
      entries.filter((entry) => accountOf(entry.item) === account),
    )
  })

  const apply = (preset: Preset) =>
    batch(() => {
      input.model.set({ providerID: preset.providerID, modelID: preset.modelID }, { recent: true })

      // Picking a model restores the speed last used with it; a preset names its own.
      if (input.model.speed && input.model.speed.current() !== preset.speed) input.model.speed.set(preset.speed)
      input.model.variant.set(preset.variant)
    })

  return {
    listed,
    find,
    variantsOf,
    variantOf,
    speedsOf,
    current,
    currentItem,
    presets,
    valid,
    apply,
    save: store.save,
    /** Stars a model at an effort and speed: it joins the favorites here and everywhere else in the app. */
    favorite(preset: Preset) {
      batch(() => {
        store.save([...presets(), preset])

        if (!isFavorite(preset)) input.model.favorite.toggle(preset)
      })
    },
    /** Unstars one favorite; the model stops being a favorite once none of its favorites is left. */
    unfavorite(index: number) {
      const list = presets()
      const removed = list[index]

      if (!removed) return
      const rest = list.filter((_, place) => place !== index)

      batch(() => {
        store.save(rest)

        if (!rest.some((preset) => sameModel(preset, removed)) && isFavorite(removed))
          input.model.favorite.toggle(removed)
      })
    },
    speedsNoted: store.speedsNoted,
    noteSpeeds: store.noteSpeeds,
    /** Keeps the favorites' order as it shows, once the menu opens. */
    settle() {
      if (!store.saved()) store.save(presets())
    },
    /** Switches to the preset a number key names. */
    switchTo(number: number) {
      const entry = valid()[number - 1]

      if (entry) apply(entry.preset)
    },
  }
}

export function ModelPresetControl(props: {
  model: ModelSelection
  title: string
  keybind: string[]
  onClose: () => void
}) {
  const language = useLanguage()
  const controller = createModelPresets({ model: props.model })
  const [state, setState] = createStore({ open: false })
  let trigger: HTMLButtonElement | undefined

  const setOpen = (open: boolean) => {
    if (open) controller.settle()
    setState("open", open)
  }

  // Several composers can be mounted at once: the one holding focus answers, else the first one on screen.
  createEffect(
    on(
      () => request.count,
      (count) => {
        if (!trigger || trigger.offsetParent === null) return

        const answer = () => {
          if (request.handled === count) return
          setRequest("handled", count)
          setOpen(!state.open)
        }

        if (state.open || trigger.closest('[data-component="composer"]')?.contains(document.activeElement))
          return answer()
        queueMicrotask(answer)
      },
      { defer: true },
    ),
  )

  const item = () => controller.currentItem()

  return (
    <Popover open={state.open} onOpenChange={setOpen} placement="top-start" gutter={6}>
      <Tooltip
        inactive={state.open}
        placement="top"
        value={
          <>
            {props.title}
            <Keybind keys={props.keybind} variant="neutral" />
          </>
        }
      >
        <Popover.Trigger
          as={Button}
          ref={(element: HTMLButtonElement) => {
            trigger = element
          }}
          data-action="composer-model"
          data-control-type="presets"
          variant="ghost-muted"
          size="normal"
          class="min-w-0 max-w-[60cqw] justify-start ![font-weight:440]"
          style={{ height: "28px" }}
          aria-label={props.title}
          onMouseDown={(event: MouseEvent) => event.preventDefault()}
        >
          <Show when={item()}>{(value) => <PresetIcon item={value()} />}</Show>
          <span class="flex min-w-0 items-baseline gap-1.5 whitespace-nowrap leading-4">
            <bdi class="min-w-0 truncate">{item()?.name ?? language.t("dialog.model.select.title")}</bdi>
            <Show when={controller.current()?.variant}>
              {(variant) => <span class="shrink-0 capitalize text-v2-text-text-muted">{variant()}</span>}
            </Show>
            <Show when={item() && controller.current()?.speed}>
              {(speed) => <SpeedMark speed={speed()} offered={controller.speedsOf(item()!)} />}
            </Show>
          </span>
          <span class="-ml-0.5 -mr-1 flex shrink-0">
            <Icon name="chevron-down" />
          </span>
        </Popover.Trigger>
      </Tooltip>
      <Popover.Portal>
        <Popover.Content
          data-component="menu-v2-content"
          data-slot="model-presets"
          aria-label={language.t("model.presets.label")}
          // Closing returns the caret to the prompt, not the trigger: the next thing typed is the message.
          onCloseAutoFocus={(event: Event) => {
            event.preventDefault()
            props.onClose()
          }}
        >
          <ModelPresetMenu controller={controller} onClose={() => setOpen(false)} />
        </Popover.Content>
      </Popover.Portal>
    </Popover>
  )
}

/** The icon of the model's maker, so a model looks the same whichever provider serves it. */
function PresetIcon(props: { item: Item }) {
  const maker = () => makerOf(props.item)

  return (
    <span data-slot="model-presets-icon">
      <ProviderModelIcon
        provider={maker() ? { id: maker()!, name: props.item.provider.name } : props.item.provider}
        class="shrink-0"
      />
    </span>
  )
}

function ModelPresetMenu(props: { controller: ReturnType<typeof createModelPresets>; onClose: () => void }) {
  const language = useLanguage()
  const command = useCommand()
  const controller = props.controller

  // `tweak`: changes to a model that is not a preset, kept while the menu is open. `speeds`: the speed menu's
  // highlighted place, while it is open.
  const [state, setState] = createStore<{
    search: string
    view: "presets" | "all"
    active: string
    tweak: Record<string, Preset>
    speeds?: number
  }>({
    search: "",
    view: "presets",
    active: "",
    tweak: {},
  })

  let field: HTMLInputElement | undefined
  let viewport: HTMLDivElement | undefined

  // The menu owns the keys while it is open: mod+number picks a row here instead of a tab.
  onCleanup(command.suspend())

  const query = () => state.search.trim()
  // Typing always searches every model.
  const view = () => (query() ? "all" : state.view)
  const isCurrent = (row: Row) => samePreset(row.preset, controller.current())

  const modelRow = (item: Item, speed?: string): Row => {
    const id = `model:${item.provider.id}:${item.id}`

    return {
      kind: "model",
      id,
      item,
      preset: state.tweak[id] ?? { ...keyOf(item), variant: controller.variantOf(item), speed },
    }
  }

  // A model's row in a list of models: its preset when it has one (at the speed asked for), else the model.
  const catalogRow = (item: Item, speed?: string): Row => {
    const entry = controller
      .valid()
      .find((preset) => preset.item === item && (speed === undefined || preset.preset.speed === speed))

    const id = `model:${item.provider.id}:${item.id}`

    if (entry && !state.tweak[id]) return { kind: "preset", id: `preset:${entry.index}`, ...entry }

    return modelRow(item, speed)
  }

  const presetNumber = (row: Row) => {
    if (row.kind !== "preset") return
    const place = controller.valid().findIndex((entry) => entry.index === row.index)

    return place >= 0 && place < PRESET_SLOTS ? place + 1 : undefined
  }

  // Groups rows under who they are paid to, in the order those first appear. A group that several providers serve,
  // such as OpenCode Console's, names each row's provider.
  const grouped = (rows: readonly Row[], counts: boolean) =>
    [...new Set(rows.map((row) => accountOf(row.item)))].flatMap((account): Entry[] => {
      const group = rows.filter((row) => accountOf(row.item) === account)
      const mixed = new Set(group.map((row) => row.item.provider.id)).size > 1

      return [
        { type: "heading", label: accountName(group[0]!.item), count: counts ? group.length : undefined },
        ...group.map(
          (row): Entry => ({
            type: "row",
            row,
            number: presetNumber(row),
            host: mixed ? providerName(row.item) : undefined,
          }),
        ),
      ]
    })

  const accountName = (item: Item) => {
    const account = accountOf(item)

    if (account === "console") return language.t("model.presets.account.console")

    if (account === "free") return language.t("model.presets.account.free")

    return providerName(item)
  }

  // Providers in the order the presets list them, then every other provider in the model dialog's order. Within a
  // provider its presets come first, in their order, so the numbers count down the list.
  const byProvider = (items: readonly Item[]) => {
    const valid = controller.valid()
    const order = [...new Set(valid.map((entry) => accountOf(entry.item)))]
    const rank = (item: Item) => (order.includes(accountOf(item)) ? order.indexOf(accountOf(item)) : order.length)

    const place = (item: Item) => {
      const index = valid.findIndex((entry) => entry.item === item)

      return index < 0 ? valid.length : index
    }

    return items.toSorted((a, b) => rank(a) - rank(b) || place(a) - place(b) || sortByProvider(a, b))
  }

  // A row's offer: the speed's promotion while it runs at one, else the model's own.
  const rowOffer = (item: Item, speed: string | undefined): Offer | undefined => {
    const promotion = speed && controller.speedsOf(item).find((entry) => entry.id === speed)?.promotion

    if (promotion && promotion.factor < 1)
      return { free: promotion.factor === 0, off: 1 - promotion.factor, until: promotion.until }

    return speed ? undefined : offerOf(item)
  }

  // Everything on offer now, discounts before what's free for good, each at the speed its offer is for.
  const offers = createMemo(() =>
    byProvider(controller.listed())
      .flatMap((item): { item: Item; speed?: string; offer: Offer }[] => {
        const own = offerOf(item)

        if (own) return [{ item, offer: own }]
        const speed = controller.speedsOf(item).find((entry) => entry.promotion && entry.promotion.factor < 1)
        const offer = speed && rowOffer(item, speed.id)

        return offer ? [{ item, speed: speed.id, offer }] : []
      })
      .toSorted((a, b) => Number(!a.offer.until) - Number(!b.offer.until)),
  )

  const offersSpeeds = createMemo(() => controller.listed().some((item) => controller.speedsOf(item).length > 0))

  const entries = createMemo((): Entry[] => {
    if (query() && offerQuery(query()).offers) {
      const asked = offerQuery(query())

      const hits = offers()
        .filter((entry) => asked.offers !== "free" || entry.offer.free)
        .filter(
          (entry) =>
            !asked.text || matchesModelSearch(asked.text, [entry.item.name, entry.item.id, entry.item.provider.name]),
        )
        .map((entry) => catalogRow(entry.item, entry.speed))

      const rows = grouped(
        byProvider(hits.map((row) => row.item)).flatMap((item) => hits.filter((row) => row.item === item)),
        true,
      ).map((entry, _, list): Entry => {
        if (entry.type !== "row") return entry

        const place = list.filter((other) => other.type === "row").indexOf(entry)

        return { ...entry, number: place < PRESET_SLOTS ? place + 1 : undefined }
      })

      return [{ type: "offered", free: asked.offers === "free", count: hits.length }, ...rows]
    }

    if (query()) {
      const asked = speedQuery(query())

      const hits = byProvider(controller.listed()).flatMap((item) => {
        const names = [item.name, item.id, item.provider.name]

        if (matchesModelSearch(query(), names)) return [catalogRow(item)]

        const speed = asked.speeds && speedFor(asked.speeds, controller.speedsOf(item))

        if (!speed || (asked.text && !matchesModelSearch(asked.text, names))) return []

        return [catalogRow(item, speed)]
      })

      // Search results count down the list, whether or not they are presets.
      const rows = grouped(hits, true).map((entry, _, list): Entry => {
        if (entry.type !== "row") return entry
        const place = list.filter((other) => other.type === "row").indexOf(entry)

        return { ...entry, number: place < PRESET_SLOTS ? place + 1 : undefined }
      })

      return asked.speeds
        ? [{ type: "found", speed: asked.speeds[0]!, count: hits.filter((row) => row.preset.speed).length }, ...rows]
        : rows
    }

    if (state.view === "all")
      return [
        ...(offersSpeeds() && !controller.speedsNoted() ? [{ type: "moved" } satisfies Entry] : []),
        // What's on offer, first, so nobody has to go looking for it. A search for "free" or "deals" lists it all.
        ...(offers().length > 0
          ? [
              { type: "heading", label: language.t("model.presets.offers"), count: offers().length } satisfies Entry,
              ...offers()
                .slice(0, OFFER_ROWS)
                .map((entry): Entry => {
                  const row = catalogRow(entry.item, entry.speed)

                  return {
                    type: "row",
                    row: { ...row, id: `offer:${row.id}` },
                    number: presetNumber(row),
                    host: accountName(entry.item),
                  }
                }),
            ]
          : []),
        ...grouped(
          byProvider(controller.listed()).map((item) => catalogRow(item)),
          true,
        ),
      ]

    const presets = controller.valid().map((entry): Row => ({ kind: "preset", id: `preset:${entry.index}`, ...entry }))
    const now = controller.current()
    const item = controller.currentItem()

    // The model in use, when it is not a preset, sits with its provider's presets, ready to be saved as one.
    const rows =
      now && item && !presets.some((row) => samePreset(row.preset, now))
        ? [...presets, { ...modelRow(item), preset: state.tweak[modelRow(item).id] ?? now }]
        : presets

    const entries = grouped(
      [...new Set(rows.map((row) => accountOf(row.item)))].flatMap((account) =>
        rows.filter((row) => accountOf(row.item) === account),
      ),
      false,
    )

    // One provider needs no heading.
    return entries.filter((entry) => entry.type !== "heading").length === rows.length &&
      new Set(rows.map((row) => accountOf(row.item))).size > 1
      ? entries
      : entries.filter((entry) => entry.type !== "heading")
  })

  const rows = createMemo(() => entries().flatMap((entry) => (entry.type === "row" ? [entry.row] : [])))
  const active = createMemo(() => rows().find((row) => row.id === state.active) ?? rows()[0])

  onMount(() => {
    // Opens on the preset in use, or on the model in use when it is not one.
    const start = rows().find((row) => isCurrent(row)) ?? rows().find((row) => row.kind === "model")

    setState("active", start?.id ?? "")
    field?.focus({ preventScroll: true })
  })

  const reveal = () =>
    queueMicrotask(() =>
      viewport?.querySelector('[data-slot="model-presets-row"][data-active]')?.scrollIntoView({ block: "nearest" }),
    )

  const highlight = (id: string) => {
    setState({ active: id, speeds: undefined })
    reveal()
  }

  const move = (delta: 1 | -1) => {
    const list = rows()
    const next = list[Math.max(0, Math.min(list.length - 1, list.findIndex((row) => row.id === active()?.id) + delta))]

    if (next) highlight(next.id)
  }

  // The highlighted model stays highlighted in the other view when it lists it.
  const setView = (next: "presets" | "all") => {
    const item = active()?.item

    setState({ view: next, search: "", active: "", speeds: undefined })
    viewport?.scrollTo(0, 0)
    field?.focus({ preventScroll: true })
    const same = rows().find((row) => row.item === item)

    if (same) highlight(same.id)
  }

  /** Changes a row in place. A change to the preset in use, or one made with the pointer, takes effect at once. */
  const adjust = (row: Row, next: Preset, apply: boolean) =>
    batch(() => {
      const inUse = isCurrent(row)

      if (row.kind === "preset")
        controller.save(controller.presets().map((preset, index) => (index === row.index ? next : preset)))

      if (row.kind === "model") setState("tweak", tweakID(row), { ...next })

      if (apply || inUse) controller.apply(next)
    })

  const setEffort = (row: Row, variant: string | undefined, apply: boolean) => {
    if (variant !== undefined && !controller.variantsOf(row.item).includes(variant)) return
    adjust(row, { ...row.preset, variant }, apply)
  }

  const setSpeed = (row: Row, speed: string | undefined, apply: boolean) => {
    if (speed !== undefined && !controller.speedsOf(row.item).some((item) => item.id === speed)) return
    setState("speeds", undefined)
    adjust(row, { ...row.preset, speed }, apply)
  }

  // One press goes between the standard speed and the one people call fast, or back from any other speed.
  const flipSpeed = (row: Row, apply: boolean) => {
    const target = toggleSpeed(controller.speedsOf(row.item))

    if (target) setSpeed(row, row.preset.speed ? undefined : target, apply)
  }

  const openSpeeds = (open: boolean) => {
    const row = active()

    if (!open || !row || controller.speedsOf(row.item).length < 2) return setState("speeds", undefined)
    setState("speeds", Math.max(0, orderedSpeeds(controller.speedsOf(row.item)).indexOf(row.preset.speed)))
  }

  // The same model from the next provider that serves it, keeping the effort and speed that provider also has.
  const nextProvider = (row: Row) => {
    const list = row.kind === "model" ? [] : sameModels(row.item, controller.listed())

    if (list.length < 2) return
    const item = list[(list.indexOf(row.item) + 1) % list.length]!

    adjust(
      row,
      {
        ...keyOf(item),
        variant:
          row.preset.variant && controller.variantsOf(item).includes(row.preset.variant)
            ? row.preset.variant
            : undefined,
        speed:
          row.preset.speed && controller.speedsOf(item).some((speed) => speed.id === row.preset.speed)
            ? row.preset.speed
            : undefined,
      },
      false,
    )
  }

  // Stars the row at its effort and speed, or unstars it; the highlight stays on it either way.
  const toggleFavorite = (row: Row) => {
    if (row.kind === "preset") {
      const item = row.item

      controller.unfavorite(row.index)

      if (view() === "presets") return

      const next = rows().find((other) => other.item === item)

      if (next) setState("active", next.id)

      return
    }

    const index = controller.presets().length

    batch(() => {
      controller.favorite(row.preset)
      setState("tweak", tweakID(row), undefined!)
      setState("active", `preset:${index}`)
    })
  }

  const remove = (row: Row) => {
    if (row.kind !== "preset") return
    const place = rows().indexOf(row)
    const neighbor = rows()[place + 1] ?? rows()[place - 1]
    controller.unfavorite(row.index)
    // The rows after the removed one move up a place in the saved list.
    setState(
      "active",
      neighbor?.kind === "preset"
        ? `preset:${neighbor.index > row.index ? neighbor.index - 1 : neighbor.index}`
        : (neighbor?.id ?? ""),
    )
  }

  // A preset moves only among the presets paid to the same account: the grouping would pull it back otherwise.
  const reorder = (row: Row, delta: 1 | -1) => {
    if (row.kind !== "preset") return
    const valid = controller.valid()
    const target = valid[valid.findIndex((entry) => entry.index === row.index) + delta]

    if (!target || accountOf(target.item) !== accountOf(row.item)) return
    controller.save(movePreset(controller.presets(), row.index, target.index))
    highlight(`preset:${target.index}`)
  }

  /** A click: the row takes effect and the menu stays open for its effort and speed. */
  const choose = (row: Row) => {
    // The row already in use is done with.
    if (row.id === active()?.id && isCurrent(row)) return props.onClose()
    setState({ active: row.id, speeds: undefined })
    controller.apply(row.preset)
  }

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing) return
    const row = active()
    const mod = IS_MAC ? event.metaKey : event.ctrlKey
    const digit = /^Digit([1-9])$/.exec(event.code)

    const stop = () => {
      event.preventDefault()
      event.stopPropagation()
    }

    // The model command closes the menu it opened.
    if (command.matches("model.choose", event)) {
      stop()

      return props.onClose()
    }

    // The speed menu has the arrows, Enter and Escape while it is open.
    if (state.speeds !== undefined && row && !mod && !event.altKey) {
      const speeds = orderedSpeeds(controller.speedsOf(row.item))

      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        stop()

        return setState(
          "speeds",
          Math.max(0, Math.min(speeds.length - 1, state.speeds + (event.key === "ArrowDown" ? 1 : -1))),
        )
      }

      if (event.key === "Enter") {
        stop()

        return setSpeed(row, speeds[state.speeds], false)
      }

      if (event.key === "Escape") {
        stop()

        return openSpeeds(false)
      }
    }

    // A number is a choice already made: the row takes effect and the menu closes.
    if (mod && digit && !event.altKey && !event.shiftKey) {
      stop()
      const picked = entries().find((entry) => entry.type === "row" && entry.number === Number(digit[1]))

      if (picked?.type !== "row") return
      controller.apply(picked.row.preset)

      return props.onClose()
    }

    if (mod && event.key === "Enter") {
      stop()

      return setView(view() === "all" ? "presets" : "all")
    }

    if (mod && event.code === "KeyF" && !event.altKey && !event.shiftKey) {
      stop()

      if (row) toggleFavorite(row)

      return
    }

    if (event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      stop()

      if (row) reorder(row, event.key === "ArrowDown" ? 1 : -1)

      return
    }

    if (event.altKey && event.code === "KeyF") {
      stop()

      if (!row) return

      if (event.shiftKey) return openSpeeds(state.speeds === undefined)
      flipSpeed(row, false)

      return
    }

    if (event.metaKey || event.ctrlKey || event.altKey) return

    // A query clears before Escape closes the menu; the popover leaves it to the field (see data-owns-escape there).
    if (event.key === "Escape" && state.search) {
      stop()
      setState({ search: "", active: "" })

      return
    }

    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      stop()

      return move(event.key === "ArrowDown" ? 1 : -1)
    }

    if (event.key === "Enter") {
      stop()

      if (!row) return
      controller.apply(row.preset)

      return props.onClose()
    }

    // Focus stays in the field, so Tab is free to switch the row's provider.
    if (event.key === "Tab") {
      stop()

      if (row && !event.shiftKey) nextProvider(row)

      return
    }

    const input = event.currentTarget instanceof HTMLInputElement ? event.currentTarget : undefined
    const rtl = language.direction() === "rtl"
    const up = rtl ? "ArrowLeft" : "ArrowRight"
    const down = rtl ? "ArrowRight" : "ArrowLeft"

    // While a query is being edited, the arrows move its caret until they reach the end they point at.
    const atEnd = !input || (input.selectionStart === input.value.length && input.selectionEnd === input.value.length)
    const atStart = !input || (input.selectionStart === 0 && input.selectionEnd === 0)

    if (row && ((event.key === up && atEnd) || (event.key === down && atStart))) {
      stop()

      const variant = stepEffort({
        scale: levels().flatMap((level) => (level ? [level] : [])),
        variants: controller.variantsOf(row.item),
        current: row.preset.variant,
        delta: event.key === up ? 1 : -1,
      })

      if (variant !== row.preset.variant) setEffort(row, variant, false)

      return
    }

    if (event.key === "Backspace" && !state.search && view() === "presets" && row) {
      stop()
      remove(row)
    }
  }

  const mod = () => formatKeybind("mod", language.t)
  const alt = () => formatKeybind("alt", language.t)

  // The highlighted model's own levels, Default first: nothing in the row is ever unavailable.
  const levels = createMemo(() => {
    const row = active()

    return [
      undefined,
      ...effortScale(
        row ? [{ variants: Object.fromEntries(controller.variantsOf(row.item).map((name) => [name, true])) }] : [],
      ),
    ]
  })

  const speeds = () => {
    const row = active()

    return row ? controller.speedsOf(row.item) : []
  }

  // Many levels beside a speed don't fit by their full names.
  const crowded = () => levels().length + (speeds().length > 0 ? 2 : 0) > 8

  const effortLabel = (level: string | undefined) =>
    level === undefined ? language.t("common.default") : crowded() ? (SHORT_EFFORTS.get(level) ?? level) : level

  const speedName = useSpeedName()

  const speedDescription = (speed: string | undefined, offered: readonly Speed[]) => {
    if (speed === undefined) return language.t("model.speed.normal")
    const bolts = boltsOf(speed, offered)

    if (bolts === 0) return language.t("model.speed.slower")

    return language.t(bolts > 1 ? "model.speed.fastest" : "model.speed.faster")
  }

  const offerLabel = (offer: Offer) => {
    const date =
      offer.until &&
      new Intl.DateTimeFormat(language.intl(), { month: "short", day: "numeric", timeZone: "UTC" }).format(
        new Date(`${offer.until}T00:00:00Z`),
      )

    const percent = Math.round(offer.off * 100)

    if (offer.free)
      return date ? language.t("model.presets.offer.freeUntil", { date }) : language.t("model.presets.offer.free")

    return date
      ? language.t("model.presets.offer.offUntil", { percent, date })
      : language.t("model.presets.offer.off", { percent })
  }

  const factorOf = (speed: string | undefined, offered: readonly Speed[]) =>
    speed === undefined ? 1 : offered.find((item) => item.id === speed)?.factor

  return (
    <>
      <div data-slot="model-presets-field" onMouseDown={(event) => event.target !== field && event.preventDefault()}>
        <input
          ref={field}
          data-slot="model-presets-search"
          data-owns-escape={state.search || state.speeds !== undefined ? "" : undefined}
          type="text"
          role="combobox"
          aria-expanded="true"
          aria-controls="model-presets-list"
          aria-activedescendant={active() ? `model-presets-row-${active()!.id}` : undefined}
          aria-label={language.t("dialog.model.search.placeholder")}
          placeholder={language.t(view() === "all" ? "model.presets.searchAll" : "dialog.model.search.placeholder")}
          value={state.search}
          spellcheck={false}
          autocomplete="off"
          autocapitalize="off"
          onInput={(event) => {
            setState({ search: event.currentTarget.value, active: "", speeds: undefined })
            viewport?.scrollTo(0, 0)
          }}
          onKeyDown={onKeyDown}
        />
        <Show when={query()}>
          <span data-slot="model-presets-count">{language.plural("model.presets.count", rows().length)}</span>
        </Show>
        <div data-slot="model-presets-views" role="group" aria-label={language.t("model.presets.view")}>
          <button type="button" tabIndex={-1} aria-pressed={view() === "presets"} onClick={() => setView("presets")}>
            {language.t("model.presets.view.presets")}
          </button>
          <button type="button" tabIndex={-1} aria-pressed={view() === "all"} onClick={() => setView("all")}>
            {language.t("model.presets.view.all")}
          </button>
        </div>
      </div>
      {/* The field keeps focus for the menu's life, so typing searches and the arrows move the highlight after a click. */}
      <div data-slot="model-presets-body" data-view={view()} onMouseDown={(event) => event.preventDefault()}>
        <MenuScroll
          data-slot="model-presets-scroll"
          viewportClass="p-1"
          viewportRef={(element) => {
            viewport = element
          }}
        >
          <div id="model-presets-list" role="listbox" aria-label={language.t("model.presets.label")}>
            <For
              each={entries()}
              fallback={<div data-slot="model-presets-empty">{language.t("dialog.model.empty")}</div>}
            >
              {(entry) => (
                <Switch>
                  <Match when={entry.type === "heading" && entry}>
                    {(heading) => (
                      <div data-slot="model-presets-heading">
                        <span class="min-w-0 truncate">{heading().label}</span>
                        <Show when={heading().count}>{(count) => <span>{count()}</span>}</Show>
                      </div>
                    )}
                  </Match>
                  <Match when={entry.type === "moved"}>
                    <div data-slot="model-presets-note">
                      <Icon name="bolt" />
                      <span class="min-w-0 flex-1">
                        {language.t("model.presets.speeds.note")}{" "}
                        <Keybind keys={[alt(), "F"]} variant="neutral" class="inline-flex align-middle" />
                      </span>
                      <button
                        type="button"
                        tabIndex={-1}
                        data-slot="model-presets-dismiss"
                        aria-label={language.t("common.dismiss")}
                        onClick={() => controller.noteSpeeds()}
                      >
                        <Icon name="close" size="small" />
                      </button>
                    </div>
                  </Match>
                  <Match when={entry.type === "found" && entry}>
                    {(found) => (
                      <div data-slot="model-presets-note">
                        <Icon name={found().speed === "flex" || found().speed === "standby" ? "clock" : "bolt"} />
                        <span class="min-w-0 flex-1">
                          {found().count > 0
                            ? language.plural("model.presets.speeds.found", found().count, {
                                speed: speedName(found().speed),
                              })
                            : language.t("model.presets.speeds.none", { speed: speedName(found().speed) })}
                        </span>
                      </div>
                    )}
                  </Match>
                  <Match when={entry.type === "offered" && entry}>
                    {(offered) => (
                      <div data-slot="model-presets-note">
                        <Icon name="star" />
                        <span class="min-w-0 flex-1">
                          {offered().count > 0
                            ? language.plural(
                                offered().free ? "model.presets.offers.free" : "model.presets.offers.any",
                                offered().count,
                              )
                            : language.t("model.presets.offers.none")}
                        </span>
                      </div>
                    )}
                  </Match>
                  <Match when={entry.type === "row" && entry}>
                    {(line) => (
                      <PresetRow
                        row={line().row}
                        number={line().number}
                        host={line().host}
                        mod={mod()}
                        active={active()?.id === line().row.id}
                        current={isCurrent(line().row)}
                        query={speedQuery(query()).text || query()}
                        effort={line().row.preset.variant ?? language.t("common.default")}
                        showEffort={
                          // "On offer" rows are for finding the offer: who pays and what it is, not the effort.
                          !line().row.id.startsWith("offer:") &&
                          (line().row.kind === "preset" || !!line().row.preset.variant || isCurrent(line().row))
                        }
                        offered={controller.speedsOf(line().row.item)}
                        offer={rowOffer(line().row.item, line().row.preset.speed)}
                        offerLabel={offerLabel}
                        onClick={() => choose(line().row)}
                        onFavorite={() => toggleFavorite(line().row)}
                        favoriteLabel={language.t(
                          line().row.kind === "preset" ? "model.presets.unfavorite" : "model.presets.favorite",
                        )}
                      />
                    )}
                  </Match>
                </Switch>
              )}
            </For>
          </div>
        </MenuScroll>
        {/* Effort and speed belong to the highlighted row: with nothing listed, there's nothing to tune. */}
        <Show when={active()}>
          <div data-slot="model-presets-tune">
            <div data-slot="model-presets-levels" role="group" aria-label={language.t("model.presets.effort")}>
              <For each={levels()}>
                {(level) => (
                  <button
                    type="button"
                    tabIndex={-1}
                    data-slot="model-presets-level"
                    class="capitalize"
                    disabled={!active()}
                    aria-pressed={active()?.preset.variant === level}
                    title={level ?? language.t("common.default")}
                    onClick={() => active() && setEffort(active()!, level, true)}
                  >
                    {effortLabel(level)}
                  </button>
                )}
              </For>
            </div>
            {/* Always in place once any model has speeds, faint for a model without, so the row never shifts. */}
            <Show when={offersSpeeds()}>
              <div
                data-slot="model-presets-speed"
                role="group"
                aria-label={language.t("model.presets.speed")}
                data-on={active()?.preset.speed ? "" : undefined}
              >
                {(() => {
                  const shown = () => active()?.preset.speed ?? toggleSpeed(speeds()) ?? "fast"
                  const factor = () => factorOf(shown(), speeds())

                  return (
                    <button
                      type="button"
                      tabIndex={-1}
                      data-slot="model-presets-speed-toggle"
                      disabled={speeds().length === 0}
                      aria-pressed={!!active()?.preset.speed}
                      title={[
                        speedName(shown()),
                        factor() ? formatFactor(factor()!) : undefined,
                        keysLabel([alt(), "F"]),
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                      onClick={() => active() && flipSpeed(active()!, true)}
                    >
                      <SpeedIcon
                        speed={shown()}
                        offered={speeds().length > 0 ? speeds() : [{ id: "fast", faster: true }]}
                      />
                      {speedName(shown())}
                    </button>
                  )
                })()}
                <Show when={speeds().length > 1}>
                  <button
                    type="button"
                    tabIndex={-1}
                    data-slot="model-presets-speed-more"
                    aria-expanded={state.speeds !== undefined}
                    aria-label={language.t("model.presets.speeds")}
                    title={`${language.t("model.presets.speeds")} · ${keysLabel([alt(), "⇧", "F"])}`}
                    onClick={() => openSpeeds(state.speeds === undefined)}
                  >
                    <Icon name="chevron-down" size="small" />
                  </button>
                </Show>
              </div>
            </Show>
            <Show when={state.speeds !== undefined && active()}>
              {(row) => (
                <div data-slot="model-presets-speeds" role="menu" aria-label={language.t("model.presets.speeds")}>
                  <div data-slot="model-presets-heading">
                    {language.t("model.presets.speeds.title", { model: row().item.name })}
                  </div>
                  <For each={orderedSpeeds(speeds())}>
                    {(speed, place) => (
                      <div
                        role="menuitemradio"
                        aria-checked={row().preset.speed === speed}
                        data-slot="model-presets-speed-option"
                        data-active={place() === state.speeds ? "" : undefined}
                        onClick={() => setSpeed(row(), speed, true)}
                      >
                        <span data-slot="model-presets-speed-icon">
                          <SpeedIcon speed={speed} offered={speeds()} />
                        </span>
                        <span data-slot="model-presets-speed-name">{speedName(speed)}</span>
                        <span data-slot="model-presets-speed-description">{speedDescription(speed, speeds())}</span>
                        <Show when={speed ? rowOffer(row().item, speed) : undefined}>
                          {(offer) => (
                            <span data-slot="model-presets-promo" data-free={offer().free ? "" : undefined}>
                              {offerLabel(offer())}
                            </span>
                          )}
                        </Show>
                        <span data-slot="model-presets-factor">
                          <Show when={factorOf(speed, speeds())}>{(factor) => formatFactor(factor())}</Show>
                        </span>
                        <span data-slot="model-presets-check">
                          <Show when={row().preset.speed === speed}>
                            <Icon name="check" />
                          </Show>
                        </span>
                      </div>
                    )}
                  </For>
                  <div data-slot="model-presets-footnote">{language.t("model.presets.speeds.footnote")}</div>
                </div>
              )}
            </Show>
          </div>
        </Show>
        <div data-slot="model-presets-hints">
          <Hint keys="← →" label={language.t("model.presets.hint.effort")} />
          <Show when={speeds().length > 0}>
            <Hint keys={keysLabel([alt(), "F"])} label={language.t("model.presets.hint.speed")} />
          </Show>
          <Hint
            keys={keysLabel([mod(), "↵"])}
            label={language.t(view() === "all" ? "model.presets.hint.presets" : "model.presets.hint.all")}
          />
          {/* Starring comes last: a model's effort and speed are chosen first, then kept. */}
          <Show when={active()}>
            {(row) => (
              <Hint
                keys={keysLabel([mod(), "F"])}
                label={language.t(
                  row().kind === "preset" ? "model.presets.hint.unfavorite" : "model.presets.hint.favorite",
                )}
              />
            )}
          </Show>
          <span class="ms-auto">
            <Hint
              keys="↵"
              label={language.t(view() === "all" ? "model.presets.hint.use" : "model.presets.hint.done")}
            />
          </span>
        </div>
      </div>
    </>
  )
}

function PresetRow(props: {
  row: Row
  number?: number
  host?: string
  mod: string
  active: boolean
  current: boolean
  query: string
  effort: string
  showEffort: boolean
  offered: readonly Speed[]
  offer?: Offer
  offerLabel: (offer: Offer) => string
  favoriteLabel: string
  onClick: () => void
  onFavorite: () => void
}) {
  // The part of the name a search matched, in bold.
  const parts = createMemo(() => {
    const name = props.row.item.name
    const at = props.query ? name.toLowerCase().indexOf(props.query.toLowerCase()) : -1

    if (at < 0) return [name, "", ""] as const

    return [name.slice(0, at), name.slice(at, at + props.query.length), name.slice(at + props.query.length)] as const
  })

  return (
    <div
      id={`model-presets-row-${props.row.id}`}
      role="option"
      data-slot="model-presets-row"
      data-active={props.active ? "" : undefined}
      aria-selected={props.current}
      onClick={props.onClick}
    >
      <span data-slot="model-presets-key">{props.number ? keysLabel([props.mod, String(props.number)]) : ""}</span>
      <PresetIcon item={props.row.item} />
      <span data-slot="model-presets-name">
        <bdi class="min-w-0 truncate">
          {parts()[0]}
          <Show when={parts()[1]}>
            <b>{parts()[1]}</b>
          </Show>
          {parts()[2]}
        </bdi>
        <Show when={props.showEffort}>
          <span class="shrink-0 capitalize text-v2-text-text-muted">{props.effort}</span>
        </Show>
        <Show when={props.row.preset.speed}>{(speed) => <SpeedMark speed={speed()} offered={props.offered} />}</Show>
        <Show when={props.offer}>
          {(offer) => (
            <span data-slot="model-presets-promo" data-free={offer().free ? "" : undefined}>
              {props.offerLabel(offer())}
            </span>
          )}
        </Show>
      </span>
      <Show when={props.host}>{(host) => <span data-slot="model-presets-host">{host()}</span>}</Show>
      {/* Filled on a favorite, shown on the others while they are pointed at or highlighted. */}
      <button
        type="button"
        tabIndex={-1}
        data-slot="model-presets-star"
        aria-pressed={props.row.kind === "preset"}
        aria-label={props.favoriteLabel}
        title={props.favoriteLabel}
        onClick={(event) => {
          event.stopPropagation()
          props.onFavorite()
        }}
      >
        <Icon name={props.row.kind === "preset" ? "star-filled" : "star"} size="small" />
      </button>
      <span data-slot="model-presets-check">
        <Show when={props.current}>
          <Icon name="check" />
        </Show>
      </span>
    </div>
  )
}

/** A speed's mark: a clock for a slower one, a bolt for a faster one, two for the fastest of several. */
function SpeedIcon(props: { speed: string | undefined; offered: readonly Speed[] }) {
  const bolts = () => (props.speed === undefined ? -1 : boltsOf(props.speed, props.offered))

  return (
    <Switch>
      <Match when={bolts() === 0}>
        <Icon name="clock" size="small" />
      </Match>
      <Match when={bolts() > 0}>
        <span data-slot="model-presets-bolts" data-count={bolts()}>
          <Icon name="bolt" size="small" />
          <Show when={bolts() > 1}>
            <Icon name="bolt" size="small" />
          </Show>
        </span>
      </Match>
    </Switch>
  )
}

/** A speed on a row or the trigger, by its mark alone; its name is for assistive technology. */
function SpeedMark(props: { speed: string; offered: readonly Speed[] }) {
  const speedName = useSpeedName()

  return (
    <span
      data-slot="model-presets-mark"
      class="shrink-0 self-center text-v2-text-text-muted"
      title={speedName(props.speed)}
    >
      <SpeedIcon speed={props.speed} offered={props.offered} />
      <span class="sr-only">{speedName(props.speed)}</span>
    </span>
  )
}
