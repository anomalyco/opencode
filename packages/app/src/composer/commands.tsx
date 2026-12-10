import { createMemo } from "solid-js"
import { useCommand, type CommandOption } from "@/shell/commands/command"
import { useLanguage } from "@/runtime/i18n/language"
import { DialogSelectModel } from "@/providers/models/select-dialog"
import { createModelPresets, toggleModelPresetMenu } from "@/providers/models/preset-menu"
import { PRESET_SLOTS, toggleSpeed } from "@/providers/models/presets"
import { useSettings } from "@/settings/model"
import { createMediaQuery } from "@solid-primitives/media"
import { useLocal, type ModelSelection } from "@/providers/models/selection"
import { useDialog } from "@opencode/ui/context/dialog"
import { useSessionLayout } from "@/session/session-layout"
import { useWorkspaceLocation } from "@/workspaces/location"
import { useData } from "@/runtime/server/current"
import { useServerSDK } from "@/runtime/server/client"
import { formatServerError } from "@/runtime/server/errors"
import { showToast } from "@/shell/notifications/toast"
import { toaster } from "@opencode/ui/toast"
import { createConfigReloadState, transitionConfigReload, type ConfigReloadEvent } from "@/composer/reload-machine"
import { composerSecrets, secretScopeKey } from "@/secrets/composer-secret-state"
import { createEnvSecretsEnabled } from "@/secrets/enabled"
import { parseSecretCommandName } from "@/secrets/name"

const withCategory = (category: string) => {
  return (option: Omit<CommandOption, "category">): CommandOption => ({
    ...option,
    category,
  })
}

export const useComposerCommands = (input: { model?: ModelSelection } = {}) => {
  const command = useCommand()
  const dialog = useDialog()
  const language = useLanguage()
  const local = useLocal()
  const workspace = useWorkspaceLocation()
  const { params } = useSessionLayout()
  const data = useData()
  const sdk = useServerSDK()

  const envSecrets = createEnvSecretsEnabled(
    () => data,
    () => workspace().directory,
  )

  const model = input.model ?? local.model
  const modelCommand = withCategory(language.t("command.category.model"))
  const agentCommand = withCategory(language.t("command.category.agent"))
  const providerCommand = withCategory(language.t("command.category.provider"))
  const viewCommand = withCategory(language.t("command.category.view"))
  const serverCommand = withCategory(language.t("command.category.server"))

  // Mirrors the TUI's `/connect`, which the Console's setup steps tell people to run.
  const connectProvider = async () => {
    const { DialogConnectProvider } = await import("@/providers/connect/dialog")
    // Like the TUI, the model chosen after connecting applies to this composer.
    void dialog.show(() => <DialogConnectProvider directory={workspace().directory} selection={model} />)
  }

  const openSecretBar = (_source?: string, rawInput?: string) => {
    const initialName = rawInput ? parseSecretCommandName(rawInput) : ""
    composerSecrets.open(secretScopeKey(params.id, workspace().directory), { mode: "add", name: initialName })
  }

  // Mirrors the TUI's `/reload`. The server rebuilds every loaded location and announces the changed agents,
  // commands, models and skills, so the data layer refreshes them without restarting the app.
  // The result still reports after this composer unmounts: toasts are app-wide.
  let reloadState = createConfigReloadState()
  let reloadToast: number | undefined

  const reloadConfig = (event: ConfigReloadEvent) => {
    const next = transitionConfigReload(reloadState, event)
    reloadState = next.state
    next.effects.forEach((effect) => {
      if (effect.type === "reload.run")
        return void sdk.api.location.reload().then(
          () => reloadConfig({ type: "reload.succeeded", attempt: effect.attempt }),
          (cause: unknown) => reloadConfig({ type: "reload.failed", attempt: effect.attempt, cause }),
        )

      if (effect.type === "toast.pending.show")
        return void (reloadToast = showToast({
          variant: "loading",
          title: language.t("command.config.reload.pending"),
          persistent: true,
        }))

      if (effect.type === "toast.pending.dismiss") {
        if (reloadToast !== undefined) toaster.dismiss(reloadToast)
        reloadToast = undefined

        return
      }

      if (effect.type === "toast.succeeded")
        return void showToast({ variant: "success", title: language.t("command.config.reload.done") })

      showToast({
        variant: "error",
        title: language.t("command.config.reload.failed"),
        description: formatServerError(effect.cause, language.t),
      })
    })
  }

  const settings = useSettings()
  const mobile = createMediaQuery("(max-width: 767px)")
  // The preset menu (Settings › Experimental) stands in for the model dialog on wider screens.
  const presetMenu = () => settings.general.modelPresets() !== "off" && !mobile()

  // Read only while the menu is on, so the experiment costs nothing when it is off.
  const presets = createMemo(() => (presetMenu() ? createModelPresets({ model }) : undefined))

  const chooseModel = () => {
    if (presetMenu()) return toggleModelPresetMenu()
    void dialog.show(() => <DialogSelectModel model={model} />)
  }

  const viewUsage = async () => {
    const current = model.current()

    // Behind usage_accounts, every provider's usage: the server lists none while the flag is off.
    const accounts = await data.location.usage.accounts
      .sync(workspace().ref)
      .then(() => data.location.usage.accounts.list(workspace().ref) ?? [])
      .catch(() => [])

    if (accounts.length > 0) {
      const { DialogUsageAccounts } = await import("@/usage/accounts-dialog")

      void dialog.show(() => (
        <DialogUsageAccounts location={workspace().ref} providerID={current?.provider.id} onSwitchModel={chooseModel} />
      ))

      return
    }

    const { DialogUsage } = await import("@/usage/dialog")

    // Console refuses with 402 only when the workspace can't pay, which the dialog explains.
    const last = params.id
      ? data.session.message.list(params.id)?.findLast((message) => message.type === "assistant")
      : undefined

    void dialog.show(() => (
      <DialogUsage
        location={workspace().ref}
        model={current && { providerID: current.provider.id, modelID: current.id, name: current.name }}
        credits={last?.type === "assistant" && last.error?.status === 402}
        onSwitchModel={chooseModel}
      />
    ))
  }

  command.register("composer", () => [
    modelCommand({
      id: "model.choose",
      title: language.t("command.model.choose"),
      description: language.t("command.model.choose.description"),
      keybind: "mod+'",
      slash: "model",
      onSelect: chooseModel,
    }),
    modelCommand({
      id: "model.variant.cycle",
      title: language.t("command.model.variant.cycle"),
      description: language.t("command.model.variant.cycle.description"),
      keybind: "shift+mod+d",
      onSelect: () => model.variant.cycle(),
    }),
    // Each saved preset switches from the keyboard without opening the menu.
    ...(presets()
      ?.valid()
      .slice(0, PRESET_SLOTS)
      .map((_, index) =>
        modelCommand({
          id: `model.preset.${index + 1}`,
          title: language.t("model.presets.switch", { number: index + 1 }),
          description: language.t("model.presets.switch.description", { number: index + 1 }),
          keybind: `alt+${index + 1}`,
          onSelect: () => presets()?.switchTo(index + 1),
        }),
      ) ?? []),
    // With the preset menu on, /fast turns the fast speed on or off, as ⌥F does in the menu: from any other speed it
    // goes back to standard.
    ...(presetMenu() && model.speed?.list().some((speed) => speed.faster)
      ? [
          modelCommand({
            id: "model.speed.fast",
            title: language.t("command.model.speed.fast"),
            description: language.t("command.model.speed.fast.description"),
            slash: "fast",
            onSelect: () => {
              const speed = model.speed

              if (speed) speed.set(speed.current() ? undefined : toggleSpeed(speed.list()))
            },
          }),
        ]
      : []),
    // Only for a model that has other speeds, so nothing about speeds shows for the rest.
    ...(model.speed?.list().length
      ? [
          modelCommand({
            id: "model.speed.cycle",
            title: language.t("command.model.speed.cycle"),
            description: language.t("command.model.speed.cycle.description"),
            slash: "speed",
            onSelect: () => model.speed?.cycle(),
          }),
        ]
      : []),
    viewCommand({
      id: "usage.view",
      title: language.t("command.usage.view"),
      description: language.t("command.usage.view.description"),
      slash: "usage",
      onSelect: () => void viewUsage(),
    }),
    providerCommand({
      id: "provider.connect",
      title: language.t("command.provider.connect"),
      description: language.t("command.provider.connect.description"),
      slash: "connect",
      onSelect: connectProvider,
    }),
    providerCommand({
      id: "secret.set",
      title: language.t("command.secret.set"),
      description: language.t("command.secret.set.description"),
      slash: "secret",
      slashArguments: true,
      disabled: !envSecrets(),
      hidden: !envSecrets(),
      onSelect: (source, input) => openSecretBar(source, input),
    }),
    serverCommand({
      id: "config.reload",
      title: language.t("command.config.reload"),
      description: language.t("command.config.reload.description"),
      slash: "reload",
      onSelect: () => reloadConfig({ type: "reload.requested" }),
    }),
    agentCommand({
      id: "agent.cycle",
      title: language.t("command.agent.cycle"),
      description: language.t("command.agent.cycle.description"),
      keybind: "mod+.",
      slash: "agent",
      disabled: !local.agent.visible(),
      onSelect: () => local.agent.move(1),
    }),
    agentCommand({
      id: "agent.cycle.reverse",
      title: language.t("command.agent.cycle.reverse"),
      description: language.t("command.agent.cycle.reverse.description"),
      keybind: "shift+mod+.",
      disabled: !local.agent.visible(),
      onSelect: () => local.agent.move(-1),
    }),
  ])
}
