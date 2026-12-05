import { createContext, useContext, type Accessor, type ParentProps } from "solid-js"

const context = createContext<Accessor<readonly string[]>>()

/** The media files the replies of a row's turn name, for parts of the turn that would show one of them again. */
export function TurnNamedMediaProvider(props: ParentProps<{ named: Accessor<readonly string[]> }>) {
  return <context.Provider value={props.named}>{props.children}</context.Provider>
}

export const useTurnNamedMedia = () => useContext(context)
