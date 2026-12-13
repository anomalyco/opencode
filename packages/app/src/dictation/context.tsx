import type { ModelListOutput } from "@opencode/client/promise"
import { bytesToBase64 } from "@opencode/util/base64"
import { Schema } from "effect"
import { createEffect, createMemo, createSignal, onCleanup, untrack, type Accessor } from "solid-js"
import type { ComposerEditorModel } from "@/composer/editor/interaction"
import { useLanguage } from "@/runtime/i18n/language"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { Persistence } from "@/runtime/persistence/schema"
import { useServerSDK } from "@/runtime/server/client"
import { showToast } from "@/shell/notifications/toast"
import { useWorkspaceLocation } from "@/workspaces/location"
import { IDLE, transition, type DictationEvent, type DictationState } from "./machine"

type TranscriptionModel = ModelListOutput["data"][number]

const MAX_RECORDING_MS = 120_000

const LANGUAGES = ["auto", "id", "en"] as const

const Preferences = Persistence.struct({
  providerID: Schema.optional(Schema.String),
  modelID: Schema.optional(Schema.String),
  language: Schema.optional(Schema.String),
})

export type DictationController = {
  readonly state: Accessor<DictationState>
  readonly models: Accessor<readonly TranscriptionModel[]>
  readonly selected: Accessor<TranscriptionModel | undefined>
  readonly language: Accessor<string>
  readonly languages: readonly (typeof LANGUAGES)[number][]
  selectModel(model: TranscriptionModel): void
  selectLanguage(language: (typeof LANGUAGES)[number]): void
  start(): void
  stop(): void
  cancel(): void
}

export function createDictation(input: { controller: ComposerEditorModel }): DictationController {
  const location = useWorkspaceLocation()
  const sdk = useServerSDK()
  const language = useLanguage()
  const [preference, setPreference] = persisted(Persist.global("dictation"), Preferences, {})
  const [models, setModels] = createSignal<readonly TranscriptionModel[]>([])

  // The composer's model catalog only syncs chat models; transcription models come from their own query.
  createEffect(() => {
    const directory = location().directory

    if (sdk.connection.status() !== "connected") return

    const controller = new AbortController()
    onCleanup(() => controller.abort())

    void sdk.api.model.list({ types: ["transcription"], location: { directory } }, { signal: controller.signal }).then(
      (result) =>
        setModels(
          result.data
            .filter((model) => model.type === "transcription" && model.enabled)
            .sort((a, b) => a.name.localeCompare(b.name)),
        ),
      () => {
        if (!controller.signal.aborted) setModels([])
      },
    )
  })

  const selected = createMemo(() => {
    const list = models()

    return (
      list.find((model) => model.providerID === preference.providerID && model.id === preference.modelID) ?? list[0]
    )
  })

  const [state, setState] = createSignal<DictationState>(IDLE)
  let attempt = 0
  let recorder: MediaRecorder | undefined
  let stream: MediaStream | undefined
  let chunks: Blob[] = []
  let timer: ReturnType<typeof setTimeout> | undefined
  let request: AbortController | undefined

  const dispatch = (event: DictationEvent) => {
    setState((previous) => transition(previous, event))
  }

  const toast = (title: string, description?: string) =>
    showToast({ variant: "error", title: language.t(title), description })

  const clear = () => {
    clearTimeout(timer)
    timer = undefined
  }

  const stopStream = () => {
    stream?.getTracks().forEach((track) => track.stop())
    stream = undefined
  }

  const stopRecorder = () => {
    if (recorder && recorder.state !== "inactive") recorder.stop()
  }

  const cancel = () => {
    dispatch({ type: "cancel" })
    clear()
    stopRecorder()
    stopStream()
    request?.abort()
    request = undefined
    chunks = []
    recorder = undefined
  }

  onCleanup(cancel)

  const fail = (id: number, message: string) => {
    if (untrack(state).status === "idle") return
    dispatch({ type: "failed", attempt: id })
    clear()
    stopRecorder()
    stopStream()
    recorder = undefined
    chunks = []
    request = undefined
    toast("dictation.failed.title", message)
  }

  const transcribe = async (id: number, audio: Blob, mime: string) => {
    const current = untrack(state)

    if (current.status !== "transcribing" || current.attempt !== id) return

    const model = selected()

    if (!model) {
      fail(id, language.t("dictation.noModel.description"))

      return
    }

    const controller = new AbortController()
    request = controller

    const spoken = preference.language && preference.language !== "auto" ? preference.language : undefined

    const body = {
      model: { id: model.id, providerID: model.providerID },
      audio: {
        data: bytesToBase64(new Uint8Array(await audio.arrayBuffer())),
        mime,
        name: `dictation.${extension(mime)}`,
      },
    }

    const result = await sdk.api.experimental.generate
      .transcription(spoken === undefined ? body : { ...body, language: spoken }, { signal: controller.signal })
      .catch((cause: unknown) => {
        if (controller.signal.aborted) return
        fail(id, cause instanceof Error ? cause.message : String(cause))

        return
      })
      .finally(() => {
        if (request === controller) request = undefined
      })

    if (!result) return
    const settled = untrack(state)

    if (settled.status !== "transcribing" || settled.attempt !== id) return

    const text = result.text.trim()

    if (text) input.controller.insertText(text + " ")
    dispatch({ type: "transcribed", attempt: id })
  }

  const finish = (id: number, active: MediaRecorder) => {
    const mime = (active.mimeType || "audio/webm").split(";")[0] ?? "audio/webm"
    const audio = new Blob(chunks, { type: mime })

    chunks = []
    stopStream()
    recorder = undefined

    const current = untrack(state)

    if (current.status !== "transcribing" || current.attempt !== id) return
    void transcribe(id, audio, mime)
  }

  const start = () => {
    if (untrack(state).status !== "idle") return

    if (!selected()) {
      toast("dictation.noModel.title", language.t("dictation.noModel.description"))

      return
    }

    if (!window.isSecureContext || !navigator.mediaDevices?.getUserMedia) {
      toast("dictation.insecure.title", language.t("dictation.insecure.description"))

      return
    }

    if (typeof MediaRecorder === "undefined") {
      toast("dictation.failed.title", language.t("dictation.unsupported.description"))

      return
    }

    const id = ++attempt
    dispatch({ type: "start", attempt: id })

    void navigator.mediaDevices.getUserMedia({ audio: true }).then(
      (media) => {
        const current = untrack(state)

        if (current.status !== "requesting" || current.attempt !== id) {
          media.getTracks().forEach((track) => track.stop())

          return
        }

        stream = media
        const mime = supportedMime()
        const active = new MediaRecorder(media, mime ? { mimeType: mime } : undefined)
        recorder = active
        chunks = []
        active.ondataavailable = (event) => {
          if (event.data.size > 0) chunks.push(event.data)
        }

        active.onerror = () => fail(id, language.t("dictation.failed.description"))
        active.onstop = () => finish(id, active)
        active.start()
        dispatch({ type: "recording.started", attempt: id })
        timer = setTimeout(() => {
          const current = untrack(state)

          if (current.status === "recording" && current.attempt === id) stop()
        }, MAX_RECORDING_MS)
      },
      (cause: unknown) => {
        const current = untrack(state)

        if (current.status !== "requesting" || current.attempt !== id) return
        dispatch({ type: "failed", attempt: id })
        stopStream()
        toast(
          cause instanceof DOMException && cause.name === "NotAllowedError"
            ? "dictation.microphone.title"
            : cause instanceof DOMException && cause.name === "NotFoundError"
              ? "dictation.microphone.notFound"
              : "dictation.failed.title",
          cause instanceof Error ? cause.message : undefined,
        )
      },
    )
  }

  const stop = () => {
    const current = untrack(state)

    if (current.status !== "recording") return
    clear()
    dispatch({ type: "stop", attempt: current.attempt })
    stopRecorder()
  }

  return {
    state,
    models,
    selected,
    language: () => preference.language ?? "auto",
    languages: LANGUAGES,
    selectModel: (model) => setPreference({ providerID: model.providerID, modelID: model.id }),
    selectLanguage: (value) => setPreference("language", value),
    start,
    stop,
    cancel,
  }
}

function supportedMime() {
  const candidates = ["audio/webm;codecs=opus", "audio/webm", "audio/mp4", "audio/ogg;codecs=opus"]

  return candidates.find((type) => !MediaRecorder.isTypeSupported || MediaRecorder.isTypeSupported(type))
}

function extension(mime: string) {
  if (mime === "audio/mp4") return "mp4"

  if (mime === "audio/ogg") return "ogg"

  return "webm"
}
