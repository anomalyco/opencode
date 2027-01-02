import { AmazonBedrockPlugin } from "./provider/amazon-bedrock.js"
import {
  CerebrasPlugin,
  KiloPlugin,
  LLMGatewayPlugin,
  NvidiaPlugin,
  ZenmuxPlugin,
} from "./provider/attribution.js"
import { AzurePlugin } from "./provider/azure.js"
import { BifrostPlugin } from "./provider/bifrost.js"
import { ChatGPTPlugin } from "./provider/chatgpt.js"
import { ClaudeAgentPlugin } from "./provider/claude-agent/index.js"
import { ClaudeContextCapsPlugin } from "./provider/claude-context-caps.js"
import { CloudflareAIGatewayPlugin } from "./provider/cloudflare-ai-gateway.js"
import { CloudflareWorkersAIPlugin } from "./provider/cloudflare-workers-ai.js"
import { DatabricksPlugin } from "./provider/databricks.js"
import { DigitalOceanPlugin } from "./provider/digitalocean.js"
import { GithubCopilotPlugin } from "./provider/github-copilot.js"
import { GitLabPlugin } from "./provider/gitlab.js"
import { GoogleAIPlanPlugin } from "./provider/google-ai-plan.js"
import { GoogleVertexPlugin } from "./provider/google-vertex.js"
import { KongPlugin } from "./provider/kong.js"
import { LiteLLMPlugin } from "./provider/litellm.js"
import { LMStudioPlugin } from "./provider/lmstudio.js"
import { ModalPlugin } from "./provider/modal.js"
import { NeonPlugin } from "./provider/neon.js"
import { NexRouterPlugin } from "./provider/nexrouter.js"
import { OllamaPlugin } from "./provider/ollama.js"
import { PersistentPlugin } from "./persistent.js"
import { OpenAIPlugin } from "./provider/openai.js"
import { OpenAIContextCapsPlugin } from "./provider/openai-context-caps.js"
import { OpenRouterPlugin } from "./provider/openrouter.js"
import { SnowflakeCortexPlugin } from "./provider/snowflake-cortex.js"
import { OpencodePlugin } from "./provider/opencode.js"
import { PoePlugin } from "./provider/poe.js"
import { PortkeyPlugin } from "./provider/portkey.js"
import { PromptCacheKeyPlugin } from "./provider/prompt-cache-key.js"
import { SapAICorePlugin } from "./provider/sap-ai-core.js"
import { VLLMPlugin } from "./provider/vllm.js"
import { XAIPlugin } from "./provider/xai.js"
import type { PluginInternal } from "./internal.js"

export const ProviderPlugins: PluginInternal.InternalPlugin[] = [
  AmazonBedrockPlugin,
  AzurePlugin,
  BifrostPlugin,
  CerebrasPlugin,
  CloudflareAIGatewayPlugin,
  CloudflareWorkersAIPlugin,
  DatabricksPlugin,
  DigitalOceanPlugin,
  GithubCopilotPlugin,
  GitLabPlugin,
  GoogleAIPlanPlugin,
  GoogleVertexPlugin,
  KiloPlugin,
  KongPlugin,
  LiteLLMPlugin,
  LLMGatewayPlugin,
  LMStudioPlugin,
  ModalPlugin,
  NeonPlugin,
  NexRouterPlugin,
  NvidiaPlugin,
  OllamaPlugin,
  OpencodePlugin,
  SnowflakeCortexPlugin,
  OpenAIPlugin,
  // After OpenAIPlugin, so Sign in with ChatGPT is listed below the Codex sign-ins.
  ChatGPTPlugin,
  PersistentPlugin,
  OpenAIContextCapsPlugin,
  OpenRouterPlugin,
  PoePlugin,
  PortkeyPlugin,
  PromptCacheKeyPlugin,
  SapAICorePlugin,
  VLLMPlugin,
  XAIPlugin,
  ZenmuxPlugin,
  ClaudeContextCapsPlugin,
  ClaudeAgentPlugin,
]
