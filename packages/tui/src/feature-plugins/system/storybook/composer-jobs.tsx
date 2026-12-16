import type { JobInfo, SessionMessageInfo } from "@opencode/client"
import type { Plugin } from "@opencode/plugin/tui"
import { createSignal } from "solid-js"
import { useMediaJobs } from "../../../config/flag"
import { ClientContext, useClient } from "../../../context/client"
import { DataContext, useData } from "../../../context/data"
import { Composer } from "../../../routes/session/composer"
import { useTerminalDimensions } from "../../../util/terminal-dimensions"
import { PromptFooter } from "../../prompt/footer"
import { StoryFooter } from "./footer"
import type { Story } from "./index"

const sessionID = "fixture-jobs"
const running = { sessionID, status: "running" } as const

const initial = (now: number): JobInfo[] => [
  { ...running, kind: "codemode", id: "cm_fixture", time: { started: now - 95_000 } },
  {
    ...running,
    kind: "video",
    id: "video_fixture_1",
    time: { started: now - 184_000 },
    path: "/work/renders/launch-teaser.mp4",
    progress: { progress: 0.4 },
  },
  {
    ...running,
    kind: "video",
    id: "video_fixture_2",
    time: { started: now - 61_000 },
    path: "/work/renders/launch-teaser-b-roll-wide-angle-second-take-with-captions.mp4",
    progress: { message: "Queued" },
  },
  {
    ...running,
    kind: "image",
    id: "image_fixture",
    time: { started: now - 8_000 },
    path: "/work/renders/poster",
    model: "opencode/gpt-image-2",
  },
]

// The execute call that moved the fixture script to the background, which names its row.
const messages: SessionMessageInfo[] = [
  {
    id: "fixture-message",
    type: "assistant",
    agent: "build",
    model: { providerID: "fixture", id: "fixture" },
    time: { created: 0, completed: 1 },
    content: [
      {
        type: "tool",
        id: "fixture-execute",
        name: "execute",
        time: { created: 0, completed: 1 },
        state: {
          status: "completed",
          input: { code: "const renders = await Promise.all(shots.map(render))" },
          content: [{ type: "text", text: "Script cm_fixture started in the background." }],
          metadata: { jobID: "cm_fixture" },
        },
      },
    ],
  },
]

function JobsStory(props: { context: Plugin.Context }) {
  const dimensions = useTerminalDimensions()
  const theme = props.context.theme
  const data = useData()
  const client = useClient()
  const mediaJobs = useMediaJobs()
  const [jobs, setJobs] = createSignal(initial(Date.now()))
  const remove = (id: string) => setJobs((list) => list.filter((job) => job.id !== id))
  const add = (job: (now: number, id: string) => JobInfo) =>
    setJobs((list) => [...list, job(Date.now(), `fixture_${Date.now()}_${list.length}`)])

  const fixtureData = {
    ...data,
    job: { ...data.job, list: () => jobs() },
    session: {
      ...data.session,
      message: { ...data.session.message, list: () => messages },
    },
  }
  // Cancelling only removes the fixture job, so the story is safe to explore repeatedly.
  const fixtureClient = {
    ...client,
    api: {
      ...client.api,
      experimental: {
        ...client.api.experimental,
        job: { ...client.api.experimental.job, cancel: async (input: { id: string }) => void remove(input.id) },
      },
    },
  }
  const back = () => props.context.ui.router.navigate({ type: "plugin", name: "storybook" })
  const command = (bind: string, title: string, run: () => void) => ({ bind, title, group: "Storybook", run })
  const commands = [
    command("v", "add video", () =>
      add((now, id) => ({
        ...running,
        kind: "video",
        id,
        time: { started: now },
        path: `/work/renders/shot-${id.slice(-2)}.mp4`,
      })),
    ),
    command("i", "add image", () =>
      add((now, id) => ({
        ...running,
        kind: "image",
        id,
        time: { started: now },
        path: `/work/renders/still-${id.slice(-2)}`,
        model: "opencode/gpt-image-2",
      })),
    ),
    command("s", "add script", () =>
      add((now, id) => ({ ...running, kind: "codemode", id, title: "Code Mode script", time: { started: now } })),
    ),
    command("p", "advance progress", () =>
      setJobs((list) =>
        list.map((job) =>
          job.kind === "video" && job.progress?.progress !== undefined
            ? { ...job, progress: { progress: (job.progress.progress + 0.2) % 1.2 } }
            : job,
        ),
      ),
    ),
    command("x", "finish oldest", () => setJobs((list) => list.slice(1))),
    command("r", "reset", () => setJobs(initial(Date.now()))),
  ]
  // The composer owns its own input mode, so the story's keys bind in every mode.
  props.context.keymap.layer(() => ({ mode: "global", commands }))

  return (
    <box
      width={dimensions().width}
      height={dimensions().height}
      flexDirection="column"
      backgroundColor={theme.background.base}
    >
      <box flexGrow={1} />
      <DataContext.Provider value={fixtureData}>
        <ClientContext.Provider value={fixtureClient}>
          <box paddingLeft={2} paddingRight={2} flexShrink={0}>
            <PromptFooter
              context={{ ...props.context, data: fixtureData }}
              sessionID={sessionID}
              mode="normal"
              showDetails={false}
              mediaJobs={mediaJobs()}
            />
          </box>
          <Composer sessionID={sessionID} open={true} defaultTab="jobs" onClose={back} />
        </ClientContext.Provider>
      </DataContext.Provider>
      <StoryFooter
        context={props.context}
        title="storybook / composer jobs"
        details={[`${jobs().length} running`, `media_jobs ${mediaJobs() ? "on" : "off"}`]}
        message="Image and video jobs list with the scripts while media_jobs is on; ↑↓ select, ctrl+d cancels a row"
        controls={[
          ...commands.map((entry) => ({ shortcut: entry.bind, label: entry.title })),
          { shortcut: "esc", label: "back" },
        ]}
      />
    </box>
  )
}

export const jobsStory: Story = {
  id: "composer-jobs",
  title: "Composer jobs: scripts, images and videos",
  render: (context) => <JobsStory context={context} />,
}
