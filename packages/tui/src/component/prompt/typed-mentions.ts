//! Typed `@skill-id` mentions (skills docs: "mention it in your prompt as `@skill-id`"). The `@`
//! popup attaches its picks as chips; this scans the submitted text for exact typed mentions so
//! they attach the same way (`opencode#71327`).

import type { Skill } from "@opencode/schema/skill"

export type SkillMention = { id: Skill.ID; mention: { start: number; end: number; text: string } }

/**
 * The registered skill ids typed as `@<id>` whole tokens in `text`, as skill attachments with
 * their mention spans, skipping ids already in `existing`. A token counts only when it is exactly
 * a registered id and sits at the text's start or after whitespace, so `user@example.com` never
 * matches. Spans are in `measure` units, the same width measure the composer's chips use.
 */
export function typedSkillMentions(
  text: string,
  existing: ReadonlyArray<Pick<SkillMention, "id">>,
  registered: ReadonlyArray<string>,
  measure: (value: string) => number,
): SkillMention[] {
  if (registered.length === 0) return []
  const known = new Set<string>(registered)
  const attached = new Set<string>(existing.map((skill) => skill.id))
  const found: SkillMention[] = []
  for (const match of text.matchAll(/(^|\s)@(\S+)/g)) {
    const id = match[2]
    if (!known.has(id) || attached.has(id)) continue
    const mention = `@${id}`
    const start = measure(text.slice(0, match.index! + match[1].length))
    attached.add(id)
    found.push({ id: id as Skill.ID, mention: { start, end: start + measure(mention), text: mention } })
  }
  return found
}
