import { Workspace } from "@opencode/schema/workspace"
import type { HostIdentity, PromiseWorkspaceProvider } from "./promise-types"

export const Binding = Workspace.Binding
export type Binding = Workspace.Binding

export const Error = Workspace.ProviderError
export type Error = Workspace.ProviderError

export const ProviderNotFound = Workspace.ProviderNotFound
export type ProviderNotFound = Workspace.ProviderNotFound

export type Interface = PromiseWorkspaceProvider
export type { HostIdentity }

export const define = (provider: Interface): Interface => provider
