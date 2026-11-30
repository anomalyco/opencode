// RM helper, driven by crates/tui/tests/all/media.rs: runs the rich media model of packages/tui/src/component/media
// over the cases on stdin and prints one JSON array of results. Run it under Solid's preload with the checkout root.
//
//   stdin: {kind, cases}, where kind is one of
//     kind        [{mime, name?}]                  mediaKind
//     playable    [item]                           isPlayableVideo
//     name        [item]                           mediaName
//     path        [item]                           mediaPath
//     viewer      [{items, item?}]                 viewerMedia, as {ids, index}
//     collect     [{messages, location?, local}]   collectSessionMedia without mentions, as [{id, kind, mime, uri, name, source}]
//     duration    [seconds]                        [formatDuration, posterTime]
//     mentions    [{text, directory, home?}]       mentionedVideos, as [[file, mime]]
//     replies     [{messages, location, home?, existing}]  collectSessionMedia with the files in existing, as collect
//     prune       [{directory, bytes}]             pruneMediaFiles with that byte budget and the default ages
const root = process.argv[2]
const model = await import(`${root}/packages/tui/src/component/media/model.ts`)
const tile = await import(`${root}/packages/tui/src/component/media/tile.tsx`)
const file = await import(`${root}/packages/tui/src/component/media/file.ts`)
const input = (await Bun.stdin.json()) as { kind: string; cases: any[] }

const run: Record<string, (value: any) => unknown> = {
  kind: (value) => model.mediaKind(value.mime, value.name ?? undefined),
  playable: (value) => model.isPlayableVideo(value),
  name: (value) => model.mediaName(value),
  path: (value) => model.mediaPath(value) ?? null,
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
  prune: async (value) => {
    await file.pruneMediaFiles(value.directory, { ...file.MEDIA_FILE_LIMITS, bytes: value.bytes })
    return null
  },
}

const output = []
for (const value of input.cases) output.push(await run[input.kind]!(value))
console.log(JSON.stringify(output))
