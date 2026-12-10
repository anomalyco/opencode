//! OpenCode server PTY execution status (`packages/protocol/src/groups/pty.ts`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PtyStatus {
    Running,
    Exited,
}
