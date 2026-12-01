import {
  COPY_FEEDBACK_MS,
  COPY_TIMEOUT_MS,
  INITIAL_COPY_STATE,
  selectCopied,
  transitionCopy,
  type CopyEffect,
  type CopyEvent,
  type CopyState,
  type CopyTransition,
} from "../hooks/copy-machine"

export const TEXT_FIELD_COPIED_MS = COPY_FEEDBACK_MS

export const TEXT_FIELD_COPY_TIMEOUT_MS = COPY_TIMEOUT_MS

export type TextFieldCopyKind = "clipboard" | "link"

export type TextFieldCopyState = CopyState

export type TextFieldCopyEvent = CopyEvent

export type TextFieldCopyEffect = CopyEffect

export type TextFieldCopyTransition = CopyTransition

export const INITIAL_TEXT_FIELD_COPY_STATE = INITIAL_COPY_STATE

export const transitionTextFieldCopy = transitionCopy

export const selectTextFieldCopied = selectCopied

export function selectTextFieldCopyLabelKey(state: TextFieldCopyState, kind: TextFieldCopyKind | undefined) {
  if (selectTextFieldCopied(state)) return "ui.textField.copied"

  if (kind === "link") return "ui.textField.copyLink"

  return "ui.textField.copyToClipboard"
}

export function selectTextFieldCopyIcon(state: TextFieldCopyState, kind: TextFieldCopyKind | undefined) {
  if (selectTextFieldCopied(state)) return "check"

  if (kind === "link") return "link"

  return "copy"
}
