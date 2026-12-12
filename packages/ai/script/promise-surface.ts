#!/usr/bin/env bun
import path from "node:path"
import ts from "typescript"
import manifest from "../package.json" with { type: "json" }

/**
 * Entry points that are intentionally Effect-only and therefore excluded from the Promise surface guard:
 * - `./effect`: the Effect runtime entry point itself
 * - `./testing`: Effect test layers and streams (`TestLLM`, `TestAI.layer`, `compileRequest`)
 * - `./experimental`: Effect-only experimental APIs (`Extraction.generate`, `Realtime.connect`)
 *
 * Every other entry point in `package.json#exports` — `@opencode/ai`, `@opencode/ai/apis`, `@opencode/ai/providers`,
 * `@opencode/ai/providers/*`, and any future export — is checked with zero allowlist. Shared entry points
 * (`/apis`, `/providers`, `/providers/*`) keep their public surface Effect-free; Effect-only extensions live on
 * `@opencode/ai/effect`.
 */
export const EFFECT_ONLY_ENTRIES = new Set(["./effect", "./testing", "./experimental"])

/**
 * Package-internal modules (relative to `src/`, POSIX-normalized) that belong exclusively to the Effect
 * implementation. Promise-facing declarations must never reference types declared in these files.
 */
const EFFECT_ONLY_INTERNALS = new Set([
  "effect.ts",
  "effect-api.ts",
  "ai.ts",
  "ai-service.ts",
  "tool-runtime.ts",
  "testing.ts",
  "test-ai.ts",
  "route/executor.ts",
  "route/executor-service.ts",
  "route/protocol.ts",
  "route/media-protocol.ts",
  "route/transport/http.ts",
  "route/transport/websocket-channel.ts",
  "route/transport/index.ts",
])

const EFFECT_ONLY_WS_SYMBOLS = new Set(["Channel", "Connector", "WebSocketTransport"])

const EFFECT_ONLY_API_SYMBOLS = new Set([
  "BaseURL",
  "Connection",
  "LanguagePatch",
  "Http",
  "MediaPatch",
  "Media",
  "DecisionPatch",
  "Decision",
  "EmbeddingPatch",
  "Embedding",
  "Custom",
  "Language",
  "Any",
  "StreamFunction",
])

const MAX_DEPTH = 20

const PRIMITIVE_FLAGS =
  ts.TypeFlags.Any |
  ts.TypeFlags.Unknown |
  ts.TypeFlags.String |
  ts.TypeFlags.Number |
  ts.TypeFlags.Boolean |
  ts.TypeFlags.Enum |
  ts.TypeFlags.BigInt |
  ts.TypeFlags.StringLiteral |
  ts.TypeFlags.NumberLiteral |
  ts.TypeFlags.BooleanLiteral |
  ts.TypeFlags.EnumLiteral |
  ts.TypeFlags.BigIntLiteral |
  ts.TypeFlags.ESSymbol |
  ts.TypeFlags.UniqueESSymbol |
  ts.TypeFlags.Void |
  ts.TypeFlags.Undefined |
  ts.TypeFlags.Null |
  ts.TypeFlags.Never |
  ts.TypeFlags.NonPrimitive

const isEffectPackage = (fileName: string) => /(?:^|[\\/])node_modules[\\/]effect[\\/]/.test(fileName)

const isBuiltinLib = (fileName: string) =>
  /(?:^|[\\/])node_modules[\\/](?:typescript[\\/]lib|@types[\\/](?:bun|node)|bun-types)[\\/]/.test(fileName)

const toPosix = (value: string) => value.split(path.sep).join("/")

export interface Leak {
  readonly entry: string
  readonly path: string
  readonly target: string
  readonly source: string
}

export interface ScanResult {
  readonly entryCount: number
  readonly leaks: ReadonlyArray<Leak>
}

interface Origin {
  readonly source: string
  readonly name: string
}

export function createProgramScanner(program: ts.Program, root: string) {
  const checker = program.getTypeChecker()
  const srcRoot = path.resolve(root, "src")
  const symbolCache = new Map<ts.Symbol, Origin | null>()
  const builtinCache = new Map<ts.Symbol, boolean>()
  const valueExportCache = new Map<ts.SourceFile, Set<string>>()
  const builtinPropsCache = new Map<ts.Type, Set<ts.Symbol>>()
  // Maps each proven-clean type to the shallowest depth at which a leak-free walk started (0 = clean at any depth).
  const cleanAtDepth = new Map<ts.Type, number>()

  const resolveSymbol = (sym: ts.Symbol) =>
    (sym.flags & ts.SymbolFlags.Alias) !== 0 ? checker.getAliasedSymbol(sym) : sym

  const isEffectInternal = (fileName: string, symbolName: string): string | undefined => {
    const rel = toPosix(path.relative(srcRoot, path.resolve(fileName)))
    if (rel.startsWith("..")) return undefined
    if (rel.startsWith("experimental/")) return rel
    if (EFFECT_ONLY_INTERNALS.has(rel)) return rel
    if (rel === "api.ts" && EFFECT_ONLY_API_SYMBOLS.has(symbolName)) return `${rel}#${symbolName}`
    if (rel === "route/transport/websocket.ts" && EFFECT_ONLY_WS_SYMBOLS.has(symbolName)) return `${rel}#${symbolName}`
    return undefined
  }

  const isBuiltinSymbol = (sym: ts.Symbol | undefined): boolean => {
    if (!sym) return false
    const cached = builtinCache.get(sym)
    if (cached !== undefined) return cached
    const decls = resolveSymbol(sym).getDeclarations() ?? []
    const result = decls.length > 0 && decls.some((decl) => isBuiltinLib(decl.getSourceFile().fileName))
    builtinCache.set(sym, result)
    return result
  }

  const checkSymbol = (sym: ts.Symbol | undefined): Origin | undefined => {
    if (!sym) return undefined
    const cached = symbolCache.get(sym)
    if (cached !== undefined) return cached ?? undefined
    const target = resolveSymbol(sym)
    const name = target.getName()
    if (name === "__type" || name === "__object") {
      symbolCache.set(sym, null)
      return undefined
    }
    const decls = target.getDeclarations() ?? []
    // Global built-ins (such as `Error`, which `effect/ErrorReporter` and `effect/Runtime` globally augment)
    // are standard JS types.
    if (decls.length === 0 || decls.some((decl) => isBuiltinLib(decl.getSourceFile().fileName))) {
      symbolCache.set(sym, null)
      return undefined
    }
    for (const decl of decls) {
      const fileName = decl.getSourceFile().fileName
      if (isEffectPackage(fileName)) {
        const match = fileName.match(/node_modules[\\/](effect[\\/].+)$/)
        const origin = { source: match ? toPosix(match[1]) : toPosix(fileName), name }
        symbolCache.set(sym, origin)
        return origin
      }
      const internal = isEffectInternal(fileName, name)
      if (internal !== undefined) {
        const origin = { source: `internal:${internal}`, name }
        symbolCache.set(sym, origin)
        return origin
      }
    }
    symbolCache.set(sym, null)
    return undefined
  }

  // Track symbols inherited from global built-in base interfaces (e.g. `interface MyError extends Error`
  // inheriting global augmentations on `Error` from `effect/ErrorReporter` or `effect/Runtime`).
  const getBuiltinBaseProps = (type: ts.InterfaceType): Set<ts.Symbol> => {
    const cached = builtinPropsCache.get(type)
    if (cached) return cached
    const inherited = new Set<ts.Symbol>()
    const seenBases = new Set<ts.Type>()
    const collect = (current: ts.InterfaceType) => {
      if (seenBases.has(current)) return
      seenBases.add(current)
      for (const base of checker.getBaseTypes(current)) {
        if (isBuiltinSymbol(base.getSymbol())) {
          for (const prop of base.getProperties()) inherited.add(prop)
          continue
        }
        if (base.isClassOrInterface()) collect(base)
      }
    }
    collect(type)
    builtinPropsCache.set(type, inherited)
    return inherited
  }

  const getValueExportNames = (sf: ts.SourceFile, seen = new Set<ts.SourceFile>()): Set<string> => {
    const cached = valueExportCache.get(sf)
    if (cached) return cached
    const names = new Set<string>()
    if (seen.has(sf)) return names
    seen.add(sf)
    for (const stmt of sf.statements) {
      if (ts.isExportDeclaration(stmt)) {
        if (stmt.isTypeOnly) continue
        if (stmt.exportClause) {
          if (ts.isNamedExports(stmt.exportClause)) {
            for (const el of stmt.exportClause.elements) {
              if (!el.isTypeOnly) names.add(el.name.text)
            }
          } else if (ts.isNamespaceExport(stmt.exportClause)) {
            names.add(stmt.exportClause.name.text)
          }
        } else if (stmt.moduleSpecifier) {
          const sym = checker.getSymbolAtLocation(stmt.moduleSpecifier)
          const targetSf =
            sym?.valueDeclaration && ts.isSourceFile(sym.valueDeclaration) ? sym.valueDeclaration : undefined
          if (targetSf) {
            for (const name of getValueExportNames(targetSf, seen)) names.add(name)
          }
        }
        continue
      }
      if (!ts.canHaveModifiers(stmt) || !ts.getModifiers(stmt)?.some((m) => m.kind === ts.SyntaxKind.ExportKeyword)) {
        continue
      }
      if (ts.isVariableStatement(stmt)) {
        for (const decl of stmt.declarationList.declarations) {
          if (ts.isIdentifier(decl.name)) names.add(decl.name.text)
        }
        continue
      }
      if (ts.isFunctionDeclaration(stmt) || ts.isClassDeclaration(stmt) || ts.isEnumDeclaration(stmt)) {
        if (stmt.name) names.add(stmt.name.text)
      }
    }
    if (seen.size === 1) valueExportCache.set(sf, names)
    return names
  }

  return (entries: ReadonlyArray<readonly [string, string]>): ScanResult => {
    const leaks: Leak[] = []
    const seen = new Set<string>()

    const record = (entry: string, exportKey: string, trail: ReadonlyArray<string>, origin: Origin, type?: ts.Type) => {
      const key = `${entry}::${exportKey}::${origin.source}::${origin.name}`
      if (seen.has(key)) return
      seen.add(key)
      const rendered = type ? checker.typeToString(type, undefined, ts.TypeFormatFlags.NoTruncation) : origin.name
      const target = rendered.length > 90 ? `${origin.name} (${rendered.slice(0, 80)}...)` : rendered
      leaks.push({ entry, path: trail.join(" › "), target, source: origin.source })
    }

    const walkRoot = (entry: string, exportKey: string, rootType: ts.Type, initialTrail: string) => {
      const visited = new Set<ts.Type>()
      const trail = [initialTrail]
      let hitDepthCap = false

      const walkType = (type: ts.Type, depth: number): { readonly leaked: boolean; readonly skipped: boolean } => {
        if ((type.flags & PRIMITIVE_FLAGS) !== 0 && !type.aliasSymbol && !type.getSymbol()) {
          return { leaked: false, skipped: false }
        }
        const savedDepth = cleanAtDepth.get(type)
        if (savedDepth !== undefined && savedDepth <= depth) {
          return { leaked: false, skipped: false }
        }
        if (depth > MAX_DEPTH) {
          hitDepthCap = true
          return { leaked: false, skipped: false }
        }
        if (visited.has(type)) return { leaked: false, skipped: true }

        const aliasOrigin = checkSymbol(type.aliasSymbol)
        if (aliasOrigin) {
          record(entry, exportKey, trail, aliasOrigin, type)
          return { leaked: true, skipped: false }
        }

        const sym = type.getSymbol()
        const symOrigin = checkSymbol(sym)
        if (symOrigin) {
          record(entry, exportKey, trail, symOrigin, type)
          return { leaked: true, skipped: false }
        }

        visited.add(type)
        let leaked = false
        let skipped = false
        const step = (child: ts.Type, segment?: string) => {
          if (segment !== undefined) trail.push(segment)
          const outcome = walkType(child, depth + 1)
          if (segment !== undefined) trail.pop()
          if (outcome.leaked) leaked = true
          if (outcome.skipped) skipped = true
        }

        if (type.isUnionOrIntersection()) {
          for (const member of type.types) step(member)
        } else if (isBuiltinSymbol(sym)) {
          for (const arg of checker.getTypeArguments(type as ts.TypeReference) ?? []) step(arg)
        } else if ((type.flags & ts.TypeFlags.TypeParameter) !== 0) {
          const constraint = checker.getBaseConstraintOfType(type)
          if (constraint) step(constraint)
          const fallback = checker.getDefaultFromTypeParameter(type as ts.TypeParameter)
          if (fallback) step(fallback)
        } else {
          for (const arg of checker.getTypeArguments(type as ts.TypeReference) ?? []) step(arg, "<arg>")

          const inheritedBuiltinProps = type.isClassOrInterface() ? getBuiltinBaseProps(type) : undefined
          if (type.isClassOrInterface()) {
            for (const base of checker.getBaseTypes(type)) step(base, "extends")
          }

          for (const sig of type.getCallSignatures()) {
            for (const tp of sig.getTypeParameters() ?? []) {
              const name = tp.symbol?.name ?? "T"
              const constraint = checker.getBaseConstraintOfType(tp)
              if (constraint) step(constraint, `<${name} extends>`)
              const fallback = checker.getDefaultFromTypeParameter(tp)
              if (fallback) step(fallback, `<${name} =>`)
            }
            for (const param of sig.getParameters()) {
              step(checker.getTypeOfSymbol(param), `(${param.name})`)
            }
            step(sig.getReturnType(), "()")
          }

          for (const sig of type.getConstructSignatures()) {
            for (const param of sig.getParameters()) {
              step(checker.getTypeOfSymbol(param), `new(${param.name})`)
            }
            step(sig.getReturnType(), "new()")
          }

          for (const info of checker.getIndexInfosOfType(type)) {
            step(info.type, "[index]")
          }

          for (const prop of type.getProperties()) {
            if (inheritedBuiltinProps?.has(prop)) continue
            const propOrigin = checkSymbol(prop)
            if (propOrigin) {
              trail.push(prop.name)
              record(entry, exportKey, trail, propOrigin)
              trail.pop()
              leaked = true
              continue
            }
            step(checker.getTypeOfSymbol(prop), prop.name)
          }
        }

        if (!leaked && !skipped) {
          const prev = cleanAtDepth.get(type)
          if (prev === undefined || depth < prev) cleanAtDepth.set(type, depth)
        }
        return { leaked, skipped }
      }

      const outcome = walkType(rootType, 0)
      if (!outcome.leaked && !hitDepthCap) {
        for (const type of visited) cleanAtDepth.set(type, 0)
      }
    }

    for (const [subpath, srcPath] of entries) {
      const pkgPath = subpath === "." ? "@opencode/ai" : `@opencode/ai/${subpath.slice(2)}`
      const absPath = path.resolve(root, srcPath)
      const sf = program.getSourceFile(absPath)
      if (!sf) throw new Error(`Missing source file for ${pkgPath}: ${absPath}`)

      const modSym = checker.getSymbolAtLocation(sf)
      if (!modSym) continue
      const valueNames = getValueExportNames(sf)
      for (const sym of checker.getExportsOfModule(modSym)) {
        const target = resolveSymbol(sym)
        if (valueNames.has(sym.name) && (target.flags & (ts.SymbolFlags.Value | ts.SymbolFlags.ExportValue)) !== 0) {
          walkRoot(pkgPath, sym.name, checker.getTypeOfSymbol(sym), sym.name)
        }
        if ((target.flags & ts.SymbolFlags.Type) !== 0) {
          walkRoot(pkgPath, `type ${sym.name}`, checker.getDeclaredTypeOfSymbol(target), `type ${sym.name}`)
        }
      }
    }

    return { entryCount: entries.length, leaks }
  }
}

export function formatLeaks(entryCount: number, leaks: ReadonlyArray<Leak>): string {
  const lines = leaks.map((leak) => `${leak.entry} › ${leak.path} › ${leak.target} [${leak.source}]`)
  return `Found ${leaks.length} Effect type leak(s) across ${entryCount} Promise-facing entry points:\n${lines.slice(0, 60).join("\n")}${lines.length > 60 ? `\n... and ${lines.length - 60} more` : ""}`
}

export function createPackageScanner(root = path.resolve(import.meta.dir, "..")) {
  const configPath = ts.findConfigFile(root, ts.sys.fileExists, "tsconfig.json")
  if (!configPath) throw new Error("Could not find packages/ai/tsconfig.json")
  const configFile = ts.readConfigFile(configPath, ts.sys.readFile)
  const parsed = ts.parseJsonConfigFileContent(configFile.config, ts.sys, root)
  const exportsMap = manifest.exports as Record<string, string>
  const rootFiles = Object.values(exportsMap).map((srcPath) => path.resolve(root, srcPath))
  const program = ts.createProgram(rootFiles, {
    ...parsed.options,
    noEmit: true,
    skipLibCheck: true,
    skipDefaultLibCheck: true,
    types: [],
  })
  return createProgramScanner(program, root)
}

if (import.meta.main) {
  const scan = createPackageScanner()
  const exportsMap = manifest.exports as Record<string, string>
  const promiseEntries = Object.entries(exportsMap).filter(([subpath]) => !EFFECT_ONLY_ENTRIES.has(subpath))
  const result = scan(promiseEntries)
  if (result.entryCount === 0) {
    console.error("Promise surface guard found no Promise-facing entry points in package.json#exports")
    process.exit(1)
  }
  if (result.leaks.length > 0) {
    console.error(formatLeaks(result.entryCount, result.leaks))
    process.exit(1)
  }
  // Sanity check: the same walker detects Effect types on the Effect entry point, so it cannot pass vacuously.
  const effectCheck = scan([["./effect", exportsMap["./effect"]]])
  if (!effectCheck.leaks.some((leak) => leak.source.startsWith("effect/"))) {
    console.error("Promise surface guard sanity check failed: ./effect reported no effect/* types")
    process.exit(1)
  }
}
