import {
  Content,
  Control,
  Input,
  Item,
  ItemIndicator,
  ItemLabel,
  Listbox,
  Portal,
  Root,
  Trigger,
} from "@kobalte/core/combobox"
import { splitProps, type ComponentProps, type JSX } from "solid-js"
import { MenuScroll } from "../../components/menu-scroll"
import { createOverlayFocus } from "../../context/overlay-focus"
import "./combobox.css"

const ChevronDown = () => (
  <svg width="16" height="16" viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
    <path
      d="M11 9.5L8 6.5L5 9.5"
      stroke="currentColor"
      stroke-width="1"
      stroke-linecap="round"
      stroke-linejoin="round"
    />
  </svg>
)

const CheckSmall = () => (
  <svg width="14" height="14" viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
    <path
      d="M3.53564 8.17857L6.39279 11.75L12.4642 4.25"
      stroke="currentColor"
      stroke-width="1"
      stroke-linecap="round"
      stroke-linejoin="round"
    />
  </svg>
)

export type ComboboxProps<T> = Omit<
  ComponentProps<typeof Root<T>>,
  | "value"
  | "onChange"
  | "onSelect"
  | "children"
  | "options"
  | "itemComponent"
  | "sectionComponent"
  | "defaultValue"
  | "multiple"
  | "placeholder"
> & {
  placeholder?: string
  options: T[]
  /** Selected option (single selection). */
  current?: T
  value?: (x: T) => string
  label?: (x: T) => string
  onSelect?: (value: T | null) => void
  /** `inline` is the borderless settings trigger; `small`, `base` and `large` are 24px, 28px and 32px inputs. */
  appearance?: "inline" | "small" | "base" | "large"
  /** Background surface of an input field; invisible gains a fill on hover. */
  surface?: "base" | "layer-1" | "invisible"
  invalid?: boolean
  children?: (item: T) => JSX.Element
  valueClass?: string
  contentClass?: string
}

export function Combobox<T>(props: ComboboxProps<T>) {
  const [local, others] = splitProps(props, [
    "class",
    "classList",
    "placeholder",
    "options",
    "current",
    "value",
    "label",
    "onSelect",
    "appearance",
    "surface",
    "children",
    "invalid",
    "valueClass",
    "contentClass",
    "placement",
    "gutter",
    "sameWidth",
    "flip",
    "slide",
    "fitViewport",
  ])

  let scroller: HTMLDivElement | undefined

  let input: HTMLInputElement | undefined

  const overlayFocus = createOverlayFocus()

  return (
    <Root<T>
      {...others}
      value={local.current}
      options={local.options}
      optionValue={(x) => (local.value ? local.value(x) : String(x))}
      optionTextValue={(x) => (local.label ? local.label(x) : String(x))}
      optionLabel={(x) => (local.label ? local.label(x) : String(x))}
      placeholder={local.placeholder}
      placement={local.placement ?? "bottom-end"}
      gutter={local.gutter ?? 4}
      sameWidth={local.sameWidth ?? false}
      flip={local.flip ?? true}
      slide={local.slide ?? true}
      fitViewport={local.fitViewport ?? false}
      itemComponent={(itemProps) => (
        <Item {...itemProps} data-component="menu-v2-item">
          <ItemLabel data-slot="menu-v2-item-content" as="span">
            {local.children
              ? local.children(itemProps.item.rawValue)
              : local.label
                ? local.label(itemProps.item.rawValue)
                : String(itemProps.item.rawValue)}
          </ItemLabel>
          <ItemIndicator data-slot="menu-v2-item-indicator" forceMount>
            <CheckSmall />
          </ItemIndicator>
        </Item>
      )}
      onChange={(next) => local.onSelect?.(next)}
      onOpenChange={(open) => overlayFocus.openChanged(open)}
    >
      <Control
        data-component="combobox-v2"
        data-appearance={local.appearance ?? "inline"}
        data-surface={local.appearance && local.appearance !== "inline" ? (local.surface ?? "base") : undefined}
        data-invalid={local.invalid ? "" : undefined}
        classList={{
          ...local.classList,
          [local.class ?? ""]: !!local.class,
        }}
      >
        <Input
          ref={input}
          data-slot="combobox-v2-input"
          class={local.valueClass}
          aria-label={props["aria-label"]}
          spellcheck={false}
          autocomplete="off"
        />
        <Trigger as="div" data-slot="combobox-v2-trigger">
          <ChevronDown />
        </Trigger>
      </Control>
      <Portal>
        {/* A modal dialog hides what's outside it from assistive tech, and this list is portaled outside it. */}
        <Content
          class={local.contentClass}
          data-kb-top-layer=""
          data-component="menu-v2-content"
          data-slot="combobox-v2-content"
          onCloseAutoFocus={(event) => overlayFocus.restore(event, input)}
        >
          <MenuScroll viewportRef={(element) => (scroller = element)}>
            <Listbox data-slot="combobox-v2-listbox" scrollRef={() => scroller} />
          </MenuScroll>
        </Content>
      </Portal>
    </Root>
  )
}
