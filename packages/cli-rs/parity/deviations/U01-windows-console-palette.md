# Windows console palette

The TypeScript TUI queries terminal colors with OSC. On a local Windows console the native TUI reads
the 16-color table and foreground/background attributes through GetConsoleScreenBufferInfoEx. A ConPTY
can deliver fragments of OSC replies to the prompt during startup. The console table supplies the system
theme and its dark/light preference without sending those queries through keyboard input. The console API
does not report a separate cursor color. Remote and headless terminals retain OpenTUI's palette handling.

The Windows smoke test verifies that the home prompt starts empty and that exiting restores the shell screen.
