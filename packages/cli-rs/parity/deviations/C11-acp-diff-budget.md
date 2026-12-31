# C11: past 4,000 edits, the ACP agent checks that recorded hunks fit instead of recomputing them

**TypeScript.** To rebuild a trimmed patch-tool diff, `withCompletedDiffs` diffs the rebuilt text against the file
with `LineDiff.bounded` (`@opencode/util/line-diff`) and keeps it when the hunk ranges equal the recorded ones.
That search skips lines found on one side only and, past 4,000 other edits, aligns on lines unique to both texts.

**Rust.** `completed_diff` runs jsdiff 8's search, which skips no lines, and stops after 4,000 edits of any kind.
Past that it keeps the diff when the recorded hunks turn the rebuilt text into the file at the positions they
give, ignoring surrounding whitespace. Up to 4,000 edits both agents compare the same ranges.

**Reason.** The unbounded search can hang on a large rewrite. Porting jsdiff 10's skipping and the fallback
alignment would be far more code for a rare case, and both checks accept the hunks core recorded.
