// @ts-check
// The quick start: a command in the palette and as `/hello`, and a line in the home footer that runs it.
import { click, define, show, span, text } from "opencode:plugin"

export default define((setup) => {
  // A command in the palette and as `/hello`.
  setup.command({ name: "hello.greet", title: "Say hello", slash: "hello", palette: true }, (host) => {
    host.toast({ variant: "success", message: "Hello from a plugin" })
  })
  // A line at the end of the home screen's footer; a click runs the command.
  setup.slot({ path: "home.footer" }, () =>
    show(text([span("hello", { fg: "text.muted" })], { on_click: click("hello.greet") })),
  )
})
