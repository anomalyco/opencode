import { createEffect, type Accessor } from "solid-js"
import type { createData } from "@opencode/client/solid"
import type { ConfigFlag } from "@opencode/schema/config/flag"
import { useData } from "@/runtime/server/current"

type FlagData = Pick<ReturnType<typeof createData>, "location">

const locationRef = (directory?: Accessor<string | undefined>) => {
  const value = directory?.()

  return value ? { directory: value } : undefined
}

/**
 * Whether the server reports `key` at a location, from the flags the client keeps in sync. Off until the server
 * reports it, so UI behind a flag stays hidden on a server that does not know it.
 */
export function createServerFlag(
  data: Accessor<FlagData | undefined>,
  key: ConfigFlag.UiKey,
  directory?: Accessor<string | undefined>,
) {
  const ref = () => locationRef(directory)

  createEffect(() => void data()?.location.flags.sync(ref()).catch(() => undefined))

  return () => data()?.location.flag(key, ref()) === true
}

/**
 * Whether the server has answered with its flag list at a location. Every flag reads as off until then, and a failed
 * sync leaves it unanswered, so a gate that must not fail open waits on this too.
 */
export function createServerFlagsReady(data: Accessor<FlagData | undefined>, directory?: Accessor<string | undefined>) {
  return () => data()?.location.flags.list(locationRef(directory)) !== undefined
}

/** `createServerFlag` for the current server, at its default location unless `directory` is given. */
export function useServerFlag(key: ConfigFlag.UiKey, directory?: Accessor<string | undefined>) {
  const data = useData()

  return createServerFlag(() => data, key, directory)
}

/** `createServerFlagsReady` for the current server, at its default location unless `directory` is given. */
export function useServerFlagsReady(directory?: Accessor<string | undefined>) {
  const data = useData()

  return createServerFlagsReady(() => data, directory)
}
