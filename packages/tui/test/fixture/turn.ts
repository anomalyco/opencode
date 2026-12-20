// Waits for state the test can read but not await. It checks again after each full turn of the event loop
// (`setImmediate`, which stays real under `jest.useFakeTimers()`), with no wall-clock deadline that a loaded runner
// can miss. A condition that never holds hangs until the test timeout, which names the test.
export const turn = () => new Promise<void>((resolve) => setImmediate(resolve))

export async function until(check: () => boolean | Promise<boolean>) {
  while (!(await check())) await turn()
}
