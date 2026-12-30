// A failed step's partial text is dropped when its retry is scheduled; only the recovered attempt prints.
import { defineCli } from "../../cli/run"
import { assistant, event, server } from "./fixture"

const tokens = { input: 5, output: 7, reasoning: 0, cache: { read: 0, write: 0 } }
const error = { type: "provider.transport", message: "Recovered transport error" }

export default defineCli({
  args: ["run", "hello"],
  server: server({
    events: () => [
      event("session.step.started", { assistantMessageID: "msg_a", agent: "build", model: { id: "model", providerID: "demo" }, started: 11 }, 11),
      event("session.text.ended", { assistantMessageID: "msg_a", ordinal: 0, text: "Partial dra" }, 12),
      event("session.step.failed", { assistantMessageID: "msg_a", error }, 13),
      event("session.retry.scheduled", { assistantMessageID: "msg_a", attempt: 2, at: 2003, error }, 14),
      event("session.step.started", { assistantMessageID: "msg_b", agent: "build", model: { id: "model", providerID: "demo" }, started: 15 }, 15),
      event("session.text.ended", { assistantMessageID: "msg_b", ordinal: 0, text: "Recovered." }, 16),
      event("session.step.ended", { assistantMessageID: "msg_b", finish: "stop", cost: 0.0012, tokens }, 20),
    ],
    messages: [
      assistant([{ type: "text", text: "Partial dra" }], { id: "msg_a", finish: "error", error }),
      assistant([{ type: "text", text: "Recovered." }], { id: "msg_b" }),
    ],
  }),
})
