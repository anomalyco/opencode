import { createEffect, type Accessor } from "solid-js"
import type { useData } from "@/runtime/server/current"

/**
 * The server's opt-in `env_secrets` flag at a location, or at the server's default location when none is given.
 * Off until the server reports it, so no secret UI shows unless the flag is on.
 */
export function createEnvSecretsEnabled(
  data: Accessor<ReturnType<typeof useData> | undefined>,
  directory?: Accessor<string | undefined>,
) {
  const ref = () => {
    const value = directory?.()

    return value ? { directory: value } : undefined
  }

  createEffect(() => void data()?.location.flags.sync(ref()).catch(() => undefined))

  return () => data()?.location.flag("env_secrets", ref()) === true
}
