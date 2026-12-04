import { Badge } from "@opencode/ui/badge"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { displayName } from "@opencode/ui/project-avatar"
import type { EnvSecretScope, EnvSecretSummary, ExperimentalSecretRemoveInput } from "@opencode/client/promise"
import { createEffect, createMemo, For, onCleanup, Show, type Component, type JSX } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { useServer } from "@/runtime/server/current"
import { formatServerError } from "@/runtime/server/errors"
import { InlineSecretBar, type SecretProjectOption } from "@/secrets/inline-secret-bar"
import { SettingsList } from "@/settings/list"
import { SettingsRow } from "@/settings/row"
import { showToast } from "@/shell/notifications/toast"
import "@/settings/settings.css"

type EditorState =
  | { readonly mode: "add" }
  | { readonly mode: "rotate"; readonly name: string; readonly scope: EnvSecretScope; readonly projectID?: string }

export const SettingsSecrets: Component<{
  headerAction?: JSX.Element
}> = (props) => {
  const language = useLanguage()
  const sdk = useServerSDK()
  const server = useServer()

  const [state, setState] = createStore<{
    items: EnvSecretSummary[]
    loading: boolean
    removing: string | undefined
    editor: EditorState | undefined
  }>({
    items: [],
    loading: true,
    removing: undefined,
    editor: undefined,
  })

  const projectOptions = createMemo<SecretProjectOption[]>(() =>
    server.ctx.projects.unique().map((project) => ({
      id: project.id,
      label: displayName(project),
    })),
  )

  const projectLabel = (projectID: string | undefined) => {
    if (!projectID) return language.t("settings.secrets.scope.project")

    return projectOptions().find((item) => item.id === projectID)?.label ?? projectID
  }

  const refresh = () => {
    void Promise.try(() => sdk.api.experimental.secret.list()).then(
      (next) => {
        setState({ items: next, loading: false })
      },
      (cause) => {
        setState("loading", false)
        showToast({
          variant: "error",
          title: language.t("common.requestFailed"),
          description: formatServerError(cause, language.t),
        })
      },
    )
  }

  createEffect(() => {
    if (sdk.connection.status() !== "connected") return
    refresh()
  })

  const stop = sdk.event.on("env_secret.updated", () => {
    refresh()
  })

  onCleanup(stop)

  const globalSecrets = createMemo(() => state.items.filter((item) => item.scope === "global"))
  const projectSecrets = createMemo(() => state.items.filter((item) => item.scope === "project"))

  const removeSecret = (item: EnvSecretSummary) => {
    const key = `${item.scope}:${item.projectID ?? ""}:${item.name}`
    setState("removing", key)

    const input: ExperimentalSecretRemoveInput = item.projectID
      ? { name: item.name, scope: item.scope, projectID: item.projectID }
      : { name: item.name, scope: item.scope }

    void Promise.try(() => sdk.api.experimental.secret.remove(input)).then(
      () => {
        setState("removing", undefined)
        showToast({
          variant: "success",
          title: language.t("settings.secrets.toast.deleted", { name: item.name }),
        })
        refresh()
      },
      (cause) => {
        setState("removing", undefined)
        showToast({
          variant: "error",
          title: language.t("common.requestFailed"),
          description: formatServerError(cause, language.t),
        })
      },
    )
  }

  const renderRows = (list: EnvSecretSummary[]) => (
    <SettingsList>
      <For each={list}>
        {(item) => {
          const rowKey = `${item.scope}:${item.projectID ?? ""}:${item.name}`

          return (
            <SettingsRow
              title={
                <span class="inline-flex items-center gap-2 min-w-0">
                  <span class="font-mono">{item.name}</span>
                  <Badge>
                    {item.scope === "global"
                      ? language.t("settings.secrets.scope.global")
                      : projectLabel(item.projectID)}
                  </Badge>
                </span>
              }
              description={
                <span class="inline-flex items-center gap-1.5">
                  <span class="font-mono tracking-wider">••••••••</span>
                  <span>·</span>
                  <span>
                    {language.t("settings.secrets.updatedAt", {
                      date: new Date(item.timeUpdated).toLocaleDateString(),
                    })}
                  </span>
                </span>
              }
            >
              <div class="flex items-center gap-1.5 shrink-0">
                <Button
                  size="normal"
                  variant="ghost-muted"
                  onClick={() =>
                    setState(
                      "editor",
                      item.projectID
                        ? { mode: "rotate", name: item.name, scope: item.scope, projectID: item.projectID }
                        : { mode: "rotate", name: item.name, scope: item.scope },
                    )
                  }
                >
                  {language.t("settings.secrets.action.rotate")}
                </Button>
                <Button
                  size="normal"
                  variant="ghost-muted"
                  disabled={state.removing === rowKey}
                  onClick={() => removeSecret(item)}
                >
                  {language.t("common.delete")}
                </Button>
              </div>
            </SettingsRow>
          )
        }}
      </For>
    </SettingsList>
  )

  return (
    <>
      <div class="settings-tab-header">
        <div class="settings-tab-header-row">
          <div class="flex min-w-0 flex-col gap-1">
            <h2 class="settings-tab-title">{language.t("settings.secrets.title")}</h2>
            <p class="settings-tab-description">{language.t("settings.secrets.description")}</p>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            {props.headerAction}
            <Button size="normal" variant="neutral" icon="plus" onClick={() => setState("editor", { mode: "add" })}>
              {language.t("settings.secrets.action.add")}
            </Button>
          </div>
        </div>
      </div>

      <div class="settings-tab-body flex flex-col gap-6">
        <Show when={state.editor} keyed>
          {(active) => (
            <InlineSecretBar
              mode={active.mode}
              initialName={active.mode === "rotate" ? active.name : ""}
              initialScope={active.mode === "rotate" ? active.scope : undefined}
              projectID={active.mode === "rotate" ? active.projectID : undefined}
              projects={projectOptions()}
              onSaved={() => {
                setState("editor", undefined)
                refresh()
              }}
              onCancel={() => setState("editor", undefined)}
            />
          )}
        </Show>

        <Show
          when={!state.loading && state.items.length > 0}
          fallback={
            <Show when={!state.loading && !state.editor}>
              <div class="flex items-center justify-between gap-4 rounded-lg border border-border-weak-base px-4 py-3.5">
                <div class="flex items-center gap-2.5 text-13-regular text-text-weak">
                  <Icon name="lock" size="small" />
                  <span>{language.t("settings.secrets.empty.description")}</span>
                </div>
                <Button size="normal" variant="neutral" icon="plus" onClick={() => setState("editor", { mode: "add" })}>
                  {language.t("settings.secrets.action.add")}
                </Button>
              </div>
            </Show>
          }
        >
          <Show when={globalSecrets().length > 0}>
            <div class="flex flex-col gap-2">
              <h3 class="text-12-medium text-text-weak">{language.t("settings.secrets.section.global")}</h3>
              {renderRows(globalSecrets())}
            </div>
          </Show>

          <Show when={projectSecrets().length > 0}>
            <div class="flex flex-col gap-2">
              <h3 class="text-12-medium text-text-weak">{language.t("settings.secrets.section.project")}</h3>
              {renderRows(projectSecrets())}
            </div>
          </Show>
        </Show>
      </div>
    </>
  )
}
