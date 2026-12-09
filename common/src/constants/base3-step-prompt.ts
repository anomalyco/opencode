/**
 * base3's per-step batching reminder on DeepSeek V4.1 Flash (`stepPrompt`,
 * agents/base3.ts). Here so the server can recognise it by its exact text
 * (`isRootStepReminderMessage`, common/src/util/system-reminder.ts): it is the
 * last user message of every such request, never the user's own words.
 */
export const BASE3_BATCHING_STEP_PROMPT = `Work in batches: make every tool call you already can in this response. Send all the searches you can think of together. Read every file worth reading in one read_files call. Search and read with code_search, glob and read_files, not grep, cat or ls in the terminal. Make all the edits you know, and run their checks in this same response as one command. When every part of the request is done and checked, write the final message instead.`

/**
 * base3's writing reminder on every model, once per turn after the user's
 * message (`instructionsPrompt`, agents/base3.ts), in system_reminder tags and
 * recognised by its exact text like the step reminder.
 */
export const BASE3_WRITING_TURN_PROMPT = `When you write to the user: keep it brief and straightforward, in simple English (ASD-STE100). Use short sentences, common words and the active voice, one idea per sentence. Do not use jargon or terms the user did not use without saying what they mean.`

/** Earlier texts of the writing reminder, which released clients still send until they update. */
export const BASE3_WRITING_TURN_PROMPT_PREVIOUS: readonly string[] = [
  `When you write to the user: keep it brief, straightforward, and in simple English.`,
]

/**
 * Earlier texts of the reminder, which released clients still send until they
 * update. "Once the request is met" read as permission to stop with part of a
 * larger change undone (docs/benchmarks/base3-batched/README.md, round 1).
 */
export const BASE3_BATCHING_STEP_PROMPT_PREVIOUS: readonly string[] = [
  `Work in batches: make every tool call you already can in this response (searches, reads, edits and their checks). When every part of the request is done and checked, write the final message instead.`,
  `Work in batches: put every tool call you can already make into this response (all the searches you can think of, every file worth reading, all the edits you know with their checks in one command). Once every part of the request is done and checked, give the final message instead.`,
  `Work in batches: put every tool call you can already make into this response (all the searches you can think of, every file worth reading, all the edits you know with their checks in one command). Once every part of the request is done and checked, give the final message instead.

When you write to the user: keep it brief, straightforward, and in simple English.`,
  `Work in batches: put every tool call you can already make into this response (all the searches you can think of, every file worth reading, all the edits you know with their checks in one command). Once the request is met, give the final message instead.`,
]
