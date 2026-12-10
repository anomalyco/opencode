import { httpFailure } from "./route/executor.js"

export { Api } from "./api.js"
export { Auth } from "./route/auth.js"
export { ProviderShared } from "./protocols/shared.js"

/** HTTP failure classification for the AI SDK bridge. */
export const RequestExecutor = { httpFailure }
