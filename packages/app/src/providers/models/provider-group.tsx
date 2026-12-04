import { Badge } from "@opencode/ui/badge"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { iconNames, type IconName } from "@opencode/ui/icons/provider"
import { Menu } from "@opencode/ui/menu"
import { ProviderIcon } from "@opencode/ui/provider-icon"
import type { JSX } from "solid-js"
import { createMemo, For, Match, Show, Switch } from "solid-js"
import { consoleProviderGroup, consoleProviderName } from "@/providers/catalog/console"
import { OpenCodeLogo } from "@/providers/opencode-logo"
import { useLanguage } from "@/runtime/i18n/language"
import { splitFreeModels } from "@/providers/models/picker-sections"
import customManagedProvider from "@/providers/custom-managed-provider.svg"
import "@/settings/settings.css"

type ModelProvider = { id: string; canonical?: string; name: string }

type ModelItem = { provider: ModelProvider & { integrationID?: string }; cost?: { input: number } }

type ModelGroup<T> = { category: string; items: T[] }

export const CONSOLE_GROUP_KEY = "console:opencode"

function CustomManagedProviderIcon(props: { class?: string }) {
  return <img data-component="custom-managed-provider-icon" src={customManagedProvider} alt="" class={props.class} />
}

export function ProviderModelIcon(props: { provider: ModelProvider; class?: string }) {
  // SAFETY: the cast only lets `includes` look up any string; the type guard narrows on the result.
  const icon = () =>
    [
      props.provider.canonical,
      props.provider.canonical?.replace(/-token-plan$/, ""),
      props.provider.id.replace(/^console-/, ""),
    ].find((id): id is IconName => !!id && id !== "synthetic" && iconNames.includes(id as IconName))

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

/** Detects the Console workspace from every listed model, so a search that hides some providers keeps the group. */
export function consoleModelGroup<T extends ModelItem>(items: readonly T[]) {
  return consoleProviderGroup([...new Map(items.map((item) => [item.provider.id, item.provider])).values()])
}

/**
 * Provider sections for a model list, with Console workspace providers nested under one OpenCode Console section and
 * free models in a section of their own, last.
 */
export function ProviderModelSections<T extends ModelItem>(props: {
  groups: ModelGroup<T>[]
  managed: ReturnType<typeof consoleModelGroup<T>>
  expanded: (key: string) => boolean
  disabled: boolean
  onExpandedChange: (key: string, expanded: boolean) => void
  rows: (items: T[]) => JSX.Element
  /** Trailing control in a direct provider's header. */
  action?: (group: ModelGroup<T>) => JSX.Element
  /** Shows direct providers as cards like the Console's providers, instead of section headers. */
  cards?: boolean
  /** `free`: the free models' section, which holds the provider's free models and only them. */
  onSetVisibility?: (providerID: string, visible: boolean, free: boolean) => void
  ref?: (providerID: string, element: HTMLElement) => void
}) {
  type Section = {
    group?: ModelGroup<T>
    free?: boolean
    managed?: { group: NonNullable<ReturnType<typeof consoleModelGroup<T>>>; providers: ModelGroup<T>[] }
  }

  const language = useLanguage()

  const sections = createMemo<Section[]>(() => {
    const managed = props.managed
    const split = splitFreeModels(props.groups)
    const free = split.free ? [{ group: split.free, free: true }] : []
    const ids = new Set(managed?.providers.map((provider) => provider.id))
    const nested = split.groups.filter((group) => ids.has(group.category))

    if (!managed || nested.length === 0) return [...split.groups.map((group) => ({ group })), ...free]
    const first = split.groups.findIndex((group) => ids.has(group.category))

    return [
      ...split.groups.flatMap<Section>((group, index) => {
        if (!ids.has(group.category)) return [{ group }]

        if (index !== first) return []

        return [{ managed: { group: managed, providers: nested } }]
      }),
      ...free,
    ]
  })

  const name = (section: Section, group: ModelGroup<T>) =>
    section.free ? language.t("provider.connect.opencode.freeName") : group.items[0].provider.name

  function Header(input: { id: string; icon: JSX.Element; title: JSX.Element; badge?: string; action?: JSX.Element }) {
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
            <Show when={input.badge}>{(badge) => <Badge>{badge()}</Badge>}</Show>
          </span>
        </button>
        {input.action}
      </h3>
    )
  }

  return (
    <For each={sections()}>
      {(section) => (
        <Show
          when={section.managed}
          fallback={
            <Show when={section.group}>
              {(group) => (
                <Show
                  when={props.cards}
                  fallback={
                    <section
                      ref={(element) => props.ref?.(group().category, element)}
                      class="settings-section"
                      data-component="settings-models-provider"
                      data-expanded={props.expanded(group().category) ? "" : undefined}
                    >
                      <Header
                        id={group().category}
                        icon={<ProviderModelIcon provider={group().items[0].provider} class="shrink-0" />}
                        title={name(section, group())}
                        action={
                          <Show
                            when={props.action}
                            fallback={
                              <Show when={props.onSetVisibility} keyed>
                                {(setVisibility) => (
                                  <ProviderVisibilityMenu
                                    onSelect={(visible) =>
                                      setVisibility(group().items[0].provider.id, visible, !!section.free)
                                    }
                                  />
                                )}
                              </Show>
                            }
                          >
                            {(action) => action()(group())}
                          </Show>
                        }
                      />
                      <Show when={props.expanded(group().category)}>{props.rows(group().items)}</Show>
                    </section>
                  }
                >
                  <ProviderModelGroup
                    ref={(element) => props.ref?.(group().category, element)}
                    provider={group().items[0].provider}
                    name={name(section, group())}
                    expanded={props.expanded(group().category)}
                    disabled={props.disabled}
                    onSetVisibility={
                      props.onSetVisibility
                        ? (visible) => props.onSetVisibility?.(group().items[0].provider.id, visible, !!section.free)
                        : undefined
                    }
                    onExpandedChange={(value) => props.onExpandedChange(group().category, value)}
                  >
                    {props.rows(group().items)}
                  </ProviderModelGroup>
                </Show>
              )}
            </Show>
          }
        >
          {(managed) => (
            <section
              class="settings-section"
              data-component="settings-models-console"
              data-expanded={props.expanded(CONSOLE_GROUP_KEY) ? "" : undefined}
            >
              <Header
                id={CONSOLE_GROUP_KEY}
                icon={<OpenCodeLogo class="size-4 shrink-0" />}
                title={language.t("provider.connect.opencode.name")}
                badge={managed().group.workspace}
              />
              <Show when={props.expanded(CONSOLE_GROUP_KEY)}>
                <div class="provider-model-groups settings-models-console-groups">
                  {/* The header button already collapses the Console for the keyboard and screen readers. */}
                  <button
                    type="button"
                    class="settings-models-console-rail"
                    tabIndex={-1}
                    aria-hidden="true"
                    disabled={props.disabled}
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => props.onExpandedChange(CONSOLE_GROUP_KEY, false)}
                  />
                  <For each={managed().providers}>
                    {(group) => (
                      <ProviderModelGroup
                        ref={(element) => props.ref?.(group.category, element)}
                        provider={group.items[0].provider}
                        name={consoleProviderName(managed().group, group.items[0].provider.name)}
                        expanded={props.expanded(group.category)}
                        disabled={props.disabled}
                        onSetVisibility={
                          props.onSetVisibility
                            ? (visible) => props.onSetVisibility?.(group.category, visible, false)
                            : undefined
                        }
                        onExpandedChange={(value) => props.onExpandedChange(group.category, value)}
                      >
                        {props.rows(group.items)}
                      </ProviderModelGroup>
                    )}
                  </For>
                </div>
              </Show>
            </section>
          )}
        </Show>
      )}
    </For>
  )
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
        <Show when={props.onSetVisibility} keyed>
          {(setVisibility) => (
            <div class="provider-model-group-actions">
              <ProviderVisibilityMenu onSelect={setVisibility} />
            </div>
          )}
        </Show>
      </h3>
      <Show when={props.expanded}>
        <div class="provider-model-group-models">{props.children}</div>
      </Show>
    </section>
  )
}
