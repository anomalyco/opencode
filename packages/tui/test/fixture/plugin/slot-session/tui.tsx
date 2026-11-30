import { Plugin } from "@opencode/plugin/tui"

// Claims on the session route's paths (slots-experiment-ts).
export default Plugin.define({
  id: "fixture.slot-session",
  setup(context) {
    context.ui.slot({
      prepend: "sidebar.content",
      render: (input) => <text>{`S-prepend ${input.sessionID}`}</text>,
    })
    context.ui.slot({
      append: "sidebar.content",
      render: () => <text>S-append</text>,
    })
    context.ui.slot({
      replace: "sidebar.footer",
      render: () => <text>S-footer-replaced</text>,
    })
    context.ui.slot({
      after: "session.composer.top",
      render: (input) => <text>{`S-composer ${input.sessionID}`}</text>,
    })
  },
})
