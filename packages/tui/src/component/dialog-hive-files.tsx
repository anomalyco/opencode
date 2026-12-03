import type { ExperimentalHiveFilesOutput } from "@opencode/client"
import os from "node:os"
import path from "node:path"
import { createMemo, createSignal, onMount } from "solid-js"
import { useClient } from "../context/client"
import { useHive } from "../context/hive"
import { useDialog } from "../ui/dialog"
import { DialogPrompt } from "../ui/dialog-prompt"
import { DialogSelect } from "../ui/dialog-select"
import { useToast } from "../ui/toast"
import { DialogHiveConfirm } from "./dialog-hive"

/** Picks a swarm profile or stack JSON file from the server's file system and adds it to Hive. */
export function DialogHiveFiles(props: { kind: "swarm" | "stack" }) {
  const hive = useHive()
  const client = useClient()
  const dialog = useDialog()
  const toast = useToast()
  const [listing, setListing] = createSignal<ExperimentalHiveFilesOutput["data"]>()
  const label = () => (props.kind === "swarm" ? "profile" : "stack")

  const load = (directory?: string) =>
    client.api.experimental.hive
      .files({ location: hive.location(), directory })
      .then((result) => setListing(result.data))
      .catch(toast.error)
  onMount(() => void load())

  const add = (path: string, replace: boolean) =>
    props.kind === "swarm"
      ? client.api.experimental.hive.swarmAdd({ location: hive.location(), path, replace })
      : client.api.experimental.hive.stackAdd({ location: hive.location(), path, replace })

  // Leaves every dialog opened above the Hive dialog, which is the first in the stack.
  const finish = (name: string) => {
    while (dialog.stack.length > 1) dialog.pop()
    toast.show({ variant: "success", message: `Added ${label()} ${name}` })
  }

  const submit = (path: string) =>
    add(path, false)
      .then((result) => {
        if (!result.data.exists) return finish(result.data.name)
        dialog.push(() => (
          <DialogHiveConfirm
            title={`Replace ${result.data.name}?`}
            confirm="Replace"
            onConfirm={() =>
              void add(path, true)
                .then((replaced) => finish(replaced.data.name))
                .catch(toast.error)
            }
          />
        ))
      })
      .catch(toast.error)

  const options = createMemo(() => {
    const current = listing()
    if (!current) return []
    const entries = [...current.entries].sort(
      (a, b) => (a.type === b.type ? a.name.localeCompare(b.name) : a.type === "directory" ? -1 : 1),
    )
    return [
      ...(current.parent ? [{ title: "..", value: current.parent }] : []),
      ...entries.map((entry) => ({ title: entry.type === "directory" ? `${entry.name}/` : entry.name, value: entry.path })),
    ]
  })

  return (
    <DialogSelect
      title={`Add ${label()}: ${listing()?.directory ?? "…"}`}
      renderFilter={false}
      options={options()}
      emptyView={<text>No JSON files here.</text>}
      onSelect={(option) => {
        const current = listing()
        const entry = current?.entries.find((item) => item.path === option.value)
        if (option.title === ".." || entry?.type === "directory") return void load(option.value)
        void submit(option.value)
      }}
      actions={[
        {
          command: "dialog.hive.files.path",
          title: "type a path",
          bind: "p",
          selection: "none",
          onTrigger: () =>
            dialog.push(() => (
              <DialogPrompt
                title={`Path of the ${label()} file`}
                placeholder="/path/to/file.json"
                onConfirm={(value) => {
                  const picked = hivePathFromInput(value)
                  if (picked) void submit(picked)
                }}
              />
            )),
        },
      ]}
    />
  )
}

/**
 * Turns a typed path into a file path: Windows Explorer's "Copy as path" adds surrounding quotes, and `~` stands
 * for the home directory of the machine running the TUI.
 */
export function hivePathFromInput(input: string) {
  const unquoted = input.trim().replace(/^(["'])(.*)\1$/, "$2").trim()
  const home = unquoted.match(/^~(?:[\\/](.*))?$/)
  if (!home) return unquoted
  return path.join(os.homedir(), (home[1] ?? "").replace(/\\/g, "/"))
}
