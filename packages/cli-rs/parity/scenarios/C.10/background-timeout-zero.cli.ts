// `--background-timeout 0`: skips waiting, cancels this prompt's running jobs quietly, and exits 0.
import { defineCli } from "../../cli/run"
import { server, textStep } from "./fixture"
import { job, old } from "./background.cli"

export default defineCli({
  args: ["run", "--background-timeout", "0", "hello"],
  server: server({
    events: () => textStep("Done."),
    routes: [
      { path: "/api/experimental/job", json: { data: [old, job] } },
      { method: "POST", path: "/api/experimental/job/sh_1/cancel", status: 204 },
    ],
  }),
})
