import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Select } from "@opencode/ui/select"
import { TextInput } from "@opencode/ui/text-input"
import { createMemo, createResource, createSignal, createEffect, onCleanup, Show, untrack } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerProvider } from "@/runtime/server/current"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { useServerSDK } from "@/runtime/server/client"
import { useDirectoryPicker } from "@/workspaces/selection/picker"
import { INITIAL_WEB_SERVER_STATE, transitionWebServer, type WebServerEvent, type WebServerState } from "./machine"

type Source = "existing" | "worktree" | "github" | "zip"

export function WebServerScreen() {
  const language = useLanguage()
  const servers = useServers()
  const [selected, setSelected] = createSignal<string>()
  const connection = createMemo(() => {
    const key = selected()
    return servers.list.find((item) => ServerConnection.key(item) === key) ?? servers.list[0]
  })

  return (
    <Show
      when={connection()}
      keyed
      fallback={<EmptyPage title={language.t("webServer.title")} message={language.t("webServer.noServers")} />}
    >
      {(conn) => (
        <ServerProvider conn={conn}>
          <WebServerPage connection={conn} onServer={(key) => setSelected(key)} />
        </ServerProvider>
      )}
    </Show>
  )
}

function WebServerPage(props: { connection: ServerConnection.Any; onServer: (key: string) => void }) {
  const language = useLanguage()
  const servers = useServers()
  const sdk = useServerSDK()
  const picker = useDirectoryPicker()
  const [serverLocation] = createResource(() => sdk.api.location.get().catch(() => undefined))
  const [form, setForm] = createStore({
    source: "existing" as Source,
    directory: "",
    destination: "",
    remote: "",
    branch: "",
    zip: undefined as File | undefined,
  })
  const [machine, setMachine] = createSignal<WebServerState>(INITIAL_WEB_SERVER_STATE)
  const activeProcess = createMemo(() => {
    const state = machine()
    return state.status === "running" || state.status === "stopping" ? state : undefined
  })
  const failure = createMemo(() => {
    const state = machine()
    return state.status === "failed" ? state : undefined
  })
  const logOutput = createMemo(() => activeProcess()?.output ?? failure()?.output)
  const dispatch = (event: WebServerEvent) => setMachine((current) => transitionWebServer(current, event))
  const [projects, { refetch }] = createResource(() => sdk.api.project.list({ archived: false }))
  const loadedProjects = () => projects.state === "ready" || projects.state === "refreshing"
  const workspaces = createMemo(() =>
    loadedProjects()
      ? (projects.latest ?? []).flatMap((project) =>
          [project.canonical, ...project.sandboxes].map((directory) => ({
            directory,
            project,
            label: project.name ? `${project.name} · ${directory}` : directory,
          })),
        )
      : [],
  )
  const selectedWorkspace = createMemo(() => workspaces().find((item) => item.directory === form.directory))
  const baseDirectory = () => {
    if (form.directory) return form.directory
    if (serverLocation.state === "ready" || serverLocation.state === "refreshing")
      return serverLocation.latest?.directory
    return workspaces()[0]?.directory ?? ""
  }
  const flagDirectory = () => baseDirectory()
  const [featureFlag] = createResource(flagDirectory, async (directory) => {
    const flags = await sdk.api.experimental.flag.get({ location: { directory } })
    return flags.data.web_server === true
  })
  const activeFlag = () =>
    (featureFlag.state === "ready" || featureFlag.state === "refreshing") && featureFlag.latest === true
  const serverUrl = () => {
    const state = activeProcess()
    return state?.status === "running" ? state.url : undefined
  }
  const processError = () => {
    const state = activeProcess()
    return state?.status === "running" ? state.error : undefined
  }
  const showLogs = () => !!activeProcess() || !!failure()?.output
  const detectionSource = () => form.directory || undefined
  const [detection] = createResource(detectionSource, (directory) =>
    sdk.api.experimental.webServer.detect({ location: { directory } }),
  )
  const detectionLoaded = () => detection.state === "ready" || detection.state === "refreshing"
  const detected = () =>
    detection.state === "ready" || detection.state === "refreshing" ? detection.latest?.data : undefined
  const serverLabel = (conn: ServerConnection.Any) =>
    conn.displayName ?? ServerConnection.http(conn)?.url ?? ServerConnection.key(conn)

  createEffect(() => {
    if (form.directory || !loadedProjects()) return
    const current =
      serverLocation.state === "ready" || serverLocation.state === "refreshing"
        ? serverLocation.latest?.directory
        : undefined
    const fallback = workspaces().find((item) => item.directory === current) ?? workspaces()[0]
    if (fallback) {
      setForm("directory", fallback.directory)
      dispatch({ type: "directory.selected", directory: fallback.directory })
    }
  })

  createEffect(() => {
    const directory = form.directory
    if (!directory) return
    const state = machine()
    if (state.status !== "idle" || state.directory !== directory) return
    const controller = new AbortController()
    const attempt = state.attempt
    void sdk.api.experimental.webServer
      .list({ location: { directory } }, { signal: controller.signal })
      .then(async (result) => {
        const process = result.data[0]
        if (!process) return
        const output = await sdk.api.experimental.webServer.output(
          { id: process.id, location: { directory }, cursor: 0 },
          { signal: controller.signal },
        )
        dispatch({
          type: "server.found",
          attempt,
          directory,
          process: { id: process.id, pid: process.pid },
          output: output.data.output,
          cursor: output.data.cursor,
        })
      })
      .catch(() => undefined)
    onCleanup(() => controller.abort())
  })

  createEffect(() => {
    const state = machine()
    if (state.status !== "running") return
    const controller = new AbortController()
    const timer = setTimeout(() => {
      void Promise.all([
        sdk.api.experimental.webServer.output(
          {
            id: state.process.id,
            location: { directory: state.directory },
            cursor: state.cursor,
          },
          { signal: controller.signal },
        ),
        sdk.api.experimental.webServer.list(
          { location: { directory: state.directory } },
          { signal: controller.signal },
        ),
      ])
        .then(([output, running]) =>
          dispatch({
            type: "output.received",
            attempt: state.attempt,
            id: state.process.id,
            output: output.data.output,
            cursor: output.data.cursor,
            running: running.data.some((item) => item.id === state.process.id),
          }),
        )
        .catch((cause: unknown) =>
          dispatch({
            type: "output.failed",
            attempt: state.attempt,
            id: state.process.id,
            message: errorMessage(cause, language.t("webServer.failed")),
          }),
        )
    }, 1000)
    onCleanup(() => {
      clearTimeout(timer)
      controller.abort()
    })
  })

  let zipInput!: HTMLInputElement

  function chooseDestination() {
    const from = baseDirectory()
    picker({
      server: props.connection,
      location: from ? { directory: from } : undefined,
      title: language.t("webServer.chooseDirectory"),
      onSelect: (result) => {
        const directory = Array.isArray(result) ? result[0] : result
        if (!directory) return
        const name =
          (form.source === "github"
            ? /([^/\s]+?)(?:\.git)?\/?$/.exec(form.remote.trim())?.[1]
            : form.zip?.name.replace(/\.zip$/i, "")) || "new-web-project"
        setForm("destination", childPath(directory, name))
      },
    })
  }

  function start() {
    const state = untrack(machine)
    const project = detected()
    const directory = form.directory
    if (!directory || !project || (state.status !== "idle" && state.status !== "failed")) return
    dispatch({ type: "start.requested", directory })
    const starting = untrack(machine)
    if (starting.status !== "starting") return
    void sdk.api.experimental.webServer
      .start({ script: project.script, location: { directory } })
      .then((result) =>
        dispatch({
          type: "start.succeeded",
          attempt: starting.attempt,
          process: { id: result.data.id, pid: result.data.pid },
        }),
      )
      .catch((cause: unknown) =>
        dispatch({
          type: "start.failed",
          attempt: starting.attempt,
          message: errorMessage(cause, language.t("webServer.failed")),
        }),
      )
  }

  function stop() {
    const state = untrack(machine)
    if (state.status !== "running") return
    dispatch({ type: "stop.requested" })
    const stopping = untrack(machine)
    if (stopping.status !== "stopping") return
    void sdk.api.experimental.webServer
      .stop({ id: state.process.id, location: { directory: state.directory } })
      .then(() => dispatch({ type: "stop.succeeded", attempt: stopping.attempt }))
      .catch((cause: unknown) =>
        dispatch({
          type: "stop.failed",
          attempt: stopping.attempt,
          message: errorMessage(cause, language.t("webServer.failed")),
        }),
      )
  }

  function importProject(source: "github" | "zip") {
    const destination = form.destination.trim()
    if (!destination) return
    const state = untrack(machine)
    if (state.status !== "idle" && state.status !== "failed") return
    dispatch({ type: "import.requested", directory: destination })
    const importing = untrack(machine)
    if (importing.status !== "importing") return
    const work =
      source === "github"
        ? sdk.api.experimental.webServer.clone({
            remote: form.remote,
            directory: destination,
            location: { directory: baseDirectory() },
          })
        : form.zip && form.zip.size <= 50 * 1024 * 1024
          ? form.zip.arrayBuffer().then((archive) =>
              sdk.api.experimental.webServer.unzip({
                directory: destination,
                payload: new Uint8Array(archive),
                location: { directory: baseDirectory() },
              }),
            )
          : Promise.reject(new Error(language.t("webServer.invalidZip")))
    void work
      .then((result) => {
        const current = untrack(machine)
        if (current.status !== "importing" || current.attempt !== importing.attempt) {
          void refetch()
          return
        }
        dispatch({
          type: "import.succeeded",
          attempt: importing.attempt,
          directory: result.directory,
        })
        setForm("source", "existing")
        setForm("directory", result.directory)
        setForm("zip", undefined)
        void refetch()
      })
      .catch((cause: unknown) =>
        dispatch({
          type: "import.failed",
          attempt: importing.attempt,
          message: errorMessage(cause, language.t("webServer.failed")),
        }),
      )
  }

  function createWorktree() {
    const current = selectedWorkspace()
    if (!current) return
    const state = untrack(machine)
    if (state.status !== "idle" && state.status !== "failed") return
    dispatch({ type: "worktree.requested", directory: current.project.canonical })
    const creating = untrack(machine)
    if (creating.status !== "creating-worktree") return
    void sdk.api.worktree
      .create({
        projectID: current.project.id,
        from: current.project.canonical,
        branch: form.branch.trim() || undefined,
      })
      .then((result) => {
        const current = untrack(machine)
        if (current.status !== "creating-worktree" || current.attempt !== creating.attempt) {
          void refetch()
          return
        }
        dispatch({
          type: "worktree.succeeded",
          attempt: creating.attempt,
          directory: result.directory,
        })
        setForm("source", "existing")
        setForm("directory", result.directory)
        void refetch()
      })
      .catch((cause: unknown) =>
        dispatch({
          type: "worktree.failed",
          attempt: creating.attempt,
          message: errorMessage(cause, language.t("webServer.failed")),
        }),
      )
  }

  const busy = () => ["starting", "stopping", "importing", "creating-worktree"].includes(machine().status)
  const canStart = () => machine().status === "idle" || machine().status === "failed"
  const source = (value: Source, label: string) => (
    <Button
      variant="ghost-muted"
      size="small"
      aria-pressed={form.source === value}
      data-state={form.source === value ? "selected" : undefined}
      class="data-[state=selected]:bg-v2-overlay-simple-overlay-hover data-[state=selected]:text-v2-text-text-base"
      onClick={() => setForm("source", value)}
    >
      {label}
    </Button>
  )

  return (
    <Show
      when={activeFlag()}
      fallback={
        <EmptyPage
          title={language.t("webServer.title")}
          message={featureFlag.state === "pending" ? language.t("webServer.loading") : language.t("webServer.disabled")}
        />
      }
    >
      <div class="@container relative flex h-full min-h-0 flex-1 flex-col">
        <section
          data-component="web-server-launcher"
          data-focus-scope
          class="relative isolate flex min-h-0 flex-1 flex-col overflow-hidden rounded-[10px] bg-v2-background-bg-base shadow-[var(--v2-elevation-raised)]"
        >
          <div class="min-h-0 flex-1 overflow-y-auto px-6 py-8" data-scrollable>
            <div class="mx-auto flex w-full max-w-[760px] flex-col gap-6">
              <header class="flex flex-col gap-2">
                <h1 class="text-xl font-medium text-v2-text-text-base">{language.t("webServer.heading")}</h1>
                <p class="max-w-[65ch] text-sm leading-5 text-v2-text-text-muted">
                  {language.t("webServer.description")}
                </p>
                <Show when={servers.list.length > 1}>
                  <label class="mt-2 flex max-w-[480px] flex-col gap-1.5 text-sm text-v2-text-text-muted">
                    {language.t("webServer.server")}
                    <Select
                      options={servers.list}
                      current={props.connection}
                      value={ServerConnection.key}
                      label={serverLabel}
                      onSelect={(value) => value && props.onServer(ServerConnection.key(value))}
                      appearance="base"
                    />
                  </label>
                </Show>
              </header>

              <div
                class="flex flex-wrap gap-1 border-b border-v2-border-border-subtle pb-2"
                role="group"
                aria-label={language.t("webServer.title")}
              >
                {source("existing", language.t("webServer.source.existing"))}
                {source("worktree", language.t("webServer.source.worktree"))}
                {source("github", language.t("webServer.source.github"))}
                {source("zip", language.t("webServer.source.zip"))}
              </div>

              <Show when={form.source === "existing" || form.source === "worktree"}>
                <div class="flex flex-col gap-4">
                  <label class="flex flex-col gap-1.5 text-sm text-v2-text-text-muted">
                    {language.t("webServer.project")}
                    <Select
                      options={workspaces()}
                      current={selectedWorkspace()}
                      value={(item) => item.directory}
                      label={(item) => item.label}
                      onSelect={(item) => {
                        if (!item) return
                        setForm("directory", item.directory)
                        dispatch({ type: "directory.selected", directory: item.directory })
                      }}
                      placeholder={projects.loading ? language.t("webServer.loading") : language.t("webServer.project")}
                      appearance="base"
                      disabled={workspaces().length === 0}
                    />
                  </label>
                  <Show when={form.source === "worktree"}>
                    <label class="flex max-w-[480px] flex-col gap-1.5 text-sm text-v2-text-text-muted">
                      {language.t("webServer.branch")}
                      <TextInput
                        value={form.branch}
                        onInput={(event) => setForm("branch", event.currentTarget.value)}
                      />
                    </label>
                    <Button
                      variant="outline"
                      icon="plus"
                      disabled={
                        !selectedWorkspace() || selectedWorkspace()?.project.vcs !== "git" || !canStart() || busy()
                      }
                      onClick={createWorktree}
                    >
                      {machine().status === "creating-worktree"
                        ? language.t("webServer.loading")
                        : language.t("webServer.createWorktree")}
                    </Button>
                    <Show when={selectedWorkspace() && selectedWorkspace()?.project.vcs !== "git"}>
                      <p class="text-sm text-v2-text-text-muted">{language.t("webServer.worktree.gitRequired")}</p>
                    </Show>
                  </Show>
                  <Show when={!selectedWorkspace() && !projects.loading}>
                    <p class="text-sm text-v2-text-text-muted">{language.t("webServer.noProjects")}</p>
                  </Show>
                  <Show when={form.source === "existing" && selectedWorkspace()}>
                    <div class="flex flex-wrap items-center gap-3">
                      <Show
                        when={detectionLoaded()}
                        fallback={<p class="text-sm text-v2-text-text-muted">{language.t("webServer.loading")}</p>}
                      >
                        <Show
                          when={detected()}
                          fallback={<p class="text-sm text-v2-text-text-muted">{language.t("webServer.noScript")}</p>}
                        >
                          {(server) => (
                            <div class="flex flex-wrap items-center gap-x-3 gap-y-2">
                              <span class="text-sm text-v2-text-text-muted">{language.t("webServer.command")}</span>
                              <code class="font-mono text-[13px] leading-4 text-v2-text-text-base">
                                {server().command}
                              </code>
                            </div>
                          )}
                        </Show>
                      </Show>
                      <Show when={activeProcess()}>
                        {(server) => (
                          <Button variant="danger" icon="stop" disabled={server().status === "stopping"} onClick={stop}>
                            {server().status === "stopping"
                              ? language.t("webServer.loading")
                              : language.t("webServer.stop")}
                          </Button>
                        )}
                      </Show>
                      <Show when={!activeProcess() && detected()}>
                        <Button variant="submit" disabled={!canStart() || busy()} onClick={start}>
                          {machine().status === "starting"
                            ? language.t("webServer.loading")
                            : language.t("webServer.start")}
                        </Button>
                      </Show>
                      <Show when={serverUrl()}>
                        {(url) => (
                          <a
                            class="inline-flex h-8 items-center gap-2 rounded-md px-2 text-sm text-v2-text-text-base underline underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-v2-border-border-focus"
                            href={url()}
                            target="_blank"
                            rel="noreferrer"
                          >
                            <Icon name="arrow-up-right" />
                            {language.t("webServer.open")}
                          </a>
                        )}
                      </Show>
                    </div>
                  </Show>
                </div>
              </Show>

              <Show when={form.source === "github" || form.source === "zip"}>
                <div class="flex flex-col gap-4">
                  <Show when={form.source === "github"}>
                    <label class="flex max-w-[560px] flex-col gap-1.5 text-sm text-v2-text-text-muted">
                      {language.t("webServer.remote")}
                      <TextInput
                        value={form.remote}
                        placeholder={language.t("webServer.remote.placeholder")}
                        onInput={(event) => setForm("remote", event.currentTarget.value)}
                      />
                    </label>
                  </Show>
                  <Show when={form.source === "zip"}>
                    <div class="flex flex-wrap items-center gap-3">
                      <input
                        ref={zipInput}
                        type="file"
                        accept=".zip,application/zip"
                        class="sr-only"
                        aria-label={language.t("webServer.chooseZip")}
                        onChange={(event) => setForm("zip", event.currentTarget.files?.[0])}
                      />
                      <Button variant="outline" icon="file-document" onClick={() => zipInput.click()}>
                        {language.t("webServer.chooseZip")}
                      </Button>
                      <Show when={form.zip}>
                        {(file) => <span class="text-sm text-v2-text-text-muted">{file().name}</span>}
                      </Show>
                    </div>
                    <Show when={form.zip && form.zip.size > 50 * 1024 * 1024}>
                      <p role="alert" class="text-sm text-v2-text-text-base">
                        {language.t("webServer.invalidZip")}
                      </p>
                    </Show>
                  </Show>
                  <label class="flex max-w-[560px] flex-col gap-1.5 text-sm text-v2-text-text-muted">
                    {language.t("webServer.destination")}
                    <div class="flex gap-2">
                      <TextInput
                        class="min-w-0 flex-1"
                        value={form.destination}
                        placeholder={language.t("webServer.destination.placeholder")}
                        onInput={(event) => setForm("destination", event.currentTarget.value)}
                      />
                      <Button variant="outline" icon="folder" onClick={chooseDestination}>
                        {language.t("webServer.chooseDirectory")}
                      </Button>
                    </div>
                    <span class="text-xs leading-4 text-v2-text-text-faint">
                      {language.t("webServer.destination.hint")}
                    </span>
                  </label>
                  <Button
                    class="self-start"
                    variant="submit"
                    icon="download"
                    disabled={
                      busy() ||
                      !canStart() ||
                      !form.destination.trim() ||
                      (form.source === "github" ? !form.remote.trim() : !form.zip || form.zip.size > 50 * 1024 * 1024)
                    }
                    onClick={() => importProject(form.source === "github" ? "github" : "zip")}
                  >
                    {machine().status === "importing"
                      ? language.t("webServer.loading")
                      : language.t("webServer.import")}
                  </Button>
                </div>
              </Show>

              <Show when={failure()}>
                {(failed) => (
                  <p
                    role="alert"
                    class="rounded-md border border-v2-border-border-subtle px-3 py-2 text-sm text-v2-text-text-base"
                  >
                    {failed().message}
                  </p>
                )}
              </Show>

              <Show when={processError()}>
                {(message) => (
                  <p role="alert" class="text-sm text-v2-text-text-base">
                    {message()}
                  </p>
                )}
              </Show>

              <Show when={showLogs()}>
                <section class="flex min-h-0 flex-col gap-2" aria-label={language.t("webServer.logs")}>
                  <h2 class="text-sm font-medium text-v2-text-text-base">{language.t("webServer.logs")}</h2>
                  <pre
                    class="max-h-[320px] min-h-24 overflow-auto rounded-md border border-v2-border-border-subtle bg-v2-background-bg-surface px-3 py-2 font-mono text-[13px] leading-4 tracking-[-0.04px] text-v2-text-text-muted"
                    data-scrollable
                  >
                    {logOutput() || language.t("webServer.loading")}
                  </pre>
                </section>
              </Show>
            </div>
          </div>
        </section>
      </div>
    </Show>
  )
}

function EmptyPage(props: { title: string; message: string }) {
  return (
    <div class="relative flex h-full min-h-0 flex-1 flex-col">
      <section class="flex min-h-0 flex-1 items-center justify-center rounded-[10px] bg-v2-background-bg-base px-6">
        <div class="flex max-w-[520px] flex-col gap-2 text-center">
          <h1 class="text-xl font-medium text-v2-text-text-base">{props.title}</h1>
          <p class="text-sm leading-5 text-v2-text-text-muted">{props.message}</p>
        </div>
      </section>
    </div>
  )
}

function childPath(parent: string, child: string) {
  const separator = parent.includes("\\") && !parent.includes("/") ? "\\" : "/"
  return `${parent.replace(/[\\/]+$/, "")}${separator}${child}`
}

function errorMessage(cause: unknown, fallback: string) {
  return cause instanceof Error ? cause.message : fallback
}
