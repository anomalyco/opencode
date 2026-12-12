import type { EnvSecretScope } from "@opencode/client/promise"
import { createStore } from "solid-js/store"

export type AttachedSecret = {
  readonly name: string
  readonly scope: EnvSecretScope
  readonly projectID?: string
}

export type InlineSecretDraft = {
  readonly mode: "add" | "rotate"
  readonly name: string
  readonly scope?: EnvSecretScope
  readonly projectID?: string
}

type ScopedEntry = {
  draft?: InlineSecretDraft
  attached: AttachedSecret[]
}

const emptyAttached: readonly AttachedSecret[] = []

const [store, setStore] = createStore<Record<string, ScopedEntry>>({})

export function secretScopeKey(sessionID: string | undefined, directory: string) {
  return sessionID ? `session:${sessionID}` : `dir:${directory}`
}

export const composerSecrets = {
  draft(scopeKey: string) {
    return store[scopeKey]?.draft
  },
  attached(scopeKey: string): readonly AttachedSecret[] {
    return store[scopeKey]?.attached ?? emptyAttached
  },
  open(
    scopeKey: string,
    input: { mode?: "add" | "rotate"; name?: string; scope?: EnvSecretScope; projectID?: string } = {},
  ) {
    const next: InlineSecretDraft = {
      mode: input.mode ?? "add",
      name: input.name ?? "",
      scope: input.scope,
      projectID: input.projectID,
    }

    setStore(scopeKey, {
      draft: next,
      attached: store[scopeKey]?.attached ?? [],
    })
  },
  close(scopeKey: string) {
    if (!store[scopeKey]) return
    setStore(scopeKey, "draft", undefined)
  },
  attach(scopeKey: string, secret: AttachedSecret) {
    const current = store[scopeKey]?.attached ?? []
    const rest = current.filter((item) => item.name !== secret.name)
    setStore(scopeKey, {
      draft: store[scopeKey]?.draft,
      attached: [...rest, secret],
    })
  },
  detach(scopeKey: string, name: string) {
    const current = store[scopeKey]?.attached

    if (!current) return
    setStore(
      scopeKey,
      "attached",
      current.filter((item) => item.name !== name),
    )
  },
  restore(scopeKey: string, items: readonly AttachedSecret[]) {
    if (items.length === 0) return
    setStore(scopeKey, {
      draft: store[scopeKey]?.draft,
      attached: [...items],
    })
  },
  clearAttached(scopeKey: string) {
    if (!store[scopeKey]) return
    setStore(scopeKey, "attached", [])
  },
  reset() {
    for (const key of Object.keys(store)) {
      setStore(key, { draft: undefined, attached: [] })
    }
  },
}
