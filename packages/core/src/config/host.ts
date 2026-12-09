export * as ConfigHost from "./host.js"

import os from "os"

/** Without `bun:ffi` (the Node build), assume Windows' default directory rather than trust the environment. */
export const windowsDirectory = () => "C:\\Windows"

/** Node reads the effective user's account name from the user database, never `$USER`. */
export const userName = () => os.userInfo().username
