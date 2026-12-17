// RM helper, driven by crates/tui/tests/all/media.rs: runs the rich media model of packages/tui/src/component/media
// over the cases on stdin and prints one JSON array of results. Run it under Solid's preload with the checkout root.
//
//   stdin: {kind, cases}, where kind is one of
//     kind        [{mime, name?}]                  mediaKind
//     playable    [item]                           isPlayableVideo
//     name        [item]                           mediaName
//     path        [item]                           mediaPath
//     key         [item]                           mediaFileKey
//     viewer      [{items, item?}]                 viewerMedia, as {ids, index}
//     collect     [{messages, location?, local}]   collectSessionMedia without mentions, as [{id, kind, mime, uri, name, source}]
//     duration    [seconds]                        [formatDuration, posterTime]
//     mentions    [{text, directory, home?}]       mentionedVideos, as [[file, mime]]
//     replies     [{messages, location, home?, existing}]  collectSessionMedia with the files in existing, as collect
//     prune       [{directory, bytes}]             pruneMediaFiles with that byte budget and the default ages
//     persist     [{prompt, state, server}]        persistablePrompt, then the names under <state>/prompt-media
//     keep        [{files, local, server?}]        which files isKeptAttachment marks
//     strip       [{items, width, height}]         stripTiles
//     zoom        [{geometry, view, cellPixels, steps}]  fillZoom, actualZoom, then layoutView after each zoomAt or panBy step
//     protocol    [{configured, tmux, kitty, sixel, resolution}]  resolveImageRenderProtocol("auto", ...)
//     oversized   [{text}]                         oversizedPastedVideo on this platform
//     paste       [{text, video}]                  resolvePastedAttachments on this platform, each attachment as {type,
//                                                  filename, path, video, bytes}: bytes is a data: URI's size, null for
//                                                  a video kept as its path
//     prompts     [{state}]                        prunePromptMedia, then the names left
const root = process.argv[2]
const model = await import(`${root}/packages/tui/src/component/media/model.ts`)
const tile = await import(`${root}/packages/tui/src/component/media/tile.tsx`)
const file = await import(`${root}/packages/tui/src/component/media/file.ts`)
const zoom = await import(`${root}/packages/tui/src/component/media/zoom.ts`)
const core = await import("@opentui/core")
const strip = await import(`${root}/packages/tui/src/component/media/strip.tsx`)
const history = await import(`${root}/packages/tui/src/prompt/history.tsx`)
const attachment = await import(`${root}/packages/tui/src/component/prompt/local-attachment.ts`)
const input = (await Bun.stdin.json()) as { kind: string; cases: any[] }
const names = async (directory: string) =>
  (await Array.fromAsync(new Bun.Glob("*").scan({ cwd: directory, onlyFiles: true })).catch(() => [])).sort()

const run: Record<string, (value: any) => unknown> = {
  kind: (value) => model.mediaKind(value.mime, value.name ?? undefined),
  playable: (value) => model.isPlayableVideo(value),
  name: (value) => model.mediaName(value),
  path: (value) => model.mediaPath(value) ?? null,
  key: (value) => model.mediaFileKey(value) ?? null,
  viewer: (value) => {
    const view = model.viewerMedia(value.items, value.item ?? undefined)
    return { ids: view.items.map((item: { id: string }) => item.id), index: view.index }
  },
  collect: (value) =>
    model
      .collectSessionMedia(value.messages, value.location ?? undefined, undefined, value.local)
      .map((item: Record<string, unknown>) => ({
        id: item.id,
        kind: item.kind,
        mime: item.mime,
        uri: item.uri,
        name: item.name ?? null,
        source: item.source ?? null,
      })),
  duration: (value) => [tile.formatDuration(value), tile.posterTime(value)],
  mentions: (value) =>
    model
      .mentionedVideos(value.text, value.directory, value.home ?? undefined)
      .map((video: { file: string; mime: string }) => [video.file, video.mime]),
  replies: (value) =>
    model
      .collectSessionMedia(value.messages, value.location, {
        home: value.home ?? undefined,
        exists: (file: string) => value.existing.includes(file),
      })
      .map((item: Record<string, unknown>) => ({ id: item.id, mime: item.mime, uri: item.uri, name: item.name })),
  persist: async (value) => {
    const prompt = history.persistablePrompt(value.prompt, value.state, value.server)
    return { prompt, files: await names(`${value.state}/prompt-media`) }
  },
  keep: (value) =>
    value.files.map((file: any) => attachment.isKeptAttachment(file, value.local, value.server ?? undefined)),
  strip: (value) => strip.stripTiles(value.items, value.width, value.height),
  zoom: (value) => {
    const geometry = value.geometry
    let view = value.view
    const layouts = value.steps.map((step: any) => {
      view =
        step.factor !== undefined
          ? zoom.zoomAt(geometry, view, step.factor, step.point ?? undefined)
          : zoom.panBy(geometry, view, step.dx, step.dy)
      return zoom.layoutView(geometry, view)
    })
    return { fill: zoom.fillZoom(geometry), actual: zoom.actualZoom(geometry, value.cellPixels), layouts }
  },
  protocol: (value) =>
    core.resolveImageRenderProtocol(
      "auto",
      { image_protocol: value.configured, multiplexer: value.tmux ? "tmux" : "none", kitty_graphics: value.kitty, sixel: value.sixel },
      value.resolution,
    ),
  oversized: async (value) => (await attachment.oversizedPastedVideo(value.text, process.platform)) ?? null,
  paste: async (value) => {
    const attachments = await attachment.resolvePastedAttachments(value.text, process.platform, value.video)
    return (
      attachments?.map((item: any) =>
        item.type === "text"
          ? { type: "text", filename: item.filename, path: null, video: false, bytes: null }
          : {
              type: "file",
              filename: item.filename,
              path: item.path,
              video: item.uri.startsWith("data:video/") || item.uri.startsWith("file:"),
              bytes: item.uri.startsWith("data:") ? Buffer.from(item.uri.split(",")[1], "base64").length : null,
            },
      ) ?? null
    )
  },
  prompts: async (value) => {
    await history.prunePromptMedia(value.state)
    return await names(`${value.state}/prompt-media`)
  },
  prune: async (value) => {
    await file.pruneMediaFiles(value.directory, { ...file.MEDIA_FILE_LIMITS, bytes: value.bytes })
    return null
  },
}

const output = []
for (const value of input.cases) output.push(await run[input.kind]!(value))
console.log(JSON.stringify(output))
