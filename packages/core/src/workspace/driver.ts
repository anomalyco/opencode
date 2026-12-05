export * as WorkspaceDriver from "./driver.js"

import { Workspace } from "@opencode/schema/workspace"
import { Context, Effect } from "effect"
import type { Scope } from "effect"
import type { EnvironmentDriver } from "../environment/driver.js"
import { Identity } from "../machine/identity.js"
import { WorkspaceProvider } from "./provider.js"

export const Binding = Workspace.Binding
export type Binding = Workspace.Binding

export const Error = Workspace.ProviderError
export type Error = Workspace.ProviderError

export const ProviderNotFound = Workspace.ProviderNotFound
export type ProviderNotFound = Workspace.ProviderNotFound

export interface Interface {
  /**
   * Static environment defaults (`path`, `shell`, `rg`, `home`) known before connecting, so callers
   * (such as shell permission scanning and path resolution) can read them without waking a cold workspace.
   */
  readonly options?: EnvironmentDriver.DriverOptions
  /**
   * Get-or-create the provider resource backing this logical workspace.
   *
   * MUST be idempotent per `workspaceID`: core retries the same ID after
   * failures and process crashes, including a crash between a successful
   * create and the binding being persisted, and another process may race the
   * same ID. Key the resource by `workspaceID` (a provider tag or a
   * deterministic name) and adopt an existing match instead of creating a
   * duplicate.
   */
  readonly create: (input: {
    readonly workspaceID: Workspace.ID
  }) => Effect.Effect<{ readonly binding: Binding }, Error, Identity.Service>
  readonly connect: (input: {
    readonly workspaceID: Workspace.ID
    readonly binding: Binding
    readonly saveBinding: (binding: Binding) => Effect.Effect<void>
  }) => Effect.Effect<EnvironmentDriver.Driver, Error, Scope.Scope | Identity.Service>
  readonly suspendForIdle: (input: {
    readonly workspaceID: Workspace.ID
    readonly binding: Binding
    readonly saveBinding: (binding: Binding) => Effect.Effect<void>
  }) => Effect.Effect<void, Error>
  /**
   * Release the provider resource for this workspace.
   *
   * `binding` is null when none was persisted: the workspace was never
   * provisioned, or provisioning was interrupted mid-create. Look up any
   * resource previously created for `workspaceID` and clean it up, treating
   * absence as success.
   */
  readonly destroy: (input: {
    readonly workspaceID: Workspace.ID
    readonly binding: Binding | null
  }) => Effect.Effect<void, Error>
}

const restrictedIdentity = (hostIdentity: WorkspaceProvider.HostIdentity) =>
  Identity.Service.of({
    publicKey: hostIdentity.publicKey,
    sign: hostIdentity.sign,
    seed: () =>
      Effect.fail(new Identity.InvalidKey({ file: "workspace", reason: "seed is not exposed to workspace drivers" })),
  })

/** Adapts a legacy `WorkspaceDriver.Interface` (reading `Identity.Service` from context) to a `WorkspaceProvider.Interface`. */
export const toProvider = (driver: Interface): WorkspaceProvider.Interface => ({
  ...(driver.options ? { options: driver.options } : {}),
  create: ({ workspaceID, hostIdentity }) =>
    driver.create({ workspaceID }).pipe(Effect.provideService(Identity.Service, restrictedIdentity(hostIdentity))),
  connect: ({ workspaceID, binding, saveBinding, hostIdentity }) =>
    driver
      .connect({ workspaceID, binding, saveBinding })
      .pipe(Effect.provideService(Identity.Service, restrictedIdentity(hostIdentity))),
  suspendForIdle: (input) => driver.suspendForIdle(input),
  destroy: (input) => driver.destroy(input),
})

export const make = (driver: Interface) => driver

/** @deprecated Use `WorkspaceDriver.registryNode` or `WorkspaceProvider.registryNode`. Removed in the next minor. */
export interface Registry {
  readonly get: (provider: string) => Effect.Effect<Interface, ProviderNotFound>
}

/** @deprecated Use `WorkspaceDriver.registryNode` or `WorkspaceProvider.registryNode`. Removed in the next minor. */
export class RegistryService extends Context.Service<RegistryService, Registry>()(
  "@opencode/WorkspaceDriverRegistry",
) {}

/** @deprecated Use `WorkspaceDriver.registryNode` or `WorkspaceProvider.registryNode`. Removed in the next minor. */
export const registry = (drivers: Readonly<Record<string, Interface>>): Registry => ({
  get: (provider) => {
    const driver = Object.hasOwn(drivers, provider) ? drivers[provider] : undefined
    return driver ? Effect.succeed(driver) : Effect.fail(new ProviderNotFound({ provider }))
  },
})

export const registryNode = (drivers: Readonly<Record<string, Interface>>) =>
  WorkspaceProvider.registryNode(
    Object.fromEntries(Object.entries(drivers).map(([name, driver]) => [name, toProvider(driver)])),
  )

export const node = WorkspaceProvider.node
