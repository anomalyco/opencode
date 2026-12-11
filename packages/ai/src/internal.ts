import { httpFailure } from "./route/executor.js"

export { Api } from "./api.js"
export { Auth } from "./route/auth.js"
export { ProviderShared } from "./protocols/shared.js"

/** HTTP failure classification, for core's tests to build the errors built-in APIs fail with. */
export const RequestExecutor = { httpFailure }
