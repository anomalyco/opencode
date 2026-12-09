import {
  createMockTreeSitterCaptures,
  createMockTreeSitterParser,
  createMockTreeSitterQuery,
  createMockTree,
} from '@codebuff/common/testing/mocks/tree-sitter'
import { describe, it, expect } from 'bun:test'

import packageJson from '../package.json'
import {
  parseTokens,
  DEBUG_PARSING,
  GRAMMAR_PACKAGES,
  getFileTokenScores,
} from '../src/parse'
import { getLanguageConfig } from '../src/languages'

import type { LanguageConfig } from '../src/languages-common'

describe('parse module', () => {
  describe('parseTokens', () => {
    it('should handle valid language config and file content', () => {
      const mockCaptures = createMockTreeSitterCaptures([
        { name: 'identifier', text: 'hello' },
        { name: 'call.identifier', text: 'console' },
      ])

      const mockTree = createMockTree()

      const mockQuery = createMockTreeSitterQuery({ captures: mockCaptures })
      const mockParser = createMockTreeSitterParser({ tree: mockTree })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: mockQuery,
      }

      const sourceCode = 'function hello() { return "world"; }'
      const result = parseTokens(
        'test.ts',
        mockLanguageConfig,
        () => sourceCode,
      )

      expect(result.numLines).toBe(1)
      expect(result.identifiers).toContain('hello')
      expect(result.calls).toContain('console')
      expect(mockParser.parse).toHaveBeenCalledWith(sourceCode)
      expect(mockQuery.captures).toHaveBeenCalledWith(mockTree.rootNode)
    })

    it('should skip parsing source larger than the byte limit', () => {
      const mockParser = createMockTreeSitterParser()
      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: createMockTreeSitterQuery(),
      }

      const result = parseTokens(
        'test.ts',
        mockLanguageConfig,
        () => 'x'.repeat(20),
        { maxBytes: 10 },
      )

      expect(result).toEqual({
        numLines: 0,
        identifiers: [],
        calls: [],
      })
      expect(mockParser.parse).not.toHaveBeenCalled()
    })

    it('should handle null file content gracefully', () => {
      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: createMockTreeSitterParser(),
        query: createMockTreeSitterQuery(),
      }

      const result = parseTokens('test.ts', mockLanguageConfig, () => null)

      expect(result).toEqual({
        numLines: 0,
        identifiers: [],
        calls: [],
      })
    })

    it('should handle missing parser gracefully', () => {
      const configWithoutParser: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: null,
        query: null,
      }

      const result = parseTokens(
        'test.ts',
        configWithoutParser,
        () => 'content',
      )

      expect(result).toEqual({
        numLines: 0,
        identifiers: [],
        calls: [],
      })
    })

    it('should handle missing query gracefully', () => {
      const configWithoutQuery: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: createMockTreeSitterParser(),
        query: null,
      }

      const result = parseTokens('test.ts', configWithoutQuery, () => 'content')

      expect(result).toEqual({
        numLines: 0,
        identifiers: [],
        calls: [],
      })
    })

    it('should count lines correctly', () => {
      const mockCaptures = createMockTreeSitterCaptures([
        { name: 'identifier', text: 'test' },
      ])
      const mockTree = createMockTree()
      const mockQuery = createMockTreeSitterQuery({ captures: mockCaptures })
      const mockParser = createMockTreeSitterParser({ tree: mockTree })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: mockQuery,
      }

      const multilineCode = 'line1\nline2\nline3'
      const result = parseTokens(
        'test.ts',
        mockLanguageConfig,
        () => multilineCode,
      )

      expect(result.numLines).toBe(3)
    })

    it('should deduplicate identifiers and calls', () => {
      const mockCaptures = createMockTreeSitterCaptures([
        { name: 'identifier', text: 'hello' },
        { name: 'identifier', text: 'hello' }, // Duplicate
        { name: 'call.identifier', text: 'console' },
        { name: 'call.identifier', text: 'console' }, // Duplicate
      ])

      const mockTree = createMockTree()
      const mockQuery = createMockTreeSitterQuery({ captures: mockCaptures })
      const mockParser = createMockTreeSitterParser({ tree: mockTree })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: mockQuery,
      }

      const result = parseTokens('test.ts', mockLanguageConfig, () => 'content')

      expect(result.identifiers).toEqual(['hello'])
      expect(result.calls).toEqual(['console'])
    })

    it('should handle parsing errors gracefully', () => {
      const mockParser = createMockTreeSitterParser({
        parseImpl: () => {
          throw new Error('Parse error')
        },
      })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: createMockTreeSitterQuery(),
      }

      const result = parseTokens('test.ts', mockLanguageConfig, () => 'content')

      expect(result).toEqual({
        numLines: 0,
        identifiers: [],
        calls: [],
      })
    })

    it('should handle query captures errors', () => {
      const mockTree = createMockTree()
      const mockQuery = createMockTreeSitterQuery({
        capturesImpl: () => {
          throw new Error('Query error')
        },
      })
      const mockParser = createMockTreeSitterParser({ tree: mockTree })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: mockQuery,
      }

      const result = parseTokens('test.ts', mockLanguageConfig, () => 'content')

      expect(result).toEqual({
        numLines: 0,
        identifiers: [],
        calls: [],
      })
    })

    it('should handle empty capture results', () => {
      const mockCaptures = createMockTreeSitterCaptures([]) // Empty captures
      const mockTree = createMockTree()
      const mockQuery = createMockTreeSitterQuery({ captures: mockCaptures })
      const mockParser = createMockTreeSitterParser({ tree: mockTree })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: mockQuery,
      }

      const result = parseTokens('test.ts', mockLanguageConfig, () => 'content')

      expect(result.identifiers).toEqual([])
      expect(result.calls).toEqual([])
    })

    it('should handle captures with missing properties', () => {
      const mockCaptures = createMockTreeSitterCaptures([
        { name: 'unknown.type', text: 'test' },
      ])

      const mockTree = createMockTree()
      const mockQuery = createMockTreeSitterQuery({ captures: mockCaptures })
      const mockParser = createMockTreeSitterParser({ tree: mockTree })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: mockQuery,
      }

      const result = parseTokens('test.ts', mockLanguageConfig, () => 'content')

      expect(result.identifiers).toEqual([])
      expect(result.calls).toEqual([])
    })

    it('should handle null tree from parser', () => {
      const mockParser = createMockTreeSitterParser({ tree: null })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: createMockTreeSitterQuery(),
      }

      const result = parseTokens('test.ts', mockLanguageConfig, () => 'content')

      expect(result).toEqual({
        numLines: 1, // Still counts lines even when tree is null (content.match(/\n/g)?.length ?? 0 + 1 = 1)
        identifiers: [],
        calls: [],
      })
    })
  })

  describe('constants', () => {
    it('should have DEBUG_PARSING set to false by default', () => {
      expect(DEBUG_PARSING).toBe(false)
    })
  })

  describe('parseFile internal logic', () => {
    it('should extract identifiers and calls from captures', () => {
      const mockCaptures = createMockTreeSitterCaptures([
        { name: 'identifier', text: 'myFunction' },
        { name: 'identifier', text: 'myVariable' },
        { name: 'call.identifier', text: 'console' },
        { name: 'call.identifier', text: 'log' },
      ])

      const mockTree = createMockTree()
      const mockQuery = createMockTreeSitterQuery({ captures: mockCaptures })
      const mockParser = createMockTreeSitterParser({ tree: mockTree })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: mockQuery,
      }

      const result = parseTokens(
        'test.ts',
        mockLanguageConfig,
        () => 'some code',
      )

      expect(result.identifiers).toEqual(['myFunction', 'myVariable'])
      expect(result.calls).toEqual(['console', 'log'])
    })

    it('should handle mixed capture types', () => {
      const mockCaptures = createMockTreeSitterCaptures([
        { name: 'identifier', text: 'myFunction' },
        { name: 'some.other.type', text: 'ignored' },
        { name: 'call.identifier', text: 'console' },
        { name: 'another.type', text: 'alsoIgnored' },
      ])

      const mockTree = createMockTree()
      const mockQuery = createMockTreeSitterQuery({ captures: mockCaptures })
      const mockParser = createMockTreeSitterParser({ tree: mockTree })

      const mockLanguageConfig: LanguageConfig = {
        extensions: ['.ts'],
        wasmFile: 'tree-sitter-typescript.wasm',
        queryText: 'mock query',
        parser: mockParser,
        query: mockQuery,
      }

      const result = parseTokens(
        'test.ts',
        mockLanguageConfig,
        () => 'some code',
      )

      expect(result.identifiers).toEqual(['myFunction'])
      expect(result.calls).toEqual(['console'])
    })
  })

  describe('integration tests - real tree-sitter parsing', () => {
    it('collects declared names and called names from TypeScript', async () => {
      const languageConfig = await getLanguageConfig('test.ts')
      const testCode = `
function calculateSum(a: number, b: number): number {
  const result = a + b;
  console.log('Sum calculated:', result);
  return result;
}

class Calculator {
  multiply(x: number, y: number): number {
    return x * y;
  }
}

const calc = new Calculator();
const product = calc.multiply(5, 3);
console.log('Product:', product);
      `.trim()

      const result = parseTokens('test.ts', languageConfig!, () => testCode)

      expect(result).toEqual({
        numLines: 15,
        identifiers: ['calculateSum', 'Calculator', 'multiply'],
        calls: ['log', 'Calculator', 'multiply'],
      })
    })

    it('collects declared names and called names from JavaScript', async () => {
      const languageConfig = await getLanguageConfig('test.js')
      const testCode = `
function greetUser(name) {
  const greeting = 'Hello, ' + name + '!';
  document.getElementById('output').textContent = greeting;
  return greeting;
}

const users = ['Alice', 'Bob', 'Charlie'];
users.forEach(user => {
  greetUser(user);
});
      `.trim()

      const result = parseTokens('test.js', languageConfig!, () => testCode)

      expect(result.identifiers).toEqual(['greetUser'])
      expect(result.calls).toEqual(['getElementById', 'forEach', 'greetUser'])
    })

    it('records cross-file callers and boosts tokens called from other files', async () => {
      const projectRoot = '/tmp/test-project'
      const utils =
        'export function calculateTax(amount: number, rate: number): number {\n  return amount * rate\n}\n'
      const main =
        "import { calculateTax } from './utils'\n\nconst total = 100 + calculateTax(100, 0.08)\nconsole.log(total)\n"
      const files: Record<string, string> = {
        'src/utils.ts': utils,
        'src/main.ts': main,
      }
      const readFile = (filePath: string) => files[filePath] ?? null

      const alone = await getFileTokenScores(
        projectRoot,
        ['src/utils.ts'],
        readFile,
      )
      const result = await getFileTokenScores(
        projectRoot,
        ['src/utils.ts', 'src/main.ts'],
        readFile,
      )

      expect(Object.keys(result.tokenScores['src/utils.ts'])).toEqual([
        'calculateTax',
      ])
      expect(result.tokenScores['src/main.ts']).toEqual({})
      expect(result.tokenCallers).toEqual({
        'src/utils.ts': { calculateTax: ['src/main.ts'] },
      })
      expect(alone.tokenCallers).toEqual({})
      expect(result.tokenScores['src/utils.ts'].calculateTax).toBeGreaterThan(
        alone.tokenScores['src/utils.ts'].calculateTax,
      )
    })

    it('should continue scoring when a provided reader rejects for one file', async () => {
      const result = await getFileTokenScores(
        '/tmp/test-project',
        ['src/unreadable.ts', 'src/readable.ts'],
        async (filePath: string) => {
          if (filePath === 'src/unreadable.ts') {
            throw new Error('permission denied')
          }

          return 'export function readable() { return helper() }\nfunction helper() { return 1 }\n'
        },
      )

      expect(result.tokenScores['src/unreadable.ts']).toEqual({})
      expect(Object.keys(result.tokenScores['src/readable.ts'])).toEqual([
        'readable',
        'helper',
      ])
    })
  })

  // Users' parse caches are keyed on these versions: a grammar upgrade they
  // miss would keep serving parses from the old grammar.
  it('keys the parse cache on the installed grammar packages', () => {
    for (const name of ['web-tree-sitter', '@vscode/tree-sitter-wasm']) {
      const version =
        packageJson.dependencies[name as keyof typeof packageJson.dependencies]
      expect(GRAMMAR_PACKAGES.split(' ')).toContain(`${name}@${version}`)
    }
  })
})
