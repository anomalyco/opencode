import { Plugin } from "@opencode/plugin/tui"

// One claim per placement, plus a nested target, a degraded and a suppressed
// claim (slots-experiment-ts). Each render counts its mounts.
const mounts: Record<string, number> = {}
const label = (name: string) => {
  mounts[name] = (mounts[name] ?? 0) + 1
  return <text>{`${name}#${mounts[name]}`}</text>
}

export default Plugin.define({
  id: "fixture.slot-placements",
  setup(context) {
    context.ui.slot({ before: "home.footer", render: () => label("P-before") })
    context.ui.slot({
      prepend: "home.footer",
      render: () => label("P-prepend"),
    })
    context.ui.slot({ append: "home.footer", render: () => label("P-append") })
    context.ui.slot({ after: "home.footer", render: () => label("P-after") })
    // Mounted by the built-in home footer's own claim.
    context.ui.slot({
      append: "home.footer.status",
      render: () => label("P-status"),
    })
    context.ui.slot({
      replace: "prompt.footer.status",
      render: () => label("P-replace"),
    })
    // Inside the replaced path: suppressed.
    context.ui.slot({
      append: "prompt.footer.status",
      render: () => label("P-suppressed"),
    })
    // No such path: degrades to an append on home.footer.
    context.ui.slot({
      append: "home.footer.missing" as "home.footer",
      render: () => label("P-degraded"),
    })
    context.ui.slot({
      prepend: "prompt.footer",
      render: (input) => label(`P-input-${typeof input.sessionID}`),
    })
  },
})
