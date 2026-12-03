import path from "path"

export const VERSION = "15.2.0"
// SHA-256 of each release asset, from the `<asset>.sha256` files published with ripgrep 15.2.0. Release assets
// can be replaced after publication, so a download is only written and run when it matches the pinned hash.
export const PLATFORM = {
  "arm64-darwin": {
    platform: "aarch64-apple-darwin",
    extension: "tar.gz",
    sha256: "3750b2e93f37e0c692657da574d7019a101c0084da05a790c83fd335bad973e4",
  },
  "arm64-linux": {
    platform: "aarch64-unknown-linux-gnu",
    extension: "tar.gz",
    sha256: "a740b91c82eaf9914cfedd353572f2791cbe0162c84101ee0951058f4dcbc90d",
  },
  "arm64-linux-musl": {
    platform: "aarch64-unknown-linux-musl",
    extension: "tar.gz",
    sha256: "800b1e7206afe799dfb5a6901f23147cfaabe0e52210538100f61e86e1740915",
  },
  "x64-darwin": {
    platform: "x86_64-apple-darwin",
    extension: "tar.gz",
    sha256: "af7825fcc69a2afc7a7aea55fc9af90e26421d8f20fe59df32e233c0b8a231c1",
  },
  "x64-linux": {
    platform: "x86_64-unknown-linux-musl",
    extension: "tar.gz",
    sha256: "33e15bcf1624b25cdd2a55813a47a2f95dbe126268203e76aa6a585d1e7b149c",
  },
  "arm64-win32": {
    platform: "aarch64-pc-windows-msvc",
    extension: "zip",
    sha256: "e4abca10c3a64ebea742667dd7009449d49403db5460dd6873e389fa2945360f",
  },
  "ia32-win32": {
    platform: "i686-pc-windows-msvc",
    extension: "zip",
    sha256: "9bf73bdb3fda9ad4b0235e1295b02c717031c986afa4d7c05dd0af8b74010a95",
  },
  "x64-win32": {
    platform: "x86_64-pc-windows-msvc",
    extension: "zip",
    sha256: "71b2fef860abe467217a538ff31de02f5258807c0129f771846f87bd029aafc5",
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
