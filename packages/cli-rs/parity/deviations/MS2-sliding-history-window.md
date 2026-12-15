# MS2: the loaded history is a bounded window of pages

TypeScript: a session's loaded messages only grow. `session.first` (`Home`) loads every older page at once
(`loadMore({ all: true })`), a scroll near the top loads the next older page of 20, and the Timeline opens at once with
the loaded prompts, loads every older page, 200 at a time, and lists their prompts when the last one lands
(`dialog-timeline.tsx`).

Rust (`crates/store/src/messages.rs`, `driver/requests.rs`, `crates/tui/src/routes/session/messages/list.rs`):
- `Home` reads one page of 60 with `order=asc` in place of the loaded messages, unless they already reach the first
  one. The window then stops short of the tail.
- A scroll reads pages of 60, one page ahead of the reader, older or newer. Once more than 400 messages are loaded,
  the page that lands drops the fewest whole pages at the other end that bring them back to 400, at the server's
  cursors, and none within a page of the mounted rows. Paging up far from the tail so drops the newest pages, and the
  window stops short of the tail too. A trim that drops a turn's prompt keeps when the turn started, for its footer.
- While the window stops short of the tail, live events still change the loaded messages, the session's info, status,
  inbox and requests, but add no rows, no head read runs (also not after a reconnect), "Jump to latest" shows, and the
  sidebar keeps the context use and todo list it read at the tail. `End` (and a submission, and "last user message")
  reads the newest page in place of the window, and ends a `Home` or Timeline page still in flight; the window counts as
  short of the tail until that read lands. A newer page that reaches the newest message reads it too, keeping the
  window. A revert committed inside the window returns it to the tail. The staged-revert banner hides meanwhile.
- The Timeline also opens at once with the loaded prompts, then lists the prompts of the older pages from the server,
  200 at a time, and loads none of them. Selecting a prompt above the loaded ones reads the server's pages, newest
  first, 200 at a time, and keeps only the one that holds the prompt.
  Readers of the whole session (undo, copy, Timeline and fork prompts) list it from the server's newest page while
  the window stops short of the tail, after the prompts waiting in the inbox. A Timeline closed before its page comes
  moves nothing.
- The older-page hint (V01) shows only when the reader reaches the loaded top before the page ahead lands.
- `completeGroupBoundary` reads older pages of 60 while the window follows the tail, until the idle marker before the
  turn of the oldest mounted row loads (its prompt in a session without idle markers), and stops before more than 400
  messages are loaded. TypeScript reads on while the oldest row is a group. It reads none away from the tail, where a
  scroll reads them, or while the window stops short of the tail, where the oldest rows are pages the window dropped.

Reason: on a generated session of the memory-2 scenario, `Home` took 212 MB and 1.2 s to load every page, and a long
scroll held every page passed. With the window, `Home` is one 4 ms request and the scenario's peak fell from 397 MB
to 121 MB.
