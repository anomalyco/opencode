

import { describe, it, expect, mock } from 'bun:test'

import {
  languageTable,
  WASM_FILES,
  setWasmDir,
  getWasmDir,
  findLanguageConfigByExtension,
  createLanguageConfig,
  loadQueryText,
  type RuntimeLanguageLoader,
} from '../src/languages'




describe('languages module', () => {
  describe('languageTable', () => {
    it('should load tag query text for every language', () => {
      languageTable.forEach((config) => {
        expect(loadQueryText(config)).toContain('@identifier')
      })
    })

    it('should support TypeScript files', () => {
      const tsConfig = languageTable.find((c) => c.extensions.includes('.ts'))
      expect(tsConfig).toBeDefined()
      expect(tsConfig?.wasmFile).toBe('tree-sitter-typescript.wasm')
      expect(tsConfig?.queryPathOrContent).toBeDefined()
    })

    it('should support TSX files', () => {
      const tsxConfig = languageTable.find((c) => c.extensions.includes('.tsx'))
      expect(tsxConfig).toBeDefined()
      expect(tsxConfig?.wasmFile).toBe('tree-sitter-tsx.wasm')
    })

    it('should support JavaScript files', () => {
      const jsConfig = languageTable.find((c) => c.extensions.includes('.js'))
      expect(jsConfig).toBeDefined()
      expect(jsConfig?.wasmFile).toBe('tree-sitter-javascript.wasm')
      expect(jsConfig?.extensions).toContain('.jsx')
    })

    it('should support Python files', () => {
      const pyConfig = languageTable.find((c) => c.extensions.includes('.py'))
      expect(pyConfig).toBeDefined()
      expect(pyConfig?.wasmFile).toBe('tree-sitter-python.wasm')
    })

    it('should support all documented languages', () => {
      const expectedLanguages = [
        { ext: '.ts', wasm: 'tree-sitter-typescript.wasm' },
        { ext: '.tsx', wasm: 'tree-sitter-tsx.wasm' },
        { ext: '.js', wasm: 'tree-sitter-javascript.wasm' },
        { ext: '.jsx', wasm: 'tree-sitter-javascript.wasm' },
        { ext: '.py', wasm: 'tree-sitter-python.wasm' },
        { ext: '.java', wasm: 'tree-sitter-java.wasm' },
        { ext: '.cs', wasm: 'tree-sitter-c-sharp.wasm' },
        { ext: '.cpp', wasm: 'tree-sitter-cpp.wasm' },
        { ext: '.hpp', wasm: 'tree-sitter-cpp.wasm' },
        { ext: '.rs', wasm: 'tree-sitter-rust.wasm' },
        { ext: '.rb', wasm: 'tree-sitter-ruby.wasm' },
        { ext: '.go', wasm: 'tree-sitter-go.wasm' },
      ]

      expectedLanguages.forEach(({ ext, wasm }) => {
        const config = languageTable.find((c) => c.extensions.includes(ext))
        expect(config).toBeDefined()
        expect(config?.wasmFile).toBe(wasm)
      })
    })
  })

  describe('WASM_FILES', () => {
    it('should have consistent keys and values', () => {
      Object.entries(WASM_FILES).forEach(([key, value]) => {
        expect(key).toBe(value)
      })
    })
  })

  describe('WASM directory management', () => {
    it('should set and get custom WASM directory', () => {
      const testDir = '/custom/wasm/path'
      setWasmDir(testDir)
      expect(getWasmDir()).toBe(testDir)

      // Reset for other tests
      setWasmDir('')
    })

    it('should return empty string when no custom directory is set', () => {
      setWasmDir('')
      expect(getWasmDir()).toBe('')
    })

    it('should allow changing WASM directory multiple times', () => {
      setWasmDir('/first/path')
      expect(getWasmDir()).toBe('/first/path')

      setWasmDir('/second/path')
      expect(getWasmDir()).toBe('/second/path')

      // Reset for other tests
      setWasmDir('')
    })
  })

  describe('findLanguageConfigByExtension', () => {
    it('should find config for TypeScript files', () => {
      const config = findLanguageConfigByExtension('test.ts')
      expect(config).toBeDefined()
      expect(config?.extensions).toContain('.ts')
      expect(config?.wasmFile).toBe('tree-sitter-typescript.wasm')
    })

    it('should find config for JavaScript files', () => {
      const config = findLanguageConfigByExtension('test.js')
      expect(config).toBeDefined()
      expect(config?.extensions).toContain('.js')
      expect(config?.wasmFile).toBe('tree-sitter-javascript.wasm')
    })

    it('should find config for Python files', () => {
      const config = findLanguageConfigByExtension('test.py')
      expect(config).toBeDefined()
      expect(config?.extensions).toContain('.py')
      expect(config?.wasmFile).toBe('tree-sitter-python.wasm')
    })

    it('should return undefined for unsupported extensions', () => {
      const config = findLanguageConfigByExtension('test.unknown')
      expect(config).toBeUndefined()
    })

    it('should handle files without extensions', () => {
      const config = findLanguageConfigByExtension('Makefile')
      expect(config).toBeUndefined()
    })

    it('should handle nested file paths', () => {
      const config = findLanguageConfigByExtension('src/components/Button.tsx')
      expect(config).toBeDefined()
      expect(config?.extensions).toContain('.tsx')
    })

    it('should handle files with multiple dots', () => {
      const config = findLanguageConfigByExtension('test.spec.ts')
      expect(config).toBeDefined()
      expect(config?.extensions).toContain('.ts')
    })

    it('should be case sensitive', () => {
      const config = findLanguageConfigByExtension('test.TS')
      expect(config).toBeUndefined()
    })
  })

  describe('createLanguageConfig', () => {
    it('should return undefined for unsupported file extensions', async () => {
      const mockLoader: RuntimeLanguageLoader = {
        initParser: mock(async () => {}),
        loadLanguage: mock(async () => ({})),
      }

      const result = await createLanguageConfig('test.unknown', mockLoader)
      expect(result).toBeUndefined()
      expect(mockLoader.initParser).not.toHaveBeenCalled()
      expect(mockLoader.loadLanguage).not.toHaveBeenCalled()
    })
  })
})
