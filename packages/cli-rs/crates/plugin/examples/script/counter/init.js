// @ts-check
// A counter in the sidebar that `/count` and a click raise and storage keeps,
// `/count-reset` asks before it clears it, a toast on a finished session, and a `shout` fence.
import { KEEP, click, column, command, define, show, span, text } from "opencode:plugin"
/** @import { Read } from "opencode:plugin" */
import shout from "./shout.js"

const COUNT = "count"

/** @param {Read} read */
function stored(read) {
  const value = /** @type {{ value?: number } | undefined} */ (read.storageGet(COUNT))
  return value && typeof value.value === "number" ? value.value : 0
}

export default define((setup) => {
  setup.storageKey(COUNT)
  setup.command({ name: "counter.count", title: "Count", slash: "count", palette: true }, (host) => {
    host.storageSet(COUNT, { value: stored(host) + 1 })
  })
  setup.command({ name: "counter.reset", title: "Reset the count", slash: "count-reset", palette: true }, (host) => {
    host.dialog({
      type: "confirm",
      title: "Reset the count?",
      message: `The count is ${stored(host)}.`,
      action: command("counter.reset.answer"),
    })
  })
  // The confirm's answer: "true" for Confirm, "false" for Cancel and escape.
  setup.command({ name: "counter.reset.answer" }, (host, answer) => {
    if (answer === "true") {
      host.storageSet(COUNT, { value: 0 })
      host.toast({ variant: "info", title: "Counter", message: "The count is 0" })
    }
  })
  setup.slot({ path: "sidebar.content" }, (read, _, changed) => {
    if (!(changed.all || changed.local)) {
      return KEEP
    }
    const count = text([span(`Counted ${stored(read)}`, { fg: "text.muted" })])
    return show(column([count], { on_click: click("counter.count") }))
  })
  setup.onEvent(["session.execution.succeeded"], (host) => {
    host.toast({ variant: "info", title: "Counter", message: "A session finished" })
  })
  setup.codeBlock("shout", shout)
})
