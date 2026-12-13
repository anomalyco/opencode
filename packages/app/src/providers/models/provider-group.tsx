import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { ProviderIcon } from "@opencode/ui/provider-icon"
import type { JSX } from "solid-js"
import { createMemo, For, Match, Show, Switch } from "solid-js"
import { OpenCodeLogo } from "@/providers/opencode-logo"
import { providerIconID } from "@/providers/provider-icon"
import { useLanguage } from "@/runtime/i18n/language"
import { splitFreeModels } from "@/providers/models/picker-sections"
import customManagedProvider from "@/providers/custom-managed-provider.svg"
import "@/settings/settings.css"

type ModelProvider = { id: string; canonical?: string; name: string }

type ModelItem = { provider: ModelProvider; cost?: { input: number } }

type ModelGroup<T> = { category: string; items: T[] }

function CustomManagedProviderIcon(props: { class?: string }) {
  return <img data-component="custom-managed-provider-icon" src={customManagedProvider} alt="" class={props.class} />
}

export function ProviderModelIcon(props: { provider: ModelProvider; class?: string }) {
  const icon = () => providerIconID(props.provider)

  return (
    <Switch>
      <Match when={props.provider.id === "opencode"}>
        <OpenCodeLogo class={`size-4 ${props.class ?? ""}`} />
      </Match>
      <Match when={icon()} keyed>
        {(id) => <ProviderIcon id={id} width={16} height={16} class={props.class} />}
      </Match>
      <Match when={true}>
        <CustomManagedProviderIcon class={`size-4 ${props.class ?? ""}`} />
      </Match>
    </Switch>
  )
}

/** Provider sections for a model list, one per provider, with free models in a section of their own, last. */
export function ProviderModelSections<T extends ModelItem>(props: {
  groups: ModelGroup<T>[]
  expanded: (key: string) => boolean
  disabled: boolean
  onExpandedChange: (key: string, expanded: boolean) => void
  rows: (items: T[]) => JSX.Element
  /** Trailing control in a direct provider's header. The free section gets none. */
  action?: (group: ModelGroup<T>) => JSX.Element
  /** Shows direct providers as cards like the Console's providers, instead of section headers. */
  cards?: boolean
  /** `free`: the free models' section, which holds the provider's free models and only them. */
  onSetVisibility?: (providerID: string, visible: boolean, free: boolean) => void
  ref?: (providerID: string, element: HTMLElement) => void
}) {
  const language = useLanguage()

  const split = createMemo(() => splitFreeModels(props.groups))
  const freeGroup = createMemo(() => split().free)
  const freeCategory = createMemo(() => freeGroup()?.category)

  // Every section key maps to its group, so a section reads fresh models instead of being rebuilt when the catalog
  // reloads. A config write triggers a bootstrap refetch that rebuilds the groups without changing the models.
  const groupByKey = createMemo(() => {
    const map = new Map<string, ModelGroup<T>>(split().groups.map((group) => [group.category, group] as const))
    const free = freeGroup()

    if (free) map.set(free.category, free)

    return map
  })

  // Stable section keys in display order. Keys are strings so `<For>` reconciles them by value and keeps a section's
  // DOM when the groups rebuild, so the settings scroll position survives a config write. Free models always list last.
  const sectionKeys = createMemo(() => {
    const keys = split().groups.map((group) => group.category)
    const freeKey = freeCategory()

    if (freeKey) keys.push(freeKey)

    return keys
  })

  const name = (free: boolean, group: ModelGroup<T>) =>
    free ? language.t("provider.connect.opencode.freeName") : group.items[0].provider.name

  function Header(input: { id: string; icon: JSX.Element; title: JSX.Element; action?: JSX.Element }) {
    return (
      <h3 class="settings-models-group-header justify-between">
        <button
          type="button"
          class="settings-models-group-trigger"
          aria-expanded={props.expanded(input.id)}
          disabled={props.disabled}
          onClick={() => props.onExpandedChange(input.id, !props.expanded(input.id))}
        >
          <span class="settings-models-group-chevron">
            <Icon name="chevron-down" classList={{ collapsed: !props.expanded(input.id) }} />
          </span>
          <span class="settings-models-group-label">
            {input.icon}
            <bdi class="settings-models-group-title">{input.title}</bdi>
          </span>
        </button>
        {input.action}
      </h3>
    )
  }

  function providerSection(key: string) {
    const group = () => groupByKey().get(key)
    const free = () => key === freeCategory()

    return (
      <Show when={group()}>
        {(value) => (
          <Show
            when={props.cards}
            fallback={
              <section
                ref={(element) => props.ref?.(value().category, element)}
                class="settings-section"
                data-component="settings-models-provider"
                data-expanded={props.expanded(value().category) ? "" : undefined}
              >
                <Header
                  id={value().category}
                  icon={<ProviderModelIcon provider={value().items[0].provider} class="shrink-0" />}
                  title={name(free(), value())}
                  action={
                    <Show
                      when={!free() && props.action}
                      fallback={
                        <Show when={props.onSetVisibility} keyed>
                          {(setVisibility) => (
                            <ProviderVisibilityMenu
                              onSelect={(visible) => setVisibility(value().items[0].provider.id, visible, !!free())}
                            />
                          )}
                        </Show>
                      }
                    >
                      {(action) => action()(value())}
                    </Show>
                  }
                />
                <Show when={props.expanded(value().category)}>{props.rows(value().items)}</Show>
              </section>
            }
          >
            <ProviderModelGroup
              ref={(element) => props.ref?.(value().category, element)}
              provider={value().items[0].provider}
              name={name(free(), value())}
              expanded={props.expanded(value().category)}
              disabled={props.disabled}
              onSetVisibility={
                props.onSetVisibility
                  ? (visible) => props.onSetVisibility?.(value().items[0].provider.id, visible, !!free())
                  : undefined
              }
              onExpandedChange={(expanded) => props.onExpandedChange(value().category, expanded)}
            >
              {props.rows(value().items)}
            </ProviderModelGroup>
          </Show>
        )}
      </Show>
    )
  }

  return <For each={sectionKeys()}>{(key) => providerSection(key)}</For>
}

function ProviderVisibilityMenu(props: { onSelect: (visible: boolean) => void }) {
  const language = useLanguage()

  return (
    <Menu gutter={4} modal={false} placement="bottom-end">
      <Menu.Trigger
        as={IconButton}
        variant="ghost-muted"
        size="small"
        class="shrink-0"
        icon={<Icon name="outline-dots" />}
        aria-label={language.t("common.moreOptions")}
      />
      <Menu.Portal>
        <Menu.Content>
          <Menu.Item onSelect={() => props.onSelect(true)}>{language.t("settings.models.enableAll")}</Menu.Item>
          <Menu.Item onSelect={() => props.onSelect(false)}>{language.t("settings.models.disableAll")}</Menu.Item>
        </Menu.Content>
      </Menu.Portal>
    </Menu>
  )
}

export function ProviderModelGroup(props: {
  provider: ModelProvider
  name?: string
  expanded: boolean
  disabled?: boolean
  /** Controls shown at the end of the header, before the more-options menu. */
  action?: JSX.Element
  onSetVisibility?: (visible: boolean) => void
  children: JSX.Element
  ref?: (element: HTMLElement) => void
  onExpandedChange: (expanded: boolean) => void
}) {
  return (
    <section
      ref={props.ref}
      class="provider-model-group"
      data-component="provider-model-group"
      data-provider={props.provider.id}
      data-expanded={props.expanded ? "" : undefined}
    >
      <h3 class="provider-model-group-header">
        <button
          type="button"
          class="provider-model-group-trigger"
          aria-expanded={props.expanded}
          disabled={props.disabled}
          onClick={() => props.onExpandedChange(!props.expanded)}
        >
          <span class="provider-model-group-label">
            <ProviderModelIcon provider={props.provider} class="shrink-0" />
            <bdi class="provider-model-group-title">{props.name ?? props.provider.name}</bdi>
            <Icon
              name="chevron-down"
              classList={{ "provider-model-group-chevron": true, collapsed: !props.expanded }}
            />
          </span>
        </button>
        <Show when={props.action || props.onSetVisibility}>
          <div class="provider-model-group-actions">
            {props.action}
            <Show when={props.onSetVisibility} keyed>
              {(setVisibility) => <ProviderVisibilityMenu onSelect={setVisibility} />}
            </Show>
          </div>
        </Show>
      </h3>
      <Show when={props.expanded}>
        <div class="provider-model-group-models">{props.children}</div>
      </Show>
    </section>
  )
}
