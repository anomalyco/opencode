import { Component } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import type { FontOption } from "@/settings/general/controllers"
import { FilterablePicker } from "./filterable-picker"
import {
  createFilterablePickerState,
  selectActiveKey,
  selectNavSource,
  selectPopoverOpen,
  selectQuery,
  transitionFilterablePicker,
  type FilterablePickerEffect,
} from "./filterable-picker-machine"
import "./picker-popover.css"
import "./font-picker.css"

export const FontPicker: Component<{
  action: string
  title: string
  searchPlaceholder: string
  options: FontOption[]
  current: FontOption
  optionKey: (option: FontOption) => string
  optionLabel: (option: FontOption) => string
  onSelect: (option: FontOption) => void
}> = (props) => {
  const language = useLanguage()

  const onEffect = (effect: FilterablePickerEffect) => {
    if (effect.type === "commit") {
      const option = props.options.find((candidate) => props.optionKey(candidate) === effect.key)

      if (option) props.onSelect(option)
    }
  }

  return (
    <FilterablePicker
      action={props.action}
      title={props.title}
      searchPlaceholder={props.searchPlaceholder}
      clearLabel={language.t("settings.appearance.font.clear")}
      emptyLabel={language.t("settings.appearance.font.empty")}
      options={props.options}
      current={props.current}
      optionKey={props.optionKey}
      optionLabel={props.optionLabel}
      match={(option, query) => props.optionLabel(option).toLowerCase().includes(query.toLowerCase())}
      triggerSlot="font-picker-trigger"
      popoverComponent="font-picker-popover"
      sameWidth
      createState={createFilterablePickerState}
      transition={transitionFilterablePicker}
      onEffect={onEffect}
      selectOpen={selectPopoverOpen}
      selectQuery={selectQuery}
      selectActiveKey={selectActiveKey}
      selectNavSource={selectNavSource}
    />
  )
}
