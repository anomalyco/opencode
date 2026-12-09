/**
 * Mock utilities index.
 *
 * Re-exports all mock factories for convenient importing.
 */

export {
  createMockLogger,
  createMockLoggerWithCapture,
  restoreMockLogger,
  clearMockLogger,
} from './logger'
export type {
  LogLevel,
  LogMethod,
  MockLogMethod,
  MockLogger,
  CreateMockLoggerOptions,
  CapturedLogEntry,
  MockLoggerWithCapture,
} from './logger'

export { createMockDbOperations, setupDbSpies } from './database'
export type { MockDbOperations, DbSpies, CreateMockDbOptions } from './database'

export { createMockTimers, installMockTimers } from './timers'
export type { PendingTimer, MockTimers } from './timers'

export { createMockFs, restoreMockFs, clearMockFs } from './filesystem'
export type { MockFs, MockFsWithMocks, CreateMockFsOptions } from './filesystem'

export {
  createMockCapture,
  createMockTreeSitterCaptures,
  createMockTree,
  createMockTreeSitterParser,
  createMockTreeSitterQuery,
  createMockLanguageConfig,
} from './tree-sitter'
export type {
  MockTreeNode,
  MockTree,
  MockCapture,
  MockParser,
  MockQuery,
  CreateMockParserOptions,
  CreateMockQueryOptions,
  CreateMockLanguageConfigOptions,
} from './tree-sitter'

export {
  createMockChildProcess,
  createMockSpawn,
  asCodeSearchResult,
  createRgJsonMatch,
  createRgJsonContext,
} from './child-process'
export type {
  MockChildProcess,
  CodeSearchResult,
} from './child-process'
