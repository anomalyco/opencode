import { createHash } from 'crypto'
import * as fs from 'fs'
import * as path from 'path'

import {
  findLanguageConfigByExtension,
  getLanguageConfig,
  languageTable,
  loadQueryText,
} from './languages'

import type { LanguageConfig } from './languages'
import type { Parser, Query } from 'web-tree-sitter'

export const DEBUG_PARSING = false
const IGNORE_TOKENS = ['__init__', '__post_init__', '__call__', 'constructor']
const MAX_CALLERS = 25
const DEFAULT_MAX_PARSE_FILES = 10_000
const DEFAULT_MAX_PARSE_FILE_BYTES = 1_000_000
const DEFAULT_MAX_TOTAL_PARSE_BYTES = 500_000_000

const MAX_PARSE_FILES = getPositiveIntegerEnv(
  'CODEBUFF_MAX_PARSE_FILES',
  DEFAULT_MAX_PARSE_FILES,
)
const MAX_PARSE_FILE_BYTES = getPositiveIntegerEnv(
  'CODEBUFF_MAX_PARSE_FILE_BYTES',
  DEFAULT_MAX_PARSE_FILE_BYTES,
)
const MAX_TOTAL_PARSE_BYTES = getPositiveIntegerEnv(
  'CODEBUFF_MAX_TOTAL_PARSE_BYTES',
  DEFAULT_MAX_TOTAL_PARSE_BYTES,
)

type ParseTokensOptions = {
  maxBytes?: number
  remainingBytes?: number
}

type ParsedTokens = {
  numLines: number
  identifiers: string[]
  calls: string[]
}

/** One file's parse. It depends only on the file's text and its grammar. */
export type ParsedSource = ParsedTokens & {
  /** The text's length as the parse byte limits count it. */
  bytes: number
}

/** `failed` (the read or parse threw) still counts as a parsed file with no
 *  tokens; `skipped` (over a limit, or no text) does not count at all. */
type ParsedTokensForScoring = ParsedSource & {
  status: 'parsed' | 'failed' | 'skipped'
}

/** Parses kept from an earlier build, so a build re-parses only the files that
 *  changed. `get` is asked before a file is read and answers only while the
 *  file is unchanged since its parse was stored; `set` receives each
 *  successful parse of a file this build read. */
export interface ParseCache {
  get(filePath: string): Promise<ParsedSource | undefined>
  set(filePath: string, parsed: ParsedSource): void
}

/** Bump when the same text would parse to different tokens. */
const PARSE_FORMAT = 1
/** The grammar packages in package.json, which a test keeps in step. */
export const GRAMMAR_PACKAGES =
  'web-tree-sitter@0.25.10 @vscode/tree-sitter-wasm@0.1.4'

let parseCacheVersion: string | undefined

/** Names everything a stored parse depends on besides the file's text: the
 *  parse format, the grammars and every language's query. A cache stored under
 *  another version must be discarded. */
export function getParseCacheVersion(): string {
  if (parseCacheVersion) return parseCacheVersion
  const hash = createHash('sha256').update(
    `${PARSE_FORMAT}\n${GRAMMAR_PACKAGES}`,
  )
  for (const language of languageTable) {
    hash.update(
      `\n${language.extensions.join(',')}\n${language.wasmFile}\n${loadQueryText(language)}`,
    )
  }
  parseCacheVersion = hash.digest('hex')
  return parseCacheVersion
}

type SourceReader = (filePath: string) => string | null | Promise<string | null>

type FileCallData = {
  calls: string[]
  scores: Record<string, number>
}

export interface TokenCallerMap {
  [filePath: string]: {
    [token: string]: string[] // Array of files that call this token
  }
}

export interface FileTokenData {
  tokenScores: { [filePath: string]: { [token: string]: number } }
  tokenCallers: TokenCallerMap
}

export async function getFileTokenScores(
  projectRoot: string,
  filePaths: string[],
  readFile?: SourceReader,
  cache?: ParseCache,
): Promise<FileTokenData> {
  const startTime = Date.now()
  const tokenScores: Record<string, Record<string, number>> = {}
  const externalCalls: Record<string, number> = {}
  const fileCallsMap = new Map<string, string[]>()
  let parsedFiles = 0
  let totalParsedBytes = 0

  for (const filePath of filePaths) {
    if (
      parsedFiles >= MAX_PARSE_FILES ||
      totalParsedBytes >= MAX_TOTAL_PARSE_BYTES
    ) {
      break
    }

    const fullPath = path.join(projectRoot, filePath)
    if (!findLanguageConfigByExtension(fullPath)) continue

    const remainingBytes = MAX_TOTAL_PARSE_BYTES - totalParsedBytes
    const cached = await cache?.get(filePath)
    let parsed: ParsedTokensForScoring
    if (cached) {
      parsed = fitsParseLimits(
        cached.bytes,
        MAX_PARSE_FILE_BYTES,
        remainingBytes,
      )
        ? { ...cached, status: 'parsed' }
        : emptyParsedTokens('skipped')
    } else {
      const languageConfig = await getLanguageConfig(fullPath)
      if (!languageConfig) continue

      parsed = await parseTokensForScoring({
        filePath,
        fullPath,
        languageConfig,
        readFile,
        remainingBytes,
      })
      if (parsed.status === 'parsed') {
        const { numLines, identifiers, calls, bytes } = parsed
        cache?.set(filePath, { numLines, identifiers, calls, bytes })
      }
    }
    if (parsed.status === 'skipped') continue

    parsedFiles++
    totalParsedBytes += parsed.bytes

    const { scores, calls } = scoreFileTokens(fullPath, parsed)
    tokenScores[filePath] = scores
    fileCallsMap.set(filePath, calls)

    for (const call of calls) {
      if (!scores[call]) {
        externalCalls[call] = (externalCalls[call] ?? 0) + 1
      }
    }
  }

  const tokenCallers = buildTokenCallers(tokenScores, fileCallsMap)
  boostScoresByExternalCalls(tokenScores, externalCalls)

  if (DEBUG_PARSING) {
    const endTime = Date.now()
    console.log(`Parsed ${filePaths.length} files in ${endTime - startTime}ms`)

    try {
      fs.writeFileSync(
        '../debug/debug-parse.json',
        JSON.stringify({
          tokenCallers,
          tokenScores,
          fileCallsMap,
          externalCalls,
        }),
      )
    } catch {
      // Silently ignore debug file write errors in test environments
    }
  }

  return { tokenScores, tokenCallers }
}

export function parseTokens(
  filePath: string,
  languageConfig: LanguageConfig,
  readFile?: (filePath: string) => string | null,
  options: ParseTokensOptions = {},
): ParsedTokens {
  const { numLines, identifiers, calls } = parseTokensWithLimits(
    filePath,
    languageConfig,
    readFile,
    options,
  )
  return { numLines, identifiers, calls }
}

async function parseTokensForScoring(params: {
  filePath: string
  fullPath: string
  languageConfig: LanguageConfig
  readFile?: SourceReader
  remainingBytes: number
}): Promise<ParsedTokensForScoring> {
  const { filePath, fullPath, languageConfig, readFile, remainingBytes } =
    params

  if (!readFile) {
    return parseTokensWithLimits(fullPath, languageConfig, undefined, {
      maxBytes: MAX_PARSE_FILE_BYTES,
      remainingBytes,
    })
  }

  try {
    const source = await readFile(filePath)
    return parseTokensWithLimits(filePath, languageConfig, () => source, {
      maxBytes: MAX_PARSE_FILE_BYTES,
      remainingBytes,
    })
  } catch (e) {
    if (DEBUG_PARSING) {
      console.error(`Error reading source: ${e}`)
      console.log(filePath)
    }
    return emptyParsedTokens('failed')
  }
}

function parseTokensWithLimits(
  filePath: string,
  languageConfig: LanguageConfig,
  readFile: ((filePath: string) => string | null) | undefined,
  options: ParseTokensOptions,
): ParsedTokensForScoring {
  const { parser, query } = languageConfig

  try {
    const maxBytes = options.maxBytes ?? MAX_PARSE_FILE_BYTES
    const remainingBytes = options.remainingBytes ?? MAX_TOTAL_PARSE_BYTES
    if (remainingBytes <= 0) {
      return emptyParsedTokens('skipped')
    }

    const source = loadSourceWithinLimits({
      filePath,
      readFile,
      maxBytes,
      remainingBytes,
    })
    if (!source) {
      return emptyParsedTokens('skipped')
    }

    if (!parser || !query) {
      throw new Error('Parser or query not found')
    }

    const parseResults = parseFile(parser, query, source.code)
    const identifiers = Array.from(new Set(parseResults.identifier))
    const calls = Array.from(new Set(parseResults['call.identifier']))

    if (DEBUG_PARSING) {
      console.log(`\nParsing ${filePath}:`)
      console.log('Identifiers:', identifiers)
      console.log('Calls:', calls)
    }

    return {
      numLines: countLines(source.code),
      identifiers: identifiers ?? [],
      calls: calls ?? [],
      bytes: source.bytes,
      status: 'parsed',
    }
  } catch (e) {
    if (DEBUG_PARSING) {
      console.error(`Error parsing query: ${e}`)
      console.log(filePath)
    }
    return emptyParsedTokens('failed')
  }
}

function loadSourceWithinLimits(params: {
  filePath: string
  readFile?: (filePath: string) => string | null
  maxBytes: number
  remainingBytes: number
}): { code: string; bytes: number } | null {
  const { filePath, readFile, maxBytes, remainingBytes } = params

  if (!readFile) {
    const bytes = fs.statSync(filePath).size
    if (!fitsParseLimits(bytes, maxBytes, remainingBytes)) return null

    return {
      code: fs.readFileSync(filePath, 'utf8'),
      bytes,
    }
  }

  const code = readFile(filePath)
  if (code === null) return null

  const bytes = Buffer.byteLength(code, 'utf8')
  if (!fitsParseLimits(bytes, maxBytes, remainingBytes)) return null

  return { code, bytes }
}

function fitsParseLimits(
  bytes: number,
  maxBytes: number,
  remainingBytes: number,
): boolean {
  return bytes <= maxBytes && bytes <= remainingBytes
}

function scoreFileTokens(fullPath: string, parsed: ParsedTokens): FileCallData {
  const scores: Record<string, number> = {}
  const dirs = path.dirname(fullPath).split(path.sep)
  const depth = dirs.length
  const tokenBaseScore =
    0.8 ** depth * Math.sqrt(parsed.numLines / (parsed.identifiers.length + 1))

  for (const identifier of parsed.identifiers) {
    if (!IGNORE_TOKENS.includes(identifier)) {
      scores[identifier] = tokenBaseScore
    }
  }

  return { scores, calls: parsed.calls }
}

function buildTokenCallers(
  tokenScores: Record<string, Record<string, number>>,
  fileCallsMap: Map<string, string[]>,
): TokenCallerMap {
  const tokenDefinitionMap = new Map<string, string>()
  const highestScores = new Map<string, number>()

  for (const [filePath, scores] of Object.entries(tokenScores)) {
    for (const [token, score] of Object.entries(scores)) {
      const currentHighestScore = highestScores.get(token) ?? -Infinity
      if (score > currentHighestScore) {
        highestScores.set(token, score)
        tokenDefinitionMap.set(token, filePath)
      }
    }
  }

  const tokenCallers: TokenCallerMap = {}
  for (const [callingFile, calls] of fileCallsMap.entries()) {
    for (const call of calls) {
      const definingFile = tokenDefinitionMap.get(call)
      if (!definingFile || callingFile === definingFile || call in {}) {
        continue
      }

      const callersByToken = (tokenCallers[definingFile] ??= {})
      const callerFiles = (callersByToken[call] ??= [])
      if (
        callerFiles.length < MAX_CALLERS &&
        !callerFiles.includes(callingFile)
      ) {
        callerFiles.push(callingFile)
      }
    }
  }

  return tokenCallers
}

function boostScoresByExternalCalls(
  tokenScores: Record<string, Record<string, number>>,
  externalCalls: Record<string, number>,
): void {
  for (const scores of Object.values(tokenScores)) {
    for (const token of Object.keys(scores)) {
      const numCalls = externalCalls[token] ?? 0
      scores[token] *= 1 + Math.log(1 + numCalls)
      scores[token] = Math.round(scores[token] * 1000) / 1000
    }
  }
}

function emptyParsedTokens(
  status: 'failed' | 'skipped',
): ParsedTokensForScoring {
  return {
    numLines: 0,
    identifiers: [],
    calls: [],
    bytes: 0,
    status,
  }
}

function countLines(sourceCode: string): number {
  return (sourceCode.match(/\n/g)?.length ?? 0) + 1
}

function getPositiveIntegerEnv(name: string, fallback: number): number {
  const raw = process.env[name]
  if (!raw) return fallback

  const parsed = Number.parseInt(raw, 10)
  return Number.isFinite(parsed) && parsed > 0 ? parsed : fallback
}

function parseFile(
  parser: Parser,
  query: Query,
  sourceCode: string,
): { [key: string]: string[] } {
  const tree = parser.parse(sourceCode)
  if (!tree) {
    return {}
  }
  try {
    const captures = query.captures(tree.rootNode)
    const result: { [key: string]: string[] } = {}

    for (const capture of captures) {
      const { name, node } = capture
      if (!result[name]) {
        result[name] = []
      }
      result[name].push(node.text)
    }

    return result
  } finally {
    ;(tree as { delete?: () => void }).delete?.()
  }
}
