import { createStore, unwrap } from "solid-js/store"
import { batch, createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js"
import { usePaste, useRenderer, type JSX } from "@opentui/solid"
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
import { useConfig, useCursorStyle } from "../../config"
import { SimulationSemantics } from "../../simulation/semantics"
import { errorMessage } from "../../util/error"
import { isRecord } from "../../util/record"
import { getScrollAcceleration } from "../../util/scroll"
import { stringWidth } from "../../util/string-width"
import { DialogBlock, DialogExecute } from "./dialog-execute"
import {
  formCellKey,
  formCustom,
  formCustomValue,
  formDisplayValue,
  formEditable,
  formInitialValues,
  formLabel,
  formRowKey,
  formRows,
  formSameValue,
  formSelected,
  formSelections,
  formSetMultiselectCustom,
  formTableChanges,
  formTableProblem,
  formTableRows,
  formTableValues,
  formTextual,
  formToggleMultiselect,
  formValidateValue,
  isFormAnswerField,
} from "../../util/form"
import type { FormAnswerField, FormTableColumn, FormTableField, FormTableRow } from "../../util/form"

export const FORM_MODE = "form"

export type FormAction = {
  id: string
  label: string
  /** Offered only while nothing is edited. */
  untouched?: boolean
  /** Lines shown instead of the fields while the action is focused. */
  detail?: ReadonlyArray<string>
  /** `answer` checks the values and, when one is invalid, shows why and returns nothing. A rejection shows in the form. */
  run: (form: { edited: boolean; answer: () => FormAnswer | undefined }) => void | Promise<void>
}

type FormStop =
  | { key: string; kind: "field"; field: Exclude<FormField, { type: "table" }> }
  | { key: string; kind: "row"; table: FormTableField; row: FormTableRow }

function truncate(label: string, max: number) {
  return label.length > max ? label.slice(0, max - 1).trimEnd() + "…" : label
}

type FormDraft = {
  tab: number
  answers: Record<string, FormValue | undefined>
  custom: Record<string, string | undefined>
  externalReady: Record<string, boolean>
  selected: number
  editing: boolean
  error: string
  /** The rest is of a card. The field or cell whose editor is open. */
  open?: string
  /** The values from before the editor opened, which leaving it brings back. */
  undo?: Pick<FormDraft, "answers" | "custom">
  /** The focused field or table row; the actions when left out. */
  focus?: string
  action?: string
  /** The note to send back, while it is written. */
  note?: string
}

type ProposalAction = {
  tool: string
  action: string
  resources: ReadonlyArray<string>
  effect: keyof typeof actionEffects
  note?: string
}

/** What approving a block means for each use of a tool in it. */
const actionEffects = {
  granted: "allowed by this approval",
  allowed: "already allowed",
  asks: "will still ask",
  denied: "denied",
}

function proposalActions(metadata: Record<string, unknown> | undefined) {
  const actions = metadata?.["kind"] === "propose" ? metadata["actions"] : undefined
  if (!Array.isArray(actions)) return []
  return actions.flatMap((item: unknown): ProposalAction[] => {
    if (!isRecord(item) || typeof item.tool !== "string" || typeof item.action !== "string") return []
    const effect = item.effect
    if (effect !== "granted" && effect !== "allowed" && effect !== "asks" && effect !== "denied") return []
    return [
      {
        tool: item.tool,
        action: item.action,
        resources: Array.isArray(item.resources) ? item.resources.filter((it) => typeof it === "string") : [],
        effect,
        note: typeof item.note === "string" ? item.note : undefined,
      },
    ]
  })
}

/** The block of the script that approving a proposal runs, and the line of the script it starts at. */
export function proposalBlock(metadata: Record<string, unknown> | undefined) {
  const block = metadata?.["kind"] === "propose" ? metadata["block"] : undefined
  if (!isRecord(block) || typeof block.source !== "string" || !block.source) return
  return { source: block.source, line: typeof block.line === "number" ? block.line : 1 }
}

// Holds in-progress answers per form across FormView remounts, since the
// session route is keyed by sessionID and unmounts on tab switch. Mirrors
// component/prompt/draft-stash.ts: a draft is consumed on take.
const drafts = new Map<string, FormDraft>()

/** Forgets the unsent edits of a form that was settled while another view was shown in its place. */
export function dropFormDraft(id: string) {
  drafts.delete(id)
}

export function FormPrompt(props: { form: FormWithLocation }) {
  const data = useData()
  const dialog = useDialog()
  const proposal = () => props.form.metadata?.["kind"] === "propose"
  const cancel = (message?: string) =>
    data.session.form.cancel(
      { sessionID: props.form.sessionID, formID: props.form.id, ...(message === undefined ? {} : { message }) },
      props.form.location,
    )
  const script = createMemo(() => {
    const tool = props.form.metadata?.["tool"]
    if (!proposal() || !isRecord(tool)) return
    return data.session.message
      .list(props.form.sessionID)
      .filter((message) => tool.messageID === undefined || message.id === tool.messageID)
      .flatMap((message) => (message.type === "assistant" ? message.content : []))
      .findLast((part) => part.type === "tool" && part.id === tool.id && part.name === "execute")
  })
  const inspect = () => {
    const block = proposalBlock(props.form.metadata)
    if (block) return () => dialog.replace(() => <DialogBlock {...block} />)
    const part = script()
    if (part?.type === "tool") return () => dialog.replace(() => <DialogExecute part={part} />)
  }
  return (
    <FormView
      id={props.form.id}
      // Only the card shows tables and values that cannot change.
      mode={
        proposal() ||
        props.form.fields.some((field) => field.type === "table" || (field.type !== "external" && field.readOnly))
          ? "card"
          : "wizard"
      }
      title={props.form.title}
      fields={props.form.fields}
      metadata={props.form.metadata}
      submitLabel={proposal() ? "Approve" : undefined}
      cancelLabel={proposal() ? "Reject" : undefined}
      // A reply or cancel removes the form from data before the view unmounts, so a
      // form still listed then is only hidden by navigation and worth restoring.
      keepDraft={() =>
        data.session.form.list(props.form.sessionID, props.form.location)?.some((item) => item.id === props.form.id) ===
        true
      }
      onSubmit={(answer) =>
        data.session.form.reply({ sessionID: props.form.sessionID, formID: props.form.id, answer }, props.form.location)
      }
      onSendBack={proposal() ? cancel : undefined}
      onInspectCode={inspect()}
      onCancel={() => cancel()}
    />
  )
}

/**
 * Shows a form's fields and collects their values. The wizard asks for one field at a time and ends with a review. The
 * card shows every value at once, starts on its first action, and edits in place: for values that were proposed.
 */
export function FormView(props: {
  id: string
  /** "wizard" when left out. */
  mode?: "wizard" | "card"
  title: string
  fields: ReadonlyArray<FormField>
  metadata?: Record<string, unknown>
  /** Names the review tab and its submit action. "Submit" when left out. */
  submitLabel?: string
  /** Names what escape does in a card. "Dismiss" when left out. */
  cancelLabel?: string
  /** Shown in a card instead of the title. */
  header?: JSX.Element
  /** Shown in a card below the fields, and scrolled with them. */
  context?: JSX.Element
  /** What a card offers. Submit, send back and cancel when left out. */
  actions?: ReadonlyArray<FormAction>
  /** How a card and its actions are found by the simulation. */
  semantics?: { id: string; label: string }
  /**
   * The values the form starts from: in a card the fields' defaults when left out. When set, changed fields are marked,
   * always reviewed, and can be reset.
   */
  baseline?: Record<string, FormValue | undefined>
  /** Asked on unmount: whether to restore the answers when the same id mounts again. */
  keepDraft?: () => boolean
  /** A rejection shows in the form, which stays open. */
  onSubmit: (answer: FormAnswer) => Promise<void>
  /** Lets a card be sent back with a note. */
  onSendBack?: (note: string) => Promise<void>
  /** Lets a card show the block it approves, or the script that asks. */
  onInspectCode?: () => void
  onCancel: () => void | Promise<void>
}) {
  const theme = useTheme()
  const renderer = useRenderer()
  const dimensions = useTerminalDimensions()
  const dialog = useDialog()
  const keymap = Keymap.use()
  const enabled = useInteractivity()
  const active = () => enabled() && dialog.stack.length === 0 && keymap.mode.current() === FORM_MODE
  const config = useConfig().data
  const cursorStyle = useCursorStyle()
  const clipboard = useClipboard()
  const toast = useToast()
  const scrollAcceleration = createMemo(() => getScrollAcceleration(config))
  const card = () => props.mode === "card"
  const configuredFields = props.fields.filter(isFormAnswerField)
  const initial = formInitialValues(props.fields)
  const baseline = createMemo(() =>
    card() ? { ...initial.answers, ...props.baseline, ...formTableValues(props.fields) } : props.baseline,
  )
  const draft = drafts.get(props.id)
  drafts.delete(props.id)

  const [tabHover, setTabHover] = createSignal<number | "confirm" | null>(null)
  const [reviewContentHeight, setReviewContentHeight] = createSignal(0)
  const [store, setStore] = createStore<FormDraft>(
    draft ?? {
      tab: 0,
      answers: card() ? { ...baseline() } : initial.answers,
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
  const stopTargets = new Map<string, BoxRenderable>()

  const proposed = createMemo(() => (card() ? proposalActions(props.metadata) : []))
  const inspectLabel = () => (proposalBlock(props.metadata) ? "block" : "script")
  const message = createMemo(() => {
    // `plainFallback` repeats read-only values, tables and actions for clients that can't render them natively.
    if (card() && props.metadata?.["kind"] === "propose" && props.metadata["plainFallback"] === true) return
    const value = props.metadata?.["message"]
    return typeof value === "string" ? value : undefined
  })
  const visibleFields = createMemo(() => {
    const answers: Record<string, FormValue | undefined> = {}
    return props.fields.filter((field) => {
      if (field.type === "external" || field.type === "table") return true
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
  // The wizard has no place for tables, so it leaves them out of the answer.
  const fields = createMemo(() => visibleFields().filter((field) => field.type !== "table"))
  const tables = createMemo(() => visibleFields().filter((field) => field.type === "table"))
  const submitLabel = () => props.submitLabel ?? "Submit"
  // Keys of the changed fields, table cells and removed table rows.
  const edited = createMemo(() => {
    const original = baseline()
    if (!original) return new Set<string>()
    return new Set([
      ...fields().flatMap((field) =>
        (card() && !formEditable(field)) || formSameValue(original[field.key], store.answers[field.key])
          ? []
          : [field.key],
      ),
      ...(card()
        ? tables().flatMap((field) =>
            formTableChanges(field, formTableRows(field, store.answers)).map((change) => change.key),
          )
        : []),
    ])
  })
  const single = createMemo(() => {
    if (baseline()) return false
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
  // Each cell of a table as a field of its own, for the editor.
  const cells = createMemo(
    () =>
      new Map(
        tables().flatMap((table) =>
          table.columns.flatMap((column) =>
            table.rows.map((row) => {
              const key = formCellKey(table, row.id, column.key)
              return [key, { table, row, field: { ...column, key, title: formLabel(column) } }] as const
            }),
          ),
        ),
      ),
  )
  const field = createMemo(() => {
    if (!card()) return fields()[store.tab]
    if (store.open === undefined) return
    return cells().get(store.open)?.field ?? fields().find((field) => field.key === store.open)
  })
  const answerField = createMemo(() => {
    const current = field()
    return current && isFormAnswerField(current) ? current : undefined
  })
  const externalField = createMemo(() => {
    const current = field()
    return current?.type === "external" ? current : undefined
  })
  // The review tab of a wizard, or a card without an open editor.
  const confirm = createMemo(() => (card() ? field() === undefined : !single() && store.tab >= fields().length))
  const stops = createMemo(() =>
    visibleFields().flatMap((field): FormStop[] => {
      if (field.type === "external") return [{ key: field.key, kind: "field", field }]
      if (!formEditable(field)) return []
      if (field.type !== "table") return [{ key: field.key, kind: "field", field }]
      return field.rows.map((row) => ({ key: formRowKey(field, row.id), kind: "row", table: field, row }))
    }),
  )
  // Nothing while the actions are focused.
  const stop = createMemo(() => stops().find((item) => item.key === store.focus))
  const actions = createMemo(() =>
    (
      props.actions ?? [
        {
          id: "submit",
          label: submitLabel(),
          run: (form) => {
            const answer = form.answer()
            if (answer) return props.onSubmit(answer)
          },
        } satisfies FormAction,
        ...(props.onSendBack ? [{ id: "send-back", label: "Send back", run: openNote } satisfies FormAction] : []),
        { id: "cancel", label: props.cancelLabel ?? "Dismiss", run: () => props.onCancel() } satisfies FormAction,
      ]
    ).filter((action) => !action.untouched || edited().size === 0),
  )
  const action = createMemo(() => actions().find((item) => item.id === store.action) ?? actions()[0])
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
    if (card()) {
      if (store.note !== undefined) return "send"
      const current = stop()
      if (confirm() && !current) return action()?.label.toLowerCase()
      if (confirm() && current?.kind === "row")
        return removed(current) ? "restore" : editableColumns(current.table).length > 0 ? "edit" : "toggle"
      if (confirm() && current?.kind === "field")
        return current.field.type === "boolean" ? "toggle" : current.field.type === "external" ? "open" : "edit"
      if (textual()) return "save"
      if (multi() && !other()) return "save"
    }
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
      ...(snapshot.note !== undefined && textarea && !textarea.isDestroyed ? { note: textarea.plainText } : {}),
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
    const original = baseline()?.[key]
    setStore(
      "answers",
      key,
      original !== undefined && formSameValue(original, value)
        ? original
        : Array.isArray(value) && value.length === 0 && field?.type === "multiselect" && !field.required
          ? undefined
          : value,
    )
    setStore("error", "")
  }

  function reset() {
    restore({ answers: baseline() ?? {}, custom: formInitialValues(props.fields).custom })
    setStore("error", "")
  }

  function restore(values: Pick<FormDraft, "answers" | "custom">) {
    // A store merges objects, so keys the values lack are cleared by name.
    const all = <T,>(current: Record<string, T | undefined>, next: Record<string, T | undefined>) =>
      Object.fromEntries([...Object.keys(current), ...Object.keys(next)].map((key) => [key, next[key]]))
    setStore("answers", all(store.answers, values.answers))
    setStore("custom", all(store.custom, values.custom))
  }

  function editableColumns(table: FormTableField) {
    return table.readOnly ? [] : table.columns.filter((column) => !column.readOnly)
  }

  function removed(stop: Extract<FormStop, { kind: "row" }>) {
    return store.answers[stop.key] === false
  }

  function removableStop() {
    const current = stop()
    return current?.kind === "row" && current.table.removable ? current : undefined
  }

  function openEditor(key: string) {
    const next = cells().get(key)?.field ?? fields().find((field) => field.key === key)
    const value = store.answers[key]
    batch(() => {
      if (!store.undo) setStore("undo", { answers: { ...unwrap(store.answers) }, custom: { ...unwrap(store.custom) } })
      setStore({
        open: key,
        selected: next && isFormAnswerField(next) ? formSelected(next, value) : 0,
        editing: false,
        error: "",
      })
      // The editor of a custom answer starts from its own text, which has to be the current value.
      if (next && isFormAnswerField(next) && formCustomValue(next, value)) setStore("custom", key, String(value))
    })
  }

  function closeEditor(discard = false) {
    batch(() => {
      if (discard && store.undo) restore(unwrap(store.undo))
      setStore({ open: undefined, undo: undefined, editing: false, error: "" })
    })
  }

  // The cell before or after the open one in its row.
  function sibling(direction: 1 | -1) {
    const cell = cells().get(store.open ?? "")
    if (!cell) return
    const keys = editableColumns(cell.table).map((column) => formCellKey(cell.table, cell.row.id, column.key))
    return keys[keys.indexOf(cell.field.key) + direction]
  }

  function step(direction: 1 | -1) {
    if (!card()) {
      selectTab((store.tab + direction + tabs()) % tabs())
      return
    }
    const next = sibling(direction)
    if (next) {
      openEditor(next)
      return
    }
    closeEditor()
  }

  // Keeps what is typed before the pointer moves on, unless it is invalid.
  function settle() {
    if (store.note !== undefined) return false
    if (confirm()) return true
    if ((textual() || store.editing) && !commitInput(editorText())) return false
    closeEditor()
    return true
  }

  function focusStop(key: string | undefined) {
    setStore({ focus: key, error: "" })
  }

  function moveFocus(direction: 1 | -1) {
    const list = stops()
    const index = list.findIndex((item) => item.key === stop()?.key)
    const target = stopTargets.get(stop()?.key ?? "")
    // A row reaching past the view is read to its end before the focus moves on.
    if (review && target) {
      const top = target.y - review.viewport.y
      if (direction === -1 && top < 0) return review.scrollBy(-1)
      if (direction === 1 && top + target.height > review.viewport.height) return review.scrollBy(1)
    }
    if (index === -1) {
      if (direction === -1 && list.length > 0) return focusStop(list[list.length - 1]!.key)
      return review?.scrollBy(direction)
    }
    if (direction === -1 && index === 0) return review?.scrollBy(-1)
    focusStop(list[index + direction]?.key)
  }

  function moveAction(direction: 1 | -1) {
    const list = actions()
    const index = list.findIndex((item) => item.id === action()?.id)
    setStore({ focus: undefined, action: list[(index + direction + list.length) % list.length]?.id, error: "" })
  }

  function runAction() {
    const current = action()
    if (!current) return
    void Promise.resolve(current.run({ edited: edited().size > 0, answer: collect })).catch(showError)
  }

  function toggleStop() {
    const current = stop()
    if (current?.kind === "row" && current.table.removable) {
      setStore("answers", current.key, removed(current) ? undefined : false)
      setStore("error", "")
    }
    if (current?.kind === "field" && current.field.type === "boolean")
      answer(current.key, store.answers[current.key] !== true)
  }

  function activate() {
    const current = stop()
    if (!current) return
    if (current.kind === "field") {
      if (current.field.type === "boolean") return toggleStop()
      return openEditor(current.key)
    }
    const column = editableColumns(current.table)[0]
    if (!column || removed(current)) return toggleStop()
    openEditor(formCellKey(current.table, current.row.id, column.key))
  }

  function openNote() {
    setStore({ note: "", error: "" })
  }

  function sendNote() {
    const note = textarea?.plainText.trim()
    if (!note) {
      setStore("error", "Write what should change")
      return
    }
    void props.onSendBack?.(note).catch(showError)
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
    step(1)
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
        if (store.editing || textual() || store.note !== undefined) {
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
    if (baseline() && answerField()?.type === "string") return text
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
      if (direction === -1 && !card()) step(direction)
      return
    }
    if (!single()) step(direction)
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

  function leaveEditor() {
    if (!card()) return cancel()
    closeEditor(true)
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
      step(1)
      return
    }
    if (!store.externalReady[current.key]) {
      openExternal()
      return
    }
    answer(current.key, true)
    step(1)
  }

  function submit() {
    const answer = collect()
    if (answer) reply(answer)
  }

  // Checks the values. An invalid one shows its error, and a card focuses it.
  function collect(): FormAnswer | undefined {
    const unacknowledged = fields().find((field) => field.type === "external" && store.answers[field.key] !== true)
    if (unacknowledged) {
      setStore({
        error: `External action must be acknowledged: ${formLabel(unacknowledged)}`,
        focus: unacknowledged.key,
      })
      return
    }
    const list = card() ? visibleFields() : fields()
    for (const field of list) {
      const problem = fieldProblem(field)
      if (!problem) continue
      setStore({ error: card() ? `${formLabel(field)}: ${problem.message}` : problem.message, focus: problem.key })
      return
    }
    return Object.fromEntries(
      list.flatMap((field) => {
        if (card() && field.type !== "external" && field.readOnly) return []
        const value = field.type === "table" ? formTableRows(field, store.answers) : store.answers[field.key]
        return value === undefined ? [] : [[field.key, value] as const]
      }),
    )
  }

  function fieldProblem(field: FormField) {
    if (field.type === "external") return
    if (field.type === "table") {
      const problem = formTableProblem(field, formTableRows(field, store.answers))
      const row = problem?.row ?? field.rows[0]
      return problem && { message: problem.message, key: row && formRowKey(field, row.id) }
    }
    const message = formValidateValue(field, store.answers[field.key])
    return message === undefined ? undefined : { message, key: field.key }
  }

  onMount(() => onCleanup(keymap.mode.push(FORM_MODE, () => dialog.stack.length === 0)))

  Keymap.createLayer(() => ({
    mode: FORM_MODE,
    enabled: (!confirm() && answerField() !== undefined) || store.note !== undefined,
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
              leaveEditor()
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
        title: textual() && !card() ? "Dismiss form" : "Close answer edit",
        group: "Form",
        run: () => {
          if (textual()) {
            leaveEditor()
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
          step(1)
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
      enabled: !store.editing && !textual() && !(card() && confirm()),
      commands: [
        {
          id: "app.exit",
          title: card() ? "Close field" : "Dismiss form",
          group: "Form",
          run: leaveEditor,
        },
        {
          bind: "left",
          title: "Previous field",
          group: "Form",
          run: () => step(-1),
        },
        {
          bind: "h",
          title: "Previous field",
          group: "Form",
          run: () => step(-1),
        },
        { bind: "right", title: "Next field", group: "Form", run: () => step(1) },
        { bind: "l", title: "Next field", group: "Form", run: () => step(1) },
        {
          bind: "tab",
          title: "Next field",
          group: "Form",
          run: () => step(1),
        },
        {
          bind: "shift+tab",
          title: "Previous field",
          group: "Form",
          run: () => step(-1),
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
              { bind: "escape", title: card() ? "Close field" : "Dismiss form", group: "Form", run: leaveEditor },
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
                {
                  bind: "return",
                  title: card() && multi() && !other() ? "Save answer" : "Select answer",
                  group: "Form",
                  // Enter keeps the selections and leaves in a card, where space toggles them.
                  run: () => (card() && multi() && !other() ? step(1) : selectOption()),
                },
                ...(multi()
                  ? [{ bind: "space", title: "Toggle answer", group: "Form", run: () => selectOption() }]
                  : []),
                {
                  bind: "escape",
                  title: card() ? "Close field" : "Dismiss form",
                  group: "Form",
                  run: leaveEditor,
                },
              ]),
      ],
    }
  })

  Keymap.createLayer(() => ({
    mode: FORM_MODE,
    enabled: card() && confirm() && store.note === undefined,
    commands: [
      { id: "app.exit", title: props.cancelLabel ?? "Dismiss", group: "Form", run: cancel },
      { bind: "escape", title: props.cancelLabel ?? "Dismiss", group: "Form", run: cancel },
      { bind: "up,k", title: "Previous row", group: "Form", run: () => moveFocus(-1) },
      { bind: "down,j", title: "Next row", group: "Form", run: () => moveFocus(1) },
      { bind: "pageup", title: "Previous page", group: "Form", run: () => review?.scrollBy(-review.viewport.height) },
      { bind: "pagedown", title: "Next page", group: "Form", run: () => review?.scrollBy(review.viewport.height) },
      { bind: "left,h", title: "Previous action", group: "Form", run: () => moveAction(-1) },
      { bind: "right,l", title: "Next action", group: "Form", run: () => moveAction(1) },
      {
        bind: "tab,shift+tab",
        title: stop() ? "Go to actions" : "Go to fields",
        group: "Form",
        run: () => focusStop(stop() ? undefined : stops()[0]?.key),
      },
      {
        bind: "return",
        title: stop() ? "Edit value" : (action()?.label ?? "Submit"),
        group: "Form",
        run: () => (stop() ? activate() : runAction()),
      },
      { bind: "space", title: "Toggle value", group: "Form", run: toggleStop },
      ...(edited().size > 0 ? [{ bind: "r", title: "Reset edits", group: "Form", run: reset }] : []),
      ...(props.onSendBack ? [{ bind: "n", title: "Send back with a note", group: "Form", run: openNote }] : []),
      ...(props.onInspectCode
        ? [{ bind: "c", title: `Show ${inspectLabel()}`, group: "Form", run: props.onInspectCode }]
        : []),
    ],
  }))

  Keymap.createLayer(() => ({
    mode: FORM_MODE,
    priority: 1,
    enabled: store.note !== undefined,
    commands: [
      {
        id: "prompt.clear",
        title: "Clear note",
        group: "Form",
        run() {
          if (textarea?.plainText) return textarea.setText("")
          setStore({ note: undefined, error: "" })
        },
      },
      { bind: "escape", title: "Close note", group: "Form", run: () => setStore({ note: undefined, error: "" }) },
      { bind: "return", title: "Send back", group: "Form", run: sendNote },
    ],
  }))

  const showStop = () => {
    const target = stopTargets.get(stop()?.key ?? "")
    if (target && review) review.scrollChildIntoView(target)
  }
  createEffect(() => {
    if (!card() || !stop()) return
    void store.open
    review?.afterLayout(showStop)
  })

  const editor = () => (
    <>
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
            <text fg={store.answers[external().key] === true ? theme.text.feedback.success.base : theme.text.muted}>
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
        <box paddingLeft={card() ? 0 : 1} gap={card() ? 0 : 1}>
          <Show when={!card() || answerField()!.description}>
            <box>
              <text fg={card() ? theme.text.muted : theme.text.base}>
                {answerField()!.description ?? formLabel(answerField()!)}
              </text>
            </box>
          </Show>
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
                initialValue={input() || formDisplayValue(answerField()!, store.answers[answerField()!.key], "(none)")}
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
                        <box backgroundColor={theme.background.raised.base} paddingRight={1}>
                          <text fg={active() ? theme.text.formfield.focused : theme.text.muted}>{`${i() + 1}.`}</text>
                        </box>
                        <box backgroundColor={theme.background.raised.base} flexDirection="row">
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
                    <box backgroundColor={theme.background.raised.base} paddingRight={1}>
                      <text fg={other() ? theme.text.formfield.focused : theme.text.muted}>
                        {`${rows().length + 1}.`}
                      </text>
                    </box>
                    <box flexDirection="row" flexGrow={1} backgroundColor={theme.background.raised.base}>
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
    </>
  )

  // Enough of a replaced value to recognize it. The new one is shown in full.
  const firstLine = (value: string) => {
    const line = value.split(/\r?\n/, 1)[0]!
    return truncate(line === value ? value : `${line}…`, 80)
  }

  // A value, or what it was and became.
  // Muted when it cannot change or was removed, and then not checked either.
  const Value = (input: { field: FormAnswerField; name: string; muted?: boolean }) => {
    const value = () => store.answers[input.name]
    const shown = () => formDisplayValue(input.field, value(), "(none)") || (value() === undefined ? "" : "(empty)")
    const before = () => {
      const value = baseline()?.[input.name]
      if (value === undefined) return "(not set)"
      return firstLine(formDisplayValue(input.field, value, "(none)")) || "(empty)"
    }
    const invalid = () => (input.muted ? undefined : formValidateValue(input.field, value()))
    return (
      <>
        <Show when={edited().has(input.name)}>
          <span style={{ fg: theme.text.muted }}>{before()} → </span>
        </Show>
        <span
          style={{
            fg: input.muted
              ? theme.text.muted
              : edited().has(input.name)
                ? theme.text.formfield.selected
                : value() === undefined
                  ? theme.text.muted
                  : theme.text.base,
          }}
        >
          {shown() || (edited().has(input.name) ? "(removed)" : invalid() ? "" : "(not set)")}
        </span>
        <Show when={invalid()}>
          <span style={{ fg: theme.text.feedback.error.base }}>
            {shown() || edited().has(input.name) ? " " : ""}({invalid()})
          </span>
        </Show>
      </>
    )
  }

  const Stop = (input: { name: string; children: JSX.Element }) => {
    onCleanup(() => stopTargets.delete(input.name))
    const focused = () => stop()?.key === input.name
    return (
      <box
        ref={(target: BoxRenderable) => stopTargets.set(input.name, target)}
        flexDirection="row"
        flexShrink={0}
        onSizeChange={() => {
          if (focused() && !confirm()) review?.afterLayout(showStop)
        }}
        onMouseUp={() => {
          if (renderer.getSelection()?.getSelectedText()) return
          if (focused() && !confirm()) return
          if (!settle()) return
          // Only what can change is focused, so a click never reaches the actions.
          if (!stops().some((item) => item.key === input.name)) return
          focusStop(input.name)
          activate()
        }}
      >
        <text width={2} flexShrink={0} fg={theme.text.formfield.focused}>
          {focused() ? "›" : ""}
        </text>
        {input.children}
      </box>
    )
  }

  const Table = (input: { field: FormTableField }) => {
    const removable = () => input.field.removable === true && !input.field.readOnly
    const kept = () => formTableRows(input.field, store.answers).length
    const [space, setSpace] = createSignal(dimensions().width - 12)
    const shown = (column: FormTableColumn, value: FormValue | undefined) =>
      value === undefined ? "(not set)" : formDisplayValue(column, value, "(none)") || "(empty)"
    const cellWidth = (column: FormTableColumn, row: FormTableRow) => {
      const key = formCellKey(input.field, row.id, column.key)
      const after = stringWidth(shown(column, store.answers[key]))
      return edited().has(key) ? stringWidth(shown(column, row.cells[column.key])) + 3 + after : after
    }
    // Every row lays out its cells from the same widths, so they stay aligned. The widest give way first, and wrap.
    const widths = createMemo(() => {
      const wanted = input.field.columns.map((column) =>
        Math.max(stringWidth(formLabel(column)), ...input.field.rows.map((row) => cellWidth(column, row))),
      )
      const available = Math.max(wanted.length, space() - 2 - (removable() ? 4 : 0) - 2 * (wanted.length - 1))
      const ascending = [...wanted].sort((a, b) => a - b)
      const limit = ascending.reduce(
        (result, width, index) => {
          const share = Math.floor(result.left / (ascending.length - index))
          return width <= share && result.limit === undefined
            ? { left: result.left - width, limit: undefined }
            : { left: result.left, limit: result.limit ?? share }
        },
        { left: available, limit: undefined as number | undefined },
      ).limit
      return wanted.map((width) => Math.max(1, Math.min(width, limit ?? width)))
    })
    const Cells = (cells: { children: (column: FormTableColumn) => JSX.Element }) => (
      <box flexDirection="row" gap={2} flexGrow={1} flexShrink={1}>
        <For each={input.field.columns}>
          {(column, index) => (
            <box width={widths()[index()]} flexShrink={0}>
              {cells.children(column)}
            </box>
          )}
        </For>
      </box>
    )
    return (
      <box
        flexShrink={0}
        onSizeChange={function (this: BoxRenderable) {
          setSpace(this.width)
        }}
      >
        <text paddingLeft={2}>
          <span style={{ fg: theme.text.muted }}>{formLabel(input.field)}:</span>{" "}
          <Show
            when={kept() < input.field.rows.length}
            fallback={
              <span style={{ fg: theme.text.muted }}>
                {input.field.rows.length} {input.field.rows.length === 1 ? "row" : "rows"}
              </span>
            }
          >
            <span style={{ fg: theme.text.formfield.selected }}>
              {kept()} of {input.field.rows.length} rows kept
            </span>
          </Show>
        </text>
        <Show when={input.field.rows.length > 0}>
          <box flexDirection="row" paddingLeft={removable() ? 6 : 2} flexShrink={0}>
            <Cells>{(column) => <text fg={theme.text.muted}>{formLabel(column)}</text>}</Cells>
          </box>
        </Show>
        <For each={input.field.rows}>
          {(row) => {
            const key = formRowKey(input.field, row.id)
            const gone = () => store.answers[key] === false
            const open = () => cells().get(store.open ?? "")
            const content = () => (
              <box flexGrow={1} flexShrink={1}>
                <box flexDirection="row" flexShrink={0}>
                  <Show when={removable()}>
                    <text
                      width={4}
                      flexShrink={0}
                      fg={
                        stop()?.key === key
                          ? theme.text.formfield.focused
                          : gone()
                            ? theme.text.muted
                            : theme.text.formfield.selected
                      }
                      onMouseUp={(event) => {
                        event.stopPropagation()
                        if (renderer.getSelection()?.getSelectedText() || !settle()) return
                        focusStop(key)
                        toggleStop()
                      }}
                    >
                      [{gone() ? " " : "✓"}]
                    </text>
                  </Show>
                  <Cells>
                    {(column) => (
                      <text attributes={gone() ? TextAttributes.STRIKETHROUGH : undefined}>
                        <Value
                          field={column}
                          name={formCellKey(input.field, row.id, column.key)}
                          muted={gone() || input.field.readOnly || column.readOnly}
                        />
                      </text>
                    )}
                  </Cells>
                </box>
                <Show when={open()?.table === input.field && open()?.row.id === row.id}>
                  <box paddingLeft={removable() ? 4 : 0} flexShrink={0}>
                    <text fg={theme.text.formfield.focused}>{formLabel(open()!.field)}:</text>
                    {editor()}
                  </box>
                </Show>
              </box>
            )
            if (formEditable(input.field)) return <Stop name={key}>{content()}</Stop>
            return (
              <box flexDirection="row" flexShrink={0} paddingLeft={2}>
                {content()}
              </box>
            )
          }}
        </For>
      </box>
    )
  }

  const semanticID = () => props.semantics?.id ?? "session.form"
  const Hint = (input: { shortcut: string; label?: string; onSelect?: () => void }) => (
    <text fg={theme.text.base} onMouseUp={() => input.onSelect?.()}>
      {input.shortcut} <span style={{ fg: theme.text.muted }}>{input.label}</span>
    </text>
  )

  const overview = () => (
    <>
      <Show when={message()}>
        <box paddingLeft={2} paddingBottom={1} flexShrink={0}>
          <text fg={theme.text.base}>{message()}</text>
        </box>
      </Show>
      <Show when={proposed().length > 0}>
        <box paddingLeft={2} paddingBottom={1} flexShrink={0}>
          <text fg={theme.text.base}>Approving runs this block. It may call:</text>
          <For each={proposed()}>
            {(item) => (
              <box flexDirection="row" flexShrink={0}>
                <text fg={theme.text.muted} width={2} flexShrink={0}>
                  -
                </text>
                <text fg={theme.text.base} flexShrink={1}>
                  {item.tool}
                  {/* An action is mostly its tool's name with other separators, which says nothing more. */}
                  {item.action === item.tool.replaceAll(".", "_") ? "" : ` (${item.action})`}
                  {item.resources.length > 0 ? `: ${item.resources.join(", ")}` : ""}
                  <span style={{ fg: theme.text.muted }}> · </span>
                  <span
                    style={{
                      fg: item.effect === "asks" || item.effect === "denied" ? theme.text.base : theme.text.muted,
                    }}
                  >
                    {actionEffects[item.effect]}
                  </span>
                  <span style={{ fg: theme.text.muted }}>{item.note ? ` (${item.note})` : ""}</span>
                </text>
              </box>
            )}
          </For>
        </box>
      </Show>
      <For each={visibleFields()}>
        {(item) => {
          if (item.type === "table") return <Table field={item} />
          if (item.type !== "external" && item.readOnly)
            return (
              <text paddingLeft={2} flexShrink={0}>
                <span style={{ fg: theme.text.muted }}>{formLabel(item)}:</span>{" "}
                <Value field={item} name={item.key} muted />
              </text>
            )
          return (
            <Stop name={item.key}>
              <box flexGrow={1} flexShrink={1}>
                <text>
                  <span style={{ fg: stop()?.key === item.key ? theme.text.formfield.focused : theme.text.muted }}>
                    {formLabel(item)}:
                  </span>{" "}
                  <Show when={store.open !== item.key}>
                    {item.type === "external" ? (
                      <span
                        style={{
                          fg:
                            store.answers[item.key] === true
                              ? theme.text.feedback.success.base
                              : theme.text.feedback.error.base,
                        }}
                      >
                        {store.answers[item.key] === true ? "Acknowledged" : "(acknowledgement required)"}
                      </span>
                    ) : (
                      <Value field={item} name={item.key} />
                    )}
                  </Show>
                </text>
                <Show when={store.open === item.key}>{editor()}</Show>
              </box>
            </Stop>
          )
        }}
      </For>
      {props.context}
    </>
  )

  if (card())
    return (
      <box
        id={semanticID()}
        ref={SimulationSemantics.bind(() => ({
          instance: props.id,
          role: "dialog",
          label: props.semantics?.label ?? props.title,
        }))}
        backgroundColor={theme.background.raised.base}
        border={["left"]}
        borderColor={theme.background.action.primary.focused}
        customBorderChars={SplitBorder.customBorderChars}
        maxHeight={Math.max(15, dimensions().height - 6)}
      >
        <box gap={1} paddingLeft={1} paddingRight={1} paddingTop={1} paddingBottom={1} flexShrink={1} minHeight={0}>
          <box paddingLeft={1} flexShrink={0}>
            {props.header ?? (
              <text fg={theme.text.base} attributes={TextAttributes.BOLD}>
                {props.title}
              </text>
            )}
          </box>
          <scrollbox
            ref={(target: ScrollBoxRenderable) => (review = target)}
            flexShrink={1}
            contentOptions={{ minHeight: 0, paddingRight: 1 }}
            scrollAcceleration={scrollAcceleration()}
            verticalScrollbarOptions={{
              trackOptions: {
                backgroundColor: theme.background.raised.base,
                foregroundColor: theme.scrollbar.base,
              },
            }}
          >
            <Show when={stop() ? undefined : action()?.detail} fallback={overview()}>
              {(lines) => (
                <box paddingLeft={2} gap={1} flexShrink={0}>
                  <For each={lines()}>
                    {(line, index) => <text fg={index() === 0 ? theme.text.muted : theme.text.base}>{line}</text>}
                  </For>
                </box>
              )}
            </Show>
          </scrollbox>
          <Show when={edited().size > 0}>
            <box paddingLeft={2} flexShrink={0}>
              <text fg={theme.text.muted} onMouseUp={() => settle() && reset()}>
                {edited().size} edited{confirm() && store.note === undefined ? " · r reset" : ""}
              </text>
            </box>
          </Show>
          <Show when={store.note !== undefined}>
            <box paddingLeft={2} flexShrink={0}>
              <text fg={theme.text.muted}>What should change?</text>
              <textarea
                cursorStyle={cursorStyle()}
                ref={(val: TextareaRenderable) => {
                  textarea = val
                  val.traits = { status: "NOTE" }
                  queueMicrotask(() => {
                    if (val.isDestroyed) return
                    val.gotoLineEnd()
                    setInputTarget(val)
                  })
                }}
                initialValue={store.note}
                placeholder="Type a note"
                placeholderColor={theme.text.muted}
                minHeight={1}
                maxHeight={1}
                textColor={theme.text.base}
                focusedTextColor={theme.text.base}
                cursorColor={theme.text.base}
              />
            </box>
          </Show>
          <Show when={store.error}>
            <box paddingLeft={2} flexShrink={0}>
              <text fg={theme.text.feedback.error.base}>{store.error}</text>
            </box>
          </Show>
        </box>
        <box
          flexDirection="row"
          flexWrap="wrap"
          flexShrink={0}
          columnGap={1}
          paddingTop={1}
          paddingLeft={2}
          paddingRight={3}
          paddingBottom={1}
          backgroundColor={theme.decrease(theme.background.raised.base)}
          justifyContent="space-between"
        >
          <box
            id={`${semanticID()}.actions`}
            ref={SimulationSemantics.bind(() => ({ instance: props.id, role: "listbox", label: "Actions" }))}
            flexDirection="row"
            gap={1}
            flexShrink={0}
          >
            <For each={actions()}>
              {(item) => {
                const focused = () => confirm() && store.note === undefined && !stop() && action()?.id === item.id
                return (
                  <box
                    id={`${semanticID()}.action.${item.id}`}
                    ref={SimulationSemantics.bind(() => ({
                      instance: props.id,
                      role: "option",
                      label: item.label,
                      focused: focused(),
                      selected: focused(),
                      disabled: false,
                    }))}
                    paddingLeft={1}
                    paddingRight={1}
                    backgroundColor={
                      focused() ? theme.background.action.primary.focused : theme.background.action.primary.base
                    }
                    onMouseUp={() => {
                      if (renderer.getSelection()?.getSelectedText() || !settle()) return
                      setStore({ focus: undefined, action: item.id })
                      runAction()
                    }}
                  >
                    <text fg={focused() ? theme.text.action.primary.focused : theme.text.action.primary.base}>
                      {item.label}
                    </text>
                  </box>
                )
              }}
            </For>
          </box>
          <box flexDirection="row" gap={2} flexShrink={0}>
            <Show when={confirm() && store.note === undefined && stops().length > 0}>
              <Hint shortcut="↑↓" label="move" />
              <Hint shortcut="tab" label={stop() ? "actions" : "fields"} />
            </Show>
            <Show when={sibling(1)}>
              <Hint shortcut="tab" label="next" />
            </Show>
            <Show when={!confirm() && multi() && !store.editing}>
              <Hint shortcut="space" label="toggle" />
            </Show>
            <Show when={confirm() && removableStop()}>
              <Hint shortcut="space" label={removed(removableStop()!) ? "restore" : "remove"} />
            </Show>
            <Hint shortcut="enter" label={actionLabel()} />
            <Show when={confirm() && store.note === undefined && !stop()}>
              <Show when={props.onSendBack}>
                <Hint shortcut="n" label="note" onSelect={openNote} />
              </Show>
              <Show when={props.onInspectCode}>
                <Hint shortcut="c" label={inspectLabel()} onSelect={() => props.onInspectCode?.()} />
              </Show>
            </Show>
            <Hint
              shortcut="esc"
              label={confirm() && store.note === undefined ? (props.cancelLabel ?? "Dismiss").toLowerCase() : "back"}
            />
          </box>
        </box>
      </box>
    )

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
                  isTab() ? theme.text.base : tabHover() === index() ? theme.text.formfield.focused : theme.text.muted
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

        {editor()}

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
                              fg: acknowledged() ? theme.text.feedback.success.base : theme.text.feedback.error.base,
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
