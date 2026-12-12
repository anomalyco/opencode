import { getFilename } from "@opencode/util/path"
import type { MountedSession, SessionScreen, usePlugin } from "@opencode/plugin/gui"
import { pickFolder } from "./folder-picker"

export type PluginContext = Pick<ReturnType<typeof usePlugin>, "t" | "dialogs" | "toast">

export type UploadProgress = { readonly done: number; readonly total: number }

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

/** Asks for a target folder, then picks the files to write there. */
export async function startUpload(
  ctx: PluginContext,
  session: MountedSession,
  screen: SessionScreen,
  initial = "",
  onProgress?: (progress: UploadProgress | undefined) => void,
) {
  const folder = await pickFolder(ctx, session, screen, initial)

  if (folder === undefined) return
  pickFiles((files) => void uploadFiles(ctx, session, screen, files, folder, onProgress))
}

/** Writes the picked files into the chosen workspace folder and reports progress while it runs. */
export async function uploadFiles(
  ctx: PluginContext,
  session: MountedSession,
  screen: SessionScreen,
  files: readonly File[],
  folder = "",
  onProgress?: (progress: UploadProgress | undefined) => void,
) {
  const root = screen.file.root

  if (!root) return

  const directory = folder.replace(/\/+$/, "")
  const total = files.length
  let processed = 0
  let written = 0
  onProgress?.({ done: 0, total })

  let progress = ctx.toast.show({
    variant: "loading",
    title: ctx.t("upload.progress", { done: 0, total }),
    persistent: true,
  })

  try {
    for (const file of files) {
      const name = getFilename(file.name.replaceAll("\\", "/"))
      const target = directory ? `${directory}/${name}` : name

      if (await screen.file.exists(target)) {
        const confirmed = await ctx.dialogs.confirm({
          title: ctx.t("upload.overwrite.title", { name }),
          description: ctx.t("upload.overwrite.description"),
          confirm: ctx.t("upload.overwrite.confirm"),
          danger: true,
        })

        if (!confirmed) {
          processed += 1
          onProgress?.({ done: processed, total })
          progress.dismiss()
          progress = ctx.toast.show({
            variant: "loading",
            title: ctx.t("upload.progress", { done: processed, total }),
            persistent: true,
          })
          continue
        }
      }

      try {
        await session.server.client.experimental.file.write({
          location: { directory: root },
          path: target,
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

      processed += 1
      onProgress?.({ done: processed, total })
      progress.dismiss()
      progress = ctx.toast.show({
        variant: "loading",
        title: ctx.t("upload.progress", { done: processed, total }),
        persistent: true,
      })
    }
  } finally {
    progress.dismiss()
    onProgress?.(undefined)
  }

  if (written === 0) return

  await screen.file.tree.sync(directory, { force: true })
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
