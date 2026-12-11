// `session list --all` with stdout piped: sessions from every project, each row ending with its
// directory. No location route, so a client that resolves the working directory fails the case.
import { defineCli } from "../../cli/run"
import { list, sessions } from "./fixture"

export default defineCli({
  args: ["session", "list", "--all"],
  server: {
    routes: [
      list([
        sessions[0],
        { ...sessions[1], projectID: "proj_other", location: { directory: "/srv/other" } },
      ]),
    ],
  },
})
