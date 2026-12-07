import type { Data } from "@opencode/client/solid"
import type { SessionMessageUser } from "@opencode/client/promise"
import type { Accessor } from "solid-js"
import type { ModelSelection } from "@/providers/models/selection"
import type { ServerSDK } from "@/runtime/server/client"
import type { SessionMessageHandoff } from "@/session/handoff"
import type { ComposerStateTarget } from "./submission-state"
import type { ComposerModelLabel } from "./model-label"
import type { ModelBadge } from "@/usage/limits"

export type ComposerControls = {
  agents: {
    available: { name: string; hidden?: boolean; mode: string }[]
    options: string[]
    current: string
    visible: boolean
    select: (name: string | undefined) => void
  }
  model: {
    selection: ModelSelection
    providerName?: string
    label?: ComposerModelLabel
    paid: boolean
    /** What the model trigger says about the selected model's limits. */
    badge?: ModelBadge
    loading: boolean
    /** While loading, the expected model's names from a catalog already loaded for another Location. */
    preview?: {
      provider?: string
      model: string
      label?: ComposerModelLabel
      badge?: ModelBadge
      variant: string
      variants: string[]
    }
  }
}

export type ComposerSelection = {
  agent: string
  model: { providerID: string; modelID: string }
  variant?: string
}

export type ComposerDelivery = "steer" | "queue"

/** What the prompt queue announces: a prompt added, sent next, removed, returned to the composer, or changed. */
export type QueueStatus = "queued" | "steered" | "queueRemoved" | "queueRestored" | "queueUpdated"

// Contract between the composer and the session prompt queue. The session
// owns the queue (pending inbox items); the composer only asks which delivery
// a submit should use and delegates edit confirmation while a queued prompt
// is loaded in the editor.
export type ComposerQueue = {
  count: Accessor<number>
  undoing: Accessor<boolean>
  // Delivery a plain submit uses right now.
  delivery: Accessor<ComposerDelivery>
  // Delivery offered on Mod+Enter and the toolbar hint button; undefined hides the hint.
  alternate: Accessor<ComposerDelivery | undefined>
  // Inbox ID of the queued prompt currently loaded in the composer for editing.
  editing: Accessor<string | undefined>
  confirmEdit: (delivery: ComposerDelivery) => void
  cancelEdit: () => void
  // Loads the first queued prompt into the composer. Returns false when the queue is empty.
  editFirst: () => boolean
  // Moves an admitted follow-up ahead of the queued prompts, using the queue's serialized reorder.
  first: (inboxID: string) => void
  // Steers the next prompt only while the queue is idle; never skips a busy first row.
  steerFirst: () => void
}

export type ComposerSession = {
  id: string
  directory: string
  // The timeline's optimistic prompt: shown on `set` (or `hold` while the send waits for the Location's agents and models),
  // held after `settle` until its admission echo, removed on `clear`.
  handoff: {
    set: (handoff: SessionMessageHandoff) => void
    hold: (handoff: SessionMessageHandoff) => void
    settle: (messageID: string) => void
    clear: (messageID: string) => void
  }
  api: {
    command: (
      input: Parameters<ServerSDK["api"]["session"]["command"]>[0],
    ) => ReturnType<ServerSDK["api"]["session"]["command"]>
    shell: (
      input: Parameters<ServerSDK["api"]["session"]["shell"]>[0],
    ) => ReturnType<ServerSDK["api"]["session"]["shell"]>
    switchAgent: (
      input: Parameters<ServerSDK["api"]["session"]["switchAgent"]>[0],
    ) => ReturnType<ServerSDK["api"]["session"]["switchAgent"]>
    switchModel: (
      input: Parameters<ServerSDK["api"]["session"]["switchModel"]>[0],
    ) => ReturnType<ServerSDK["api"]["session"]["switchModel"]>
    revert: {
      commit: (
        input: Parameters<ServerSDK["api"]["session"]["revert"]["commit"]>[0],
      ) => ReturnType<ServerSDK["api"]["session"]["revert"]["commit"]>
    }
  }
  file: {
    list: (
      input: Parameters<ServerSDK["api"]["file"]["list"]>[0],
    ) => Promise<{ data: readonly { path: string }[] }>
  }
  data: {
    location: { command: Pick<Data["location"]["command"], "list"> }
    session: {
      prompt: (input: Parameters<Data["session"]["prompt"]>[0]) => ReturnType<Data["session"]["prompt"]>
      // Runs a request in the session's send chain, after the sends made before it have settled.
      sequence: Data["session"]["sequence"]
      setStatus: Data["session"]["setStatus"]
      // Records an accepted user send so the desktop list promotes the session immediately.
      acceptSend: (sessionID: string) => void
    }
  }
  current: Accessor<
    | {
        agent?: string
        model?: { id: string; providerID: string; variant?: string }
        revert?: { messageID: string }
      }
    | undefined
  >
  admitted: (messageID: string) => boolean
  // Moves the run's blocking work to the background once a steer is admitted; undefined for another session.
  background?: () => { move: () => Promise<void> } | undefined
}

type ComposerAdapterBase = {
  state: ComposerStateTarget
  ready: Accessor<boolean>
  controls: Accessor<ComposerControls>
  working: Accessor<boolean>
  beforeSubmit?: () => void
  submitted: () => void
}

export type ActiveComposerAdapter = ComposerAdapterBase & {
  kind: "active-session"
  session: () => ComposerSession
  interrupt: () => Promise<void>
  setEditor: (element: HTMLDivElement) => void
}

// The first prompt's draft while its new Session starts. `retarget` moves the draft into the promoted Session's
// composer; `target` reads the composer that owns it now.
export type ComposerSubmissionHandle = {
  target: () => ComposerStateTarget
  retarget: (next: ComposerStateTarget, options?: { preserveDraft?: boolean }) => void
}

export type NewSessionComposerAdapter = ComposerAdapterBase & {
  kind: "new-session"
  start: (
    selection: ComposerSelection,
    submission: ComposerSubmissionHandle,
    message: SessionMessageUser,
  ) => Promise<{ session: ComposerSession; cleanupReady: Promise<void>; complete?: () => Promise<void> } | undefined>
}

export type ComposerAdapter = ActiveComposerAdapter | NewSessionComposerAdapter
