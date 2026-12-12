import type { SessionMessageAssistant } from "@opencode/client/promise"
import { mediaMentionFolders, mediaMentions, sameMediaFile } from "../components/markdown-image"
import { currentToolImages } from "../message/current-tool-state"
import { mediaExperiment } from "./experiment"

type Content = SessionMessageAssistant["content"][number]

/** The media a finished turn named, for its gallery: the files, and where each is looked for first. */
export type TurnMediaFiles = {
  /** The turn, so a gallery opened past its limit stays open for it alone. */
  readonly id: string
  readonly paths: readonly string[]
  readonly folders: ReadonlyMap<string, string>
}

/**
 * The files a finished turn's gallery gathers: what its replies name and isn't in view. The last reply, `last`, shows its
 * own, and tool calls whose rows `shows` show theirs, as the experiment's "A file shown twice" decides.
 */
export function turnGalleryMedia(
  id: string,
  replies: readonly SessionMessageAssistant[],
  last: string,
  shows: (content: Content) => boolean,
): TurnMediaFiles | undefined {
  const paths = turnMedia(
    replies,
    mediaExperiment.dedupe === "off" ? "" : last,
    mediaExperiment.dedupe === "tools" ? turnToolMedia(replies, shows) : [],
  )

  if (paths.length === 0) return undefined

  return { id, paths, folders: turnMediaFolders(replies) }
}

/** Whether two turn galleries hold the same files, looked for in the same places. */
export function sameTurnMedia(a: TurnMediaFiles | undefined, b: TurnMediaFiles | undefined) {
  if (!a || !b) return a === b

  return (
    a.id === b.id &&
    sameMediaList(a.paths, b.paths) &&
    a.folders.size === b.folders.size &&
    Array.from(a.folders).every(([file, path]) => b.folders.get(file) === path)
  )
}

/**
 * The media files one turn's replies name in inline code, each once, in the order they are named. Files that `shown`,
 * a reply's Markdown, already names are left out, and so are those in `skip`.
 */
export function turnMedia(messages: readonly SessionMessageAssistant[], shown = "", skip: readonly string[] = []) {
  const hidden = [...mediaMentions(shown), ...skip]

  return texts(messages)
    .flatMap(mediaMentions)
    .filter(
      (path, index, all) =>
        !hidden.some((other) => sameMediaFile(other, path)) &&
        !all.slice(0, index).some((other) => sameMediaFile(other, path)),
    )
}

/** Where each file one turn's replies name is looked for first: in the folder its reply named before it. */
export function turnMediaFolders(messages: readonly SessionMessageAssistant[]) {
  // A file named in two replies is looked for where the first one put it.
  return new Map(
    texts(messages)
      .flatMap((text) => Array.from(mediaMentionFolders(text)))
      .toReversed(),
  )
}

/** The named images one turn's tool calls returned, of the calls whose rows `shows`. */
export function turnToolMedia(
  messages: readonly SessionMessageAssistant[],
  shows: (content: Content) => boolean = () => true,
) {
  return messages.flatMap((message) =>
    message.content.flatMap((content) =>
      content.type === "tool" && shows(content) ? currentToolImages(content).flatMap((image) => image.name || []) : [],
    ),
  )
}

/** Whether two lists of files are the same, so a derived list that did not change doesn't run its readers again. */
export function sameMediaList(a: readonly string[], b: readonly string[]) {
  return a.length === b.length && a.every((path, index) => path === b[index])
}

const texts = (messages: readonly SessionMessageAssistant[]) =>
  messages.flatMap((message) => message.content.flatMap((content) => (content.type === "text" ? content.text : [])))
