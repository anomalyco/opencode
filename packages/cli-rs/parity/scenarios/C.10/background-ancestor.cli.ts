// The foreground shell in a grandchild stays active until this command exits. Its parent
// wakes during the run; only the target's new shell should hold the command open.
import { defineCli } from "../../cli/run"
import type { Logged } from "../../lib/fake-server"
import { job, jobs, waitingJson, woken } from "./background.cli"
import { nowMask, server, session, textStep } from "./fixture"

export default defineCli({
  args: ["run", "--session", "ses_run", "--format", "json", "hello"],
  env: { OPENCODE_SESSION_ID: "ses_grandchild" },
  server: server({
    events: () => textStep("Started the job."),
    routes: [
      { path: "/api/session/ses_run", json: { data: session() } },
      { path: "/api/session/ses_child", json: { data: session("ses_child", { parentID: "ses_run" }) } },
      { path: "/api/session/ses_grandchild", json: { data: session("ses_grandchild", { parentID: "ses_child" }) } },
      {
        path: "/api/session/active",
        json: (_: Logged, requests: Logged[]) => ({
          data: {
            ses_grandchild: { type: "running" },
            ...(requests.some((entry) => entry.path.endsWith("/prompt")) ? { ses_child: { type: "running" } } : {}),
          },
        }),
      },
      jobs((count) => [
        ...(count === 2 ? [job] : []),
        ...(count > 1 ? [{ ...job, id: "sh_parent", shellID: "sh_parent", sessionID: "ses_child" }] : []),
      ]),
    ],
  }),
  late: { after: waitingJson, events: woken },
  masks: [nowMask],
})
