// Fake servers and client reads settle through promises, so a wait checks again after each full turn of the event
// loop. `setImmediate` stays real under `jest.useFakeTimers()`. A condition that never holds hangs until the test
// timeout, which names the test; there is no wall-clock deadline to race a loaded runner.
export const turn = () => new Promise<void>((resolve) => setImmediate(resolve))

export async function until(check: () => boolean) {
  while (!check()) await turn()
}
