/** Keep stream events ordered. A failed write invalidates the rest of the turn, including its ACP cursor. */
export function orderedWrites() {
  const failure = new AbortController()
  let pending = Promise.resolve()
  return {
    signal: failure.signal,
    enqueue(write: () => Promise<unknown>) {
      pending = pending.then(async () => {
        await write()
      })
      void pending.catch((cause) => failure.abort(cause))
    },
    drain: () => pending,
  }
}
