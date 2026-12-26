# W01: a remounted tab pulse keeps its prompt count

**TypeScript.** OpenTUI's Solid reconciler constructs `TabPulseRenderable` with defaults, `promptPulse` 0, and then
applies the props through their setters (`@opentui/solid` `createElement`). `set promptPulse`
(`packages/tui/src/component/tab-pulse.tsx:517`) sees the tab's prompt count change from 0 and restarts the edge flash
at twice its strength (`setPromptPulse`, `tab-pulse.tsx:357`). The rail mounts its `TabPulse`s under
`<Show when={!compact()}>` (`packages/tui/src/component/session-tabs.tsx:966`), so each time the rail opens from
compact, or the strip or rail shows again, every tab that ever counted a prompt flashes for 800 ms, idle or not.

**Rust.** `Pulse::mount` (`crates/tui/src/tabs/pulse.rs`) starts from the tab's current prompt count, so only a prompt
that arrives while the pulse is mounted flashes. A busy tab still flashes at mount and an unread glow still ignites,
as in TypeScript.

**Reason.** The prompt count is a counter of past prompts, not a state. Replaying it at mount lights idle tabs with the
working background whenever the rail opens. No parity scenario counts a prompt pulse, so no checkpoint differs.