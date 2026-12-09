# Freebuff

English | [简体中文](./README.zh-CN.md)

**The largest free AI coding agent, used by over a million developers.** Free unlimited usage of powerful coding models funded by ads — no subscription, credit card, or API key required.

[Freebuff](https://freebuff.com) brings specialized coding agents and frontier-level models (including DeepSeek V4.1 Flash, performing at Claude Opus 5 level on benchmarks) to your desktop, browser, terminal, and phone. Built by the team behind [Codebuff](https://codebuff.com) and backed by Y Combinator.

## Choose your Freebuff

| Product | What it does | Get started |
| --- | --- | --- |
| **Freebuff Desktop** | Run parallel coding agents locally on macOS, Windows, and Linux | [Download Freebuff Desktop](https://freebuff.com) |
| **Freebuff Browser Workspace** | Code, build and deploy apps, and chat with AI in your browser | [Open in browser](https://freebuff.com/app) |
| **Freebuff CLI** | Code from any terminal beside your editor | [Install the CLI](https://freebuff.com/cli) |
| **Freebuff Website & App Builder** | Build and host full-stack apps and websites for free | [Build an app](https://freebuff.com/app-builder) |
| **Freebuff Chat** | Research, plan, and think with free AI chat | [Start a chat](https://freebuff.com/chat) |

The Freebuff apps for iOS and Android let you follow and continue your chats from your phone, including chats running on your computer while Freebuff Desktop is open: [get the mobile app](https://freebuff.com/mobile).

## Quick start

Run Freebuff in any project from your terminal:

```bash
npm install -g freebuff
cd ~/my-project
freebuff
```

Then describe what you want. Freebuff finds the relevant files, makes changes, and runs the checks that matter for your project.

## Models

Freebuff includes a curated catalog of leading coding models. The regular picker currently offers:

| Model | Access | Best for |
| --- | --- | --- |
| **DeepSeek V4.1 Flash Fast** | Free (full and limited access) | DeepSeek V4.1 Flash at full speed, 1M context; performs at Claude Opus 5 level on benchmarks; default at full access |
| **DeepSeek V4.1 Flash** | Free (full and limited access) | The same DeepSeek model at a steady speed, 1M context |
| **DeepSeek V4.1 Flash Efficient** | Free (full and limited access) | The same DeepSeek model in efficient mode; default at limited access without a plan, and in Chat mode |
| **Solar Pro 4** | Free (full and limited access) | Upstage's larger, stronger model; 500K context, text only |
| **Solar Mini 4.5** | Free (full and limited access) | Upstage's fast, compact model; 500K context, text only |
| **Beam 1.0**, **Glyph Cluster**, and **Nemotron 3.5 Lightning** | Free (full and limited access) | Free experimental models; 256K context |
| **GPT-6 Luna** | Full access; optional paid plans on newer accounts | Strong all-around with native images; 1M context |
| **Muse Spark 1.3** | Optional paid plans | Meta's agentic coding model; 1M context. When busy or unavailable, it answers on DeepSeek V4.1 Flash rather than making you wait |
| **Muse Ember** | Optional paid plans | Meta's fast coding model; 375K context |
| **Claude Haiku 5.5 · 100k context** | Optional paid plans | Anthropic's fast model, with a 100K context window |
| **GPT-6.1 Terra** | Optional paid plans | OpenAI's model; 1M context, images |

**Gemini 3.1 Flash Lite** powers specialist tasks such as file finding and research behind the scenes rather than appearing in the main picker. Models may serve from a quantized (`Q8_0`) build.

Freebuff Desktop can also run locally installed Claude Code and Codex agents in tabs using your existing provider account, or connect your ChatGPT subscription or own API keys; those connected models are separate from Freebuff's included free catalog.

## How Freebuff works

Freebuff uses 9 specialized subagents instead of sending every task through one model and one prompt. Depending on the task, agents gather context, plan, edit or research, run tools, and review the result.

- **Codebase context** — File-finding agents map the relevant parts of a project before editing.
- **Implementation and review** — Agents divide work, make changes, run commands, and review their own diffs with per-turn undo.
- **Research and browser use** — Agents investigate documentation and test applications in a real browser.
- **Parallel local work** — Desktop isolates concurrent agents in separate git worktrees.
- **Built-in hosting** — The browser workspace and website builder provide sandboxes, live previews, and one-click publishing.

## Free unlimited access

Freebuff is completely free in every country, funded by ads inside the app: no subscription, credit card, API key, or monthly cap is required. Supported regions receive full access, and other regions or VPN connections work for free in limited mode. Optional [paid plans](https://freebuff.com/plans) are available only if you want specific additional third-party models or extra parallel capacity.

Freebuff shows any model-specific data-use notice in the picker before you start.

<!-- BEGIN GENERATED FREEBUFF DATA USE -->

**Is my data used to train AI?** Some models and features collect limited data for advertising, AI training, and sharing or selling with third parties.

**How is my data used and stored?** Freebuff uses your messages, agent traces, and files to run the service and respond to your requests. We may analyze this data, and how you use the app, to personalize ads and train ad models. We do not give separately uploaded files, project files, or connected repositories to advertising providers. Restricted partners may evaluate repositories you connect to Freebuff Cloud, but cannot otherwise use, broadly share, or train on them. See the Privacy Policy for details.

**Does Freebuff read files outside my project?** No, with a few exceptions, such as files an agent reads in the conversation, files you share, and settings like your agent instructions and skills. See the Privacy Policy for details.

See the [Privacy Policy](https://freebuff.com/privacy-policy) for complete details.

<!-- END GENERATED FREEBUFF DATA USE -->

## Contributing

Freebuff is a TypeScript monorepo built with Bun. Contributions to the products, agents, tools, documentation, and underlying runtime are welcome.

Local development requires Docker and a configured `.env.local`; see the
[Contributing Guide](./CONTRIBUTING.md) before starting the services.

```bash
git clone https://github.com/CodebuffAI/freebuff.git
cd freebuff
bun install
bun up
```

Start the CLI separately with:

```bash
bun dev
```

See the [Contributing Guide](./CONTRIBUTING.md), [development guide](./docs/development.md), and [testing guide](./docs/testing.md) for environment setup and the checks to run before opening a pull request.

## Agent framework

Freebuff runs on the open multi-agent framework in this repository. The framework handles orchestration, tools, and the SDK. To build custom agents or embed them in another application, see the [agents and tools guide](./docs/agents-and-tools.md) and [`@codebuff/sdk`](https://www.npmjs.com/package/@codebuff/sdk).

## Links

- [Website](https://freebuff.com)
- [Trust & safety](https://freebuff.com/trust)
- [GitHub](https://github.com/CodebuffAI/freebuff)
- [Discord](https://discord.gg/yXG3w7wxfs)
