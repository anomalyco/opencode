export * as Identifier from "./identifier.js"

const length = 26
const chars = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
let lastTimestamp = 0
let counter = 0

export function ascending() {
  return create(false)
}

export function descending() {
  return create(true)
}

export function create(descending: boolean, timestamp = Date.now()) {
  // Never move backwards: a claimed millisecond (below) or a clock step back
  // must not let later IDs sort before ones already issued.
  if (timestamp < lastTimestamp) timestamp = lastTimestamp
  if (timestamp !== lastTimestamp) {
    lastTimestamp = timestamp
    counter = 0
  }
  counter++
  if (counter >= 0x1000) {
    // The counter shares its encoding with the low bits of the timestamp, so
    // overflowing it would sort these IDs after the next millisecond's.
    // Claim the next millisecond instead; this ID is its first.
    lastTimestamp = timestamp + 1
    timestamp = lastTimestamp
    counter = 1
  }

  const current = BigInt(timestamp) * 0x1000n + BigInt(counter)
  const value = descending ? ~current : current
  const time = Array.from({ length: 6 }, (_, index) =>
    Number((value >> BigInt(40 - 8 * index)) & 0xffn)
      .toString(16)
      .padStart(2, "0"),
  ).join("")
  const bytes = crypto.getRandomValues(new Uint8Array(length - 12))
  return time + Array.from(bytes, (byte) => chars[byte % 62]).join("")
}
