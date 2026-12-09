import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { createMemo, createUniqueId, For, onCleanup, onMount, Show } from "solid-js"
import { createKeyed, usePlugin, type SessionRef } from "@opencode/plugin/gui"
import { ADDRESS_SUGGESTIONS, type AddressPage } from "./address-machine"
import { AddressField, BrowserNavigation, PageRow, type AddressControls } from "./address-field"

import { bare } from "./history/page"
import type definition from "./index"
import type { SessionMessageInfo } from "@opencode/client/promise"
import type { Model } from "./model"
import { ConsoleIcon, PrStatusIcon } from "./pr-status-icon"
import { cachedSessionLinks, resolveSessionLinks, sessionLinkKey, syncSessionLinks } from "./session-links"

// The New tab page has no tab: its field shows a blank page, and what the person enters opens in a new tab.
const BLANK: AddressPage = { tabID: undefined, url: "", loading: false, generation: 0, error: undefined }

/** The browser bar across the top of the side panel's New tab page, as a blank browser tab draws it. */
export function NewTabBar(props: {
  model: Model
  open: (url: string) => void
  /** Hands the New tab view the field that takes the keyboard when the person opens the New tab. */
  autofocus: (control: { focus(): void }) => () => void
}) {
  const plugin = usePlugin<typeof definition>()
  let field: AddressControls | undefined

  onMount(() => {
    if (field) onCleanup(props.autofocus(field))
  })

  return (
    <div
      data-component="browser-bar"
      class="h-11 shrink-0 flex items-center gap-2 px-3 border-b-[0.5px] border-v2-border-border-muted"
    >
      <BrowserNavigation back={false} forward={false} loading={false} reloadable={false} go={() => {}} reload={() => {}} />
      <AddressField
        model={props.model}
        page={() => BLANK}
        icon={() => undefined}
        failed={() => false}
        disabled={() => false}
        navigate={(url) => props.open(url)}
        controls={(controls) => {
          field = controls
        }}
      />
      {/* The element picker and the page's options act on a page, and there is none yet. */}
      <div class="flex shrink-0 items-center gap-1">
        <IconButton
          variant="ghost-muted"
          size="large"
          disabled
          aria-label={plugin.t("inspect")}
          icon={<Icon name="select-element" />}
        />
        <IconButton
          variant="ghost-muted"
          size="large"
          disabled
          aria-label={plugin.t("options")}
          icon={<Icon name="outline-dots" />}
        />
      </div>
    </div>
  )
}

/** Links from the current session and the pages the browser showed last, on the side panel's New tab page. */
export function NewTabRecent(props: { model: Model; session: SessionRef; open: (url: string) => void }) {
  const plugin = usePlugin<typeof definition>()
  const sessionHeading = createUniqueId()
  const recentHeading = createUniqueId()

  const messages = () => (props.session.id ? props.session.server.data.session.message.list(props.session.id) : [])

  createKeyed(
    () => {
      const list = messages()
      const last = list[list.length - 1]

      return `${props.session.key}\n${list.length}\n${last?.id ?? ""}\n${messageTailLength(last)}`
    },
    () => props.model.syncSessionLinks(props.session, messages()),
  )

  const fromSession = createMemo(() => {
    const options = {
      sessionKey: props.session.key,
      sessionID: props.session.id,
      serverUrl: props.session.server.url,
      builtinServer: props.session.server.builtin,
      limit: ADDRESS_SUGGESTIONS,
    }

    const store = props.model.sessionLinksStore()
    const next = syncSessionLinks(store, props.session.key, messages(), options)
    const cached = cachedSessionLinks(next ?? store, props.session.key)

    return resolveSessionLinks(cached, props.model.visits(), props.model.openPages(props.session), options)
  })

  createKeyed(
    () =>
      fromSession()
        .flatMap((item) => (item.kind === "github" ? [item.url] : []))
        .join("\n"),
    (urls) => {
      for (const url of urls.split("\n")) {
        if (url) props.model.loadGitHubPR(url)
      }
    },
  )

  const recent = createMemo(() => {
    const seen = new Set(fromSession().map((item) => item.key))
    const serverUrl = props.session.server.url

    return props.model
      .visits()
      .filter((visit) => !seen.has(sessionLinkKey(visit.url, serverUrl)))
      .slice(0, ADDRESS_SUGGESTIONS)
  })

  return (
    <>
      <Show when={fromSession().length > 0}>
        <section class="flex flex-col gap-1 pt-6" aria-labelledby={sessionHeading}>
          <h2 id={sessionHeading} class="px-2 pb-1 text-[13px] font-[440] text-v2-text-text-muted">
            {plugin.t("home.session")}
          </h2>
          <For each={fromSession()}>
            {(item) => {
              const pr = () => (item.kind === "github" ? props.model.githubPR(item.url) : undefined)

              const leadingIcon = () => {
                const info = pr()

                if (info) return <PrStatusIcon status={info.status} />

                if (item.kind === "console" && !item.icon) return <ConsoleIcon />

                return undefined
              }

              return (
                <PageRow
                  icon={item.icon}
                  fallbackIcon={item.fallbackIcon}
                  leadingIcon={leadingIcon()}
                  title={pr()?.title || item.title}
                  detail={item.detail}
                  onClick={() => props.open(item.url)}
                />
              )
            }}
          </For>
        </section>
      </Show>
      <Show when={recent().length > 0}>
        <section class="flex flex-col gap-1 pt-6" aria-labelledby={recentHeading}>
          <h2 id={recentHeading} class="px-2 pb-1 text-[13px] font-[440] text-v2-text-text-muted">
            {plugin.t("home.recent")}
          </h2>
          <For each={recent()}>
            {(visit) => (
              <PageRow icon={visit.icon} title={visit.title} detail={bare(visit.url)} onClick={() => props.open(visit.url)} />
            )}
          </For>
        </section>
      </Show>
    </>
  )
}

function messageTailLength(message: SessionMessageInfo | undefined) {
  if (!message) return 0

  if (message.type === "user") return message.text.length

  if (message.type !== "assistant") return 0

  return message.content.reduce((sum, part) => sum + (part.type === "text" ? part.text.length : 0), 0)
}
