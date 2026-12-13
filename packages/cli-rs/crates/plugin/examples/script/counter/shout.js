// @ts-check
// The `shout` fence: each line of the block in capitals, bold. A module of its own, which `init.js` imports.
/** @import { Fence, Fenced, Read } from "opencode:plugin" */

/**
 * @param {Read} _read
 * @param {Fence} fence
 * @returns {Fenced}
 */
export default function shout(_read, fence) {
  const lines = fence.code
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => [{ text: line.toUpperCase(), bold: true }])
  return { type: "lines", lines }
}
