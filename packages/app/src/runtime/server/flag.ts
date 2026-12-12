import { createEffect, type Accessor } from "solid-js"
import type { createData } from "@opencode/client/solid"
import type { ConfigFlag } from "@opencode/schema/config/flag"
import { useData } from "@/runtime/server/current"

type FlagData = Pick<ReturnType<typeof createData>, "location">

/**
 * Whether the server reports `key` at a location, from the flags the client keeps in sync. Off until the server
 * reports it, so UI behind a flag stays hidden on a server that does not know it.
 */
export function createServerFlag(
  data: Accessor<FlagData | undefined>,
  key: ConfigFlag.UiKey,
  directory?: Accessor<string | undefined>,
) {
  const ref = () => {
    const value = directory?.()

    return value ? { directory: value } : undefined
  }

  createEffect(() => void data()?.location.flags.sync(ref()).catch(() => undefined))

  return () => data()?.location.flag(key, ref()) === true
}

/** `createServerFlag` for the current server, at its default location unless `directory` is given. */
export function useServerFlag(key: ConfigFlag.UiKey, directory?: Accessor<string | undefined>) {
  const data = useData()

  return createServerFlag(() => data, key, directory)
}
