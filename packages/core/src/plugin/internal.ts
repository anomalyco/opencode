export * as PluginInternal from "./internal.js"

import type { Plugin } from "@opencode/plugin/effect/plugin"
import { LayerNode } from "@opencode/util/effect/layer-node"
import type { Generation } from "./service.js"
import { httpClient, httpFetch } from "@opencode/util/effect/app-node-platform"
import { AppProcess } from "@opencode/util/process"
import { Context, Effect, Exit, Scope, Semaphore, Stream } from "effect"
import { Agent } from "../agent.js"
import { App } from "../app.js"
import { Artifact } from "../artifact.js"
import { BlobStore } from "../blob-store.js"
import { Model } from "../model.js"
import { Provider } from "../provider.js"
import { Command } from "../command.js"
import { Config } from "../config.js"
import { Credential } from "../credential.js"
import { EnvSecret } from "../env-secret.js"
import { aiClient } from "../effect/app-node-platform.js"
import { ConfigAgentPlugin } from "../config/plugin/agent.js"
import { ConfigCommandPlugin } from "../config/plugin/command.js"
import { ConfigFormatterPlugin } from "../config/plugin/formatter.js"
import { ConfigIdentityPlugin } from "../config/plugin/identity.js"
import { ConfigInstructionPlugin } from "../config/plugin/instruction.js"
import { ConfigMcpPlugin } from "../config/plugin/mcp.js"
import { ConfigObservers } from "../config/plugin/observers.js"
import { ConfigProviderPlugin } from "../config/plugin/provider.js"
import { ConfigPolicyPlugin } from "../config/plugin/policy.js"
import { ConfigReferencePlugin } from "../config/plugin/reference.js"
import { ConfigSessionSearchPlugin } from "../config/plugin/session-search.js"
import { ConfigSkillPlugin } from "../config/plugin/skill.js"
import { VideoGeneration } from "../video-generation.js"
import { Worktree } from "../worktree.js"
import { WorktreeStrategies } from "../worktree/strategies.js"
import { Bus } from "../bus.js"
import { Environment } from "../environment/index.js"
import { FileAccess } from "../file-access.js"
import { FileMutation } from "../file-mutation.js"
import { FileWrite } from "../file-write.js"
import { Flag } from "../flag.js"
import { Formatter } from "../formatter.js"
import { Generate } from "../generate.js"
import { Form } from "../form.js"
import { FileSystem } from "../filesystem.js"
import { LocationWatcherPolicy } from "../filesystem/location-watcher-policy.js"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Identity } from "../identity.js"
import { Image } from "../image.js"
import { InstructionDiscovery } from "../instruction-discovery.js"
import { Integration } from "../integration.js"
import { Job } from "../job.js"
import { KV } from "../kv.js"
import { Location } from "../location.js"
import { Machines } from "../machine/machines.js"
import { ModelsDev } from "../models-dev.js"
import { Mcp } from "../mcp/index.js"
import { Npm } from "@opencode/util/npm"
import { Permission } from "../permission.js"
import { Reference } from "../reference.js"
import { WebSearch } from "../websearch.js"
import { Ripgrep } from "../ripgrep.js"
import { RipgrepBinary } from "../ripgrep/binary.js"
import { Automation } from "../automation.js"
import { Session } from "../session.js"
import { SessionCompaction } from "../session/compaction.js"
import { SessionInstructions } from "../session/instructions.js"
import { SessionSearch } from "../session/search.js"
import { SessionSearchBuild } from "../session/search-build.js"
import { SubagentJob } from "../session/subagent-job.js"
import { SharedCache } from "../shared-cache.js"
import { Shell } from "../shell.js"
import { ShellSelect } from "../shell/select.js"
import { Snapshot } from "../snapshot.js"
import { Skill } from "../skill.js"
import { SkillDiscovery } from "../skill/discovery.js"
import { Watcher } from "../filesystem/watcher.js"
import { PatchTool } from "../tool/plugin/patch.js"
import { EditTool } from "../tool/plugin/edit.js"
import { EnvSecretTool } from "../tool/plugin/env-secret.js"
import { GlobTool } from "../tool/plugin/glob.js"
import { GrepTool } from "../tool/plugin/grep.js"
import { ClassifyTool } from "../tool/plugin/classify.js"
import { ImageGenerateTool } from "../tool/plugin/image-generate.js"
import { VideoGenerateTool } from "../tool/plugin/video-generate.js"
import { CdTool } from "../tool/plugin/cd.js"
import { MachineTools } from "../tool/plugin/machine.js"
import { McpEventTools } from "../tool/plugin/mcp-events.js"
import { McpResourceTools } from "../tool/plugin/mcp-resource.js"
import { OpenCodeTools } from "../tool/plugin/opencode.js"
import { QuestionTool } from "../tool/plugin/question.js"
import { ReadTool } from "../tool/plugin/read.js"
import { ArtifactTools } from "../tool/plugin/artifact.js"
import { AutomationTools } from "../tool/plugin/automation.js"
import { CrossSessionTools } from "../tool/plugin/cross-session.js"
import { SessionInterruptTool } from "../tool/plugin/session-interrupt.js"
import { CancelTool } from "../tool/plugin/cancel.js"
import { SessionSearchTools } from "../tool/plugin/session-search.js"
import { ShellTool } from "../tool/plugin/shell.js"
import { SkillTool } from "../tool/plugin/skill.js"
import { SubagentTool } from "../tool/plugin/subagent.js"
import { CodeModeAgentsPlugin } from "../tool/plugin/codemode-agents.js"
import { CodeModeAgents } from "../codemode/agents.js"
import { CodeModeRepl } from "../codemode/repl.js"
import { TodoTool } from "../tool/plugin/todo.js"
import { Tool } from "../tool.js"
import { ToolOutput } from "../tool-output.js"
import { WebFetchTool } from "../tool/plugin/webfetch.js"
import { WebSearchTool } from "../tool/plugin/websearch.js"
import { WellKnown } from "../wellknown.js"
import { WriteTool } from "../tool/plugin/write.js"
import { AgentPlugin } from "./agent.js"
import BrowserPlugin from "@opencode/plugin-browser"
import WidgetsPlugin from "@opencode/plugin-widgets"
import { BrowserTunnelHost } from "@opencode/plugin-browser/experimental/tunnel-host"
import { BrowserTunnelGateway } from "../experimental/browser-tunnel.js"
import { CommandPlugin } from "./command.js"
import { IdentityPlugin } from "./identity.js"
import { ForkNoticePlugin } from "./fork-notice.js"
import { HomeMemoryPlugin } from "./home-memory.js"
import { PlanPlugin } from "./plan.js"
import { GoalPlugin } from "./goal.js"
import { ModelsDevPlugin } from "./models-dev.js"
import { McpCodeModeDefaultsPlugin } from "./mcp-codemode-defaults.js"
import { ProviderPlugins } from "./provider.js"
import { DynamicProviderPlugin } from "./provider/dynamic.js"
import { OpencodePlugin } from "./provider/opencode.js"
import { WebSearchPlugins } from "./websearch/index.js"
import { SkillPlugin } from "./skill.js"
import { McpSkillPlugin } from "./mcp-skill.js"
import { VcsHgPlugin } from "./vcs/hg.js"
import { ToolInputRepairPlugin } from "./tool-input-repair.js"
import { OptimizePlugin } from "./optimize.js"
import { VcsGitPlugin } from "./vcs/git.js"
import { VerbosityPlugin } from "./verbosity.js"
import { WarmingPlugin } from "./warming.js"
import { WellKnownPlugin } from "../wellknown/plugin.js"

const nodes = [
  Agent.node,
  // Activation clears the ambient context, so built-ins see the configured build channel only through this.
  App.node,
  Artifact.node,
  AppProcess.node,
  BrowserTunnelGateway.node,
  BlobStore.node,
  CodeModeAgents.node,
  CodeModeRepl.node,
  Provider.node,
  Model.node,
  Command.node,
  Config.node,
  Credential.node,
  EnvSecret.node,
  Bus.node,
  Environment.node,
  FileAccess.node,
  FileMutation.node,
  FileWrite.node,
  Flag.node,
  Formatter.node,
  Generate.node,
  LocationWatcherPolicy.node,
  FileSystem.node,
  FSUtil.node,
  Global.node,
  httpClient,
  httpFetch,
  Identity.node,
  Image.node,
  InstructionDiscovery.node,
  Integration.node,
  Job.node,
  KV.node,
  aiClient,
  Location.node,
  Machines.node,
  ModelsDev.node,
  Mcp.node,
  Npm.node,
  Permission.node,
  Form.node,
  Reference.node,
  WebSearch.node,
  Ripgrep.node,
  RipgrepBinary.node,
  Automation.node,
  Session.node,
  SessionCompaction.node,
  SessionInstructions.node,
  SessionSearch.node,
  SessionSearchBuild.node,
  SubagentJob.node,
  SharedCache.node,
  Shell.node,
  ShellSelect.node,
  Snapshot.node,
  Skill.node,
  SkillDiscovery.node,
  Tool.node,
  ToolOutput.node,
  Watcher.node,
  WellKnown.node,
  VideoGeneration.node,
  Worktree.node,
  WorktreeStrategies.node,
] as const

// Built-in plugins see exactly these nodes' services, each declared with its `service` so it can be picked.
export const requirements = LayerNode.group(nodes)

export type Requirements = LayerNode.Output<typeof requirements>

export type InternalPlugin = Plugin<Requirements | Scope.Scope>

// Experimental and opt-in only: the plugin runs only while the location has the `widgets` flag on. A config edit doesn't
// reactivate unchanged built-ins, so this follows `config.updated` itself and starts or stops the plugin in its own
// scope, the way `experimental.widgets: true` in a config file takes effect without a restart.
const Widgets: InternalPlugin = {
  id: WidgetsPlugin.id,
  effect: Effect.fn("PluginInternal.widgets")(function* (host) {
    const parent = yield* Effect.scope
    const lock = Semaphore.makeUnsafe(1)
    const running: { scope?: Scope.Closeable } = {}
    const apply = Effect.gen(function* () {
      const on = yield* Flag.enabled("widgets")
      if (on === (running.scope !== undefined)) return
      if (running.scope) {
        const scope = running.scope
        running.scope = undefined
        return yield* Scope.close(scope, Exit.void)
      }
      const scope = yield* Scope.fork(parent)
      running.scope = scope
      yield* WidgetsPlugin.effect(host).pipe(Scope.provide(scope))
    }).pipe(Semaphore.withPermit(lock))
    yield* host.event.subscribe({ types: ["config.updated"] }).pipe(
      Stream.runForEach(() => apply),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* apply
  }),
}

const pre = [
  ToolInputRepairPlugin.Plugin,
  ConfigObservers.worktree,
  ConfigMcpPlugin.Plugin,
  McpCodeModeDefaultsPlugin.Plugin,
  WellKnownPlugin.Plugin,
  VcsGitPlugin.Plugin,
  AgentPlugin.Plugin,
  ForkNoticePlugin.Plugin,
  HomeMemoryPlugin.Plugin,
  PlanPlugin.Plugin,
  CommandPlugin.Plugin,
  GoalPlugin.Plugin,
  SkillPlugin.Plugin,
  VcsHgPlugin.Plugin,
  ModelsDevPlugin,
  ...ProviderPlugins,
  ...WebSearchPlugins,
  PatchTool.Plugin,
  ...OptimizePlugin.Plugins,
  VerbosityPlugin.Plugin,
  IdentityPlugin.Plugin,
  EditTool.Plugin,
  EnvSecretTool.Plugin,
  GlobTool.Plugin,
  GrepTool.Plugin,
  ImageGenerateTool.Plugin,
  VideoGenerateTool.Plugin,
  ClassifyTool.Plugin,
  OpenCodeTools.Plugin,
  McpEventTools.Plugin,
  McpResourceTools.Plugin,
  QuestionTool.Plugin,
  ReadTool.Plugin,
  ArtifactTools.Plugin,
  AutomationTools.Plugin,
  CancelTool.Plugin,
  CdTool.Plugin,
  MachineTools.Plugin,
  CrossSessionTools.Plugin,
  SessionInterruptTool.Plugin,
  SessionSearchTools.Plugin,
  ShellTool.Plugin,
  SkillTool.Plugin,
  SubagentTool.Plugin,
  CodeModeAgentsPlugin.Plugin,
  TodoTool.Plugin,
  WebFetchTool.Plugin,
  WebSearchTool.Plugin,
  WriteTool.Plugin,
  WarmingPlugin.Plugin,
  Widgets,
] as const satisfies readonly InternalPlugin[]

const post = [
  ConfigInstructionPlugin.Plugin,
  ConfigReferencePlugin.Plugin,
  ConfigAgentPlugin.Plugin,
  BrowserPlugin,
  ConfigCommandPlugin.Plugin,
  ConfigObservers.compaction,
  ConfigFormatterPlugin.Plugin,
  ConfigObservers.image,
  ConfigObservers.locationWatcher,
  ConfigObservers.shell,
  ConfigSessionSearchPlugin.Plugin,
  ConfigObservers.snapshot,
  ConfigObservers.toolOutput,
  ConfigSkillPlugin.CompatibilityPlugin,
  ConfigSkillPlugin.Plugin,
  McpSkillPlugin.Plugin,
  ConfigIdentityPlugin.Plugin,
  ConfigProviderPlugin.Plugin,
  // Run the dynamic npm SDK loader after SDK, instance, and external plugins register their `sdk` hooks.
  DynamicProviderPlugin,
  ConfigObservers.websearch,
  ConfigPolicyPlugin.Plugin,
] as const satisfies readonly InternalPlugin[]

// Repository config must not switch off policy enforcement or the Console connection that delivers
// organization statements, so plugin remove operations skip these IDs.
export const guarded: ReadonlySet<string> = new Set([OpencodePlugin.id, ConfigPolicyPlugin.Plugin.id])

export const list = Effect.fn("PluginInternal.list")(function* () {
  // Capture only services; activation supplies the child Scope and batching context.
  const context = Context.pick(...nodes.map((node) => node.service))(yield* Effect.context<Requirements>())
  const gateway = Context.get(context, BrowserTunnelGateway.Service)
  const flags = Context.get(context, Flag.Service)
  const browserContext = Context.add(
    context,
    BrowserTunnelHost.Reference,
    gateway.hostForLocation(flags.enabled("browser_stream_tunnel")),
  )
  const resolve = (plugins: readonly InternalPlugin[]) =>
    plugins.map(
      (plugin) =>
        ({
          id: plugin.id,
          effect: (host) =>
            plugin.effect(host).pipe(Effect.provide(plugin.id === BrowserPlugin.id ? browserContext : context)),
          revision: "internal",
          source: { type: "builtin" },
        }) satisfies Generation,
    )
  return {
    pre: resolve(pre),
    post: resolve(post),
  }
})
