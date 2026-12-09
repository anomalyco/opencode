/**
 * `AbortSignal.any`, on every browser the web app still serves.
 *
 * `AbortSignal.any` landed in Chrome 116 / Safari 17.4 / Firefox 124. Browsers
 * without it include every browser on an iPhone stuck on iOS 16 or 17.0-17.3
 * (all WebKit) and Chrome 109, the last Chrome for Windows 7 and 8.1. There the
 * bare call is a synchronous `TypeError`: the workspace's sign-in check failed
 * on every load on those iPhones (2026-10-17/18), and the run stream, device
 * panels, downloads and attachment checks failed the same way. Use this in any
 * code that can run in a browser; the fallback aborts with the first signal's
 * reason, as `any` does.
 */
export function anySignal(signals: AbortSignal[]): AbortSignal {
  if (typeof AbortSignal.any === 'function') return AbortSignal.any(signals)
  const controller = new AbortController()
  const stop = () => {
    for (const signal of signals) signal.removeEventListener('abort', abort)
  }
  function abort(this: AbortSignal) {
    stop()
    controller.abort(this.reason)
  }
  for (const signal of signals) {
    if (signal.aborted) {
      stop()
      controller.abort(signal.reason)
      break
    }
    signal.addEventListener('abort', abort)
  }
  return controller.signal
}
