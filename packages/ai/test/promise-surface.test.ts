import { expect, test } from "bun:test"
import path from "node:path"
import ts from "typescript"
import manifest from "../package.json"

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
const EFFECT_ONLY_ENTRIES = new Set(["./effect", "./testing", "./experimental"])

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

const isEffectPackage = (fileName: string) => /(?:^|[\\/])node_modules[\\/]effect[\\/]/.test(fileName)

const isBuiltinLib = (fileName: string) =>
  /(?:^|[\\/])node_modules[\\/](?:typescript[\\/]lib|@types[\\/](?:bun|node)|bun-types)[\\/]/.test(fileName)

const toPosix = (value: string) => value.split(path.sep).join("/")

interface Leak {
  readonly entry: string
  readonly path: string
  readonly target: string
  readonly source: string
}

function createScanner() {
  const root = path.resolve(import.meta.dir, "..")
  const srcRoot = path.resolve(root, "src")
  const configPath = ts.findConfigFile(root, ts.sys.fileExists, "tsconfig.json")
  if (!configPath) throw new Error("Could not find packages/ai/tsconfig.json")
  const configFile = ts.readConfigFile(configPath, ts.sys.readFile)
  const parsed = ts.parseJsonConfigFileContent(configFile.config, ts.sys, root)
  const program = ts.createProgram(parsed.fileNames, { ...parsed.options, noEmit: true, skipLibCheck: true })
  const checker = program.getTypeChecker()

  const relativeToSrc = (fileName: string) => toPosix(path.relative(srcRoot, path.resolve(fileName)))

  const isEffectInternal = (fileName: string, symbolName: string): string | undefined => {
    const rel = relativeToSrc(fileName)
    if (rel.startsWith("..")) return undefined
    if (rel.startsWith("experimental/")) return rel
    if (EFFECT_ONLY_INTERNALS.has(rel)) return rel
    if (rel === "api.ts" && EFFECT_ONLY_API_SYMBOLS.has(symbolName)) return `${rel}#${symbolName}`
    if (rel === "route/transport/websocket.ts" && EFFECT_ONLY_WS_SYMBOLS.has(symbolName)) return `${rel}#${symbolName}`
    return undefined
  }

  const isBuiltinSymbol = (sym: ts.Symbol | undefined): boolean => {
    if (!sym) return false
    const target = (sym.flags & ts.SymbolFlags.Alias) !== 0 ? checker.getAliasedSymbol(sym) : sym
    const decls = target.getDeclarations() ?? []
    return decls.length > 0 && decls.some((d) => isBuiltinLib(d.getSourceFile().fileName))
  }

  const checkSymbol = (sym: ts.Symbol | undefined): { readonly source: string; readonly name: string } | undefined => {
    if (!sym) return undefined
    const target = (sym.flags & ts.SymbolFlags.Alias) !== 0 ? checker.getAliasedSymbol(sym) : sym
    const name = target.getName()
    if (name === "__type" || name === "__object") return undefined
    const decls = target.getDeclarations() ?? []
    if (decls.length === 0) return undefined
    // Global built-ins (such as `Error`, which `effect/ErrorReporter` and `effect/Runtime` globally augment)
    // are standard JS types.
    if (decls.some((d) => isBuiltinLib(d.getSourceFile().fileName))) return undefined
    for (const decl of decls) {
      const fileName = decl.getSourceFile().fileName
      if (isEffectPackage(fileName)) {
        const match = fileName.match(/node_modules[\\/](effect[\\/].+)$/)
        return { source: match ? toPosix(match[1]) : toPosix(fileName), name }
      }
      const internal = isEffectInternal(fileName, name)
      if (internal !== undefined) return { source: `internal:${internal}`, name }
    }
    return undefined
  }

  const getValueExportNames = (sf: ts.SourceFile, seen = new Set<ts.SourceFile>()): Set<string> => {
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
      } else if (
        ts.canHaveModifiers(stmt) &&
        ts.getModifiers(stmt)?.some((m) => m.kind === ts.SyntaxKind.ExportKeyword)
      ) {
        if (ts.isVariableStatement(stmt)) {
          for (const decl of stmt.declarationList.declarations) {
            if (ts.isIdentifier(decl.name)) names.add(decl.name.text)
          }
        } else if (ts.isFunctionDeclaration(stmt) || ts.isClassDeclaration(stmt) || ts.isEnumDeclaration(stmt)) {
          if (stmt.name) names.add(stmt.name.text)
        }
      }
    }
    return names
  }

  return (entries: ReadonlyArray<readonly [string, string]>) => {
    const leaks: Leak[] = []
    const seen = new Set<string>()

    const record = (
      entry: string,
      exportKey: string,
      trail: ReadonlyArray<string>,
      origin: { readonly source: string; readonly name: string },
      type?: ts.Type,
    ) => {
      const key = `${entry}::${exportKey}::${origin.source}::${origin.name}`
      if (seen.has(key)) return
      seen.add(key)
      const rendered = type ? checker.typeToString(type, undefined, ts.TypeFormatFlags.NoTruncation) : origin.name
      const target = rendered.length > 90 ? `${origin.name} (${rendered.slice(0, 80)}...)` : rendered
      leaks.push({ entry, path: trail.join(" › "), target, source: origin.source })
    }

    const walkType = (
      entry: string,
      exportKey: string,
      type: ts.Type,
      trail: ReadonlyArray<string>,
      visited: Set<ts.Type>,
      depth: number,
    ) => {
      if (depth > 20 || visited.has(type)) return
      visited.add(type)

      const aliasOrigin = checkSymbol(type.aliasSymbol)
      if (aliasOrigin) {
        record(entry, exportKey, trail, aliasOrigin, type)
        return
      }

      const sym = type.getSymbol()
      const symOrigin = checkSymbol(sym)
      if (symOrigin) {
        record(entry, exportKey, trail, symOrigin, type)
        return
      }

      if (type.isUnionOrIntersection()) {
        for (const member of type.types) walkType(entry, exportKey, member, trail, visited, depth + 1)
        return
      }

      if (isBuiltinSymbol(sym)) {
        for (const arg of checker.getTypeArguments(type as ts.TypeReference) ?? []) {
          walkType(entry, exportKey, arg, trail, visited, depth + 1)
        }
        return
      }

      if ((type.flags & ts.TypeFlags.TypeParameter) !== 0) {
        const constraint = checker.getBaseConstraintOfType(type)
        if (constraint) walkType(entry, exportKey, constraint, trail, visited, depth + 1)
        const fallback = checker.getDefaultFromTypeParameter(type as ts.TypeParameter)
        if (fallback) walkType(entry, exportKey, fallback, trail, visited, depth + 1)
        return
      }

      for (const arg of checker.getTypeArguments(type as ts.TypeReference) ?? []) {
        walkType(entry, exportKey, arg, [...trail, "<arg>"], visited, depth + 1)
      }

      // Track symbols inherited from global built-in base interfaces (e.g. `interface MyError extends Error`
      // inheriting global augmentations on `Error` from `effect/ErrorReporter` or `effect/Runtime`).
      const inheritedBuiltinProps = new Set<ts.Symbol>()
      const collectBuiltinBases = (current: ts.InterfaceType, seenBases = new Set<ts.Type>()) => {
        if (seenBases.has(current)) return
        seenBases.add(current)
        for (const base of checker.getBaseTypes(current)) {
          if (isBuiltinSymbol(base.getSymbol())) {
            for (const prop of base.getProperties()) inheritedBuiltinProps.add(prop)
          } else if (base.isClassOrInterface()) {
            collectBuiltinBases(base, seenBases)
          }
        }
      }

      if (type.isClassOrInterface()) {
        collectBuiltinBases(type)
        for (const base of checker.getBaseTypes(type)) {
          walkType(entry, exportKey, base, [...trail, "extends"], visited, depth + 1)
        }
      }

      for (const sig of type.getCallSignatures()) {
        for (const tp of sig.getTypeParameters() ?? []) {
          const name = tp.symbol?.name ?? "T"
          const constraint = checker.getBaseConstraintOfType(tp)
          if (constraint) walkType(entry, exportKey, constraint, [...trail, `<${name} extends>`], visited, depth + 1)
          const fallback = checker.getDefaultFromTypeParameter(tp)
          if (fallback) walkType(entry, exportKey, fallback, [...trail, `<${name} =>`], visited, depth + 1)
        }
        for (const param of sig.getParameters()) {
          walkType(entry, exportKey, checker.getTypeOfSymbol(param), [...trail, `(${param.name})`], visited, depth + 1)
        }
        walkType(entry, exportKey, sig.getReturnType(), [...trail, "()"], visited, depth + 1)
      }

      for (const sig of type.getConstructSignatures()) {
        for (const param of sig.getParameters()) {
          walkType(
            entry,
            exportKey,
            checker.getTypeOfSymbol(param),
            [...trail, `new(${param.name})`],
            visited,
            depth + 1,
          )
        }
        walkType(entry, exportKey, sig.getReturnType(), [...trail, "new()"], visited, depth + 1)
      }

      for (const info of checker.getIndexInfosOfType(type)) {
        walkType(entry, exportKey, info.type, [...trail, "[index]"], visited, depth + 1)
      }

      for (const prop of type.getProperties()) {
        if (inheritedBuiltinProps.has(prop)) continue
        const propOrigin = checkSymbol(prop)
        if (propOrigin) {
          record(entry, exportKey, [...trail, prop.name], propOrigin)
          continue
        }
        walkType(entry, exportKey, checker.getTypeOfSymbol(prop), [...trail, prop.name], visited, depth + 1)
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
        const target = (sym.flags & ts.SymbolFlags.Alias) !== 0 ? checker.getAliasedSymbol(sym) : sym
        if (valueNames.has(sym.name) && (target.flags & (ts.SymbolFlags.Value | ts.SymbolFlags.ExportValue)) !== 0) {
          walkType(pkgPath, sym.name, checker.getTypeOfSymbol(sym), [sym.name], new Set(), 0)
        }
        if ((target.flags & ts.SymbolFlags.Type) !== 0) {
          walkType(
            pkgPath,
            `type ${sym.name}`,
            checker.getDeclaredTypeOfSymbol(target),
            [`type ${sym.name}`],
            new Set(),
            0,
          )
        }
      }
    }

    return { entryCount: entries.length, leaks }
  }
}

test("Promise-facing entry points expose no Effect types or Effect-only internals", () => {
  const scan = createScanner()
  const exportsMap = manifest.exports as Record<string, string>
  const promiseEntries = Object.entries(exportsMap).filter(([subpath]) => !EFFECT_ONLY_ENTRIES.has(subpath))
  const { entryCount, leaks } = scan(promiseEntries)
  expect(entryCount).toBeGreaterThan(0)
  if (leaks.length > 0) {
    const lines = leaks.map((leak) => `${leak.entry} › ${leak.path} › ${leak.target} [${leak.source}]`)
    throw new Error(
      `Found ${leaks.length} Effect type leak(s) across ${entryCount} Promise-facing entry points:\n${lines.slice(0, 60).join("\n")}${lines.length > 60 ? `\n... and ${lines.length - 60} more` : ""}`,
    )
  }
  // Sanity check: the same walker detects Effect types on the Effect entry point, so it cannot pass vacuously.
  const effectCheck = scan([["./effect", manifest.exports["./effect"]]])
  expect(effectCheck.leaks.some((leak) => leak.source.startsWith("effect/"))).toBe(true)
})
