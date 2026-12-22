export * as WorkspaceProvider from "./provider.js"

import { Workspace } from "@opencode/schema/workspace"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer } from "effect"
import type { Scope } from "effect"
import type { EnvironmentDriver } from "../environment/driver.js"
import type { Identity } from "../machine/identity.js"

export const Binding = Workspace.Binding
export type Binding = Workspace.Binding

export const Error = Workspace.ProviderError
export type Error = Workspace.ProviderError

export const ProviderNotFound = Workspace.ProviderNotFound
export type ProviderNotFound = Workspace.ProviderNotFound

/** Narrow host-identity capability passed to providers: reads the home public key and signs handshakes, never exposing the seed. */
export type HostIdentity = Identity.Signer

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
    readonly hostIdentity: HostIdentity
  }) => Effect.Effect<{ readonly binding: Binding }, Error>
  readonly connect: (input: {
    readonly workspaceID: Workspace.ID
    readonly binding: Binding
    readonly saveBinding: (binding: Binding) => Effect.Effect<void>
    readonly hostIdentity: HostIdentity
  }) => Effect.Effect<EnvironmentDriver.Driver, Error, Scope.Scope>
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

export const define = (provider: Interface) => provider

export interface Registry {
  readonly get: (provider: string) => Effect.Effect<Interface, ProviderNotFound>
}

export class RegistryService extends Context.Service<RegistryService, Registry>()(
  "@opencode/WorkspaceProviderRegistry",
) {}

export const registry = (providers: Readonly<Record<string, Interface>>): Registry => ({
  get: (provider) => {
    const found = Object.hasOwn(providers, provider) ? providers[provider] : undefined
    return found ? Effect.succeed(found) : Effect.fail(new ProviderNotFound({ provider }))
  },
})

export const registryNode = (providers: Readonly<Record<string, Interface>>) =>
  makeGlobalNode({
    service: RegistryService,
    layer: Layer.succeed(RegistryService, RegistryService.of(registry(providers))),
    deps: [],
  })

export const node = registryNode({})
