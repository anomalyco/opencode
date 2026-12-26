# Voice switch

An opt-in OpenCode server plugin that lets you switch the active realtime voice provider between **GPT Live 1.1** and **Gemini Live** from any session via slash commands.

## Install

```sh
opencode plugin add 'git+https://github.com/anomalyco/opencode.git#path:packages/plugins/voice-switch'
```

Add it to the server's global `plugins` list (voice requests without a directory header resolve against the config Location).

## Commands

- `/voice` — opens an interactive form card showing the active provider and availability of GPT Live and Gemini Live. Selecting an option persists the choice in plugin storage and reloads realtime models across active Locations.
- `/voice-gpt` — switches the next voice call directly to GPT Live 1.1.
- `/voice-gemini` — switches the next voice call directly to Gemini 4 Live.

## Behavior

- Never modifies chat models, provider credentials, or integrations; only filters the realtime voice candidate list in `model.transform`.
- Keeps open `/voice` cards synchronized when Google, OpenAI, or OpenCode credentials are added or switched.
- When ChatGPT OAuth is active alongside a separate OpenAI API key, restores `gpt-live-1.1` against `https://api.openai.com/v1` without affecting Codex chat models.
- Maps the iOS `gemini-3.8-live` client request to `gemini-4-live` when Gemini Live is selected and `gemini-4-live` is available.

## Test

```sh
cd packages/plugins/voice-switch
bun run typecheck
bun run test
```
