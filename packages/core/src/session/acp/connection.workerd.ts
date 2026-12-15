import type { Connect } from "./connection.js"

// workerd cannot spawn local ACP processes, and the Antigravity plugin skips itself there.
export const connect: Connect = async () => {
  throw new Error("ACP connections are unavailable on the workerd runtime")
}
