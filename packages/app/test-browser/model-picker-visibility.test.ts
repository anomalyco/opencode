import { afterEach, describe, expect, test } from "bun:test"
import { createRequire } from "node:module"
import { createSignal, onMount, type JSX } from "solid-js"
import { createComponent, render } from "solid-js/web"
import type { ModelSelection } from "@/providers/models/selection"

// Bun does not compile Solid JSX. Compile the real components with the same presets as Vite.
const require = createRequire(import.meta.url)

const solid = createRequire(require.resolve("vite-plugin-solid"))

const { transformSync } = solid("@babel/core")

// This file runs with --isolate. Replace the shared hyperscript preload so Solid owns JSX, refs, and effects.
Bun.plugin.clearAll()

Bun.plugin({
  name: "model-picker-visibility-solid",
  setup(build) {
    build.onLoad({ filter: /\.tsx$/ }, async (args) => ({
      contents: transformSync(
        (await Bun.file(args.path).text()).replace(/import\.meta\.glob(?:<[^>]*>)?\([^)]*\)/g, "({})"),
        {
          filename: args.path,
          presets: [solid.resolve("babel-preset-solid"), solid.resolve("@babel/preset-typescript")],
        },
      ).code,
      loader: "js",
    }))
    build.onLoad({ filter: /\.css$/ }, () => ({ contents: "", loader: "js" }))
  },
})

const { MemoryRouter, Route } = await import("@solidjs/router")

const { DialogProvider, useDialog } = await import("@opencode/ui/context/dialog")

const { ThemeProvider } = await import("@opencode/ui/theme/context")

const { createMemoryStorage, DialogLabRuntime } = await import("@/lab/dialog-runtime")

const { consoleModelGroup, ProviderModelSections } = await import("@/providers/models/provider-group")

const { DialogSelectModel } = await import("@/providers/models/select-dialog")

const { LanguageProvider, UiI18nBridge } = await import("@/runtime/i18n/language")

const { PlatformProvider } = await import("@/runtime/platform/platform")

type PickerModel = NonNullable<ReturnType<ModelSelection["current"]>>

const cleanups: (() => void)[] = []

afterEach(() => {
  cleanups.splice(0).forEach((dispose) => dispose())
  document.body.innerHTML = ""
})

function makeModel(input: {
  id: string
  name: string
  providerID: string
  providerName: string
  integrationID?: string
  inputCost?: number
}): PickerModel {
  return {
    id: input.id,
    providerID: input.providerID,
    api: {
      id: input.id,
      url: `https://api.${input.providerID}.example/v1`,
      npm: `@opencode/ai/providers/${input.providerID}`,
    },
    name: input.name,
    family: input.id,
    capabilities: {
      temperature: true,
      reasoning: true,
      attachment: true,
      toolcall: true,
      input: { text: true, audio: false, image: false, video: false, pdf: false },
      output: { text: true, audio: false, image: false, video: false, pdf: false },
      interleaved: false,
    },
    cost: { input: input.inputCost ?? 1, output: 2, cache: { read: 0, write: 0 } },
    limit: { context: 128_000, output: 16_000 },
    status: "active",
    options: {},
    headers: {},
    release_date: "2026-09-01",
    variants: {},
    provider: {
      id: input.providerID,
      name: input.providerName,
      integrationID: input.integrationID,
      source: "custom",
      env: [],
      options: {},
      models: {},
    },
    latest: false,
  }
}

function mount(view: () => JSX.Element) {
  const container = document.createElement("div")
  document.body.append(container)

  const platform = {
    platform: "web" as const,
    openExternal() {},
    restart: async () => {},
    notify: async () => {},
    storage: createMemoryStorage(),
  }

  cleanups.push(
    render(
      () =>
        createComponent(PlatformProvider, {
          value: platform,
          get children() {
            return createComponent(LanguageProvider, {
              locale: "en",
              get children() {
                return createComponent(UiI18nBridge, {
                  get children() {
                    return view()
                  },
                })
              },
            })
          },
        }),
      container,
    ),
  )

  return container
}

function clickMenuAction(section: HTMLElement, label: "Enable all models" | "Disable all models") {
  const trigger = section.querySelector<HTMLButtonElement>('button[aria-label="More options"]')
  expect(trigger).not.toBeNull()
  trigger!.focus()
  trigger!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }))
  const menuId = trigger!.getAttribute("aria-controls")
  expect(menuId).not.toBeNull()
  const menu = document.getElementById(menuId!)
  expect(menu).not.toBeNull()

  const item = [...menu!.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
    (element) => element.textContent?.trim() === label,
  )

  expect(item).not.toBeUndefined()
  item!.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, button: 0, pointerType: "mouse" }))
}

describe("DialogSelectModel visibility filtering", () => {
  test("hides disabled models from Favorites, Recent, provider groups, and search even when active", async () => {
    const alpha = makeModel({ id: "alpha", name: "Alpha", providerID: "anthropic", providerName: "Anthropic" })
    const beta = makeModel({ id: "beta", name: "Beta", providerID: "anthropic", providerName: "Anthropic" })
    const gamma = makeModel({ id: "gamma", name: "Gamma", providerID: "openai", providerName: "OpenAI" })
    const all = [alpha, beta, gamma]

    const [hidden, setHidden] = createSignal(new Set(["anthropic:alpha", "openai:gamma"]))

    const selection = {
      ready: Object.assign(() => true, { promise: undefined }),
      key: () => ({ providerID: alpha.provider.id, modelID: alpha.id }),
      current: () => alpha,
      recent: () => [alpha, beta],
      favorite: {
        list: () => [gamma, beta],
        toggle() {},
      },
      list: () => all,
      cycle() {},
      set() {},
      visible: (key) => !hidden().has(`${key.providerID}:${key.modelID}`),
      setVisibility() {},
      variant: {
        configured: () => undefined,
        current: () => undefined,
        list: () => [],
        set() {},
        cycle() {},
      },
    } satisfies ModelSelection

    mount(() =>
      createComponent(MemoryRouter, {
        get children() {
          return createComponent(Route, {
            path: "*",
            component: () =>
              createComponent(ThemeProvider, {
                get children() {
                  return createComponent(DialogProvider, {
                    get children() {
                      return createComponent(DialogLabRuntime, {
                        get children() {
                          return createComponent(() => {
                            const dialog = useDialog()
                            onMount(() => {
                              void dialog.show(() => createComponent(DialogSelectModel, { model: selection }))
                            })

                            return document.createElement("div")
                          }, {})
                        },
                      })
                    },
                  })
                },
              }),
          })
        },
      }),
    )

    await Promise.resolve()
    await Promise.resolve()

    const keys = () =>
      [...document.querySelectorAll<HTMLElement>('[data-slot="search-list-row"]')].map(
        (element) => element.dataset.optionKey,
      )

    const dialogContent = () => document.querySelector('[data-slot="dialog-container"]')?.textContent ?? ""

    expect(keys()).toEqual(["anthropic:beta"])
    expect(dialogContent()).not.toContain("Alpha")
    expect(dialogContent()).not.toContain("Gamma")

    // Searching for a hidden model never surfaces it.
    const input = document.querySelector<HTMLInputElement>('[data-slot="text-input-v2-input"]')
    expect(input).not.toBeNull()
    input!.value = "Alpha"
    input!.dispatchEvent(new Event("input", { bubbles: true }))
    expect(keys()).toEqual([])

    input!.value = ""
    input!.dispatchEvent(new Event("input", { bubbles: true }))

    // Hiding every model leaves no Favorites or Recent rows behind.
    setHidden(new Set(["anthropic:alpha", "anthropic:beta", "openai:gamma"]))
    expect(keys()).toEqual([])

    // Re-enabling hidden models restores them to Favorites and Recent.
    setHidden(new Set())
    expect(keys()).toEqual(["openai:gamma", "anthropic:beta", "anthropic:alpha"])
  })
})

describe("ProviderModelSections direct provider visibility menu", () => {
  test("exposes Enable all / Disable all on direct providers, OpenCode Free, and Console nested providers", () => {
    const sonnet = makeModel({ id: "sonnet", name: "Sonnet", providerID: "anthropic", providerName: "Anthropic" })

    const paid = makeModel({
      id: "opus",
      name: "Opus",
      providerID: "opencode",
      providerName: "Acme / OpenCode",
      integrationID: "opencode",
      inputCost: 5,
    })

    const free = makeModel({
      id: "big-pickle",
      name: "Big Pickle",
      providerID: "opencode",
      providerName: "Acme / OpenCode",
      integrationID: "opencode",
      inputCost: 0,
    })

    const managedGoogle = makeModel({
      id: "gemini",
      name: "Gemini",
      providerID: "console-google",
      providerName: "Acme / Google",
      integrationID: "opencode",
      inputCost: 2,
    })

    const groups = [
      { category: "opencode", items: [paid, free] },
      { category: "console-google", items: [managedGoogle] },
      { category: "anthropic", items: [sonnet] },
    ]

    const calls: Array<{ providerID: string; visible: boolean; free: boolean }> = []

    const container = mount(() =>
      createComponent(ProviderModelSections, {
        groups,
        managed: consoleModelGroup([paid, free, managedGoogle, sonnet]),
        expanded: () => true,
        disabled: false,
        onExpandedChange: () => {},
        onSetVisibility: (providerID, visible, free) => calls.push({ providerID, visible, free }),
        rows: (items) => {
          const list = document.createElement("ul")
          items.forEach((item) => {
            const row = document.createElement("li")
            row.textContent = item.name
            list.append(row)
          })

          return list
        },
      }),
    )

    const directSections = [...container.querySelectorAll<HTMLElement>('[data-component="settings-models-provider"]')]
    const nestedGroups = [...container.querySelectorAll<HTMLElement>('[data-component="provider-model-group"]')]
    expect(directSections).toHaveLength(2)
    expect(nestedGroups).toHaveLength(2)

    // Direct Anthropic provider, OpenCode Free section (listed last), and Console nested Google provider.
    clickMenuAction(directSections[0], "Enable all models")
    clickMenuAction(directSections[0], "Disable all models")
    clickMenuAction(directSections[1], "Disable all models")
    clickMenuAction(directSections[1], "Enable all models")
    clickMenuAction(nestedGroups[1], "Disable all models")

    expect(calls).toEqual([
      { providerID: "anthropic", visible: true, free: false },
      { providerID: "anthropic", visible: false, free: false },
      { providerID: "opencode", visible: false, free: true },
      { providerID: "opencode", visible: true, free: true },
      { providerID: "console-google", visible: false, free: false },
    ])
  })

  test("separates direct paid OpenCode from OpenCode Free when not in a Console workspace", () => {
    const paid = makeModel({ id: "opus", name: "Opus", providerID: "opencode", providerName: "OpenCode", inputCost: 5 })

    const free = makeModel({
      id: "big-pickle",
      name: "Big Pickle",
      providerID: "opencode",
      providerName: "OpenCode",
      inputCost: 0,
    })

    const calls: Array<{ providerID: string; visible: boolean; free: boolean }> = []

    const container = mount(() =>
      createComponent(ProviderModelSections, {
        groups: [{ category: "opencode", items: [paid, free] }],
        managed: consoleModelGroup([paid, free]),
        expanded: () => true,
        disabled: false,
        onExpandedChange: () => {},
        onSetVisibility: (providerID, visible, free) => calls.push({ providerID, visible, free }),
        rows: () => document.createElement("div"),
      }),
    )

    const sections = [...container.querySelectorAll<HTMLElement>('[data-component="settings-models-provider"]')]
    expect(sections).toHaveLength(2)

    clickMenuAction(sections[0], "Disable all models")
    clickMenuAction(sections[1], "Disable all models")

    expect(calls).toEqual([
      { providerID: "opencode", visible: false, free: false },
      { providerID: "opencode", visible: false, free: true },
    ])
  })

  test("omits the visibility menu on direct providers when onSetVisibility is not provided", () => {
    const sonnet = makeModel({ id: "sonnet", name: "Sonnet", providerID: "anthropic", providerName: "Anthropic" })

    const container = mount(() =>
      createComponent(ProviderModelSections, {
        groups: [{ category: "anthropic", items: [sonnet] }],
        managed: undefined,
        expanded: () => true,
        disabled: false,
        onExpandedChange: () => {},
        rows: () => document.createElement("div"),
      }),
    )

    expect(container.querySelector('button[aria-label="More options"]')).toBeNull()
  })

  test("prefers an explicit action prop over the default visibility menu", () => {
    const sonnet = makeModel({ id: "sonnet", name: "Sonnet", providerID: "anthropic", providerName: "Anthropic" })

    const container = mount(() =>
      createComponent(ProviderModelSections, {
        groups: [{ category: "anthropic", items: [sonnet] }],
        managed: undefined,
        expanded: () => true,
        disabled: false,
        onExpandedChange: () => {},
        onSetVisibility: () => {},
        action: () => {
          const button = document.createElement("button")
          button.type = "button"
          button.textContent = "Custom action"

          return button
        },
        rows: () => document.createElement("div"),
      }),
    )

    expect(container.querySelector('button[aria-label="More options"]')).toBeNull()
    expect(container.textContent).toContain("Custom action")
  })
})
