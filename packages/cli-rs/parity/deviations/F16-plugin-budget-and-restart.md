# F16: plugin calls are timed

## TypeScript

The TUI times no plugin callback. A slow callback makes the UI slow and nobody is told; a callback that never
returns freezes the TUI for good.

## Rust

Every plugin call, of a built-in and of an external plugin, is timed.

- A plugin over 1 ms in more than 12 of the last 120 frames it ran in is slow. One warning toast a session says
  `Plugin is slow: <id>`, with what a slow frame costs and a Disable action, and its row in `/plugins` shows p50, p99
  and worst per call kind. A slow built-in gets the row and a line in the log, but no toast.
- One call over 100 ms fails an external plugin, after the call's effects applied: the toast `Plugin failed: <id>`,
  and `/plugins` lists `<call> took <n> ms, over the limit of 100 ms`. A script call is stopped by its own VM
  at that limit, before it returns, and leaves no effect; a script plugin's limit holds for each stretch between two
  waits (`F16-script-plugins`). For a built-in it is logged as a host bug. `OPENCODE_PLUGIN_LIMITS` changes the
  limits.

There is no crash guard: a plugin that crashes the process ends the client, and `opencode-native --no-plugins` starts
it with no external plugin ([`D01-no-plugins.md`](D01-no-plugins.md)). The script VM is safe Rust, so its fault is a
panic, which fails the plugin.

## Reason

The client runs plugin UI code in the client's process and on its UI thread, so the budget is what tells the user which
plugin makes the UI slow. TS plugins run in the JS host's process, script calls stop on their VM's own CPU
limit, and the built-ins are first-party, so nothing in process needs a watchdog or a restarting parent. A slow
built-in is ours to fix: the user cannot, and the time a virtual machine takes from the client counts as the plugin's.
