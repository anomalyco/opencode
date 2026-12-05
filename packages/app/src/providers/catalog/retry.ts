import { ClientError, isLocationNotFoundError, isServiceUnavailableError } from "@opencode/client"

const firstDelayMs = 500

const maxDelayMs = 5_000

// A read the request queue aborted at its headers deadline, a network failure, or a server fault is worth another
// read; a missing Location is not.
// SAFETY: a rejection's reason is unknown by contract; this is the boundary that classifies it.
// oxlint-disable-next-line anti-slop/no-unknown-parameters -- see SAFETY above
export function isRetryableCatalogError(error: unknown) {
  if (isLocationNotFoundError(error)) return false

  if (isServiceUnavailableError(error)) return true

  if (error instanceof ClientError) {
    if (error.reason === "Transport") return true

    if (error.reason !== "UnexpectedStatus") return false

    // SAFETY: the client sets an UnexpectedStatus cause to `{ status: response.status }`.
    const cause = error.cause as { status: number }

    return cause.status >= 500
  }

  if (!(error instanceof Error)) return false

  if (error.name === "TimeoutError" || error instanceof TypeError) return true

  return /network|fetch|econnreset|econnrefused|enotfound|etimedout/i.test(error.message)
}

/**
 * Keeps loading a catalog after a transient failure, backing off from 500 ms up to 5 s. The request queue aborts a
 * read that waits 60 s for response headers, so a server that was unreachable then answers must load its catalog
 * again without a reconnect. The data layer drops a failed read from its sync state, so every attempt starts a fresh
 * request. The returned cleanup stops the retries on unmount or connection loss.
 */
export function retryCatalog(input: { load: () => Promise<void>; connected: () => boolean }) {
  let cancelled = false
  let timer: ReturnType<typeof setTimeout> | undefined
  let delay = firstDelayMs

  const attempt = async () => {
    try {
      await input.load()
    } catch (error) {
      if (cancelled || !input.connected() || !isRetryableCatalogError(error)) return

      timer = setTimeout(() => {
        timer = undefined

        if (cancelled || !input.connected()) return

        delay = Math.min(delay * 2, maxDelayMs)
        void attempt()
      }, delay)
    }
  }

  void attempt()

  return () => {
    cancelled = true
    clearTimeout(timer)
  }
}
