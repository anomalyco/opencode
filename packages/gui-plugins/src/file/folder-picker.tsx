import { Button } from "@opencode/ui/button"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { Loader } from "@opencode/ui/loader"
import { getDirectory, getFilename } from "@opencode/util/path"
import type { MountedSession, SessionScreen } from "@opencode/plugin/gui"
import { createResource, createSignal, For, onCleanup, Show } from "solid-js"
import type { PluginContext } from "./transfer"

const dir = (path: string) => path.replace(/[/\\]+$/, "")

/** Opens a folder picker over the session's workspace and resolves with the chosen folder. */
export function pickFolder(ctx: PluginContext, session: MountedSession, screen: SessionScreen, initial = "") {
  return new Promise<string | undefined>((resolve) => {
    let settled = false

    const done = (path: string | undefined) => {
      if (settled) return

      settled = true
      resolve(path)
    }

    ctx.dialogs.open((handle) => (
      <FolderPicker
        ctx={ctx}
        session={session}
        screen={screen}
        initial={initial}
        onSelect={(path) => {
          done(path)
          handle.close()
        }}
        onCancel={() => {
          done(undefined)
          handle.close()
        }}
      />
    ))
  })
}

function FolderPicker(props: {
  ctx: PluginContext
  session: MountedSession
  screen: SessionScreen
  initial: string
  onSelect: (path: string) => void
  onCancel: () => void
}) {
  const [current, setCurrent] = createSignal(dir(props.initial))

  const [entries] = createResource(current, async (path) => {
    const result = await props.session.server.client.file.list({
      location: { directory: props.screen.file.root },
      path: path || undefined,
    })

    return result.data
  })

  const directories = () => {
    const list = entries.loading ? [] : (entries.latest ?? [])

    return list
      .filter((entry) => entry.type === "directory")
      .map((entry) => {
        const path = dir(entry.path)

        return { path, name: getFilename(path) }
      })
  }

  const loading = () => entries.loading

  const error = () => entries.error

  const parent = () => {
    const path = current()

    if (!path) return

    return dir(getDirectory(path))
  }

  onCleanup(() => props.onCancel())

  return (
    <Dialog fit>
      <DialogHeader hideClose>
        <DialogTitleGroup title={props.ctx.t("folder.title")} description={current() || props.ctx.t("folder.root")} />
      </DialogHeader>
      <DialogBody class="min-h-0">
        <div class="max-h-[320px] min-h-[180px] w-[min(512px,calc(100vw-64px))] overflow-y-auto">
          <Show when={current()}>
            <button
              type="button"
              class="flex h-9 w-full items-center gap-2 px-3 text-left text-13-regular hover:bg-v2-overlay-simple-overlay-hover"
              onClick={() => setCurrent(parent() ?? "")}
            >
              <Icon name="arrow-left" size="small" />
              {props.ctx.t("folder.parent")}
            </button>
          </Show>
          <Show when={loading()}>
            <div class="flex h-9 items-center px-3">
              <Loader />
            </div>
          </Show>
          <Show when={error()}>
            <div class="flex h-9 items-center px-3 text-12-regular text-v2-text-text-muted">
              {props.ctx.t("folder.error")}
            </div>
          </Show>
          <For each={directories()}>
            {(entry) => (
              <button
                type="button"
                class="flex h-9 w-full items-center gap-2 px-3 text-left text-13-regular hover:bg-v2-overlay-simple-overlay-hover"
                onClick={() => setCurrent(entry.path)}
              >
                <Icon name="folder" size="small" />
                <span class="truncate">{entry.name}</span>
              </button>
            )}
          </For>
          <Show when={!loading() && !error() && directories().length === 0}>
            <div class="flex h-9 items-center px-3 text-12-regular text-v2-text-text-muted">
              {props.ctx.t("folder.empty")}
            </div>
          </Show>
        </div>
      </DialogBody>
      <DialogFooter>
        <Button variant="ghost" onClick={props.onCancel}>
          {props.ctx.t("common.cancel")}
        </Button>
        <Button variant="contrast" autofocus onClick={() => props.onSelect(current())}>
          {props.ctx.t("folder.select")}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}
