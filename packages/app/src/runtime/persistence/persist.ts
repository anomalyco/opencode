import type { AsyncStorage, PersistenceSyncAPI, SyncStorage } from "@solid-primitives/storage"
import { batch, createMemo, createSignal, getOwner, onCleanup, untrack, useTransition } from "solid-js"
import { reconcile, type SetStoreFunction, type Store } from "solid-js/store"
import {
  createPersistStoreState,
  isPersistReady,
  needsPersistFlush,
  transitionPersistStore,
  type PersistStoreEffect,
  type PersistStoreEvent,
} from "./persist-machine"

const persistSaveDelay = 100

const pending = new Set<() => void>()

// True while a transition waits on pending work; its signal and tracked store writes stay hidden until it commits.
const [transitionPending] = useTransition()

const EDITED: PersistStoreEvent = Object.freeze({ type: "edited", baseline: undefined })

/** Serialize and write every store with unsaved changes now. */
export function flushPersisted() {
  for (const save of [...pending]) save()
}

// Covers synchronous web storage. Desktop registers its own pagehide handling earlier than this
// module loads, so its shutdown path calls flushPersisted() itself before flushing namespaces.
if (typeof document !== "undefined") {
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") flushPersisted()
  })
  window.addEventListener("pagehide", flushPersisted)
}

// A store whose serialized form is written to storage on a schedule instead of on every setter
// call. The setter only marks the store dirty; serialization happens once per save window, once
// per owner cleanup, and when the page hides. Mirrors VS Code's Memento. The lifecycle is the
// pure machine in persist-machine.ts; this driver owns the timer, storage calls and broadcasts.
export function persistStore<T extends object>(input: {
  store: Store<T>
  setStore: SetStoreFunction<T>
  name: string
  /** A sync `setItem` that returns `false`, or an async one that rejects, marks the write failed. */
  storage: SyncStorage | AsyncStorage
  serialize: (value: T) => string
  deserialize: (raw: string) => T
  sync?: PersistenceSyncAPI
  delay?: number
  /** Replaces `storage.setItem` for stores whose storage can take the value itself; rejects when it fails. */
  write?: (value: T, serialized: string) => Promise<void>
}) {
  const delay = input.delay ?? persistSaveDelay
  const init = input.storage.getItem(input.name)
  const initial = createPersistStoreState(init instanceof Promise ? { async: true } : { raw: init })
  // The machine reads and advances this plain value. A signal set inside a Solid transition stays forked until the
  // transition commits, so a save timer reading it outside would see a stale state and never write the edit.
  let current = initial.state
  // Mirrors `current` for reactive readers only.
  const [persistState, setPersistState] = createSignal(initial.state)
  let timer: ReturnType<typeof setTimeout> | undefined

  const stopSave = () => {
    clearTimeout(timer)
    timer = undefined
    pending.delete(flush)
  }

  const dispatch = (event: PersistStoreEvent) => {
    const prev = current
    const next = transitionPersistStore(prev, event)

    if (next.state === prev && next.effects.length === 0) return
    current = next.state

    // The state is set before effects run so a write that fails synchronously transitions from it.
    batch(() => {
      setPersistState(next.state)
      next.effects.forEach(run)
    })
  }

  const run = (effect: PersistStoreEffect) => {
    if (effect.type === "hydrate") return input.setStore(reconcile(input.deserialize(effect.raw)))

    if (effect.type === "schedule-save") {
      pending.add(flush)
      timer ??= setTimeout(save, delay)

      return
    }

    input.sync?.[1](input.name, effect.serialized)
    const failed = () => dispatch({ type: "write.failed", attempted: effect.serialized, fallback: effect.fallback })

    // A sync localStorage view returns `false` when the value could not be stored.
    const result: unknown = input.write
      ? input.write(input.store, effect.serialized)
      : input.storage.setItem(input.name, effect.serialized)

    if (result === false) return failed()

    if (result instanceof Promise) {
      result.catch((error) => {
        console.error(`[persistence] write failed for ${input.name}`, error)
        failed()
      })
    }
  }

  // A save while a transition is pending would serialize the store as it was before that transition's edits, so the
  // scheduled save waits for the commit. Forced flushes (page hide, disposal) still write what is committed.
  // A forced flush during a transition reschedules this save (see `flush`).
  const save = () => {
    if (untrack(transitionPending)) {
      timer = setTimeout(save, delay)

      return
    }

    flush()
  }

  const flush = () => {
    stopSave()

    if (!needsPersistFlush(current)) return
    dispatch({ type: "flushed", serialized: untrack(() => input.serialize(input.store)) })

    // A forced flush during a pending transition wrote the store without that transition's edits, so it stays
    // dirty and the scheduled save writes them once the transition commits.
    if (current.status === "clean" && untrack(transitionPending)) dispatch(EDITED)
  }

  // SAFETY: Solid's setter overloads are too deep to spread generically; the wrapper only forwards its arguments.
  // oxlint-disable-next-line anti-slop/no-chained-type-assertions -- see SAFETY above
  const apply = input.setStore as unknown as (...values: unknown[]) => void

  // SAFETY: forwards every argument to the setter typed above, so it accepts exactly what `SetStoreFunction` does.
  // oxlint-disable-next-line anti-slop/no-chained-type-assertions -- see SAFETY above
  const setStore = ((...values: unknown[]) => {
    // The first edit while loading records what the store held, so a save can tell a no-op edit apart.
    const baseline =
      current.status === "hydrating" && !current.edit ? untrack(() => input.serialize(input.store)) : undefined

    apply(...values)

    dispatch(baseline === undefined ? EDITED : { type: "edited", baseline })
  }) as unknown as SetStoreFunction<T>

  initial.effects.forEach(run)

  if (init instanceof Promise) {
    void init.then(
      (raw) => dispatch({ type: "init.resolved", raw }),
      () => dispatch({ type: "init.failed" }),
    )
  }

  input.sync?.[0]((data) => {
    if (data.key !== input.name || !sameOrigin(data.url)) return

    if (!data.newValue) return
    dispatch({ type: "remote.received", raw: data.newValue })
  })

  if (getOwner()) {
    onCleanup(() => {
      const serialized = needsPersistFlush(current) ? untrack(() => input.serialize(input.store)) : undefined

      stopSave()
      dispatch({ type: "disposed", serialized })
    })
  }

  // A memo, so readers rerun only when readiness changes, not on every edit and save.
  const ready = createMemo(() => isPersistReady(persistState()))

  return { setStore, init, flush, state: () => current, ready }
}

function sameOrigin(url: string | undefined) {
  if (!url || typeof location === "undefined") return true

  if (!location.origin || location.origin === "null") return url === location.href

  try {
    return new URL(url, location.href).origin === location.origin
  } catch {
    return false
  }
}
