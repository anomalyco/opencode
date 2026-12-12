import { CurrentSessionTimelineLab } from "../../lab/current-session-lab"
import { CURRENT_SESSION_ID, LAB_MODEL, LAB_TIME } from "../../lab/current-session-fixtures"
import { timelinePresets } from "../../timeline/detail"
import { NextSessionTimeline } from "./session-timeline"

export default {
  title: "OpenCode/Conversation/Synthetic messages",
  id: "synthetic-message-notices",
  parameters: { layout: "fullscreen" },
}

export const Messages = {
  args: { next: false },
  argTypes: { next: { control: "boolean" } },
  render: (args: { next: boolean }) => (
    <CurrentSessionTimelineLab
      title="Synthetic messages"
      description="Compact updates disclose their full message without changing the stored text."
      timelineDetail={timelinePresets[2].value}
      timeline={
        args.next
          ? (document) => <NextSessionTimeline document={document} timelineDetail={timelinePresets[2].value} />
          : undefined
      }
      document={{
        sessionID: CURRENT_SESSION_ID,
        status: { type: "idle" },
        diffs: [],
        messages: [
          { id: "msg_notice_user", type: "user", text: "Run it", time: { created: LAB_TIME } },
          {
            id: "msg_notice_assistant",
            type: "assistant",
            agent: "build",
            model: LAB_MODEL,
            content: [{ type: "text", text: "Working" }],
            time: { created: LAB_TIME + 1, completed: LAB_TIME + 2 },
          },
          {
            id: "msg_completed_agent",
            type: "synthetic",
            text: "Internal subagent result",
            description: "Search code",
            metadata: { source: "subagent", agent: "review", state: "completed", childID: "session_child_review" },
            time: { created: LAB_TIME + 3 },
          },
          {
            id: "msg_completed_shell",
            type: "synthetic",
            text: "Internal shell result",
            description: "Build finished",
            metadata: { source: "shell", state: "completed", shellID: "shell_build" },
            time: { created: LAB_TIME + 4 },
          },
          {
            id: "msg_peer_review",
            type: "synthetic",
            description: "Message from Review",
            text: "[agent-message from ses_review]\nReview findings:\n\n  Keep the indentation.\n\tKeep the tab.\n<script>not executable</script>\nمرحبا — src/session.ts\n",
            metadata: { from: "ses_review" },
            time: { created: LAB_TIME + 5 },
          },
          {
            id: "msg_legacy_update",
            type: "synthetic",
            description: "Plugin update",
            text: "A legacy producer has no sender metadata.\nIts full text is still available.",
            time: { created: LAB_TIME + 6 },
          },
          {
            id: "msg_plain_update",
            type: "synthetic",
            text: "An update without a description",
            time: { created: LAB_TIME + 7 },
          },
          {
            id: "msg_identical_update",
            type: "synthetic",
            text: "An update already shown in full",
            description: "An update already shown in full",
            time: { created: LAB_TIME + 8 },
          },
          {
            id: "msg_empty_update",
            type: "synthetic",
            text: "",
            description: "An update without a body",
            time: { created: LAB_TIME + 9 },
          },
          {
            id: "msg_restarted",
            type: "synthetic",
            text: "Internal restart instructions",
            description: "Continuing after restart",
            time: { created: LAB_TIME + 10 },
          },
          {
            id: "msg_completed_script",
            type: "synthetic",
            text: "Internal script result",
            description: "Script finished",
            metadata: { source: "codemode", state: "completed", jobID: "job_script" },
            time: { created: LAB_TIME + 11 },
          },
          {
            id: "msg_goal",
            type: "synthetic",
            text: "Internal goal kickoff instructions",
            description: "Goal: Finish the review",
            metadata: { source: "goal", goalID: "goal_review" },
            time: { created: LAB_TIME + 12 },
          },
        ],
      }}
      width="720px"
    />
  ),
}
