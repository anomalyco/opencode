# O89: the shared stash, history, and frecency files lose as little as Rust alone can

**TypeScript.** `frecency.jsonl` is written without a lock (`packages/tui/src/util/persistence.ts:12-20`). Since #70886
the stash (`packages/tui/src/prompt/stash.tsx`) and since #76153 a history save (`packages/tui/src/prompt/history.tsx`)
take the same `<state>/locks` lock as Rust and make every change against the file, but the rewrite on history load
still takes no lock, and neither does a TUI from before those changes.

**Rust.** Every write takes the `<state>/locks` file-key lock and works from the file, never from memory. Saves
append, except a stash push to a file at its 50 entries or not as Rust would write it, which rewrites it as TypeScript's
`push` does every time; appending below the limit keeps an older TUI's unlocked append from being lost to a rename. A stash pop or remove, and the trim on load, reread the file, drop or keep lines, write the new text
to a temporary file, sync it, and rename it over the file only when it still holds the bytes read. Otherwise they read again and redo the change, up to five times, then give up with
a logged error and leave the file as it is. The file is never truncated in place. Lines appended to the old file
after the rename check are carried over from its open handle to the end of the new file.

**Remaining risk.** TypeScript frecency and history loads, and TUIs from before #70886 for the stash and #76153 for
history saves, still write without the lock, so Rust cannot make the files fully safe:

- A TypeScript append that opened the old file before the rename and writes after Rust has read its late lines is
  lost. The window is the time between Rust's last read of the old file and the TypeScript write.
- A TypeScript rewrite (its `pop`, `remove`, or trim) that lands between Rust's check and its rename is replaced
  by the Rust text.
- A TypeScript rewrite from memory drops lines Rust appended since TypeScript loaded the file, as it drops its own
  other clients' lines today.

**Reason.** Defects the TS client shares are fixed in Rust and recorded as deviations. Upstream added the same lock
to the stash in #70886 and to history saves in #76153; frecency has none.
