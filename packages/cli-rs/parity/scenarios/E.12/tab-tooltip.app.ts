// Compact vertical tab rail tooltip: hovering a tab beside the compact rail shows its truncated title and detail,
// and hovering the last tab near the bottom clamps the tooltip to the screen.
import { defineApp, session } from "../../lib/app"

const here = { directory: "/tmp/opencode/packages/tui" }
const select = (id: string, sessionID: string) => [
  { event: { id, created: 3, type: "tui.session.select", location: here, data: { sessionID } } },
  { wait: 50 },
]

const tabs: [string, string][] = [
  ["ses_1", "Investigate the compact rail hover tooltip truncation across narrow panes"],
  ["ses_2", "Review the build cache"],
  ["ses_3", "Clean up old fixtures"],
  ["ses_4", "Trim startup allocations"],
  ["ses_5", "Fix focus restore"],
  ["ses_6", "Update theme tokens"],
  ["ses_7", "Last tab near the bottom"],
]

export default defineApp({
  width: 120,
  height: 16,
  config: { experimental: { "new-designs": true }, tabs: { layout: "vertical" } },
  args: { sessionID: "ses_1" },
  routes: tabs.flatMap(([id, title]) => [
    { path: `/api/session/${id}`, json: { data: session(id, title, { updated: 2 }) } },
    { path: `/api/session/${id}/message`, json: { data: [], cursor: {} } },
    { path: `/api/session/${id}/inbox`, json: { data: [] } },
  ]),
  steps: [
    ...tabs.slice(1).flatMap(([id], index) => select(`evt_${index + 1}`, id)),
    ...select("evt_back", "ses_1"),
    // Release at column 3 (clamped to width 5) so the resize handle at column 4 does not stay hovered.
    { drag: [[41, 8], [3, 8]] },
    { hover: [2, 3] },
    { checkpoint: "top", until: "Investigate the compact rail hover tooltip truncati…" },
    { hover: [2, 15] },
    {
      checkpoint: "bottom",
      until: "▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
      deviation: [{ file: "W01-compact-tooltip-layer", cells: 135 }],
    },
  ],
})
