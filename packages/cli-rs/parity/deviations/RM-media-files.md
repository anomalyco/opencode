# RM: concurrent copies of one media file

TypeScript (`packages/tui/src/component/media/file.ts`, `createMediaFiles`): concurrent writes of the same
content-addressed file under the media cache share one write.

Rust (`crates/tui/src/media/files.rs`): each write goes to its own temporary file and is renamed into place, so two
tiles that resolve the same video at once may both write it; the second rename replaces the first with the same bytes.

Reason: the result a reader sees is the same, a whole file named by its content, and a shared in-flight table across
the runtime's worker threads would add locking for a case that costs one redundant write.
