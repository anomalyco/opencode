import { createContext, useContext, type Accessor, type ParentProps } from "solid-js"

type TurnShownMedia = {
  /** The files the turn's replies name, when a reply keeps a file a tool call also shows. */
  readonly named: Accessor<readonly string[]>
  /** The files the turn's tool calls show, when the tool call keeps a file a reply also names. */
  readonly tools: Accessor<readonly string[]>
  /** The files the turn's replies name, when a tool call shows those larger than its other images. */
  readonly promoted: Accessor<readonly string[]>
}

const context = createContext<TurnShownMedia>()

/** What a row's turn already shows, for parts of the turn that would show one of those files again. */
export function TurnNamedMediaProvider(props: ParentProps<{ value: TurnShownMedia }>) {
  return <context.Provider value={props.value}>{props.children}</context.Provider>
}

export const useTurnNamedMedia = () => useContext(context)
