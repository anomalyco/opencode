// SIGTERM while `run` waits on an open, silent stdin cancels the wait and exits 143 without creating a session.
import { defineCli } from "../../cli/run"
import { server } from "./fixture"

export default defineCli({
  args: ["run"],
  stdinOpen: true,
  server: server({}),
  signal: { after: "/api/info", name: "SIGTERM" },
})
