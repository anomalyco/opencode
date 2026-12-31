// Reconciling a missed retry prints the recovered text-only step and omits the superseded failed step's text.
import { defineCli } from "../../cli/run"
import { assistant, server } from "./fixture"

const error = { type: "provider.transport", message: "Recovered transport error" }

export default defineCli({
  args: ["run", "hello"],
  server: server({
    messages: [
      assistant([{ type: "text", text: "Partial dra" }], { id: "msg_a", finish: "error", error }),
      assistant([{ type: "text", text: "Recovered." }], { id: "msg_b" }),
    ],
  }),
})
