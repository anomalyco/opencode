// Pure-TypeScript binary size and `.text` section inspector for PE, Mach-O (thin/fat), and ELF.
// Reads only object headers instead of mapping entire executables into memory.
import { closeSync, existsSync, openSync, readSync, statSync } from "node:fs"
import { dirname, join } from "node:path"

import { findCompanionDll, resolveAppExecutable } from "./variant"

export interface BinarySizeReport {
  exePath: string
  dllPath: string | null
  exeBytes: number
  dllBytes: number
  textBytes: number
  wasmBytes: number
  wasmBrBytes: number
  totalBytes: number
}

const FAT_MAGIC = 0xcafebabe
const FAT_CIGAM = 0xbebafeca
const FAT_MAGIC_64 = 0xcafebabf
const FAT_CIGAM_64 = 0xbfbafeca
const MH_MAGIC_64 = 0xfeedfacf
const MH_CIGAM_64 = 0xcffaedfe
const LC_SEGMENT_64 = 0x19
const CPU_TYPE_ARM64 = 0x0100000c
const CPU_TYPE_X86_64 = 0x01000007

/** Measures executable, companion DLL, `.text` section, and optional WebAssembly bundle sizes. */
export function measureBinarySize(targetPath: string): BinarySizeReport {
  const resolved = resolveAppExecutable(targetPath)
  const exeBytes = statSync(resolved.exe).size
  const dllPath = findCompanionDll(resolved.exe)
  const dllBytes = dllPath ? statSync(dllPath).size : 0
  const textBytes = readTextSectionSize(resolved.exe) + (dllPath ? readTextSectionSize(dllPath) : 0)

  const searchDir = dirname(resolved.exe)
  const wasmPath = firstExisting([join(searchDir, "app_bg.wasm"), join(searchDir, "web", "app_bg.wasm")])
  const wasmBrPath = firstExisting([join(searchDir, "app_bg.wasm.br"), join(searchDir, "web", "app_bg.wasm.br")])
  const wasmBytes = wasmPath ? statSync(wasmPath).size : 0
  const wasmBrBytes = wasmBrPath ? statSync(wasmBrPath).size : 0

  return {
    exePath: resolved.exe,
    dllPath,
    exeBytes,
    dllBytes,
    textBytes,
    wasmBytes,
    wasmBrBytes,
    totalBytes: exeBytes + dllBytes,
  }
}

/** Parses `.text` (PE/ELF) or `__TEXT.__text` (Mach-O 64-bit) byte size, returning 0 if unrecognized. */
export function readTextSectionSize(filePath: string): number {
  const size = statSync(filePath).size
  if (size < 64) return 0
  const fd = openSync(filePath, "r")
  try {
    const head = readSlice(fd, 0, Math.min(size, 65_536))
    const view = new DataView(head.buffer, head.byteOffset, head.byteLength)
    if (head[0] === 0x4d && head[1] === 0x5a) return parsePeText(fd, size, view)
    if (head[0] === 0x7f && head[1] === 0x45 && head[2] === 0x4c && head[3] === 0x46) return parseElfText(fd, size, head, view)
    const magicBe = view.getUint32(0, false)
    if (magicBe === FAT_MAGIC || magicBe === FAT_MAGIC_64) return parseFatMachO(fd, size, view, magicBe === FAT_MAGIC_64)
    if (magicBe === FAT_CIGAM || magicBe === FAT_CIGAM_64) return parseFatMachO(fd, size, view, magicBe === FAT_CIGAM_64)
    return parseMachO64(fd, size, 0)
  } finally {
    closeSync(fd)
  }
}

function parsePeText(fd: number, fileSize: number, head: DataView): number {
  const peOffset = head.getUint32(0x3c, true)
  if (peOffset + 24 > fileSize) return 0
  const coff = readSlice(fd, peOffset, Math.min(fileSize - peOffset, 24))
  if (coff.length < 24 || coff[0] !== 0x50 || coff[1] !== 0x45 || coff[2] !== 0 || coff[3] !== 0) return 0
  const coffView = new DataView(coff.buffer, coff.byteOffset, coff.byteLength)
  const sectionCount = coffView.getUint16(6, true)
  const optSize = coffView.getUint16(20, true)
  const tableOffset = peOffset + 24 + optSize
  const tableBytes = sectionCount * 40
  if (tableOffset + tableBytes > fileSize || sectionCount === 0) return 0

  const table = readSlice(fd, tableOffset, tableBytes)
  const tableView = new DataView(table.buffer, table.byteOffset, table.byteLength)
  let total = 0
  for (let i = 0; i < sectionCount; i++) {
    const off = i * 40
    const name = readAsciiZ(table, off, 8)
    if (name === ".text") total += tableView.getUint32(off + 16, true)
  }
  return total
}

function parseFatMachO(fd: number, fileSize: number, head: DataView, is64: boolean): number {
  const count = head.getUint32(4, false)
  const entrySize = is64 ? 32 : 20
  if (count === 0 || 8 + count * entrySize > head.byteLength) return 0
  const preferred = process.arch === "arm64" ? CPU_TYPE_ARM64 : CPU_TYPE_X86_64
  let chosenOffset = -1
  let fallbackOffset = -1
  for (let i = 0; i < count; i++) {
    const off = 8 + i * entrySize
    const cpu = head.getUint32(off, false)
    const sliceOffset = is64 ? Number(head.getBigUint64(off + 8, false)) : head.getUint32(off + 8, false)
    if (fallbackOffset < 0) fallbackOffset = sliceOffset
    if (cpu === preferred) {
      chosenOffset = sliceOffset
      break
    }
  }
  const slice = chosenOffset >= 0 ? chosenOffset : fallbackOffset
  return slice >= 0 && slice < fileSize ? parseMachO64(fd, fileSize, slice) : 0
}

function parseMachO64(fd: number, fileSize: number, base: number): number {
  if (base + 32 > fileSize) return 0
  const hdr = readSlice(fd, base, 32)
  const hdrView = new DataView(hdr.buffer, hdr.byteOffset, hdr.byteLength)
  const magic = hdrView.getUint32(0, false)
  const little = magic === MH_CIGAM_64
  if (!little && magic !== MH_MAGIC_64) return 0

  const ncmds = hdrView.getUint32(16, little)
  const cmdsSize = hdrView.getUint32(20, little)
  if (cmdsSize === 0 || base + 32 + cmdsSize > fileSize) return 0

  const cmds = readSlice(fd, base + 32, cmdsSize)
  const view = new DataView(cmds.buffer, cmds.byteOffset, cmds.byteLength)
  let pos = 0
  let total = 0
  for (let i = 0; i < ncmds && pos + 8 <= cmds.length; i++) {
    const cmd = view.getUint32(pos, little)
    const cmdsize = view.getUint32(pos + 4, little)
    if (cmdsize < 8 || pos + cmdsize > cmds.length) break
    if (cmd === LC_SEGMENT_64 && cmdsize >= 72) {
      const segname = readAsciiZ(cmds, pos + 8, 16)
      const nsects = view.getUint32(pos + 64, little)
      if (segname === "__TEXT") {
        for (let s = 0; s < nsects; s++) {
          const sectOff = pos + 72 + s * 80
          if (sectOff + 80 > pos + cmdsize) break
          if (readAsciiZ(cmds, sectOff, 16) === "__text") {
            total += Number(view.getBigUint64(sectOff + 40, little))
          }
        }
      }
    }
    pos += cmdsize
  }
  return total
}

function parseElfText(fd: number, fileSize: number, head: Uint8Array, view: DataView): number {
  const is64 = head[4] === 2
  const little = head[5] === 1
  if (!is64) return parseElf32Text(fd, fileSize, view, little)
  const shoff = Number(view.getBigUint64(40, little))
  const shentsize = view.getUint16(58, little)
  const shnum = view.getUint16(60, little)
  const shstrndx = view.getUint16(62, little)
  if (shoff === 0 || shentsize < 64 || shnum === 0 || shstrndx >= shnum) return 0
  if (shoff + shentsize * shnum > fileSize) return 0

  const table = readSlice(fd, shoff, shentsize * shnum)
  const tv = new DataView(table.buffer, table.byteOffset, table.byteLength)
  const strBase = shstrndx * shentsize
  const strOff = Number(tv.getBigUint64(strBase + 24, little))
  const strSize = Number(tv.getBigUint64(strBase + 32, little))
  if (strOff + strSize > fileSize) return 0
  const strtab = readSlice(fd, strOff, strSize)

  let total = 0
  for (let i = 0; i < shnum; i++) {
    const off = i * shentsize
    const nameOff = tv.getUint32(off, little)
    if (nameOff < strtab.length && readAsciiZ(strtab, nameOff, strtab.length - nameOff) === ".text") {
      total += Number(tv.getBigUint64(off + 32, little))
    }
  }
  return total
}

function parseElf32Text(fd: number, fileSize: number, view: DataView, little: boolean): number {
  const shoff = view.getUint32(32, little)
  const shentsize = view.getUint16(46, little)
  const shnum = view.getUint16(48, little)
  const shstrndx = view.getUint16(50, little)
  if (shoff === 0 || shentsize < 40 || shnum === 0 || shstrndx >= shnum) return 0
  if (shoff + shentsize * shnum > fileSize) return 0

  const table = readSlice(fd, shoff, shentsize * shnum)
  const tv = new DataView(table.buffer, table.byteOffset, table.byteLength)
  const strBase = shstrndx * shentsize
  const strOff = tv.getUint32(strBase + 16, little)
  const strSize = tv.getUint32(strBase + 20, little)
  if (strOff + strSize > fileSize) return 0
  const strtab = readSlice(fd, strOff, strSize)

  let total = 0
  for (let i = 0; i < shnum; i++) {
    const off = i * shentsize
    const nameOff = tv.getUint32(off, little)
    if (nameOff < strtab.length && readAsciiZ(strtab, nameOff, strtab.length - nameOff) === ".text") {
      total += tv.getUint32(off + 20, little)
    }
  }
  return total
}

function readSlice(fd: number, offset: number, length: number): Uint8Array {
  const buf = new Uint8Array(length)
  const got = readSync(fd, buf, 0, length, offset)
  return got === length ? buf : buf.subarray(0, got)
}

function readAsciiZ(bytes: Uint8Array, start: number, maxLen: number): string {
  const end = Math.min(bytes.length, start + maxLen)
  let len = 0
  while (start + len < end && bytes[start + len] !== 0) len++
  return Buffer.from(bytes.buffer, bytes.byteOffset + start, len).toString("ascii")
}

function firstExisting(paths: string[]): string | null {
  for (const path of paths) {
    if (existsSync(path)) return path
  }
  return null
}

if (import.meta.main) {
  const idx = process.argv.indexOf("--target")
  const target = idx >= 0 ? process.argv[idx + 1] : process.argv[2]
  if (!target) {
    console.error("usage: bun binary-size.ts --target <exe-or-app>")
    process.exit(2)
  }
  const report = measureBinarySize(target)
  console.log(`strobe:metric size.dll_bytes=${report.dllBytes}`)
  console.log(`strobe:metric size.exe_bytes=${report.exeBytes}`)
  console.log(`strobe:metric size.text_bytes=${report.textBytes}`)
  console.log(`strobe:metric size.wasm_bytes=${report.wasmBytes}`)
  console.log(`strobe:metric size.wasm_br_bytes=${report.wasmBrBytes}`)
  console.log(`strobe:metric size.total_bytes=${report.totalBytes}`)
}
