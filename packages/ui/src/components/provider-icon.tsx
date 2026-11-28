import type { Component, JSX } from "solid-js"
import { createMemo, Show, splitProps } from "solid-js"
import sprite from "./provider-icons/sprite.svg"
import { iconNames } from "./provider-icons/types"

// Mirrors Provider.Icon's contract. The component is public, so it validates again before putting a source in the DOM.
const customSourcePattern =
  /^(?:https:\/\/\S+|data:image\/(?:avif|bmp|gif|jpeg|png|svg\+xml|webp)(?:;charset=utf-8)?(?:;base64,[A-Za-z0-9+/]+={0,2}|;?,%[0-9A-Fa-f]{2}[^\s]*))$/iu

export type ProviderIconProps = JSX.SVGElementTags["svg"] & {
  id: string
  src?: string
}

/** Whether a provider has its own icon. Others fall back to a generic one, which callers may prefer to leave out. */
export function hasProviderIcon(id: string) {
  return iconNames.some((name) => name === id)
}

/** Whether a source passed to ProviderIcon is safe to load as an image. */
export function isCustomProviderIconSource(src: string | undefined): src is string {
  return src !== undefined && customSourcePattern.test(src)
}

export const ProviderIcon: Component<ProviderIconProps> = (props) => {
  const [local, rest] = splitProps(props, ["id", "src", "class", "classList"])
  const source = createMemo(() => (isCustomProviderIconSource(local.src) ? local.src : undefined))
  const resolved = createMemo(() => (hasProviderIcon(local.id) ? local.id : "synthetic"))

  return (
    <svg
      data-component="provider-icon"
      {...rest}
      classList={{
        ...local.classList,
        [local.class ?? ""]: !!local.class,
      }}
    >
      <Show
        when={source()}
        fallback={<use href={`${sprite}#${resolved()}`} />}
      >
        {(href) => <image href={href()} width="100%" height="100%" />}
      </Show>
    </svg>
  )
}
