# Fix: Native options leaking into Gemini generationConfig

## Background
When using Gemini models through opencode, requests fail with:
```
Invalid JSON payload received. Unknown name "thinkingLevel" at 'generation_config': Cannot find field.
Invalid JSON payload received. Unknown name "thinkingSummaries" at 'generation_config': Cannot find field.
```

## Problem
The `nativeOptions` function in `packages/core/src/aisdk-native.ts` has an `asWritten` path that sends direct native keys as-is when they're not in the `OPTIONS` table. Keys like `thinkingLevel` and `thinkingSummaries` (which are valid for the Google Interactions API but not for Gemini's generate-content API) bypass the `thinkingConfig` wire function's filtering.

When these keys reach `withNative` (`packages/ai/src/route/protocol.ts`), they're not in Gemini's `nativeKeys` (`cachedContent`, `safetySettings`, `serviceTier`, `thinkingConfig`), so they get merged under `nativeField` (`generationConfig`). The Gemini API rejects them because they're not valid top-level `generationConfig` fields.

## Design
Modify the `asWritten` filter in `nativeOptions` to only pass through direct keys when the target API declares them as native options (`typed.includes(entry[0])`). Unknown keys not in `nativeKeys` are dropped rather than leaked into `generationConfig`.

## Files Changed
- `packages/core/src/aisdk-native.ts`: One-line change to `asWritten` filter

## Verification
- Run `packages/core/test/` tests, especially `provider-google-ai-plan.test.ts` and `variant.test.ts`
- Run `packages/ai/test/` tests for gemini protocol