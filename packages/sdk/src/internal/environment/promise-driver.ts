import { makeDriver, makeMemory } from "./promise"
import type { Driver, MakeDriverInput, MemoryDriver } from "./promise-types"

export type {
  Driver,
  DriverOptions,
  EnvironmentFilesImpl,
  ExecInput,
  ExecProcess,
  MakeDriverInput,
  MemoryDriver,
} from "./promise-types"

export const make: (impl: MakeDriverInput) => Driver = makeDriver
export const memory: () => MemoryDriver = makeMemory
