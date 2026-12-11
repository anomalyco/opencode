import path from "path"

export const VERSION = "16.0.0"
// SHA-256 of each release asset, from the `<asset>.sha256` files published with ripgrep 16.0.0. Release assets
// can be replaced after publication, so a download is only written and run when it matches the pinned hash.
export const PLATFORM = {
  "arm64-darwin": {
    platform: "aarch64-apple-darwin",
    extension: "tar.gz",
    sha256: "5a145656d5067144001bfce6648767fd3254599aa736f1ffdb7fb907760b8ca1",
  },
  "arm64-linux": {
    platform: "aarch64-unknown-linux-gnu",
    extension: "tar.gz",
    sha256: "0b0bddcfaf42be1f3c56bf929d70defd1a2d96f2577aecbd7029a3734ddb4740",
  },
  "arm64-linux-musl": {
    platform: "aarch64-unknown-linux-musl",
    extension: "tar.gz",
    sha256: "374f1886be881e8e8683d7107278f7af1b6017fda75eb97de71f5783f42b0110",
  },
  "arm64-android": {
    platform: "aarch64-unknown-linux-musl",
    extension: "tar.gz",
    sha256: "374f1886be881e8e8683d7107278f7af1b6017fda75eb97de71f5783f42b0110",
  },
  "x64-darwin": {
    platform: "x86_64-apple-darwin",
    extension: "tar.gz",
    sha256: "aa9183b0e0bfac03c5818895ad18b75001c402d230063898abfe5a58cd413caa",
  },
  "x64-linux": {
    platform: "x86_64-unknown-linux-musl",
    extension: "tar.gz",
    sha256: "54268ab4643c00a290a29b0086066d64b3f56236dd805ec64629a86f9bd29fd0",
  },
  "arm64-win32": {
    platform: "aarch64-pc-windows-msvc",
    extension: "zip",
    sha256: "3302ede09745d33ca2b287bf3c6434c54cb35c3b408a7d3a265939961add5a1a",
  },
  "ia32-win32": {
    platform: "i686-pc-windows-msvc",
    extension: "zip",
    sha256: "13516d80b8851949e5929b27accfa07b5df2228791f93f8422a6c7a25b7b2980",
  },
  "x64-win32": {
    platform: "x86_64-pc-windows-msvc",
    extension: "zip",
    sha256: "f418ae83e63046a94a7b5f3a44bf3a169f66e689164856ecee02547131c73931",
  },
} as const

// The command that unpacks a release asset into `dir`, run with `dir` as its working directory, on this host.
// Windows hosts use the bsdtar in System32 (Windows 10 1803+), not PowerShell, which policy can block. Git's GNU
// tar can come first on PATH, can't read zip and takes "C:" for a remote host, so the system copy is called by
// path. bsdtar decodes its arguments in the ANSI code page, so it only sees the archive's ASCII name: a profile path
// such as C:\Users\用户 would otherwise reach it as C:\Users\??.
export function extraction(archive: string, dir: string, extension: "zip" | "tar.gz") {
  if (process.platform === "win32")
    return {
      command: path.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe"),
      args: ["-xf", path.relative(dir, archive)],
    }
  if (extension === "zip") return { command: "unzip", args: ["-oq", archive, "-d", dir] }
  return { command: "tar", args: ["-xzf", archive, "-C", dir] }
}
