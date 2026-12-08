export * as WindowsDirectory from "./windows-directory.js"

/** Without `bun:ffi` (the Node build), assume Windows' default directory rather than trust the environment. */
export const system = () => "C:\\Windows"
