import { Prompt, type PromptRef } from "../component/prompt"
import { createEffect, createMemo, createResource, createSignal, onCleanup, onMount, Show, untrack } from "solid-js"
import { Logo } from "../component/logo"
import { useArgs } from "../context/args"
import { useRouteData } from "../context/route"
import { usePromptRef } from "../context/prompt"
import { useLocal } from "../context/local"
import { useEditorContext } from "../context/editor"
import { locationKey, useData } from "../context/data"
import { useLocation } from "../context/location"
import { useClient } from "../context/client"
import { FormPrompt } from "./session/form"
import { Slot } from "../plugin/render"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import { Keymap } from "../context/keymap"
import { useTheme } from "../context/theme"
import { useUpdateNotification } from "../context/update-notification"
import { useExit } from "../context/exit"
import { FadeInText } from "../component/fade-in-text"
import { hasConnectedProvider } from "../util/connected-provider"

const placeholder = {
  normal: ["Fix a TODO in the codebase", "What is the tech stack of this project?", "Fix broken tests"],
  shell: ["ls -la", "git status", "pwd"],
}

export function Home() {
  const route = useRouteData("home")
  const promptRef = usePromptRef()
  const [ref, setRef] = createSignal<PromptRef | undefined>()
  const [startup, setStartup] = createSignal<string>()
  const args = useArgs()
  const local = useLocal()
  const editor = useEditorContext()
  const data = useData()
  const location = useLocation()
  const dimensions = useTerminalDimensions()
  const client = useClient()
  const theme = useTheme()
  const [logoWidth, setLogoWidth] = createSignal(0)
  // Global MCP elicitations can arrive without a session route, so keep them reachable from Home.
  const currentLocation = () => route.location ?? data.location.default()
  const forms = createMemo(() => data.session.form.list("global", currentLocation()) ?? [])
  let sent = false
  // Until plugins load, the server lists only the built-in agents, so the first agent is not yet the default one.
  // Wait for the plugin inventory, then reload agents in case the agent.updated refetch read the old list.
  const [plugins, { refetch }] = createResource(
    () => !!startup() && client.connection.status() === "connected" && currentLocation(),
    async (target) => {
      const response = await client.api.plugin.list({ location: target })
      if (response.data.length === 0) return false
      data.location.agent.invalidate(target)
      await data.location.agent.sync(target)
      return true
    },
  )
  const pluginsReady = () => plugins.state === "ready" && plugins()
  onCleanup(
    data.on("plugin.updated", (event) => {
      if (sent || (event.location && locationKey(event.location) !== locationKey(currentLocation()))) return
      void refetch()
    }),
  )

  // Track only the route location and (when absent) the default location; location.set
  // reads other signals internally and tracking them would re-assert the route location
  // after the user overrides it with /cd. Copy the fields: navigating Home to Home reconciles
  // the route's location object in place, so tracking the object alone misses the change.
  createEffect(() => {
    const target = { ...currentLocation() }
    untrack(() => location.set(target))
  })

  onMount(() => {
    editor.clearSelection()
  })

  const bind = (r: PromptRef | undefined) => {
    setRef(r)
    promptRef.set(r)
    if (!r || route.prompt) return
    const text = args.takePrompt()
    if (!text) return
    r.set({ text, files: [], agents: [], pasted: [] })
    setStartup(text)
  }

  createEffect(() => {
    const composer = ref()
    const prompt = route.prompt
    if (!composer || prompt?.text === undefined) return
    untrack(() => composer.set(prompt))
  })

  // Wait for everything submit needs before auto-submitting --prompt; it runs once.
  createEffect(() => {
    const r = ref()
    const text = startup()
    if (sent) return
    if (!r || !text) return
    if (!local.model.ready || !local.model.catalogReady) return
    if (!local.agent.current() || !local.model.current()) return
    if (!pluginsReady()) return
    if (r.current.text !== text) return
    sent = true
    r.submit()
  })

  return (
    <>
      <box
        flexGrow={1}
        alignItems="center"
        paddingLeft={dimensions().width < 44 ? 1 : 2}
        paddingRight={dimensions().width < 44 ? 1 : 2}
      >
        <box flexGrow={1} minHeight={0} />
        <box height={3} minHeight={0} flexShrink={1} />
        <box
          flexShrink={0}
          onSizeChange={function () {
            setLogoWidth(this.width)
          }}
        >
          <Logo />
        </box>
        <box height={1} flexShrink={0} />
        <UpdateNotification width={logoWidth()} />
        <box width="100%" maxWidth={75} zIndex={1000} paddingTop={1} flexShrink={0} position="relative">
          <Prompt ref={bind} placeholders={placeholder} disabled={forms().length > 0} />
          <Show
            when={
              startup() &&
              ref()?.current.text === startup() &&
              local.model.ready &&
              local.model.catalogReady &&
              local.agent.current() &&
              local.model.current() &&
              !pluginsReady()
            }
          >
            <text fg={theme.text.muted} paddingLeft={2}>
              {`${plugins.error ? "Could not load plugins." : "Waiting for plugins before sending."} Press Enter to send manually.`}
            </text>
          </Show>
        </box>
        <ConnectTip />
        <box flexGrow={1} minHeight={0} />
      </box>
      <box width="100%" flexShrink={0}>
        <Slot path="home.footer" />
      </box>
      <Show when={forms()[0]?.id} keyed>
        {(_) => {
          const form = forms()[0]
          return form ? (
            <box position="absolute" zIndex={2000} left={0} right={0} bottom={1} paddingLeft={2} paddingRight={2}>
              <box width="100%">
                <FormPrompt form={form} />
              </box>
            </box>
          ) : null
        }}
      </Show>
    </>
  )
}

function ConnectTip() {
  const data = useData()
  const location = useLocation()
  const keymap = Keymap.use()
  const theme = useTheme()
  const dimensions = useTerminalDimensions()
  const show = createMemo(() => {
    if (dimensions().height < 18) return false
    const ref = location.ref ?? data.location.default()
    const integrations = data.location.integration.list(ref)
    const providers = data.location.provider.list(ref)
    const models = data.location.model.list(ref)
    if (!integrations || !providers || !models) return false
    return !hasConnectedProvider({ integrations, providers, models })
  })

  return (
    <Show when={show()}>
      <box
        width="100%"
        maxWidth={75}
        alignItems="center"
        paddingTop={dimensions().height < 24 ? 1 : 3}
        flexShrink={1}
        minHeight={0}
      >
        <box
          id="home.connect-tip"
          flexDirection="row"
          maxWidth="100%"
          onMouseUp={() => keymap.dispatch("provider.connect")}
        >
          <text flexShrink={0} fg={theme.text.feedback.warning.base}>
            ●{" "}
          </text>
          <text flexShrink={1} fg={theme.text.muted} wrapMode="word">
            Run <span style={{ fg: theme.text.base }}>/connect</span> to add a provider and start coding
          </text>
        </box>
      </box>
    </Show>
  )
}

function UpdateNotification(props: { width: number }) {
  const update = useUpdateNotification()
  const exit = useExit()
  const theme = useTheme()
  const [hovered, setHovered] = createSignal(false)
  const backdrop = () => (hovered() ? theme.background.action.primary.hovered : theme.background.base)
  createEffect(() => {
    update.notification()
    setHovered(false)
  })

  return (
    <Show when={update.notification()} keyed>
      {(state) => {
        const remote = state.source === "server" && state.remote
        return (
          <Show when={!remote || state.type === "available"}>
            <box
              flexShrink={0}
              flexDirection="row"
              justifyContent="center"
              width={props.width}
              maxWidth="100%"
              gap={1}
              backgroundColor={hovered() ? theme.background.action.primary.hovered : undefined}
              onMouseOver={() => setHovered(true)}
              onMouseOut={() => setHovered(false)}
              onMouseUp={() => {
                if (remote) return update.dismiss()
                if (state.type === "installed") return exit()
                update.open?.("notification")
              }}
            >
              <FadeInText fg={theme.text.muted} backdrop={backdrop()}>
                <Show when={!remote}>
                  <span style={{ fg: theme.text.action.primary.selected }}>
                    {state.type === "installed" ? "/exit" : "/update"}
                  </span>
                </Show>
                {remote
                  ? "remote server update available"
                  : state.type === "installed"
                    ? ` restart to use v${state.version}`
                    : ` to install v${state.version}`}
              </FadeInText>
            </box>
          </Show>
        )
      }}
    </Show>
  )
}
