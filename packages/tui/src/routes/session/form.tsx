import { createStore, unwrap } from "solid-js/store"
import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js"
import { usePaste, useRenderer } from "@opentui/solid"
import { useTerminalDimensions } from "../../util/terminal-dimensions"
import {
  decodePasteBytes,
  stripAnsiSequences,
  TextAttributes,
  type BoxRenderable,
  type ScrollBoxRenderable,
  type TextareaRenderable,
} from "@opentui/core"
import { openUrl } from "@opencode/util/open"
import { useTheme } from "../../context/theme"
import type { FormAnswer, FormField, FormValue } from "@opencode/client"
import { useData, type FormWithLocation } from "../../context/data"
import { useClipboard } from "../../context/clipboard"
import { SplitBorder } from "../../ui/border"
import { useDialog } from "../../ui/dialog"
import { useToast } from "../../ui/toast"
import { Keymap } from "../../context/keymap"
import { useInteractivity } from "../../context/interactivity"
import { useCursorStyle } from "../../config"
import { errorMessage } from "../../util/error"
import {
  formCustom,
  formDisplayValue,
  formInitialValues,
  formLabel,
  formRows,
  formSelected,
  formSelections,
  formSetMultiselectCustom,
  formTextual,
  formToggleMultiselect,
  formValidateValue,
  isFormAnswerField,
} from "../../util/form"
import type { FormAnswerField } from "../../util/form"

export const FORM_MODE = "form"

function truncate(label: string, max: number) {
  return label.length > max ? label.slice(0, max - 1).trimEnd() + "…" : label
}

// Ignores differences the editors make on their own: selection order, line endings, and an empty text read as no answer.
function sameValue(before: FormValue | undefined, after: FormValue | undefined) {
  if (Array.isArray(before) && Array.isArray(after)) {
    const previous = formSelections(before)
    const next = formSelections(after)
    return (
      previous.length === next.length &&
      previous.every((item) => next.includes(item)) &&
      next.every((item) => previous.includes(item))
    )
  }
  if (before === "") return after === "" || after === undefined
  if (typeof before === "string" && typeof after === "string")
    return before.replace(/\r\n?/g, "\n") === after.replace(/\r\n?/g, "\n")
  return before === after
}

type FormDraft = {
  tab: number
  answers: Record<string, FormValue | undefined>
  custom: Record<string, string | undefined>
  externalReady: Record<string, boolean>
  selected: number
  editing: boolean
  error: string
}

// Holds in-progress answers per form across FormView remounts, since the
// session route is keyed by sessionID and unmounts on tab switch. Mirrors
// component/prompt/draft-stash.ts: a draft is consumed on take.
const drafts = new Map<string, FormDraft>()

export function FormPrompt(props: { form: FormWithLocation }) {
  const data = useData()
  return (
    <FormView
      id={props.form.id}
      title={props.form.title}
      fields={props.form.fields}
      metadata={props.form.metadata}
      // A reply or cancel removes the form from data before the view unmounts, so a
      // form still listed then is only hidden by navigation and worth restoring.
      keepDraft={() =>
        data.session.form.list(props.form.sessionID, props.form.location)?.some((item) => item.id === props.form.id) ===
        true
      }
      onSubmit={(answer) =>
        data.session.form.reply({ sessionID: props.form.sessionID, formID: props.form.id, answer }, props.form.location)
      }
      onCancel={() =>
        data.session.form.cancel({ sessionID: props.form.sessionID, formID: props.form.id }, props.form.location)
      }
    />
  )
}

export function FormView(props: {
  id: string
  title: string
  fields: ReadonlyArray<FormField>
  metadata?: Record<string, unknown>
  /** Names the review tab and its submit action. "Submit" when left out. */
  submitLabel?: string
  /** The values the form starts from. When set, changed fields are marked, always reviewed, and can be reset. */
  baseline?: Record<string, FormValue | undefined>
  /** Asked on unmount: whether to restore the answers when the same id mounts again. */
  keepDraft?: () => boolean
  /** A rejection shows in the form, which stays open. */
  onSubmit: (answer: FormAnswer) => Promise<void>
  onCancel: () => void | Promise<void>
}) {
  const theme = useTheme()
  const renderer = useRenderer()
  const dimensions = useTerminalDimensions()
  const dialog = useDialog()
  const keymap = Keymap.use()
  const enabled = useInteractivity()
  const active = () => enabled() && dialog.stack.length === 0 && keymap.mode.current() === FORM_MODE
  const cursorStyle = useCursorStyle()
  const clipboard = useClipboard()
  const toast = useToast()
  const configuredFields = props.fields.filter(isFormAnswerField)
  const initial = formInitialValues(props.fields)
  const draft = drafts.get(props.id)
  drafts.delete(props.id)

  const [tabHover, setTabHover] = createSignal<number | "confirm" | null>(null)
  const [reviewContentHeight, setReviewContentHeight] = createSignal(0)
  const [store, setStore] = createStore<FormDraft>(
    draft ?? {
      tab: 0,
      answers: initial.answers,
      custom: initial.custom,
      externalReady: {},
      selected: formSelected(configuredFields[0], configuredFields[0]?.default),
      editing: false,
      error: "",
    },
  )

  let textarea: TextareaRenderable | undefined
  const [inputTarget, setInputTarget] = createSignal<TextareaRenderable>()
  let review: ScrollBoxRenderable | undefined

  const message = createMemo(() => {
    const value = props.metadata?.["message"]
    return typeof value === "string" ? value : undefined
  })
  const fields = createMemo(() => {
    const answers: Record<string, FormValue | undefined> = {}
    return props.fields.filter((field): field is Exclude<FormField, { type: "table" }> => {
      if (field.type === "external") return true
      // Tables have no editor here yet, so they are left out of the answer.
      if (field.type === "table") return false
      const active = (field.when ?? []).every((when) => {
        const value = answers[when.key]
        if (value === undefined) return false
        const hit = Array.isArray(value) ? value.some((item) => item === when.value) : value === when.value
        return when.op === "eq" ? hit : !hit
      })
      if (active) answers[field.key] = store.answers[field.key]
      return active
    })
  })
  const submitLabel = () => props.submitLabel ?? "Submit"
  const edited = createMemo(() => {
    const baseline = props.baseline
    if (!baseline) return new Set<string>()
    return new Set(
      fields().flatMap((field) => (sameValue(baseline[field.key], store.answers[field.key]) ? [] : [field.key])),
    )
  })
  const single = createMemo(() => {
    if (props.baseline) return false
    const list = fields()
    if (list.length !== 1) return false
    const field = list[0]
    if (field.type === "external") return false
    return field.type === "boolean" || (field.type === "string" && field.options !== undefined)
  })
  const tabs = createMemo(() => (single() ? 1 : fields().length + 1))
  const tabbed = createMemo(() => {
    // Reserves room for the edited marker, so marking a field never switches the layout.
    const gap = props.baseline ? 5 : 3
    const width = fields().reduce(
      (sum, item) => sum + truncate(formLabel(item), 24).length + gap,
      submitLabel().length + 3,
    )
    return width <= dimensions().width - 8
  })
  const completed = (item: FormField) => {
    const value = store.answers[item.key]
    if (value === undefined) return false
    if (item.type === "external") return value === true
    return isFormAnswerField(item) && formValidateValue(item, value) === undefined
  }
  const answered = createMemo(() => fields().filter(completed).length)
  const field = createMemo(() => fields()[store.tab])
  const answerField = createMemo(() => {
    const current = field()
    return current && isFormAnswerField(current) ? current : undefined
  })
  const externalField = createMemo(() => {
    const current = field()
    return current?.type === "external" ? current : undefined
  })
  const confirm = createMemo(() => !single() && store.tab >= fields().length)
  const reviewMaxHeight = createMemo(() => Math.max(3, dimensions().height - (edited().size > 0 ? 16 : 14)))
  const configuredRows = createMemo(() => {
    const current = answerField()
    return current ? formRows(current) : []
  })
  const rows = createMemo(() => {
    const current = answerField()
    if (!current) return []
    const configured = configuredRows()
    const value = store.answers[current.key]
    if (current.type !== "multiselect" || !Array.isArray(value)) return configured
    const known = new Set(configured.map((row) => row.value))
    return [
      ...configured,
      ...formSelections(value)
        .filter((item) => !known.has(item) && item !== store.custom[current.key])
        .map((item) => ({ value: item, label: item, description: undefined })),
    ]
  })
  const textual = createMemo(() => {
    if (confirm()) return false
    return formTextual(answerField())
  })
  const custom = createMemo(() => {
    return formCustom(answerField())
  })
  const multi = createMemo(() => answerField()?.type === "multiselect")
  const placeholder = createMemo(() => {
    const current = answerField()
    if (current?.type === "string") {
      if (current.placeholder) return current.placeholder
      if (current.format === "email") return "name@example.com"
      if (current.format === "uri") return "https://example.com"
      if (current.format === "date") return "YYYY-MM-DD"
      if (current.format === "date-time") return "YYYY-MM-DDTHH:MM:SSZ"
    }
    if (current?.type === "number" || current?.type === "integer") {
      const minimum = typeof current.minimum === "number" ? current.minimum : undefined
      const maximum = typeof current.maximum === "number" ? current.maximum : undefined
      if (minimum !== undefined && maximum !== undefined) return `${minimum}-${maximum}`
      if (minimum !== undefined) return `at least ${minimum}`
      if (maximum !== undefined) return `at most ${maximum}`
    }
    return "Type your answer"
  })
  const other = createMemo(() => custom() && store.selected === rows().length)
  const input = createMemo(() => store.custom[answerField()?.key ?? ""] ?? "")
  const customPicked = createMemo(() => {
    const value = input()
    if (!value) return false
    const answer = store.answers[answerField()?.key ?? ""]
    if (Array.isArray(answer)) return formSelections(answer).includes(value)
    return answer === value
  })
  const customChecked = createMemo(() => customPicked() || (multi() && other() && store.editing))
  const actionLabel = createMemo(() => {
    if (confirm()) return submitLabel().toLowerCase()
    const external = externalField()
    if (external) {
      if (store.answers[external.key] === true) return "continue"
      return store.externalReady[external.key] ? "I finished" : "open link"
    }
    if (multi()) {
      if (other() && store.editing) return "done"
      if (other() && !input()) return "edit"
      return "toggle"
    }
    if (single()) return "submit"
    return "confirm"
  })

  onCleanup(() => {
    if (!props.keepDraft?.()) return
    // Textual answers live in the editor until committed, so capture them here.
    const current = answerField()
    const snapshot = unwrap(store)
    drafts.set(props.id, {
      ...snapshot,
      custom:
        current && textarea && !textarea.isDestroyed
          ? { ...snapshot.custom, [current.key]: textarea.plainText }
          : snapshot.custom,
    })
  })

  // Refs publish after initialization so burst typing stays with the interceptor until the editor is ready.
  createEffect(() => {
    const target = inputTarget()
    if (!target || target.isDestroyed) return
    if (!active()) {
      target.blur()
      target.focusable = false
      return
    }
    target.focusable = true
    target.focus()
  })

  onCleanup(
    keymap.intercept("key", ({ event, consume }) => {
      if (!active()) return
      if (textual() || !other() || (store.editing && renderer.currentFocusedEditor === textarea)) return
      if (event.ctrl || event.meta || event.option || event.super || event.hyper) return
      if ((!store.editing && event.sequence === " ") || !/^[^\p{C}\p{Zl}\p{Zp}]$/u.test(event.sequence)) return
      const current = answerField()
      if (!current) return
      updateCustom(current, input() + event.sequence)
      if (!store.editing) setStore("editing", true)
      consume()
    }),
  )

  function answer(key: string, value: FormValue | undefined) {
    const field = fields().find((item) => item.key === key)
    const original = props.baseline?.[key]
    setStore(
      "answers",
      key,
      original !== undefined && sameValue(original, value)
        ? original
        : Array.isArray(value) && value.length === 0 && field?.type === "multiselect" && !field.required
          ? undefined
          : value,
    )
    setStore("error", "")
  }

  function reset() {
    const custom = formInitialValues(props.fields).custom
    setStore("answers", Object.fromEntries(props.fields.map((field) => [field.key, props.baseline?.[field.key]])))
    setStore("custom", Object.fromEntries(props.fields.map((field) => [field.key, custom[field.key]])))
    setStore("error", "")
  }

  function reply(answer: FormAnswer) {
    void props.onSubmit(answer).catch(showError)
  }

  function replySingle(field: FormAnswerField, value: FormValue) {
    reply({ [field.key]: value })
  }

  function pick(value: FormValue, customValue?: string) {
    const current = answerField()
    if (!current) return
    const invalid = formValidateValue(current, value)
    if (invalid) {
      setStore("error", invalid)
      return
    }
    answer(current.key, value)
    if (customValue !== undefined) setStore("custom", current.key, customValue)
    if (single()) {
      replySingle(current, value)
      return
    }
    selectTab(store.tab + 1)
  }

  function toggle(value: string) {
    const current = answerField()
    if (!current) return
    answer(current.key, formToggleMultiselect(store.answers[current.key], value))
  }

  function updateCustom(current: FormAnswerField, value: string) {
    const previous = store.custom[current.key]
    if (previous === value) return
    setStore("custom", current.key, value)
    answer(
      current.key,
      current.type === "multiselect"
        ? formSetMultiselectCustom(store.answers[current.key], previous, value)
        : value || undefined,
    )
  }

  function selectTab(index: number) {
    const next = fields()[index]
    setStore("tab", index)
    setStore("selected", next && isFormAnswerField(next) ? formSelected(next, store.answers[next.key]) : 0)
    setStore("editing", false)
    setStore("error", "")
  }

  function selectOption() {
    if (other()) {
      if (!multi()) {
        setStore("editing", true)
        return
      }
      const value = input()
      if (value && customPicked()) {
        toggle(value)
        return
      }
      setStore("editing", true)
      return
    }
    const row = rows()[store.selected]
    if (!row) return
    if (multi()) {
      toggle(String(row.value))
      return
    }
    pick(row.value)
  }

  function pasteCustom(value: string) {
    const current = answerField()
    if (!current || textual() || !custom() || confirm()) return false
    setStore("selected", rows().length)
    updateCustom(current, input() + value)
    setStore("editing", true)
    return true
  }

  usePaste((event) => {
    if (!active()) return
    const value = stripAnsiSequences(decodePasteBytes(event.bytes)).replace(/\r\n?/g, "\n")
    if (store.editing && renderer.currentFocusedEditor === textarea) {
      textarea.insertText(value)
      event.preventDefault()
      return
    }
    if (!pasteCustom(value)) return
    event.preventDefault()
  })

  function pasteClipboard() {
    return clipboard
      .read()
      .then((content) => {
        if (!active() || content?.mime !== "text/plain") return
        const value = stripAnsiSequences(content.data).replace(/\r\n?/g, "\n")
        if (store.editing || textual()) {
          textarea?.insertText(value)
          return
        }
        pasteCustom(value)
      })
      .catch(toast.error)
  }

  function editorText() {
    const text = textarea?.plainText ?? ""
    // An edited value is used exactly as shown, so whitespace the user never touched survives.
    if (props.baseline && answerField()?.type === "string") return text
    return text.trim()
  }

  function commitInput(text: string) {
    const current = answerField()
    if (!current) return false
    const isTextual = textual()
    const isMulti = multi()
    if (!text) {
      const value =
        !isTextual && isMulti
          ? formSetMultiselectCustom(store.answers[current.key], store.custom[current.key], "")
          : undefined
      if (isTextual || !isMulti) {
        const invalid = formValidateValue(current, value)
        if (invalid) {
          setStore("error", invalid)
          return false
        }
      }
      answer(current.key, value)
      setStore("custom", current.key, "")
      setStore("editing", false)
      return true
    }

    if (isTextual && (current.type === "number" || current.type === "integer")) {
      const value = Number(text)
      const invalid = formValidateValue(current, value)
      if (invalid) {
        setStore("error", invalid)
        return false
      }
      answer(current.key, value)
    }

    if (isTextual && current.type === "string") {
      const invalid = formValidateValue(current, text)
      if (invalid) {
        setStore("error", invalid)
        return false
      }
      answer(current.key, text)
    }

    if (!isTextual && isMulti) {
      answer(current.key, formSetMultiselectCustom(store.answers[current.key], store.custom[current.key], text))
    }

    if (!isTextual && !isMulti) {
      const invalid = formValidateValue(current, text)
      if (invalid) {
        setStore("error", invalid)
        return false
      }
      answer(current.key, text)
    }

    const configured = current.type === "string" && current.options?.some((option) => option.value === text)
    setStore("custom", current.key, configured ? "" : text)
    setStore("editing", false)
    return true
  }

  function submitInput(text: string, direction: 1 | -1 = 1) {
    if (!commitInput(text)) {
      if (direction === -1) selectTab((store.tab + direction + tabs()) % tabs())
      return
    }
    if (!single()) selectTab((store.tab + direction + tabs()) % tabs())
  }

  function selectTabFromMouse(target?: FormField) {
    const targetIndex = () => {
      const index = target ? fields().findIndex((field) => field === target) : fields().length
      return index === -1 ? fields().length : index
    }
    const move = () => selectTab(targetIndex())
    if (!textual() && !store.editing) {
      move()
      return
    }
    if (!commitInput(editorText())) {
      if (targetIndex() < store.tab) move()
      return
    }
    move()
  }

  function cancel() {
    void Promise.resolve(props.onCancel()).catch(showError)
  }

  function showError(error: unknown) {
    setStore("error", errorMessage(error))
  }

  function openExternal() {
    const current = externalField()
    if (!current) return
    setStore("error", "")
    void openUrl(current.url)
      .then(() => setStore("externalReady", { ...store.externalReady, [current.key]: true }))
      .catch(() => setStore("error", "Could not open the browser. Copy the URL and continue manually."))
  }

  function copyExternal() {
    const current = externalField()
    if (!current) return
    void clipboard
      .write(current.url)
      .then(() => {
        setStore("externalReady", { ...store.externalReady, [current.key]: true })
        toast.show({ message: "Copied URL to clipboard", variant: "info" })
      })
      .catch(toast.error)
  }

  function acknowledgeExternal() {
    const current = externalField()
    if (!current) return
    if (store.answers[current.key] === true) {
      selectTab(store.tab + 1)
      return
    }
    if (!store.externalReady[current.key]) {
      openExternal()
      return
    }
    answer(current.key, true)
    selectTab(store.tab + 1)
  }

  function submit() {
    const unacknowledged = fields().find((field) => field.type === "external" && store.answers[field.key] !== true)
    if (unacknowledged) {
      setStore("error", `External action must be acknowledged: ${formLabel(unacknowledged)}`)
      return
    }
    const invalid = fields()
      .filter(isFormAnswerField)
      .find((field) => formValidateValue(field, store.answers[field.key]))
    if (invalid) {
      setStore("error", formValidateValue(invalid, store.answers[invalid.key]) ?? "Invalid answer")
      return
    }
    reply(
      Object.fromEntries(
        fields().flatMap((field) => {
          const value = store.answers[field.key]
          return value === undefined ? [] : [[field.key, value] as const]
        }),
      ),
    )
  }

  onMount(() => onCleanup(keymap.mode.push(FORM_MODE, () => dialog.stack.length === 0)))

  Keymap.createLayer(() => ({
    mode: FORM_MODE,
    enabled: !confirm() && answerField() !== undefined,
    commands: [
      {
        id: "prompt.paste",
        title: "Paste from clipboard",
        group: "Form",
        run: (_input, event) => {
          event?.preventDefault()
          event?.stopPropagation()
          return pasteClipboard()
        },
      },
    ],
  }))

  Keymap.createLayer(() => ({
    mode: FORM_MODE,
    priority: 1,
    enabled: (store.editing || textual()) && !confirm(),
    commands: [
      {
        id: "prompt.clear",
        title: "Clear answer edit",
        group: "Form",
        run() {
          const text = textarea?.plainText ?? ""
          if (!text) {
            if (textual()) {
              cancel()
              return
            }
            setStore("editing", false)
            return
          }
          textarea?.setText("")
        },
      },
      {
        bind: "escape",
        title: textual() ? "Dismiss form" : "Close answer edit",
        group: "Form",
        run: () => {
          if (textual()) {
            cancel()
            return
          }
          setStore("editing", false)
        },
      },
      {
        bind: "tab",
        title: "Next field",
        group: "Form",
        run: () => {
          submitInput(editorText())
        },
      },
      {
        bind: "shift+tab",
        title: "Previous field",
        group: "Form",
        run: () => {
          submitInput(editorText(), -1)
        },
      },
      {
        bind: "up",
        title: "Leave answer edit",
        group: "Form",
        run: () => {
          if (textual() || !textarea || textarea.isDestroyed || store.selected === 0) return false
          if (textarea.scrollY + textarea.visualCursor.visualRow > 0) return false
          setStore("editing", false)
          setStore("selected", store.selected - 1)
        },
      },
      {
        bind: "return",
        title: "Submit answer edit",
        group: "Form",
        run: () => {
          const text = editorText()
          const current = answerField()
          if (!current) return
          if (textual()) {
            submitInput(text)
            return
          }
          const wasMulti = multi()
          if (!commitInput(text) || wasMulti || !text) return
          if (single()) {
            replySingle(current, text)
            return
          }
          selectTab(store.tab + 1)
        },
      },
    ],
  }))

  Keymap.createLayer(() => {
    const total = rows().length + (custom() ? 1 : 0)
    const max = Math.min(total, 9)
    const external = externalField()

    return {
      mode: FORM_MODE,
      enabled: !store.editing && !textual(),
      commands: [
        {
          id: "app.exit",
          title: "Dismiss form",
          group: "Form",
          run: cancel,
        },
        {
          bind: "left",
          title: "Previous field",
          group: "Form",
          run: () => selectTab((store.tab - 1 + tabs()) % tabs()),
        },
        {
          bind: "h",
          title: "Previous field",
          group: "Form",
          run: () => selectTab((store.tab - 1 + tabs()) % tabs()),
        },
        { bind: "right", title: "Next field", group: "Form", run: () => selectTab((store.tab + 1) % tabs()) },
        { bind: "l", title: "Next field", group: "Form", run: () => selectTab((store.tab + 1) % tabs()) },
        {
          bind: "tab",
          title: "Next field",
          group: "Form",
          run: () => selectTab((store.tab + 1) % tabs()),
        },
        {
          bind: "shift+tab",
          title: "Previous field",
          group: "Form",
          run: () => selectTab((store.tab - 1 + tabs()) % tabs()),
        },
        ...(external
          ? [
              {
                bind: "return",
                title:
                  store.answers[external.key] === true
                    ? "Continue"
                    : store.externalReady[external.key]
                      ? "Confirm completion"
                      : "Open link",
                group: "Form",
                run: acknowledgeExternal,
              },
              { bind: "c", title: "Copy link", group: "Form", run: copyExternal },
              { bind: "escape", title: "Dismiss form", group: "Form", run: cancel },
            ]
          : confirm()
            ? [
                {
                  bind: "return",
                  title: "Submit form",
                  group: "Form",
                  run: submit,
                },
                {
                  bind: "escape",
                  title: "Dismiss form",
                  group: "Form",
                  run: cancel,
                },
                { bind: "up", title: "Scroll review", group: "Form", run: () => review?.scrollBy(-1) },
                { bind: "k", title: "Scroll review", group: "Form", run: () => review?.scrollBy(-1) },
                { bind: "down", title: "Scroll review", group: "Form", run: () => review?.scrollBy(1) },
                { bind: "j", title: "Scroll review", group: "Form", run: () => review?.scrollBy(1) },
                ...(edited().size > 0 ? [{ bind: "r", title: "Reset edits", group: "Form", run: reset }] : []),
              ]
            : [
                ...Array.from({ length: max }, (_, index) => ({
                  bind: String(index + 1),
                  title: `Select answer ${index + 1}`,
                  group: "Form",
                  run: () => {
                    setStore("selected", index)
                    selectOption()
                  },
                })),
                {
                  bind: "up",
                  title: "Previous answer",
                  group: "Form",
                  run: () => setStore("selected", (store.selected - 1 + total) % total),
                },
                {
                  bind: "k",
                  title: "Previous answer",
                  group: "Form",
                  run: () => setStore("selected", (store.selected - 1 + total) % total),
                },
                {
                  bind: "down",
                  title: "Next answer",
                  group: "Form",
                  run: () => setStore("selected", (store.selected + 1) % total),
                },
                {
                  bind: "j",
                  title: "Next answer",
                  group: "Form",
                  run: () => setStore("selected", (store.selected + 1) % total),
                },
                { bind: "return", title: "Select answer", group: "Form", run: () => selectOption() },
                ...(multi()
                  ? [{ bind: "space", title: "Toggle answer", group: "Form", run: () => selectOption() }]
                  : []),
                {
                  bind: "escape",
                  title: "Dismiss form",
                  group: "Form",
                  run: cancel,
                },
              ]),
      ],
    }
  })

  return (
    <box
      backgroundColor={theme.background.raised.base}
      border={["left"]}
      borderColor={theme.background.action.primary.focused}
      customBorderChars={SplitBorder.customBorderChars}
    >
      <box gap={1} paddingLeft={1} paddingRight={3} paddingTop={1} paddingBottom={1}>
        <box paddingLeft={1}>
          <text fg={theme.text.muted}>{props.title}</text>
        </box>
        <Show when={message()}>
          <box paddingLeft={1}>
            <text fg={theme.text.base}>{message()}</text>
          </box>
        </Show>
        <Show when={!single() && !tabbed()}>
          <box flexDirection="row" gap={3} paddingLeft={1}>
            <text fg={theme.text.muted}>
              {confirm() ? "Review" : `Field ${Math.min(store.tab, fields().length - 1) + 1} of ${fields().length}`}
              <Show when={edited().has(field()?.key ?? "")}>
                <span style={{ fg: theme.text.formfield.selected }}> •</span>
              </Show>
            </text>
            <Show when={fields().length > 0}>
              <text fg={theme.text.muted}>
                · {answered()}/{fields().length} completed
              </text>
            </Show>
          </box>
        </Show>
        <Show when={!single() && tabbed()}>
          <box flexDirection="row" paddingLeft={1}>
            <For each={fields()}>
              {(item, index) => {
                const isTab = () => index() === store.tab
                const color = () =>
                  isTab()
                    ? theme.text.base
                    : tabHover() === index()
                      ? theme.text.formfield.focused
                      : theme.text.muted
                return (
                  <box
                    paddingRight={2}
                    backgroundColor={theme.background.raised.base}
                    onMouseOver={() => setTabHover(index())}
                    onMouseOut={() => setTabHover(null)}
                    onMouseUp={() => {
                      if (renderer.getSelection()?.getSelectedText()) return
                      selectTabFromMouse(item)
                    }}
                  >
                    <text fg={color()} attributes={isTab() ? TextAttributes.BOLD : undefined}>
                      {truncate(formLabel(item), 24)}
                      <Show when={edited().has(item.key)}>
                        <span style={{ fg: theme.text.formfield.selected }}> •</span>
                      </Show>
                    </text>
                  </box>
                )
              }}
            </For>
            <box
              backgroundColor={theme.background.raised.base}
              onMouseOver={() => setTabHover("confirm")}
              onMouseOut={() => setTabHover(null)}
              onMouseUp={() => {
                if (renderer.getSelection()?.getSelectedText()) return
                selectTabFromMouse()
              }}
            >
              <text
                fg={
                  confirm()
                    ? theme.text.base
                    : tabHover() === "confirm"
                      ? theme.text.formfield.focused
                      : theme.text.muted
                }
                attributes={confirm() ? TextAttributes.BOLD : undefined}
              >
                {submitLabel()}
              </text>
            </box>
          </box>
        </Show>

        <Show when={!confirm() && externalField()}>
          {(external) => (
            <box paddingLeft={1} gap={1}>
              <Show when={external().title}>
                <text fg={theme.text.base}>{external().title}</text>
              </Show>
              <Show when={external().description}>
                <text fg={theme.text.muted}>{external().description}</text>
              </Show>
              <text
                fg={theme.text.action.primary.base}
                onMouseUp={() => {
                  if (renderer.getSelection()?.getSelectedText()) return
                  openExternal()
                }}
              >
                {external().url}
              </text>
              <text
                fg={store.answers[external().key] === true ? theme.text.feedback.success.base : theme.text.muted}
              >
                {store.answers[external().key] === true
                  ? "✓ Acknowledged"
                  : store.externalReady[external().key]
                    ? "Complete the external action, then press enter to confirm."
                    : "Open or copy the URL, complete the external action, then confirm."}
              </text>
            </box>
          )}
        </Show>

        <Show when={!confirm() && answerField()}>
          <box paddingLeft={1} gap={1}>
            <box>
              <text fg={theme.text.base}>{answerField()!.description ?? formLabel(answerField()!)}</text>
            </box>
            <Show when={textual() ? answerField()!.key : undefined} keyed>
              <box paddingLeft={1}>
                <textarea
                  cursorStyle={cursorStyle()}
                  ref={(val: TextareaRenderable) => {
                    textarea = val
                    val.traits = { status: "ANSWER" }
                    queueMicrotask(() => {
                      if (val.isDestroyed) return
                      val.gotoLineEnd()
                      setInputTarget(val)
                    })
                  }}
                  initialValue={
                    input() || formDisplayValue(answerField()!, store.answers[answerField()!.key], "(none)")
                  }
                  placeholder={placeholder()}
                  placeholderColor={theme.text.muted}
                  minHeight={1}
                  maxHeight={6}
                  textColor={theme.text.base}
                  focusedTextColor={theme.text.base}
                  cursorColor={theme.text.base}
                />
              </box>
            </Show>
            <Show when={!textual()}>
              <box>
                <For each={rows()}>
                  {(row, i) => {
                    const active = () => i() === store.selected
                    const picked = () => {
                      const value = store.answers[answerField()?.key ?? ""]
                      if (Array.isArray(value)) return formSelections(value).includes(String(row.value))
                      return value === row.value
                    }
                    return (
                      <box
                        onMouseMove={() => setStore("selected", i())}
                        onMouseDown={() => setStore("selected", i())}
                        onMouseUp={() => {
                          if (renderer.getSelection()?.getSelectedText()) return
                          selectOption()
                        }}
                      >
                        <box flexDirection="row">
                          <box
                            backgroundColor={theme.background.raised.base}
                            paddingRight={1}
                          >
                            <text
                              fg={active() ? theme.text.formfield.focused : theme.text.muted}
                            >{`${i() + 1}.`}</text>
                          </box>
                          <box
                            backgroundColor={theme.background.raised.base}
                            flexDirection="row"
                          >
                            <Show when={multi()}>
                              <text
                                width={4}
                                flexShrink={0}
                                fg={
                                  active()
                                    ? theme.text.formfield.focused
                                    : picked()
                                      ? theme.text.formfield.selected
                                      : theme.text.muted
                                }
                              >
                                [{picked() ? "✓" : " "}]
                              </text>
                            </Show>
                            <text fg={active() ? theme.text.formfield.focused : theme.text.formfield.base}>
                              {row.label}
                            </text>
                          </box>
                          <Show when={!multi()}>
                            <text fg={theme.text.formfield.selected}>{picked() ? " ✓" : ""}</text>
                          </Show>
                        </box>
                        <Show when={row.description}>
                          <box paddingLeft={multi() ? 7 : 3}>
                            <text fg={theme.text.muted}>{row.description}</text>
                          </box>
                        </Show>
                      </box>
                    )
                  }}
                </For>
                <Show when={custom()}>
                  <box
                    onMouseMove={() => setStore("selected", rows().length)}
                    onMouseDown={() => setStore("selected", rows().length)}
                    onMouseUp={() => {
                      if (renderer.getSelection()?.getSelectedText()) return
                      selectOption()
                    }}
                  >
                    <box flexDirection="row">
                      <box
                        backgroundColor={theme.background.raised.base}
                        paddingRight={1}
                      >
                        <text fg={other() ? theme.text.formfield.focused : theme.text.muted}>
                          {`${rows().length + 1}.`}
                        </text>
                      </box>
                      <box
                        flexDirection="row"
                        flexGrow={1}
                        backgroundColor={theme.background.raised.base}
                      >
                        <Show when={multi()}>
                          <text
                            width={4}
                            flexShrink={0}
                            fg={
                              other()
                                ? theme.text.formfield.focused
                                : customChecked()
                                  ? theme.text.formfield.selected
                                  : theme.text.muted
                            }
                          >
                            [{customChecked() ? "✓" : " "}]
                          </text>
                        </Show>
                        <Show
                          when={store.editing}
                          fallback={
                            <>
                              <text fg={other() ? theme.text.formfield.focused : theme.text.formfield.base}>
                                {input() || "Type your own answer"}
                              </text>
                              <Show when={!multi() && customPicked()}>
                                <text fg={theme.text.formfield.selected}>✓</text>
                              </Show>
                            </>
                          }
                        >
                          <textarea
                            flexGrow={1}
                            cursorStyle={cursorStyle()}
                            ref={(val: TextareaRenderable) => {
                              textarea = val
                              val.traits = { status: "ANSWER" }
                              queueMicrotask(() => {
                                if (val.isDestroyed) return
                                val.setText(input())
                                val.gotoLineEnd()
                                setInputTarget(val)
                              })
                            }}
                            initialValue={input()}
                            placeholder="Type your own answer"
                            placeholderColor={theme.text.muted}
                            minHeight={1}
                            maxHeight={6}
                            textColor={theme.text.formfield.focused}
                            focusedTextColor={theme.text.formfield.focused}
                            cursorColor={theme.text.formfield.focused}
                            onContentChange={(value) => {
                              const current = answerField()
                              if (!current || !textarea || textarea.isDestroyed) return
                              updateCustom(current, typeof value === "string" ? value : textarea.plainText)
                            }}
                          />
                        </Show>
                      </box>
                    </box>
                  </box>
                </Show>
              </box>
            </Show>
          </box>
        </Show>

        <Show when={confirm()}>
          <scrollbox
            maxHeight={reviewMaxHeight()}
            contentOptions={{ minHeight: 0 }}
            scrollbarOptions={{ visible: false }}
            ref={(r: ScrollBoxRenderable) => (review = r)}
          >
            <box
              onSizeChange={function (this: BoxRenderable) {
                setReviewContentHeight(this.height)
              }}
            >
              <For each={fields()}>
                {(item) => {
                  if (item.type === "external") {
                    const acknowledged = () => store.answers[item.key] === true
                    return (
                      <box paddingLeft={1}>
                        <text>
                          <span style={{ fg: theme.text.muted }}>{truncate(formLabel(item), 40)}:</span>{" "}
                          <span
                            style={{
                              fg: acknowledged()
                                ? theme.text.feedback.success.base
                                : theme.text.feedback.error.base,
                            }}
                          >
                            {acknowledged() ? "Acknowledged" : "(acknowledgement required)"}
                          </span>
                        </text>
                      </box>
                    )
                  }
                  const value = () => formDisplayValue(item, store.answers[item.key], "(none)")
                  const answered = () => store.answers[item.key] !== undefined
                  const missing = () => !answered() && item.required === true
                  const invalid = () => formValidateValue(item, store.answers[item.key])
                  const change = () => {
                    if (invalid() || !edited().has(item.key)) return
                    const before = props.baseline?.[item.key]
                    return {
                      before:
                        before === undefined ? "(not set)" : formDisplayValue(item, before, "(none)") || "(empty)",
                      after: answered() ? value() : "(removed)",
                    }
                  }
                  return (
                    <box paddingLeft={1}>
                      <text>
                        <span style={{ fg: theme.text.muted }}>{truncate(formLabel(item), 40)}:</span>{" "}
                        <Show
                          when={change()}
                          fallback={
                            <span
                              style={{
                                fg:
                                  invalid() || missing()
                                    ? theme.text.feedback.error.base
                                    : answered()
                                      ? theme.text.base
                                      : theme.text.muted,
                              }}
                            >
                              {invalid() ?? (answered() ? value() : missing() ? "(required)" : "(not answered)")}
                            </span>
                          }
                        >
                          {(change) => (
                            <>
                              <span style={{ fg: theme.text.muted }}>{change().before} → </span>
                              <span style={{ fg: theme.text.formfield.selected }}>{change().after}</span>
                            </>
                          )}
                        </Show>
                      </text>
                    </box>
                  )
                }}
              </For>
            </box>
          </scrollbox>
          <Show when={edited().size > 0}>
            <box paddingLeft={1}>
              <text fg={theme.text.muted} onMouseUp={reset}>
                {edited().size} edited · r reset
              </text>
            </box>
          </Show>
        </Show>
      </box>
      <box
        flexDirection="row"
        flexWrap="wrap"
        flexShrink={0}
        columnGap={1}
        paddingLeft={2}
        paddingRight={3}
        paddingBottom={1}
        justifyContent="space-between"
      >
        <box flexDirection="row" gap={2} flexShrink={0}>
          <Show when={!single()}>
            <text fg={theme.text.base}>
              {"⇆"} <span style={{ fg: theme.text.muted }}>tab</span>
            </text>
          </Show>
          <Show when={!confirm() && !textual() && !externalField() && !store.editing}>
            <text fg={theme.text.base}>
              {"↑↓"} <span style={{ fg: theme.text.muted }}>select</span>
            </text>
          </Show>
          <Show when={confirm() && reviewContentHeight() > reviewMaxHeight()}>
            <text fg={theme.text.base}>
              {"↑↓"} <span style={{ fg: theme.text.muted }}>scroll</span>
            </text>
          </Show>
          <text
            fg={theme.text.base}
            onMouseUp={() => {
              if (renderer.getSelection()?.getSelectedText()) return
              if (confirm()) submit()
              if (externalField()) acknowledgeExternal()
            }}
          >
            enter <span style={{ fg: theme.text.muted }}>{actionLabel()}</span>
          </text>
          <Show when={externalField()}>
            <text fg={theme.text.base} onMouseUp={copyExternal}>
              c <span style={{ fg: theme.text.muted }}>copy</span>
            </text>
          </Show>
          <text fg={theme.text.base} onMouseUp={cancel}>
            esc{" "}
            <span style={{ fg: theme.text.muted }}>
              {store.editing && !textual() ? "close" : props.baseline ? "back" : "dismiss"}
            </span>
          </text>
        </box>
        <Show when={store.error}>
          <text fg={theme.text.feedback.error.base}>{store.error}</text>
        </Show>
      </box>
    </box>
  )
}
