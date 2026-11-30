# Windows console palette

The local Windows TUI asks for the default foreground and background before requesting the full
terminal palette. If neither color comes back within OpenTUI's startup query window (250 ms),
it skips the full query and relies on the configured or cached theme. On Windows 10 build 19045,
the inbox ConPTY can turn parts of a batch of color replies into keystrokes. A responding terminal
keeps its own palette, including the default background from a light Windows Terminal profile.

The Windows smoke test verifies that the home prompt starts empty and that exiting restores the shell screen.
