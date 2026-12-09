import { ErrorBoundary, createEffect, createMemo, Match, on, Show, Switch, type ParentProps } from "solid-js"
import { Title } from "@solidjs/meta"
import { useParams } from "@solidjs/router"
import { createStore } from "solid-js/store"
import { makeEventListener } from "@solid-primitives/event-listener"
import { DataProvider } from "@opencode/session-ui/context"
import { SessionUserMessage } from "@opencode/session-ui/message"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { CommentsProvider } from "@/composer/comments"
import { readPromptPresentation } from "@/composer/comment-note"
import { FileProvider } from "@/workspaces/files/model"
import { LocationProvider } from "@/workspaces/location"
import { ModelsProvider } from "@/providers/models/models"
import { useProviders } from "@/providers/catalog/providers"
import { useLanguage } from "@/runtime/i18n/language"
import { useNotification } from "@/shell/notifications/notification"
import { ComposerPersistenceProvider } from "@/composer/persistence"
import { useData, useServer } from "@/runtime/server/current"
import { ServerConnection } from "@/runtime/server/registry"
import { useSettingsCommand } from "@/settings/command"
import { useSettings } from "@/settings/model"
import { SessionUIProvider } from "@/shell/routes/session-ui-provider"
import { useTabs, type PendingSession } from "@/shell/tabs/tabs"
import { requireServerKey } from "@/shell/routes/session"
import { ErrorPage } from "@/shell/errors/error"
import { useSessionModel } from "./model"
import { SessionPanelFrame } from "./session-frame"
import { SessionIdentityHeader } from "./session-identity-header"
import { ServerSignedOutPanel, ServerUnavailablePanel } from "./server-unavailable-panel"
import { SessionErrorFallback, SessionNotFoundPanel } from "./route-error"
import { sessionDocumentTitle, sessionModelDirectory, sessionRouteView, viewedSessionID } from "./resolution-machine"
import { createSessionResolution } from "./session-resolution"
import { SessionScreenView } from "./screen"
import { PreparingComposer } from "./preparing-composer"
import { ComposerFocusProvider } from "./composer/focus"
import { INITIAL_SESSION_VIEWED_STATE, transitionSessionViewed, type SessionViewedState } from "./viewed-machine"

export function TargetSessionRouteContent() {
  const params = useParams<{ serverKey: string; id: string }>()
  const data = useData()
  const server = useServer()
  const tabs = useTabs()

  const resolution = createSessionResolution(
    () => params.id,
    () => data.session,
    {
      children: true,
      connected: () => server.ctx.sdk.connection.status() === "connected",
      pending: (sessionID) => tabs.pendingSession(server.key, sessionID),
    },
  )

  const view = createMemo(() => sessionRouteView(resolution(), server.health))

  const retrying = () => {
    const current = view()

    return current.type === "unreachable" && current.retrying
  }

  const viewed = createMemo(() => viewedSessionID(view()))
  const title = createMemo(() => sessionDocumentTitle(view()))
  const modelDirectory = createMemo(() => sessionModelDirectory(resolution()))

  // Kept once the session leaves `ready`: the session providers can still read it while the route
  // swaps them out, where a narrowed <Match> value would throw a stale read.
  const directory = createMemo((previous: string) => {
    const current = view()

    return current.type === "ready" ? current.session.location.directory : previous
  }, "")

  // Health updates rebuild the view; the preparing screen and its composer stay mounted through them.
  const preparing = createMemo(
    () => {
      const current = view()

      return current.type === "preparing" ? current : undefined
    },
    undefined,
    { equals: (a, b) => a?.sessionID === b?.sessionID && a?.pending === b?.pending },
  )

  const failure = createMemo(() => {
    const current = view()

    return current.type === "error" ? current : undefined
  })

  const closeTab = () => tabs.removeSessionTab({ server: server.key, sessionId: params.id })

  return (
    <>
      <MarkSessionViewed sessionID={viewed} />
      <SessionDocumentTitle title={title} />
      <ModelsProvider directory={modelDirectory()}>
        <TargetSessionSettingsCommand />
        <SessionRouteErrorBoundary sessionID={params.id} serverKey={requireServerKey(params.serverKey)}>
          <ComposerFocusProvider sessionID={params.id}>
            <Switch>
              <Match when={view().type === "incompatible"}>
                <SessionStatePanel>
                  <ServerUnavailablePanel reason="incompatible" onClose={closeTab} />
                </SessionStatePanel>
              </Match>
              <Match when={preparing()} keyed>
                {(value) => <PreparingSession sessionID={value.sessionID} pending={value.pending} />}
              </Match>
              {/* Not keyed: the session providers stay mounted while tabs switch between resolved sessions. */}
              <Match when={view().type === "ready"}>
                <LocationProvider directory={directory()}>
                  <SessionUIProvider directory={directory()} server={server.key}>
                    <TargetSessionPage />
                  </SessionUIProvider>
                </LocationProvider>
              </Match>
              <Match when={view().type === "not-found"}>
                <SessionStatePanel>
                  <SessionNotFoundPanel sessionID={params.id} serverKey={server.key} />
                </SessionStatePanel>
              </Match>
              <Match when={failure()} keyed>
                {(value) => (
                  <SessionStatePanel>
                    <ErrorPage error={value.error} />
                  </SessionStatePanel>
                )}
              </Match>
              <Match when={view().type === "signed-out"}>
                <SessionStatePanel>
                  <ServerSignedOutPanel conn={server.conn} />
                </SessionStatePanel>
              </Match>
              <Match when={view().type === "unreachable"}>
                <SessionStatePanel>
                  <ServerUnavailablePanel
                    reason="unreachable"
                    onClose={closeTab}
                    onRetry={resolution.retry}
                    retrying={retrying()}
                  />
                </SessionStatePanel>
              </Match>
              <Match when={view().type === "resolving"}>
                <PendingSessionState sessionID={params.id} />
              </Match>
            </Switch>
          </ComposerFocusProvider>
        </SessionRouteErrorBoundary>
      </ModelsProvider>
    </>
  )
}

function PreparingSession(props: { sessionID: string; pending: PendingSession }) {
  const language = useLanguage()
  const providers = useProviders(() => props.pending.draft.directory)
  const settings = useSettings()

  return (
    <SessionStatePanel>
      <DataProvider
        directory={props.pending.draft.directory}
        agents={settings.visibility.customAgents()}
        data={{
          session: [],
          session_status: {},
          session_diff: {},
          provider: { all: providers.all(), default: providers.default(), connected: [] },
        }}
      >
        <div data-component="session-preparing" class="min-h-0 flex-1 overflow-y-auto">
          <SessionIdentityHeader sessionID={props.sessionID} />
          <div class="mx-auto w-full min-w-0 px-4 pb-5 md:max-w-session md:px-6">
            <SessionUserMessage
              sessionID={props.sessionID}
              message={props.pending.message}
              fold={settings.general.foldUserMessages()}
              comments={readPromptPresentation(props.pending.message.metadata)?.comments}
              historicalAgent={props.pending.selection.agent}
              historicalModel={{
                id: props.pending.selection.model.modelID,
                providerID: props.pending.selection.model.providerID,
                variant: props.pending.selection.variant,
              }}
            />
            <div
              role="status"
              class="mt-3 flex min-h-6 items-center text-[13px] font-medium leading-[var(--line-height-compact)] text-v2-text-text-muted"
            >
              <TextShimmer text={language.t(props.pending.view().status)} active />
            </div>
          </div>
        </div>
        <PreparingComposer sessionID={props.sessionID} pending={props.pending} />
      </DataProvider>
    </SessionStatePanel>
  )
}

function TargetSessionSettingsCommand() {
  useSettingsCommand()

  return null
}

// Session resolution never throws; this only catches render crashes. Every session tab on a server
// shares the route, so a crash belongs to one target and clears when the tab changes.
function SessionRouteErrorBoundary(props: ParentProps<{ sessionID?: string; serverKey?: ServerConnection.Key }>) {
  return (
    <ErrorBoundary
      fallback={(error, reset) => {
        createEffect(on([() => props.serverKey, () => props.sessionID], reset, { defer: true }))

        return (
          <SessionStatePanel>
            <SessionErrorFallback error={error} sessionID={props.sessionID} serverKey={props.serverKey} />
          </SessionStatePanel>
        )
      }}
    >
      {props.children}
    </ErrorBoundary>
  )
}

function PendingSessionState(props: { sessionID: string }) {
  return (
    <SessionStatePanel>
      <SessionIdentityHeader sessionID={props.sessionID} />
    </SessionStatePanel>
  )
}

function SessionStatePanel(props: ParentProps) {
  return (
    <div class="flex min-h-0 flex-1 px-[var(--shell-inline-inset,8px)] pb-[var(--shell-bottom-inset,8px)] pt-[var(--shell-top-inset,8px)]">
      <SessionPanelFrame raised>{props.children}</SessionPanelFrame>
    </div>
  )
}

function TargetSessionPage() {
  return (
    // These providers select their scoped state reactively and retain bounded caches,
    // so keep their owners alive while navigating between workspaces on this server.
    <FileProvider>
      <ComposerPersistenceProvider>
        <CommentsProvider>
          <SessionPage />
        </CommentsProvider>
      </ComposerPersistenceProvider>
    </FileProvider>
  )
}

function SessionPage() {
  const session = useSessionModel()

  return <SessionScreenView session={session} />
}

function MarkSessionViewed(props: { sessionID: () => string | undefined }) {
  const notification = useNotification()
  const [focus, setFocus] = createStore({ window: document.hasFocus() })
  const update = () => setFocus("window", document.hasFocus())
  makeEventListener(window, "focus", update)
  makeEventListener(window, "blur", update)
  makeEventListener(document, "visibilitychange", update)

  const viewed = createMemo<SessionViewedState>(
    (previous) =>
      transitionSessionViewed(previous, {
        type: "changed",
        sessionID: props.sessionID(),
        focused: focus.window,
        ready: notification.session.ready(),
      }),
    INITIAL_SESSION_VIEWED_STATE,
  )

  createEffect(
    on(viewed, (state) => {
      if (state.status === "viewed") notification.session.opened(state.sessionID)
    }),
  )

  // Viewed state is shared by every client, so only a focused window reports what its user has seen.
  // markViewed reads the session's idle watermark, so a turn finishing while it stays open re-runs this.
  createEffect(() => {
    const sessionID = props.sessionID()

    if (!sessionID || !focus.window) return
    notification.session.markViewed(sessionID)
  })

  return null
}

// Browser tabs and desktop windows are otherwise indistinguishable, so name them after the open session.
function SessionDocumentTitle(props: { title: () => string | undefined }) {
  // Keyed: <Title> reads its text inside a meta effect, which would hit a stale Show accessor once the session is deleted.
  return (
    <Show when={props.title()} keyed>
      {(value) => <Title>{`${value} · OpenCode`}</Title>}
    </Show>
  )
}
