# O89: the shared stash, history, and frecency files lose as little as Rust alone can

**TypeScript.** `frecency.jsonl` is written without a lock (`packages/tui/src/util/persistence.ts:12-20`). The stash
(since #70886) and the prompt history take the same `<state>/locks` lock as Rust and make every change against the file
(`packages/tui/src/prompt/stash.tsx`, `history.tsx`), but older TUIs still write both without the lock, and their
trimmed history save overwrites the file from the list in memory, dropping lines other clients appended.

**Rust.** Every write takes the `<state>/locks` file-key lock and works from the file, never from memory. Saves
append, except a stash push to a file at its 50 entries or not as Rust would write it, which rewrites it as TypeScript's
`push` does every time; appending below the limit keeps an older TUI's unlocked append from being lost to a rename. A stash pop or remove, and the trim on load, reread the file, drop or keep lines, write the new text
to a temporary file, sync it, and rename it over the file only when it still holds the bytes read. Otherwise they read again and redo the change, up to five times, then give up with
a logged error and leave the file as it is. The file is never truncated in place. Lines appended to the old file
after the rename check are carried over from its open handle to the end of the new file.

**Remaining risk.** TypeScript frecency, and older TUIs for the stash and history, still write without the lock,
so Rust cannot make the files fully safe:

- Such an append that opened the old file before the rename and writes after Rust has read its late lines is
  lost. The window is the time between Rust's last read of the old file and the TypeScript write.
- Such a rewrite (a `pop`, `remove`, or trim) that lands between Rust's check and its rename is replaced
  by the Rust text.
- A rewrite from memory (frecency, and history in older TUIs) drops lines Rust appended since that TUI loaded the
  file, as it drops other TypeScript clients' lines.

**Reason.** Defects the TS client shares are fixed in Rust and recorded as deviations. Upstream added the same lock
to the stash in #70886 and later to the history; frecency has none.
