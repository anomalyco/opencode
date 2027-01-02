import { connectStdio } from "./promise"
import type { Driver, FromStdioInput, HostIdentity } from "./promise-types"

export type { Driver, FromStdioInput, HostIdentity }

export const fromStdio: (input: FromStdioInput) => Promise<Driver> = connectStdio
