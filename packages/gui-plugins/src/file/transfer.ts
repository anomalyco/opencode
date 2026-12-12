import { getFilename } from "@opencode/util/path"
import type { MountedSession, SessionScreen, usePlugin } from "@opencode/plugin/gui"

type PluginContext = Pick<ReturnType<typeof usePlugin>, "t" | "dialogs" | "toast">

/** Opens the browser's file picker. A cancelled picker leaves the input behind, which is harmless and hidden. */
export function pickFiles(onFiles: (files: readonly File[]) => void) {
  const input = document.createElement("input")
  input.type = "file"
  input.multiple = true
  input.hidden = true
  input.onchange = () => {
    const files = Array.from(input.files ?? [])
    input.remove()

    if (files.length > 0) onFiles(files)
  }

  input.oncancel = () => input.remove()
  document.body.append(input)
  input.click()
}

/** Writes the picked files into the routed workspace's root and refreshes the file tree. */
export async function uploadFiles(
  ctx: PluginContext,
  session: MountedSession,
  screen: SessionScreen,
  files: readonly File[],
) {
  const root = screen.file.root

  if (!root) return

  let written = 0

  for (const file of files) {
    const name = getFilename(file.name.replaceAll("\\", "/"))

    if (await screen.file.exists(name)) {
      const confirmed = await ctx.dialogs.confirm({
        title: ctx.t("upload.overwrite.title", { name }),
        description: ctx.t("upload.overwrite.description"),
        confirm: ctx.t("upload.overwrite.confirm"),
        danger: true,
      })

      if (!confirmed) continue
    }

    try {
      await session.server.client.experimental.file.write({
        location: { directory: root },
        path: name,
        payload: file,
      })
      written += 1
    } catch (cause) {
      ctx.toast.show({
        variant: "error",
        title: ctx.t("upload.failed.title"),
        description: message(cause),
      })
    }
  }

  if (written === 0) return

  await screen.file.tree.sync("", { force: true })
  ctx.toast.show({ variant: "success", title: ctx.t("upload.done") })
}

/** Downloads a workspace file through the browser's download path. */
export async function downloadFile(ctx: PluginContext, session: MountedSession, screen: SessionScreen, path: string) {
  try {
    const bytes = await session.server.client.file.read({
      location: { directory: screen.file.root },
      path,
    })

    const url = URL.createObjectURL(new Blob([new Uint8Array(bytes)], { type: "application/octet-stream" }))
    const link = document.createElement("a")
    link.href = url
    link.download = getFilename(path)
    link.click()
    setTimeout(() => URL.revokeObjectURL(url), 0)
  } catch (cause) {
    ctx.toast.show({
      variant: "error",
      title: ctx.t("download.failed.title"),
      description: message(cause),
    })
  }
}

function message(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause)
}
