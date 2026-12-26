// `session list --all --format json`: every summary keeps its directory, and no project filter goes
// to the server.
import { defineCli } from "../../cli/run"
import { list, sessions } from "./fixture"

export default defineCli({
  args: ["session", "list", "--all", "--format", "json"],
  server: {
    routes: [
      list([
        sessions[0],
        { ...sessions[1], projectID: "proj_other", location: { directory: "/srv/other" } },
      ]),
    ],
  },
})
