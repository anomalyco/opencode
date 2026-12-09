/**
 * The fields of a tool call's JSON arguments while the model is still writing
 * them, for display only. A string value still being written is kept as far
 * as it goes, so a file's content grows on screen; a key or number still being
 * written is left out until it completes. Never run a tool on the result: the
 * call's finished arguments are the only input.
 */
export function parsePartialToolInput(
  text: string,
): Record<string, unknown> | undefined {
  const stack: ('{' | '[')[] = []
  // The longest prefix that closes into valid JSON, with the stack at that point.
  let safeEnd = 0
  let safeStack: ('{' | '[')[] = []
  let inString = false
  let stringIsValue = false
  let escapeAt = -1
  // The last structural character outside a string, which says whether the
  // next string is an object key.
  let previous = ''

  const markSafe = (end: number) => {
    safeEnd = end
    safeStack = [...stack]
  }

  for (let i = 0; i < text.length; i++) {
    const char = text[i]!
    if (inString) {
      if (escapeAt >= 0) {
        // A \uXXXX escape spans four more characters.
        if (text[escapeAt + 1] === 'u' && i - escapeAt < 5) continue
        escapeAt = -1
      } else if (char === '\\') {
        escapeAt = i
      } else if (char === '"') {
        inString = false
        previous = '"'
        if (stringIsValue) markSafe(i + 1)
      }
      continue
    }
    if (char === '"') {
      inString = true
      stringIsValue = stack.at(-1) !== '{' || previous === ':'
    } else if (char === '{' || char === '[') {
      stack.push(char)
      previous = char
      markSafe(i + 1)
    } else if (char === '}' || char === ']') {
      stack.pop()
      previous = char
      markSafe(i + 1)
    } else if (char === ',') {
      previous = char
      markSafe(i)
    } else if (char === ':') {
      previous = char
    }
  }

  let closed: string
  if (inString && stringIsValue) {
    const end = escapeAt >= 0 ? escapeAt : text.length
    closed = text.slice(0, end) + '"' + closers(stack)
  } else {
    closed = text.slice(0, safeEnd) + closers(safeStack)
  }
  try {
    const value: unknown = JSON.parse(closed)
    return value && typeof value === 'object' && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : undefined
  } catch {
    return undefined
  }
}

function closers(stack: ('{' | '[')[]): string {
  return stack
    .map((open) => (open === '{' ? '}' : ']'))
    .reverse()
    .join('')
}

/** One `key: value` line per field, strings as written (newlines kept), for a
 *  text preview of arguments still being written. */
export function formatPartialToolInput(text: string): string {
  const input = parsePartialToolInput(text)
  if (!input) return text
  return Object.entries(input)
    .map(([key, value]) =>
      `${key}: ${typeof value === 'string' ? value : JSON.stringify(value)}`,
    )
    .join('\n')
}
