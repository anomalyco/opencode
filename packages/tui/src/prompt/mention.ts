import type { PromptInput, PromptMention } from "@opencode/schema"
import { measureEditText, type WidthMethod } from "@opentui/core"
import type { EditablePromptInput } from "./codec"
import { expandTrackedPastedText } from "./part"

type TextRange = {
  start: number
  end: number
}

type MentionItem = {
  index: number
  mention: PromptMention
}

type CandidateRange = TextRange & {
  offset: number
}

export function realignPromptMentions(
  content: string,
  mentions: readonly (PromptMention | undefined)[],
  widthMethod: WidthMethod,
): Array<PromptMention | undefined> {
  const protectedRanges: TextRange[] = []
  const aligned = mentions.map((mention) => (mention && !mention.text ? { ...mention } : undefined))
  const groups = mentions.reduce((result, mention, index) => {
    if (!mention?.text) return result
    const group = result.get(mention.text) ?? []
    group.push({ mention, index })
    result.set(mention.text, group)
    return result
  }, new Map<string, MentionItem[]>())

  for (const [text, items] of [...groups.entries()].sort(
    ([left], [right]) => right.length - left.length || left.localeCompare(right),
  )) {
    const candidates = mentionRanges(content, text, widthMethod)
    const available = candidates.filter((candidate) => !protectedRanges.some((range) => overlaps(candidate, range)))
    for (const [item, candidate] of assignMentions(items, available)) {
      aligned[item.index] = {
        text,
        start: candidate.offset,
        end: candidate.offset + measureEditText(text, { widthMethod }),
      }
    }
    protectedRanges.push(...candidates)
  }

  return aligned
}

export function realignPromptInputMentions(
  content: string,
  input: PromptInput.Prompt,
  widthMethod: WidthMethod,
): EditablePromptInput {
  const files = input.files ?? []
  const agents = input.agents ?? []
  const skills = input.skills ?? []
  const mentions = realignPromptMentions(
    content,
    [
      ...files.map((file) => file.mention),
      ...agents.map((agent) => agent.mention),
      ...skills.map((skill) => skill.mention),
    ],
    widthMethod,
  )
  const align = <T extends { mention?: PromptMention }>(items: readonly T[] | undefined, offset = 0) =>
    items?.flatMap((item, index) => {
      if (!item.mention?.text) return [{ ...item, mention: item.mention ? { ...item.mention } : undefined }]
      const mention = mentions[offset + index]
      return mention ? [{ ...item, mention }] : []
    })

  return {
    text: content,
    files: align(input.files),
    agents: align(input.agents, files.length),
    skills: align(input.skills, files.length + agents.length),
  }
}

/**
 * The web composer stores mention ranges as string indexes and the TUI as cells; the two differ after a tab or a wide
 * character. A range that does not cover its text in cells but does as string indexes is converted to cells.
 */
export function promptMentionsToCells<T extends PromptInput.Prompt>(prompt: T, widthMethod: WidthMethod): T {
  const cells = (index: number) => measureEditText(prompt.text.slice(0, index), { widthMethod })
  const convert = <M extends { mention?: PromptMention }>(item: M): M => {
    const mention = item.mention
    if (!mention?.text || prompt.text.slice(mention.start, mention.end) !== mention.text) return item
    for (let at = prompt.text.indexOf(mention.text); at !== -1; at = prompt.text.indexOf(mention.text, at + 1))
      if (cells(at) === mention.start) return item
    return { ...item, mention: { ...mention, start: cells(mention.start), end: cells(mention.end) } }
  }
  return {
    ...prompt,
    files: prompt.files?.map(convert),
    agents: prompt.agents?.map(convert),
    skills: prompt.skills?.map(convert),
  }
}

/** Splits a typed `@token` into the skill ID it names, ignoring trailing prose punctuation unless a skill is named so. */
function typedSkillID(token: string, known: ReadonlySet<string>) {
  return known.has(token) ? token : token.replace(/[.,;:!?)\]}'"]+$/u, "")
}

/**
 * Drops skill mentions whose text was edited into a different known `@skill-id`, e.g. a picked `@grill-me` chip
 * extended to `@grill-me-html`. The typed scan then attaches the skill the text names instead. Ranges are in cells.
 */
export function currentSkillMentions<T extends { mention?: PromptMention }>(
  prompt: Pick<PromptInput.Prompt, "text">,
  skills: readonly T[],
  skillIDs: readonly string[],
  widthMethod: WidthMethod,
): T[] {
  if (!skills.length || !skillIDs.length) return skills.slice()
  const known = new Set(skillIDs)
  const tokens = new Map<number, string>()
  for (const match of prompt.text.matchAll(/(?<=^|\s)@(\S+)/g)) {
    const id = typedSkillID(match[1]!, known)
    if (!known.has(id)) continue
    tokens.set(measureEditText(prompt.text.slice(0, match.index), { widthMethod }), id)
  }
  return skills.filter((skill) => {
    const mention = skill.mention
    if (!mention?.text) return true
    const id = tokens.get(mention.start)
    return id === undefined || "@" + id === mention.text
  })
}

/**
 * Finds skill mentions typed as plain `@skill-id` text instead of picked from the `@` popup. A token counts when it is
 * whitespace-delimited, names a known skill (ignoring trailing punctuation), and does not overlap an existing mention.
 * Existing skill mentions superseded by a longer typed skill ID (see `currentSkillMentions`) do not count. Ranges are in
 * cells.
 */
export function typedSkillMentions(
  prompt: PromptInput.Prompt,
  skillIDs: readonly string[],
  widthMethod: WidthMethod,
  pickedSkills = currentSkillMentions(prompt, prompt.skills ?? [], skillIDs, widthMethod),
): Array<{ id: string; mention: PromptMention }> {
  const known = new Set(skillIDs)
  const skills = pickedSkills
  const attached = new Set(skills.map((skill) => skill.id as string))
  const taken: TextRange[] = [
    ...(prompt.files ?? []).map((file) => file.mention),
    ...(prompt.agents ?? []).map((agent) => agent.mention),
    ...skills.map((skill) => skill.mention),
  ].flatMap((mention) => (mention ? [{ start: mention.start, end: mention.end }] : []))
  const result: Array<{ id: string; mention: PromptMention }> = []
  for (const match of prompt.text.matchAll(/(?<=^|\s)@(\S+)/g)) {
    // Prose punctuation after the name (`@triage,` or `use @triage.`) is not part of the ID unless a skill is named so.
    const id = typedSkillID(match[1]!, known)
    if (!known.has(id) || attached.has(id)) continue
    const text = "@" + id
    const start = measureEditText(prompt.text.slice(0, match.index), { widthMethod })
    const end = start + measureEditText(text, { widthMethod })
    if (taken.some((range) => overlaps(range, { start, end }))) continue
    attached.add(id)
    result.push({ id, mention: { start, end, text } })
  }
  return result
}

export function expandPromptInputPastedText(
  input: PromptInput.Prompt,
  pasted: readonly { text: string; source: { start: number; end: number } }[],
  widthMethod: WidthMethod,
): EditablePromptInput {
  const ranges = pasted.map((part) => ({ ...part.source, text: part.text }))
  const shift = (mention: PromptMention | undefined) => {
    if (!mention) return
    const offset = ranges
      .filter((range) => range.end <= mention.start)
      .reduce((total, range) => total + measureEditText(range.text, { widthMethod }) - (range.end - range.start), 0)
    return { ...mention, start: mention.start + offset, end: mention.end + offset }
  }

  return {
    text: expandTrackedPastedText(input.text, ranges, widthMethod),
    files: input.files?.map((file) => ({ ...file, mention: shift(file.mention) })),
    agents: input.agents?.map((agent) => ({ ...agent, mention: shift(agent.mention) })),
    skills: input.skills?.map((skill) => ({ ...skill, mention: shift(skill.mention) })),
  }
}

function mentionRanges(content: string, text: string, widthMethod: WidthMethod): CandidateRange[] {
  const ranges: CandidateRange[] = []
  let searchFrom = 0
  while (true) {
    const start = content.indexOf(text, searchFrom)
    if (start === -1) return ranges
    ranges.push({ start, end: start + text.length, offset: measureEditText(content.slice(0, start), { widthMethod }) })
    searchFrom = start + text.length
  }
}

function assignMentions(items: MentionItem[], candidates: CandidateRange[]) {
  const ordered = items.toSorted((left, right) => left.mention.start - right.mention.start || left.index - right.index)
  const memo = new Map<string, { matches: number; cost: number; pairs: Array<[MentionItem, CandidateRange]> }>()

  function solve(
    item: number,
    candidate: number,
  ): { matches: number; cost: number; pairs: Array<[MentionItem, CandidateRange]> } {
    if (item >= ordered.length || candidate >= candidates.length) return { matches: 0, cost: 0, pairs: [] }
    const key = `${item}:${candidate}`
    const cached = memo.get(key)
    if (cached) return cached

    const tail = solve(item + 1, candidate + 1)
    const current = ordered[item]!
    const range = candidates[candidate]!
    const matched = {
      matches: tail.matches + 1,
      cost: tail.cost + Math.abs(range.offset - current.mention.start),
      pairs: [[current, range] as [MentionItem, CandidateRange], ...tail.pairs],
    }
    const result = [matched, solve(item + 1, candidate), solve(item, candidate + 1)].reduce((best, next) => {
      if (next.matches !== best.matches) return next.matches > best.matches ? next : best
      return next.cost < best.cost ? next : best
    })
    memo.set(key, result)
    return result
  }

  return solve(0, 0).pairs
}

function overlaps(left: TextRange, right: TextRange) {
  return left.start < right.end && left.end > right.start
}
