import type { EnvSecretScope } from "@opencode/client/promise"
import { createSignal } from "solid-js"

export type AttachedSecret = {
  readonly name: string
  readonly scope: EnvSecretScope
  readonly projectID?: string
}

export type InlineSecretDraft = {
  readonly mode: "add" | "rotate"
  readonly name: string
  readonly scope?: EnvSecretScope
}

const [draft, setDraft] = createSignal<InlineSecretDraft | undefined>(undefined)

const [attached, setAttached] = createSignal<AttachedSecret[]>([])

export const composerSecrets = {
  draft,
  attached,
  open(input: { mode?: "add" | "rotate"; name?: string; scope?: EnvSecretScope } = {}) {
    const next: InlineSecretDraft = input.scope
      ? { mode: input.mode ?? "add", name: input.name ?? "", scope: input.scope }
      : { mode: input.mode ?? "add", name: input.name ?? "" }

    setDraft(next)
  },
  close() {
    setDraft(undefined)
  },
  attach(secret: AttachedSecret) {
    setAttached((current) => {
      const rest = current.filter((item) => item.name !== secret.name)

      return [...rest, secret]
    })
  },
  detach(name: string) {
    setAttached((current) => current.filter((item) => item.name !== name))
  },
  clearAttached() {
    setAttached([])
  },
}