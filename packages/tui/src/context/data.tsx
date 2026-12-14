import { createData } from "@opencode/client/solid"
import { withMediaRefs, type LocationRef, type SessionInfo } from "@opencode/client"
import type { Plugin } from "@opencode/plugin/tui"
import { createEffect, on, onCleanup } from "solid-js"
import { createStore } from "solid-js/store"
import { createSimpleContext } from "./helper"
import { useRoute } from "./route"
import { useClient } from "./client"
import { useTranscriptMedia } from "../config/flag"

export { locationKey } from "@opencode/client/solid"
export type { FormWithLocation } from "@opencode/client/solid"

export const {
  use: useData,
  provider: DataProvider,
  context: DataContext,
} = createSimpleContext({
  name: "Data",
  init: (props: { directory: string }) => {
    const client = useClient()
    const transcriptMedia = useTranscriptMedia()
    const data = createData({
      // Only the transcript store reads stored media as `media:<hash>` refs; plugins and other callers keep inline bytes.
      api: () => withMediaRefs(client.api),
      event: client.event,
      connection: client.connection,
      directory: props.directory,
      // Live tool events carry screenshots as inline base64, which open tabs would otherwise hold for the whole run.
      // Read per event, so toggling previews applies to new results without a restart.
      omitToolFileData: () => !transcriptMedia(),
    })
    // Turning previews on brings back the screenshots dropped while they were off.
    createEffect(
      on(
        transcriptMedia,
        (preview) => {
          if (preview) void data.session.message.restoreFiles()
        },
        { defer: true },
      ),
    )
    // /btw is experimental. Keep its parent links separate from ordinary Session.Info.
    // Create/list already tell us the parent. A direct link to a fork needs one lookup.
    const [sides, setSides] = createStore<Record<string, string | null | undefined>>({})
    const route = useRoute()
    onCleanup(
      client.event.on("session.forked", (event) => {
        setSides(event.data.sessionID, event.metadata?.sideThread === true ? event.data.parentID : null)
      }),
    )
    onCleanup(client.event.on("session.deleted", (event) => setSides(event.data.sessionID, undefined)))
    createEffect(() => {
      if (route.data.type !== "session") return
      const sessionID = route.data.sessionID
      if (!data.session.get(sessionID)?.fork || sides[sessionID] !== undefined) return
      void client.api.experimental.session.side
        .metadata({ sessionID })
        .then((metadata) => setSides(sessionID, metadata?.mainSessionID ?? null))
        .catch(() => undefined)
    })
    data satisfies Plugin.Context["data"]
    const [generatingTitles, setGeneratingTitles] = createStore<Record<string, boolean | undefined>>({})
    return {
      ...data,
      location: {
        ...data.location,
        async sync(ref?: LocationRef) {
          await data.location.syncInfo(ref)
          await Promise.all([data.location.sync(ref), data.location.config.sync(ref)])
        },
      },
      session: {
        ...data.session,
        sideParent: (id: string) => sides[id] ?? undefined,
        rememberSide(parent: string, thread: SessionInfo) {
          setSides(thread.id, parent)
          data.session.remember(thread)
        },
        title: {
          pending: (sessionID: string) => generatingTitles[sessionID] === true,
          async generate(sessionID: string) {
            if (generatingTitles[sessionID]) return
            setGeneratingTitles(sessionID, true)
            await client.api.session
              .update({ sessionID, title: "" })
              .then(() => {
                // The HTTP response can beat the renamed event. Keep pending until the new title is projected locally.
                data.session.invalidate(sessionID)
                return data.session.sync(sessionID)
              })
              .finally(() => setGeneratingTitles(sessionID, undefined))
          },
        },
      },
    }
  },
})
