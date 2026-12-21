# O89: a failed stash change toasts with a prefix

**TypeScript.** Since #70886 a failed `push`, `pop` or `remove` rejects, and the prompt or the stash list toasts the
error with `toast.error`, which shows the error's own message (`EISDIR: illegal operation on a directory, read`). A failed
push keeps the prompt (`packages/tui/src/component/prompt/index.tsx`, `packages/tui/src/component/dialog-stash.tsx`).

**Rust.** The same changes fail the same way and keep the prompt, but the toast reads "Could not save the stash: <error>",
with the operating system's text for the error (`Is a directory (os error 21)`).

**Reason.** Rust's I/O errors do not name the file or the call as Node's do, so the prefix says what failed.
