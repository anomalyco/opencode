import {
  activeQuestionRequest,
  editThenTestDocument,
  questionPendingDocument,
  recoveryDocument,
  requestHistoryDocument,
} from "@opencode/session-ui/lab"
import type { FormInfo } from "@opencode/client/promise"
import { Show } from "solid-js"
import { SessionPreview } from "./lab-model"
import { SessionQuestionDockClassic } from "./requests/session-question-dock-classic"

export default {
  title: "OpenCode/Session/Question switch",
  id: "session-question-switch",
  component: SessionPreview,
  parameters: {
    layout: "fullscreen",
    docs: {
      description: {
        component:
          "The question dock: the New question UI, which answers from the composer and is on by default, and the classic dock, which Settings › Experimental › New question UI switches back to.",
      },
    },
  },
}

// Questions of different lengths, with and without answer descriptions, ending in a text-only one.
const composerAnswerRequest = {
  ...activeQuestionRequest,
  fields: [
    ...activeQuestionRequest.fields,
    {
      key: "open",
      type: "string",
      title: "Open automatically",
      description: "Open it automatically?",
      options: [
        { value: "manual", label: "Only when I ask" },
        { value: "ready", label: "When changes are ready", description: "Open it after a session edits files." },
      ],
      custom: true,
    },
    {
      key: "narrow",
      type: "string",
      title: "Small windows",
      description:
        "On a small window, the review panel competes with the transcript and the file tree for space. People may be reading a long diff, checking the session’s explanation, or jumping between files. How should the panel behave when there isn’t room to keep all three surfaces visible at once?",
      options: [
        {
          value: "overlay",
          label: "Open review over the transcript",
          description: "Keep the file tree visible so people can move between changed files without leaving review.",
        },
        {
          value: "replace",
          label: "Replace both the transcript and the file tree with a full-width review",
          description:
            "Give the diff the whole window. Back returns to the same transcript position and restores the file tree exactly as it was.",
        },
        { value: "collapse", label: "Collapse the file tree" },
      ],
      custom: true,
    },
    {
      key: "filters",
      type: "multiselect",
      title: "Review filters",
      description: "Which filters should be available in the review panel?",
      options: [
        { value: "staged", label: "Staged changes", description: "Show what will go into the next commit." },
        { value: "unstaged", label: "Unstaged changes" },
        { value: "added", label: "New files" },
        { value: "deleted", label: "Deleted files" },
        { value: "renamed", label: "Renamed files" },
        {
          value: "generated",
          label: "Generated files and lockfiles",
          description: "Review these separately from hand-written changes.",
        },
        { value: "tests", label: "Test files" },
        { value: "docs", label: "Documentation" },
        { value: "unread", label: "Files I haven’t reviewed yet" },
        { value: "commented", label: "Files with unresolved comments" },
      ],
      custom: true,
    },
    {
      key: "empty",
      type: "string",
      title: "Empty state",
      description: "What should the panel say when there’s nothing to review?",
      custom: true,
    },
  ],
} satisfies FormInfo

export const ComposerAnswer = {
  name: "New question UI",
  globals: { theme: "dark" },
  parameters: {
    docs: {
      description: {
        page:
          "Focus stays in the composer: ↑ and ↓ highlight an answer, Space or its number marks it, and typing writes a custom answer. Clicking the question's header folds the question to its header, and the chevron beside × unfolds it. Answering or dismissing restores the chat draft. Use Reset to try again.",
      },
    },
  },
  render: () => (
    <SessionPreview
      title="Add the Session review panel"
      description="opencode · question composer"
      document={questionPendingDocument}
      draft="Keep the review panel compact on smaller screens."
      composerPreview={(finish) => (
        <SessionQuestionDockClassic
          request={composerAnswerRequest}
          composer
          respond={(action) =>
            finish(
              action.type === "reply"
                ? `Answered locally: ${JSON.stringify(action.answer)}`
                : "Dismissed the question locally",
            )
          }
        />
      )}
    />
  ),
}

// A required answer, fixed answers with a minimum, and an optional typed one, as the server checks them.
const composerChecksRequest = {
  ...activeQuestionRequest,
  id: "form_session_checks",
  fields: [
    {
      key: "layout",
      type: "string",
      title: "Layout",
      description: "Which layout should the session use?",
      required: true,
      options: [
        { value: "focused", label: "Focused" },
        { value: "wide", label: "Wide" },
      ],
      custom: true,
    },
    {
      key: "panels",
      type: "multiselect",
      title: "Panels",
      description: "Which panels should stay open?",
      required: true,
      minItems: 2,
      options: [
        { value: "files", label: "Changed files" },
        { value: "terminal", label: "Terminal" },
        { value: "tasks", label: "Background tasks" },
      ],
    },
    {
      key: "notes",
      type: "string",
      title: "Notes",
      description: "Anything else?",
    },
  ],
} satisfies FormInfo

export const ComposerChecks = {
  name: "New question UI, required and fixed answers",
  render: () => (
    <SessionPreview
      title="Add the Session review panel"
      description="opencode · question composer"
      document={questionPendingDocument}
      draft="Keep the review panel compact on smaller screens."
      composerPreview={(finish) => (
        <SessionQuestionDockClassic
          request={composerChecksRequest}
          composer
          respond={(action) =>
            finish(
              action.type === "reply"
                ? `Answered locally: ${JSON.stringify(action.answer)}`
                : "Dismissed the question locally",
            )
          }
        />
      )}
    />
  ),
}

// A long conversation before the question, so there is something to read while it is folded.
const foldDocument = {
  ...questionPendingDocument,
  messages: [
    ...editThenTestDocument.messages,
    ...recoveryDocument.messages,
    ...requestHistoryDocument.messages,
    ...questionPendingDocument.messages,
  ],
}

const foldQuestions = {
  short: "Which Session layout should I implement?",
  long: "The review panel can either sit beside the conversation, which keeps both visible on wide screens but squeezes the transcript on a laptop, or replace the transcript while it is open, which gives the diff the whole width but hides what the agent said about it. Which layout should I implement for the Session review panel?",
  markdown: `## Review panel layout

Two layouts work with the current timeline:

- **Beside the conversation**: both stay visible; the transcript narrows to about 60% on a 1440px screen.
- **Over the conversation**: the diff gets the full width; \`Esc\` returns to the transcript.

The first matches [the files panel](https://example.com/files). The second is closer to how the classic review dialog worked, and is simpler to build because it reuses the dialog's keyboard handling.

Which layout should I implement?`,
}

// Clicking the question's header folds it to the header and back, to read the conversation behind it. Folded, it stays
// pending and still blocks a new prompt.
export const ComposerFold = {
  name: "New question UI, fold",
  globals: { theme: "dark" },
  parameters: {
    docs: {
      description: {
        page:
          "Click the question's header to fold it to the header, and click it again, or the chevron beside ×, to unfold it. Hovering the header tints it; with a single question its chevron also shows on hover, and Tab reaches it as a button. The dashes and × keep their own clicks, and folded, a dash switches the question the header shows. Switching questions animates the card's height. Folded, the question still blocks a new prompt.",
      },
    },
  },
  args: { question: "short", series: true },
  argTypes: {
    series: { name: "Several questions", control: "boolean", table: { category: "Question" } },
    question: {
      name: "Question",
      control: { type: "select", labels: { short: "Short", long: "Long sentence", markdown: "Several paragraphs" } },
      options: Object.keys(foldQuestions),
      table: { category: "Question" },
    },
  },
  render: (args: { question: keyof typeof foldQuestions; series: boolean }) => (
    <Show when={`${args.question}:${args.series}`} keyed>
      {(_key) => (
        <SessionPreview
          title="Add the Session review panel"
          description="opencode · question composer"
          document={foldDocument}
          draft="Keep the review panel compact on smaller screens."
          composerPreview={(finish) => (
            <SessionQuestionDockClassic
              request={{
                ...composerAnswerRequest,
                id: "form_fold",
                fields: [
                  { ...composerAnswerRequest.fields[0], description: foldQuestions[args.question] },
                  ...(args.series ? composerAnswerRequest.fields.slice(1) : []),
                ],
              }}
              composer
              respond={(action) =>
                finish(
                  action.type === "reply"
                    ? `Answered locally: ${JSON.stringify(action.answer)}`
                    : "Dismissed the question locally",
                )
              }
            />
          )}
        />
      )}
    </Show>
  ),
}

// Several questions of different lengths and kinds in a row.
export const QuestionSeries = {
  render: () => (
    <SessionPreview
      title="Decide what to build next"
      description="opencode · modular-session-ui"
      document={questionPendingDocument}
      request={{
        type: "question",
        value: {
          ...activeQuestionRequest,
          fields: [
            activeQuestionRequest.fields[0],
            {
              key: "eval",
              type: "string",
              title: "Eval",
              description: "Build the skill-trigger eval: the full list against a budgeted one, on real prompts?",
              options: [
                {
                  value: "build",
                  label: "Build the eval (Recommended)",
                  description: "Measurement only. No change to the product.",
                },
                {
                  value: "trim",
                  label: "Also trim our skills",
                  description: "Eval, plus shorten skill descriptions over 1,024 characters.",
                },
                { value: "later", label: "Not now", description: "Park it." },
              ],
              custom: true,
            },
            {
              ...activeQuestionRequest.fields[1],
              options: [...activeQuestionRequest.fields[1].options, { value: "diagnostics", label: "Diagnostics" }],
            },
            {
              key: "backup",
              type: "string",
              title: "Backup",
              description:
                "motion-lint has five unpushed commits on main, plus other branches and uncommitted edits. Push it to the private repo as a backup?",
              options: [
                {
                  value: "push",
                  label: "Push it (Recommended)",
                  description: "Commit the work in progress to a branch and push everything.",
                },
                { value: "local", label: "Leave local", description: "Don't push." },
              ],
              custom: true,
            },
            {
              key: "levers",
              type: "multiselect",
              title: "Levers",
              description: "Which levers should I build now?",
              options: [
                { value: "sweep", label: "Stale PR sweep" },
                { value: "diet", label: "Review diet" },
                { value: "ladder", label: "Resume ladder" },
                { value: "none", label: "None for now" },
              ],
            },
          ],
        },
      }}
    />
  ),
}

// A question whose text includes a URL to open before answering.
export const LinkPrompt = {
  render: () => (
    <SessionPreview
      title="Harden package publishing"
      description="opencode · release"
      document={questionPendingDocument}
      request={{
        type: "question",
        value: {
          ...activeQuestionRequest,
          fields: [
            {
              key: "approval",
              type: "string",
              title: "Approval",
              description:
                'One more approval (it turns on "require 2FA, disallow tokens" for all 3 packages):\nhttps://www.npmjs.com/auth/cli/2ff15723-dfa2-4eec-addd-53cb3ff7597f',
              options: [{ value: "done", label: "Done", description: "Approved." }],
              custom: true,
            },
          ],
        },
      }}
    />
  ),
}

// A pick-any question with more answers than the dock has room for, then a short one.
export const LongList = {
  render: () => (
    <SessionPreview
      title="Polish the docs site"
      description="opencode · docs"
      document={questionPendingDocument}
      request={{
        type: "question",
        value: {
          ...activeQuestionRequest,
          fields: [
            {
              key: "details",
              type: "multiselect",
              title: "Details",
              description: "Which should the builder add next? Pick any.",
              options: [
                {
                  value: "typography",
                  label: "All typography (Recommended)",
                  description:
                    "Hanging punctuation, tabular figures, typesetting fixes, one label style, accent selection",
                },
                { value: "links", label: "Heading links", description: "Hover shows #, click copies the section link" },
                {
                  value: "contents",
                  label: "Sticky contents list",
                  description: "Section list in the margin on wide screens, highlights where you are",
                },
                { value: "sidenotes", label: "Sidenotes", description: "Margin notes on desktop, inline on phone" },
                { value: "glossary", label: "Glossary terms", description: "Dotted underline, definition on hover" },
                { value: "fade", label: "Scroll fade", description: "Fade the edge of anything that scrolls sideways" },
                { value: "code", label: "Highlighted code lines", description: "Tint the lines that matter" },
                { value: "verdict", label: "Verdict line", description: "Answer or decision first, in the header" },
                {
                  value: "checked",
                  label: "Checked / not checked",
                  description: "Marker for verified vs unverified claims",
                },
                {
                  value: "diagram",
                  label: "Diagram interaction",
                  description: "Hover highlights connections, click enlarges",
                },
                { value: "footer", label: "Footer", description: "Source path to copy, plus the date it was made" },
              ],
            },
            {
              key: "ship",
              type: "string",
              title: "Ship",
              description: "Ship them in one pull request?",
              options: [
                { value: "one", label: "One pull request" },
                { value: "split", label: "One per detail" },
              ],
            },
          ],
        },
      }}
    />
  ),
}

const longMobileOptions = [
  {
    value: "opt-1",
    label: "1. Incremental schema migration with dual-read verification (Recommended)",
    description:
      "Backfill every existing session row in bounded batches while reading from both tables and logging any mismatch before cutover.",
  },
  {
    value: "opt-2",
    label: "2. Blue-green SQLite snapshot swap on daemon restart",
    description:
      "Build a fresh projected database beside the live file during idle windows and atomically swap file descriptors once parity holds.",
  },
  {
    value: "opt-3",
    label: "3. Lazy per-session hydration on first transcript open",
    description:
      "Leave historical sessions untouched at startup and upgrade each transcript inside a single write transaction when opened.",
  },
  {
    value: "opt-4",
    label: "4. Shadow journal replay from durable event log",
    description:
      "Replay ordered session aggregate events into a new read-model table in the background without blocking active prompt drains.",
  },
  {
    value: "opt-5",
    label: "5. Read-only archive boundary for legacy schema versions",
    description:
      "Keep older transcripts viewable through a frozen decoder while writing all newly admitted prompts exclusively to the v4 tables.",
  },
  {
    value: "opt-6",
    label: "6. Checkpoint compaction before running structural DDL",
    description:
      "Truncate the write-ahead log, vacuum dead pages, and verify foreign-key integrity prior to adding the new composite indexes.",
  },
  {
    value: "opt-7",
    label: "7. Partitioned attachment metadata with external blob refs",
    description:
      "Move inline base64 tool outputs into content-addressed files on disk so mobile queries never scan oversized row payloads.",
  },
  {
    value: "opt-8",
    label: "8. Staged rollout gated by workspace recovery marker",
    description:
      "Enable the new projection only after all claimed top-level sessions finish draining cleanly without pending inbox items.",
  },
  {
    value: "opt-9",
    label: "9. Deterministic fixture verification before live migration",
    description:
      "Clone the workspace header and sample fifty recent conversations into a temporary file to benchmark query plans first.",
  },
  {
    value: "opt-10",
    label: "10. Reversible trigger mirror between v3 and v4 columns",
    description:
      "Install temporary SQLite triggers that keep old and new columns synchronized so an older binary can still open the workspace.",
  },
  {
    value: "opt-11",
    label: "11. Offline CLI migration subcommand with progress bar",
    description:
      "Require explicit operator confirmation via opencode db migrate and refuse automatic background writes on startup.",
  },
  {
    value: "opt-12",
    label: "12. Clean slate rebuild of derived read projections only",
    description:
      "Drop disposable summary caches and rebuild every read projection directly from the canonical event history on boot.",
  },
]

const tallMobilePrompt = [
  "Before I run the workspace storage migration on this repository, please review the full rollout plan and confirm how failure recovery should behave if the connection drops mid-run.",
  "Step 1 inspects the active SQLite write-ahead log, verifies that no other local coordinator currently holds a busy execution claim, and records the starting event sequence number in a durable checkpoint row.",
  "Step 2 scans session_inbox for any unconsumed user or synthetic items so steered prompts admitted right before shutdown remain preserved in exact enqueue order without duplicate delivery.",
  "Step 3 creates the new normalized message part tables beside the existing transcript projection, keeping every original row intact until row counts, byte checksums, and foreign-key constraints match across all sessions.",
  "Step 4 streams large diff and terminal output blobs out of inline JSON columns into content-addressed storage files, preventing multi-megabyte rows from stalling mobile timeline queries over remote tunnels.",
  "Step 5 rebuilds the full-text search index and session summary projections in slices of twenty-five conversations per transaction, yielding between slices so interactive HTTP requests and live SSE updates stay responsive.",
  "Step 6 validates cursor pagination from both ends of the longest session timeline, checking that sticky tool headers, collapsed reasoning blocks, and pending permission or question docks restore to identical state.",
  "Step 7 writes a reversible compatibility view so older CLI processes inspecting the same directory fail gracefully with a clear upgrade message rather than corrupting partially migrated state.",
  "Step 8 runs PRAGMA integrity_check and compares aggregate token, cost, and tool-call totals before and after the projection swap to catch any silent truncation in historical metadata.",
  "Step 9 retains the pre-migration backup snapshot in the cache directory for seven days so you can roll back with a single command if any downstream script or plugin depends on the legacy layout.",
  "Step 10 revalidates workspace permissions, active MCP server tool bindings, and pending form or elicitation state so an in-flight agent session resumes cleanly without re-prompting for completed answers.",
  "Step 11 checks disk free space on both the database volume and temporary directory before committing the final rename, ensuring low-storage mobile hosts and containers never wedge mid-checkpoint.",
  "Step 12 emits a structured migration summary event with elapsed wall time, migrated row counts, reclaimed page bytes, and fallback instructions for operators monitoring remote headless servers.",
  "If a power loss, SIGKILL, or mobile network timeout interrupts any of these steps before the final checkpoint commits, how should the server handle the unfinished migration when it starts back up?",
].join(" ")

// Twelve verbose options followed by a question prompt taller than a phone viewport.
export const LongPrompt = {
  render: () => (
    <SessionPreview
      title="Plan the storage migration"
      description="opencode · storage-rollout"
      document={questionPendingDocument}
      request={{
        type: "question",
        value: {
          ...activeQuestionRequest,
          fields: [
            {
              key: "strategy",
              type: "string",
              title: "Strategy",
              description: "Which migration strategy should I use for existing workspace sessions?",
              options: longMobileOptions,
              custom: true,
            },
            {
              key: "recovery",
              type: "string",
              title: "Recovery",
              description: tallMobilePrompt,
              options: [
                {
                  value: "resume",
                  label: "Resume from the last committed slice (Recommended)",
                  description: "Continue from the recorded checkpoint sequence without repeating verified batches.",
                },
                {
                  value: "rollback",
                  label: "Roll back to the pre-migration snapshot automatically",
                  description: "Restore the original file immediately and surface a diagnostic toast in the session.",
                },
                {
                  value: "pause",
                  label: "Pause startup recovery and ask before retrying",
                  description: "Keep the workspace read-only until an explicit retry or rollback choice is confirmed.",
                },
                {
                  value: "rebuild",
                  label: "Discard partial projections and replay from scratch",
                  description: "Drop the incomplete target tables and restart a fresh pass from event sequence zero.",
                },
                {
                  value: "readonly",
                  label: "Serve existing sessions read-only while retrying in background",
                  description: "Allow browsing transcripts immediately and unlock new prompts once parity finishes.",
                },
                {
                  value: "export",
                  label: "Export a diagnostic bundle and halt migration",
                  description: "Write schema stats and mismatch logs to disk without touching the live workspace.",
                },
              ],
              custom: true,
            },
          ],
        },
      }}
    />
  ),
}

export const FreeResponse = {
  render: () => (
    <SessionPreview
      title="Name the release"
      description="opencode · release"
      document={questionPendingDocument}
      request={{
        type: "question",
        value: {
          ...activeQuestionRequest,
          fields: [
            {
              key: "name",
              type: "string",
              title: "Release name",
              description: "What should we call this release?",
              custom: true,
            },
          ],
        },
      }}
    />
  ),
}
