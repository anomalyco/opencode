import type { UsageLimitsGo } from "@opencode/client/promise"
import { Badge } from "@opencode/ui/badge"
import { Icon } from "@opencode/ui/icon"
import { Menu } from "@opencode/ui/menu"
import { For, Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import type { ProviderAccount } from "@/settings/providers/accounts"
import { GoMeter } from "@/usage/go-meter"

/**
 * The header of OpenCode's own models in the model picker: the provider's name, the active Console account and its plan,
 * the menu that switches, adds and manages accounts, and the workspace's Go usage.
 */
export function WorkspaceHeader(props: {
  /** The provider's name as the server sends it. */
  provider: string
  /** The OpenCode sign-in accounts, the active one first, as the server lists them. Shown only when there is one. */
  accounts: readonly ProviderAccount[]
  /** The workspace has Go. Go's team plans read the same, and other accounts' plans are unknown. */
  go: boolean
  /** The workspace's Go allowance, one per member across every Go model. */
  usage: UsageLimitsGo | undefined
  onActivate: (account: ProviderAccount) => void
  onAdd: () => void
  onManage: () => void
  onViewUsage: () => void
  /** Whether this provider's model list is folded; its trigger leads the header. */
  expanded?: boolean
  /** Folds or unfolds this provider's model list; no trigger when absent. */
  onExpandedChange?: () => void
  /** Search expands every section, so its fold trigger has nothing to do until the query clears. */
  foldDisabled?: boolean
}) {
  const language = useLanguage()
  const provider = () => props.provider
  const active = () => props.accounts[0]

  return (
    <span
      data-slot="model-dialog-header-line"
      class="flex min-w-0 items-center gap-1.5"
      onFocusIn={(event) => {
        // Later headers slide over this one as the list scrolls, so Tab scrolls its models back under it. Solid delivers
        // focus inside the portalled menus here too, which must not scroll the list.
        const target = event.target

        if (!(target instanceof Element) || !event.currentTarget.contains(target) || !target.matches(":focus-visible"))
          return
        event.currentTarget.closest('[data-slot="search-list-header"]')?.nextElementSibling?.scrollIntoView({
          block: "nearest",
        })
      }}
    >
      <Show when={props.onExpandedChange}>
        {(onExpandedChange) => (
          <button
            type="button"
            data-slot="model-dialog-fold"
            class="model-dialog-fold-trigger shrink-0"
            aria-expanded={props.expanded}
            aria-label={language.t("dialog.model.provider.toggle", { name: provider() })}
            disabled={props.foldDisabled}
            onClick={() => onExpandedChange()()}
          >
            <Icon name="chevron-down" size="small" classList={{ collapsed: !(props.expanded ?? true) }} />
          </button>
        )}
      </Show>
      <span class="shrink-0">{provider()}</span>
      <Show when={active()}>
        {(current) => (
          <Menu gutter={6} modal={false} placement="bottom-start">
            <Menu.Trigger
              as="button"
              type="button"
              data-slot="model-dialog-account"
              aria-label={language.t("dialog.model.account.title", { provider: provider(), account: current().label })}
            >
              <span class="min-w-0 truncate">{current().label}</span>
              {/* 2px more room on each side than the trigger's gap. */}
              <PlanBadge show={props.go} class="mx-0.5" />
              <Icon name="chevron-down" size="small" />
            </Menu.Trigger>
            <Menu.Portal>
              {/* Escape closes the menu, not the picker under it. */}
              <Menu.Content data-owns-escape="">
                <Menu.Group>
                  <Menu.GroupLabel>{language.t("settings.providers.account.group")}</Menu.GroupLabel>
                  <Menu.RadioGroup
                    value={active()?.id}
                    onChange={(id) => {
                      const account = props.accounts.find((item) => item.id === id)

                      if (account && account !== active()) props.onActivate(account)
                    }}
                  >
                    {/* Sorted by name, so rows stay put when the server moves the active account first. */}
                    <For
                      each={props.accounts.toSorted(
                        (a, b) => a.label.localeCompare(b.label) || a.id.localeCompare(b.id),
                      )}
                    >
                      {(account) => (
                        <Menu.RadioItem value={account.id} closeOnSelect>
                          <span class="flex min-w-0 items-center gap-1.5">
                            <span class="min-w-0 truncate">{account.label}</span>
                            <PlanBadge show={props.go && account === active()} />
                          </span>
                        </Menu.RadioItem>
                      )}
                    </For>
                  </Menu.RadioGroup>
                </Menu.Group>
                <Menu.Separator />
                <Menu.Item onSelect={props.onAdd}>{language.t("settings.providers.account.add")}</Menu.Item>
                <Menu.Item onSelect={props.onManage}>{language.t("dialog.model.account.manage")}</Menu.Item>
              </Menu.Content>
            </Menu.Portal>
          </Menu>
        )}
      </Show>
      <Show when={props.usage}>
        {(usage) => (
          <span class="ms-auto flex min-w-0 ps-2">
            <GoMeter go={usage()} onViewAll={props.onViewUsage} />
          </span>
        )}
      </Show>
    </span>
  )
}

function PlanBadge(props: { show: boolean; class?: string }) {
  const language = useLanguage()

  return (
    <Show when={props.show}>
      <Badge class={`shrink-0 ${props.class ?? ""}`}>{language.t("dialog.model.plan.go")}</Badge>
    </Show>
  )
}
