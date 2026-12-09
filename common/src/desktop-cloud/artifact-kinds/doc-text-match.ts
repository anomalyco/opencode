/**
 * The one whitespace-flexible text match shared by doc `edits` and `replaceText`.
 * Tokens stay in order and only whitespace between them may differ, so an outline
 * line (`"Ship the beta today."`) matches source that wrapped (`"Ship the beta\ntoday."`).
 * A word in between, or a different word, does not match. Nothing else is fuzzy.
 */

const escapeRegExp = (text: string) =>
  text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')

export type WhitespaceMatch = { start: number; end: number }

export function whitespaceFlexibleMatches(
  hay: string,
  find: string,
): WhitespaceMatch[] {
  const tokens = find.trim().split(/\s+/).filter(Boolean)
  if (tokens.length === 0) return []
  const re = new RegExp(tokens.map(escapeRegExp).join('\\s+'), 'g')
  const matches: WhitespaceMatch[] = []
  for (const match of hay.matchAll(re)) {
    if (match.index === undefined) continue
    matches.push({ start: match.index, end: match.index + match[0].length })
  }
  return matches
}
