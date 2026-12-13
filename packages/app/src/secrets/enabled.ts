import { createServerFlag } from "@/runtime/server/flag"
import type { useData } from "@/runtime/server/current"
import type { Accessor } from "solid-js"

/**
 * The server's opt-in `env_secrets` flag at a location, or at the server's default location when none is given.
 * Off until the server reports it, so no secret UI shows unless the flag is on.
 */
export function createEnvSecretsEnabled(
  data: Accessor<ReturnType<typeof useData> | undefined>,
  directory?: Accessor<string | undefined>,
) {
  return createServerFlag(data, "env_secrets", directory)
}
