import { Button } from "@opencode/ui/button"
import { Badge } from "@opencode/ui/badge"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { showToast } from "@/shell/notifications/toast"
import { popularProviders, useProviders } from "@/providers/catalog/providers"
import { useIntegrations } from "@/providers/catalog/integrations"
import {
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  untrack,
  type Component,
  For,
  type JSX,
  Show,
} from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { useData } from "@/runtime/server/current"
import { formatServerError } from "@/runtime/server/errors"
import { CONSOLE_INTEGRATION } from "@/providers/connect/dialog-machine"
import { DialogConnectProvider, useProviderConnectController } from "@/providers/connect/dialog"
import { ProviderModelIcon } from "@/providers/models/provider-group"
import { SettingsList } from "@/settings/list"
import { createExtensionLoad } from "@/settings/extension-load"
import { DialogCustomProvider } from "./custom-provider-dialog"
import { savedCustomProviders } from "./custom-provider"
import { activeProviderAccount, identityAccount, providerAccounts, type ProviderAccount } from "./accounts"
import { AccountNameInput } from "./account-name"
import { SettingsGoUsage } from "./go-usage"
import { useProviderAccountActions } from "./account-actions"
import {
  availableProviders,
  connectedProviders,
  createSettingsProvidersState,
  providerAccountView,
  transitionSettingsProviders,
  type SettingsProvidersEffect,
  type SettingsProvidersEvent,
} from "./machine"
import "@/settings/settings.css"

type ProviderSource = "env" | "api" | "account" | "config" | "custom"

type ProviderItem = ReturnType<ReturnType<typeof useProviders>["connected"]>[number]

const PROVIDER_NOTES = [
  { match: (id: string) => id === "opencode-go", key: "dialog.provider.opencodeGo.tagline" },
  { match: (id: string) => id === "anthropic", key: "dialog.provider.anthropic.note" },
  { match: (id: string) => id === "claude-agent", key: "dialog.provider.claudeAgent.note" },
  { match: (id: string) => id.startsWith("github-copilot"), key: "dialog.provider.copilot.note" },
  { match: (id: string) => id === "openai", key: "dialog.provider.openai.note" },
  { match: (id: string) => id === "google", key: "dialog.provider.google.note" },
  { match: (id: string) => id === "openrouter", key: "dialog.provider.openrouter.note" },
  { match: (id: string) => id === "vercel", key: "dialog.provider.vercel.note" },
] as const

export const SettingsProviders: Component<{
  directory: string | undefined
  onSelectProvider?: (providerID: string) => void
  headerAction?: JSX.Element
}> = (props) => {
  const dialog = useDialog()
  const language = useLanguage()
  const serverSdk = useServerSDK()
  const providers = useProviders(() => props.directory)
  const integrations = useIntegrations(() => props.directory)
  const providerConnect = useProviderConnectController()
  const accountActions = useProviderAccountActions(() => props.directory)

  const [pageState, setPageState] = createSignal(createSettingsProvidersState<ProviderItem>())
  const accountView = createMemo(() => providerAccountView(pageState()))

  const dispatch = (event: SettingsProvidersEvent<ProviderItem>) => {
    const result = transitionSettingsProviders(untrack(pageState), event)
    setPageState(result.state)
    result.effects.forEach(
      (effect) => void Promise.try(() => run(effect)).catch((cause: unknown) => console.error(cause)),
    )
  }

  // Results that arrive after Settings closes still report through a toast, as the user asked for the change.
  const run = (effect: SettingsProvidersEffect) => {
    if (effect.type === "dialog.open") {
      providerConnect.select(effect.provider)
      void dialog.show(
        () => (
          <DialogConnectProvider
            directory={props.directory}
            defaultLocation={props.directory === undefined}
            controller={providerConnect}
            onConnected={(providerID) => dispatch({ type: "provider.reconnected", providerID })}
          />
        ),
        () => dispatch({ type: "dialog.closed", attempt: effect.attempt }),
      )

      return
    }

    if (effect.type === "catalog.refresh") {
      void accountActions
        .refresh()
        .catch(() => undefined)
        .finally(() => dispatch({ type: "dialog.refresh.settled", attempt: effect.attempt }))

      return
    }

    // The actions toast their own request failures; anything else they throw still settles the menus.
    if (effect.type === "account.activate.run" || effect.type === "account.remove.run") {
      const input = { integrationID: effect.integrationID, provider: effect.providerName, account: effect.account }
      void Promise.try(() =>
        effect.type === "account.activate.run"
          ? accountActions.activate(input)
          : accountActions.remove({ ...input, final: effect.final }),
      )
        .catch((error) =>
          showToast({ title: language.t("common.requestFailed"), description: formatServerError(error, language.t) }),
        )
        .finally(() => dispatch({ type: "account.settled", attempt: effect.attempt }))

      return
    }

    if (effect.type === "disconnect.run") {
      void serverSdk.api.integration
        .get({
          integrationID: effect.integrationID,
          location: props.directory ? { directory: props.directory } : undefined,
        })
        .then(async (integration) => {
          const credentials = integration.data?.connections.filter((item) => item.type === "credential") ?? []

          if (credentials.length === 0) {
            dispatch({ type: "disconnect.failed", attempt: effect.attempt, reason: { kind: "no-credentials" } })

            return
          }

          await Promise.all(
            credentials.map((credential) => serverSdk.api.credential.remove({ credentialID: credential.id })),
          )
          dispatch({ type: "disconnect.succeeded", attempt: effect.attempt })
        })
        .catch((error) =>
          dispatch({ type: "disconnect.failed", attempt: effect.attempt, reason: { kind: "request", error } }),
        )

      return
    }

    if (effect.type === "toast.disconnected") {
      showToast({
        variant: "success",
        icon: "circle-check",
        title: language.t("provider.disconnect.toast.disconnected.title", { provider: effect.providerName }),
        description: language.t("provider.disconnect.toast.disconnected.description", {
          provider: effect.providerName,
        }),
      })

      return
    }

    showToast({
      title: language.t("common.requestFailed"),
      description:
        effect.reason.kind === "no-credentials"
          ? language.t("provider.disconnect.toast.noCredentials.description", { provider: effect.providerName })
          : language.tDynamic(
              "provider.disconnect.toast.failed.description",
              formatServerError(effect.reason.error, language.t),
              { provider: effect.providerName },
            ),
    })
  }

  const data = useData()
  const flagLocation = () => (props.directory ? { directory: props.directory } : data.location.default())

  createEffect(() => {
    if (serverSdk.connection.status() !== "connected") return
    void data.location.flags.sync(flagLocation()).catch(() => undefined)
  })

  // Guarded by the `custom_providers` flag until it ships.
  const customEnabled = () => data.location.flag("custom_providers", flagLocation())

  // Custom providers live in the global config, which Settings reads again whenever it changes.
  const customLoad = createExtensionLoad({
    key: () => serverSdk.scope,
    task: (_, signal) => serverSdk.api.config.get(undefined, { signal }).then(savedCustomProviders),
  })

  onCleanup(serverSdk.event.on("config.updated", () => customLoad.invalidate()))

  const customProviders = () => {
    const current = customLoad.view()

    return current.status === "ready" ? current.value : []
  }

  const takenProviderIDs = () => [
    ...providers.all().keys(),
    ...integrations.list().map((item) => item.id),
    ...customProviders().map((item) => item.id),
  ]

  const editCustom = (editing?: ReturnType<typeof customProviders>[number]) =>
    void dialog.show(() => (
      <DialogCustomProvider directory={props.directory} taken={takenProviderIDs()} editing={editing} />
    ))

  // The stored key goes first: once the config entry is gone the provider's integration, and its credentials, are too.
  const removeCustom = (item: ReturnType<typeof customProviders>[number]) =>
    void dialog.push(() => (
      <DialogConfirmProviderRemoval
        title={language.t("settings.providers.custom.remove.title", { provider: item.name })}
        description={language.t("settings.providers.custom.remove.description")}
        action={language.t("dialog.provider.accounts.remove")}
        onConfirm={() =>
          void serverSdk.api.integration
            .get({ integrationID: item.id, location: props.directory ? { directory: props.directory } : undefined })
            .then((current) =>
              Promise.all(
                (current.data?.connections ?? [])
                  .filter((connection) => connection.type === "credential")
                  .map((credential) => serverSdk.api.credential.remove({ credentialID: credential.id })),
              ),
            )
            .catch(() => undefined)
            .then(() => serverSdk.api.experimental.config.update({ providers: { [item.id]: null } }))
            .then(() =>
              showToast({
                variant: "success",
                icon: "circle-check",
                title: language.t("settings.providers.custom.toast.removed", { provider: item.name }),
              }),
            )
            .catch((error) =>
              showToast({
                title: language.t("common.requestFailed"),
                description: formatServerError(error, language.t),
              }),
            )
        }
      />
    ))

  // Console-managed providers (`opencode-go`, `console-*`) connect through the `opencode`
  // integration, so the lookup must follow `integrationID` rather than the provider id.
  const integration = (item: ProviderItem) => {
    const id = item.integrationID ?? item.id

    return integrations.list().find((entry) => entry.id === id)
  }

  // The list stays as it was while the dialog connects, so a new sign-in that briefly drops the
  // Console workspace providers from the catalog can't flash rows behind the dialog.
  const connect = (provider?: string) => dispatch({ type: "dialog.opened", provider, catalog: untrack(available) })

  const liveAvailable = createMemo(() => {
    const connected = providers.connected()

    const consoleConnected = integrations
      .list()
      .find((item) => item.id === CONSOLE_INTEGRATION)
      ?.connections.some((connection) => connection.type === "credential" || connection.type === "env")

    return connected
      .filter(
        (provider) =>
          provider.id !== "opencode" ||
          consoleConnected ||
          Object.values(provider.models).some((model) => model.cost.input > 0),
      )
      .toSorted((a, b) => Number(b.id === "opencode-go") - Number(a.id === "opencode-go"))
  })

  const available = createMemo(() => availableProviders(pageState(), liveAvailable()))

  // Tells the machine which providers the server catalog lists, so a confirmed removal stops hiding a
  // provider once the server drops it and shows it again if it is later reconnected.
  createEffect(
    on(
      () => available().map((item) => item.id),
      (providerIDs) => dispatch({ type: "catalog.synced", providerIDs }),
    ),
  )

  const connected = createMemo(() => connectedProviders(pageState(), available()))

  // The signed-in Console workspace's own providers connect through its sign-in: the `opencode` row manages and
  // disconnects them, so their rows lead to their models instead. OpenCode Go keeps its own row.
  const workspaceOwned = (item: ProviderItem) =>
    item.integrationID === CONSOLE_INTEGRATION && item.id !== CONSOLE_INTEGRATION && item.id !== "opencode-go"

  const popular = createMemo(() => {
    const connectedIDs = new Set(connected().map((p) => p.id))
    // The Console account (integration `opencode`) shares its id with the Zen provider. A stored API
    // key, including one imported from a v1 auth.json, makes Zen "connected" without any account, so
    // the Popular list keeps the sign-in row until the active credential is an OAuth grant. Until the
    // integration list arrives the row is still the models.dev Zen provider, so dedupe it as before.
    // OpenCode Go connects through OpenCode, so it's only listed for people who already saved a Go key.
    const account = integrations.list().find((entry) => entry.id === CONSOLE_INTEGRATION)
    const go = integrations.list().find((entry) => entry.id === "opencode-go")

    const items = providers
      .popular()
      .filter((p) => p.id !== "opencode-go" || !!go?.connections.some((connection) => connection.type === "credential"))
      .filter((p) => {
        if (p.id !== CONSOLE_INTEGRATION || !account) return !connectedIDs.has(p.id)

        return account.connections.find((connection) => connection.type === "credential")?.method !== "oauth"
      })
      .slice()

    items.sort((a, b) => popularProviders.indexOf(a.id) - popularProviders.indexOf(b.id))

    return items
  })

  // Connection state comes from the integration list like the TUI: credential
  // connections mean an API key or an account login, env connections mean detected
  // environment variables, and a connectionless integration is config-provided.
  const source = (item: ProviderItem): ProviderSource | undefined => {
    const current = integration(item)
    const credential = current?.connections.find((connection) => connection.type === "credential")

    if (credential) return credential.method === "key" ? "api" : "account"

    if (current?.connections.some((connection) => connection.type === "env")) return "env"

    if (current) return "config"

    if (!("source" in item)) return
    const value = item.source

    if (value === "env" || value === "api" || value === "config" || value === "custom") return value

    return
  }

  const type = (item: ProviderItem) => {
    const current = source(item)

    if (current === "env") return language.t("settings.providers.tag.environment")

    if (current === "api") return language.t("provider.connect.method.apiKey")

    if (current === "account") return language.t("settings.providers.tag.account")

    if (current === "config") return language.t("settings.providers.tag.config")

    if (current === "custom") return language.t("settings.providers.tag.custom")

    return language.t("settings.providers.tag.other")
  }

  const canDisconnect = (item: ProviderItem) => {
    const current = integration(item)

    if (current) return current.connections.some((connection) => connection.type === "credential")
    const currentSource = source(item)

    return currentSource !== "env" && currentSource !== "config"
  }

  const canManageAccounts = (item: ProviderItem) => providerAccounts(integration(item)).length > 0

  const note = (id: string) => PROVIDER_NOTES.find((item) => item.match(id))?.key

  const disconnect = (item: ProviderItem, name: string) => {
    // Signing out of the Console removes every provider its sign-in brought.
    const bound =
      item.id === CONSOLE_INTEGRATION && item.integrationID === CONSOLE_INTEGRATION
        ? available().filter((provider) => provider.integrationID === CONSOLE_INTEGRATION)
        : [item]

    const account = activeProviderAccount(integration(item))

    void dialog.push(() => (
      <DialogConfirmProviderRemoval
        title={language.t("settings.providers.disconnect.title", { provider: name })}
        description={
          bound.length > 1 && account?.method === "oauth"
            ? language.plural("settings.providers.disconnect.consoleDescription", bound.length, {
                count: bound.length,
                workspace: account.label,
              })
            : language.t("settings.providers.disconnect.description")
        }
        action={language.t("common.disconnect")}
        onConfirm={() =>
          dispatch({
            type: "disconnect.requested",
            providerIDs: bound.map((provider) => provider.id),
            integrationID: item.integrationID ?? item.id,
            providerName: name,
          })
        }
      />
    ))
  }

  const activate = (provider: ProviderItem, providerName: string, account: ProviderAccount) =>
    dispatch({
      type: "account.activate.requested",
      integrationID: provider.integrationID ?? provider.id,
      providerName,
      account,
      activeCredentialID: activeProviderAccount(integration(provider))?.id,
      catalog: untrack(available),
    })

  const remove = (provider: ProviderItem, providerName: string, account: ProviderAccount) =>
    void dialog.push(() => (
      <DialogConfirmProviderRemoval
        title={language.t("settings.providers.account.remove.title", { account: account.label })}
        description={
          // An identity's sign-in is shared, so removing it signs out everything that uses the identity.
          account.experimental?.identity
            ? language.t("settings.providers.account.remove.identityDescription", {
                identity: account.experimental.identity,
              })
            : language.t(
                providerAccounts(integration(provider)).length === 1
                  ? "settings.providers.account.remove.finalDescription"
                  : "settings.providers.account.remove.description",
                { provider: providerName },
              )
        }
        action={language.t("dialog.provider.accounts.remove")}
        // The account list can change while the dialog is open, so whether this is the last one is read on confirm.
        onConfirm={() =>
          dispatch({
            type: "account.remove.requested",
            integrationID: provider.integrationID ?? provider.id,
            providerName,
            account,
            final: providerAccounts(integration(provider)).length === 1,
            catalog: untrack(available),
          })
        }
      />
    ))

  // The accounts belong to the integration, so the menu and its toasts name the integration.
  function AccountMenu(menuProps: { provider: ProviderItem }) {
    const accounts = () => providerAccounts(integration(menuProps.provider))
    const active = () => activeProviderAccount(integration(menuProps.provider))
    const name = () => integration(menuProps.provider)?.name ?? menuProps.provider.name
    const renaming = () => accounts().find((account) => account.id === accountView().renaming)

    return (
      <Show
        when={renaming()}
        fallback={
          <AccountMenuTrigger provider={menuProps.provider} name={name()} accounts={accounts()} active={active()} />
        }
      >
        {(account) => (
          <AccountNameInput
            value={account().label}
            class="settings-provider-account-input"
            onSave={(label) => accountActions.rename(account(), label)}
            onClose={() => dispatch({ type: "account.rename.closed" })}
          />
        )}
      </Show>
    )
  }

  function AccountMenuTrigger(menuProps: {
    provider: ProviderItem
    name: string
    accounts: ProviderAccount[]
    active: ProviderAccount | undefined
  }) {
    const accounts = () => menuProps.accounts
    const active = () => menuProps.active
    const name = () => menuProps.name

    return (
      <div class="settings-provider-account-actions">
        <Menu placement="bottom-end" gutter={6}>
          <Menu.Trigger
            as={Button}
            size="normal"
            variant="ghost-muted"
            class="settings-provider-account-trigger"
            aria-label={language.t("settings.providers.account.manage", { provider: name() })}
          >
            <span>{active()?.label}</span>
            <Icon name="chevron-down" />
          </Menu.Trigger>
          <Menu.Portal>
            <Menu.Content class="settings-provider-account-menu" onEscapeKeyDown={(event) => event.stopPropagation()}>
              <Menu.Group>
                <Menu.GroupLabel>{language.t("settings.providers.account.group")}</Menu.GroupLabel>
                <Menu.RadioGroup
                  class="settings-provider-account-list"
                  value={active()?.id}
                  onChange={(credentialID) => {
                    const account = accounts().find((item) => item.id === credentialID)

                    if (account) activate(menuProps.provider, name(), account)
                  }}
                >
                  <For each={accounts()}>
                    {(account) => (
                      <Menu.RadioItem value={account.id} closeOnSelect disabled={accountView().busy}>
                        <span class="settings-provider-account-label">{account.label}</span>
                      </Menu.RadioItem>
                    )}
                  </For>
                </Menu.RadioGroup>
              </Menu.Group>
              {/* An identity has one sign-in, so there is no other account to add. */}
              <Show when={!identityAccount(accounts())}>
                <Menu.Separator />
                <Menu.Item disabled={accountView().busy} onSelect={() => connect(menuProps.provider.id)}>
                  <Icon name="plus" class="shrink-0" />
                  {language.t("settings.providers.account.add")}
                </Menu.Item>
              </Show>
            </Menu.Content>
          </Menu.Portal>
        </Menu>
        <Menu placement="bottom-end" gutter={6}>
          <Menu.Trigger
            as={IconButton}
            variant="ghost-muted"
            size="large"
            icon={<Icon name="outline-dots" />}
            disabled={accountView().busy || !active()}
            aria-label={language.t("dialog.provider.accounts.options", { account: active()?.label ?? "" })}
          />
          <Menu.Portal>
            <Menu.Content onCloseAutoFocus={(event) => accountView().renaming && event.preventDefault()}>
              {/* An identity's sign-in is shared, and its label with it. */}
              <Show when={!active()?.experimental?.identity}>
                <Menu.Item
                  onSelect={() => {
                    const account = active()

                    if (account) dispatch({ type: "account.rename.started", credentialID: account.id })
                  }}
                >
                  {language.t("common.rename")}
                </Menu.Item>
              </Show>
              <Menu.Item
                onSelect={() => {
                  const account = active()

                  if (account) remove(menuProps.provider, name(), account)
                }}
              >
                {language.t("dialog.provider.accounts.remove")}
              </Menu.Item>
            </Menu.Content>
          </Menu.Portal>
        </Menu>
      </div>
    )
  }

  return (
    <>
      <div class="settings-tab-header">
        <div class="settings-tab-header-row">
          <div class="flex min-w-0 flex-col gap-1">
            <h2 class="settings-tab-title">{language.t("settings.providers.title")}</h2>
            <span class="text-11-regular text-v2-text-text-muted">{language.t("settings.providers.description")}</span>
          </div>
          <div class="settings-tab-header-actions">{props.headerAction}</div>
        </div>
      </div>

      <div class="settings-tab-body settings-tab-body--sectioned settings-providers">
        <div class="settings-section" data-component="connected-providers-section">
          <h3 class="settings-section-title">{language.t("settings.providers.section.connected")}</h3>
          <SettingsList variant="catalog">
            <Show
              when={connected().length > 0}
              fallback={<div class="settings-provider-empty">{language.t("settings.providers.connected.empty")}</div>}
            >
              <For each={connected()}>
                {(item) => (
                  <div class="settings-provider-row group">
                    <div class="settings-provider-lead">
                      <ProviderModelIcon provider={item} class="settings-provider-icon shrink-0" />

                      <div class="settings-provider-main">
                        <span class="settings-provider-name truncate">{item.name}</span>
                        <Badge>{type(item)}</Badge>
                      </div>
                    </div>
                    <Show when={item.id === "opencode-go"}>
                      <SettingsGoUsage directory={props.directory} />
                    </Show>
                    <Show
                      when={!workspaceOwned(item)}
                      fallback={
                        <Show when={props.onSelectProvider}>
                          {(select) => (
                            <Button size="normal" variant="ghost-muted" onClick={() => select()(item.id)}>
                              {language.t("settings.models.title")}
                            </Button>
                          )}
                        </Show>
                      }
                    >
                      <Show
                        when={canManageAccounts(item)}
                        fallback={
                          <Show
                            when={canDisconnect(item)}
                            fallback={
                              <span class="settings-provider-env-hint">
                                {language.t("settings.providers.connected.environmentDescription")}
                              </span>
                            }
                          >
                            <Button size="normal" variant="ghost-muted" onClick={() => disconnect(item, item.name)}>
                              {language.t("common.disconnect")}
                            </Button>
                          </Show>
                        }
                      >
                        <Show when={activeProviderAccount(integration(item))?.status}>
                          {(status) => (
                            <Button
                              size="normal"
                              variant="ghost-muted"
                              class="text-[var(--v2-state-fg-warning)]"
                              title={status().message}
                              onClick={() => connect(item.id)}
                            >
                              {language.t("dialog.provider.needsSignIn")}
                            </Button>
                          )}
                        </Show>
                        <AccountMenu provider={item} />
                      </Show>
                    </Show>
                  </div>
                )}
              </For>
            </Show>
          </SettingsList>
        </div>

        <div class="settings-section">
          <h3 class="settings-section-title">{language.t("settings.providers.section.popular")}</h3>
          <SettingsList variant="catalog">
            <For each={popular()}>
              {(item) => (
                <div class="settings-provider-row">
                  <div class="settings-provider-lead">
                    <ProviderModelIcon provider={item} class="settings-provider-icon shrink-0" />

                    <div class="settings-provider-copy">
                      <div class="settings-provider-main">
                        <span class="settings-provider-name">{item.name}</span>
                        <Show when={item.id === "opencode" || item.id === "opencode-go"}>
                          <Badge>{language.t("dialog.provider.tag.recommended")}</Badge>
                        </Show>
                      </div>
                      <Show when={note(item.id)}>
                        {(key) => <p class="settings-provider-description">{language.t(key())}</p>}
                      </Show>
                    </div>
                  </div>
                  <Button size="normal" variant="neutral" icon="plus" onClick={() => connect(item.id)}>
                    {language.t("common.connect")}
                  </Button>
                </div>
              )}
            </For>
          </SettingsList>

          <button type="button" class="settings-providers-view-all" onClick={() => connect()}>
            {language.t("dialog.provider.viewAll")}
          </button>
        </div>

        <Show when={customEnabled()}>
          <div class="settings-section" data-component="custom-providers-section">
            <div class="flex items-start justify-between gap-3">
              <div class="flex min-w-0 flex-col gap-1">
                <h3 class="settings-section-title">{language.t("settings.providers.section.custom")}</h3>
                <span class="text-11-regular text-v2-text-text-muted">
                  {language.t("settings.providers.custom.description")}
                </span>
              </div>
              <Button
                size="normal"
                variant="neutral"
                icon="plus"
                class="shrink-0"
                data-action="custom-provider-add"
                onClick={() => editCustom()}
              >
                {language.t("settings.providers.custom.add")}
              </Button>
            </div>
            <SettingsList variant="catalog">
              <Show
                when={customProviders().length > 0}
                fallback={<div class="settings-provider-empty">{language.t("settings.providers.custom.empty")}</div>}
              >
                <For each={customProviders()}>
                  {(item) => (
                    <div class="settings-provider-row" data-provider={item.id}>
                      <div class="settings-provider-lead">
                        <ProviderModelIcon provider={item} class="settings-provider-icon shrink-0" />
                        <div class="settings-provider-copy">
                          <div class="settings-provider-main">
                            <span class="settings-provider-name truncate">{item.name}</span>
                            <Badge>
                              {language.t(
                                item.api === "anthropic"
                                  ? "settings.providers.custom.api.anthropic"
                                  : "settings.providers.custom.api.openai",
                              )}
                            </Badge>
                          </div>
                          <p class="settings-provider-description truncate">
                            {[
                              item.baseURL,
                              language.plural("settings.providers.custom.modelCount", item.models.length, {
                                count: item.models.length,
                              }),
                            ]
                              .filter(Boolean)
                              .join(" · ")}
                          </p>
                        </div>
                      </div>
                      <div class="flex items-center gap-1">
                        <Button size="normal" variant="ghost-muted" onClick={() => editCustom(item)}>
                          {language.t("common.edit")}
                        </Button>
                        <Button size="normal" variant="ghost-muted" onClick={() => removeCustom(item)}>
                          {language.t("dialog.provider.accounts.remove")}
                        </Button>
                      </div>
                    </div>
                  )}
                </For>
              </Show>
            </SettingsList>
          </div>
        </Show>
      </div>
    </>
  )
}

// The row leaves the list as soon as the removal starts, so the dialog closes before the request settles.
function DialogConfirmProviderRemoval(props: {
  title: string
  description: string
  action: string
  onConfirm: () => void
}) {
  const dialog = useDialog()
  const language = useLanguage()

  const confirm = () => {
    if (dialog.closing) return
    dialog.close()
    props.onConfirm()
  }

  return (
    <Dialog fit>
      <DialogHeader hideClose>
        <DialogTitleGroup title={props.title} description={props.description} />
      </DialogHeader>
      <DialogFooter>
        <Button variant="ghost" autofocus disabled={dialog.closing} onClick={() => dialog.close()}>
          {language.t("common.cancel")}
        </Button>
        <Button variant="danger" disabled={dialog.closing} onClick={confirm}>
          {props.action}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}
