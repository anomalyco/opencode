import type { SessionMessageAssistant } from "@opencode/client/promise"
import { createContext, createMemo, useContext, type Accessor, type ParentProps } from "solid-js"
import { mediaExperiment } from "./experiment"
import { sameMediaList, turnMedia, turnToolMedia } from "./turn-media"

type Content = SessionMessageAssistant["content"][number]

type TurnShownMedia = {
  /** The files the turn's replies name, when a reply keeps a file a tool call also shows. */
  readonly named: Accessor<readonly string[]>
  /** The files the turn's tool calls show, when the tool call keeps a file a reply also names. */
  readonly tools: Accessor<readonly string[]>
  /** The files the turn's replies name, when a tool call shows those larger than its other images. */
  readonly promoted: Accessor<readonly string[]>
}

const none: readonly string[] = []

const context = createContext<TurnShownMedia>()

/**
 * What a turn already shows, for the parts of it that would show one of those files again. `shows` says whether a
 * tool call's row is on screen, so an image whose call is hidden is not counted as shown.
 */
export function createTurnShownMedia(
  replies: Accessor<readonly SessionMessageAssistant[]>,
  shows: (content: Content) => boolean,
): TurnShownMedia {
  const list = (derive: () => readonly string[]) =>
    createMemo(() => (mediaExperiment.enabled ? derive() : none), none, { equals: sameMediaList })

  return {
    named: list(() => (mediaExperiment.dedupe === "reply" ? turnMedia(replies()) : none)),
    tools: list(() => (mediaExperiment.dedupe === "tools" ? turnToolMedia(replies(), shows) : none)),
    promoted: list(() =>
      mediaExperiment.dedupe === "tools" && mediaExperiment.strip === "named" ? turnMedia(replies()) : none,
    ),
  }
}

export function TurnShownMediaProvider(props: ParentProps<{ value: TurnShownMedia }>) {
  return <context.Provider value={props.value}>{props.children}</context.Provider>
}

export const useTurnShownMedia = () => useContext(context)
