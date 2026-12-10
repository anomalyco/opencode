import { Match, Switch } from "solid-js"
import type { PullRequestStatus } from "./github-pr"

const LABELS: Record<PullRequestStatus, string> = {
  open: "Open pull request",
  draft: "Draft pull request",
  merged: "Merged pull request",
  closed: "Closed pull request",
}

const COLORS: Record<PullRequestStatus, string> = {
  open: "var(--v2-state-fg-success)",
  draft: "var(--v2-icon-icon-muted)",
  merged: "var(--v2-agent-writer-solid)",
  closed: "var(--v2-state-fg-danger)",
}

export function PrStatusIcon(props: { status: PullRequestStatus }) {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      aria-label={LABELS[props.status]}
      class="pointer-events-none size-4 shrink-0"
      style={{ color: COLORS[props.status] }}
    >
      <Switch>
        <Match when={props.status === "open"}>
          <circle cx="4" cy="12" r="1.5" stroke="currentColor" />
          <path
            d="M4.22998 10.4381V5.43807M7.5 4.5H11.75V10.4381M9.5 6.5L7.5 4.5L9.5 2.5"
            stroke="currentColor"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
          <circle cx="4" cy="4" r="1.5" stroke="currentColor" />
          <circle cx="12" cy="12" r="1.5" stroke="currentColor" />
        </Match>
        <Match when={props.status === "draft"}>
          <circle cx="4" cy="12" r="1.5" stroke="currentColor" />
          <path
            d="M4.22998 10.4382V9.18815M4.22998 5.43815V6.68815M11.75 3.25V4.14852M11.75 10.4382V9.53963M11.75 5.94556V7.74259"
            stroke="currentColor"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
          <circle cx="4" cy="4" r="1.5" stroke="currentColor" />
          <circle cx="12" cy="12" r="1.5" stroke="currentColor" />
        </Match>
        <Match when={props.status === "closed"}>
          <circle cx="4" cy="12" r="1.5" stroke="currentColor" />
          <path
            d="M4.22998 10.438V5.43799M11.75 8.5V10.438"
            stroke="currentColor"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
          <path
            d="M13.5 2.5L11.5 4.5M11.5 4.5L9.5 6.5M11.5 4.5L13.5 6.5M11.5 4.5L9.5 2.5"
            stroke="currentColor"
            stroke-linecap="round"
          />
          <circle cx="4" cy="4" r="1.5" stroke="currentColor" />
          <circle cx="12" cy="12" r="1.5" stroke="currentColor" />
        </Match>
        <Match when={props.status === "merged"}>
          <circle cx="4" cy="12" r="1.5" stroke="currentColor" />
          <path
            d="M4.22998 10.438V6.5M4.22998 6.5V5.43799M4.22998 6.5C4.81999 7.33333 6.9 9 10.5 9"
            stroke="currentColor"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
          <circle cx="4" cy="4" r="1.5" stroke="currentColor" />
          <circle cx="12" cy="9" r="1.5" stroke="currentColor" />
        </Match>
      </Switch>
    </svg>
  )
}

export function ConsoleIcon() {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 512 512"
      fill="none"
      aria-hidden="true"
      class="pointer-events-none size-4 shrink-0"
    >
      <rect width="512" height="512" rx="96" fill="#131010" />
      <path d="M320 224V352H192V224H320Z" fill="#5A5858" />
      <path fill-rule="evenodd" clip-rule="evenodd" d="M384 416H128V96H384V416ZM320 160H192V352H320V160Z" fill="white" />
    </svg>
  )
}
