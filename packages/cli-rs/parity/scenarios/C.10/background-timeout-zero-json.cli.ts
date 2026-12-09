// `--background-timeout 0` with `--format json`: emits `background_timeout` instead of `background_wait`.
import { defineCli } from "../../cli/run"
import { nowMask, server, textStep } from "./fixture"
import { job, old } from "./background.cli"

export default defineCli({
  args: ["run", "--format", "json", "--background-timeout", "0", "hello"],
  server: server({
    events: () => textStep("Done."),
    routes: [
      { path: "/api/experimental/job", json: { data: [old, job] } },
      { method: "POST", path: "/api/experimental/job/sh_1/cancel", status: 204 },
    ],
  }),
  masks: [nowMask],
})
