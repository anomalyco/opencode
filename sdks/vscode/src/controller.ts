import * as path from "node:path";
import * as vscode from "vscode";
import { OpenCodeClient } from "./client.js";
import { splitUnifiedPatch } from "./diff.js";
import { resolveServerEndpoint } from "./serviceDiscovery.js";
import { SessionStore } from "./sessionStore.js";
import type {
  EditorContextInfo,
  ExtensionToWebviewMessage,
  FileDiffInfo,
  ModelRef,
  OpenCodeSettings,
  ServerEndpoint,
  WebviewStateSnapshot,
  WebviewToExtensionMessage,
} from "./types.js";

export const DIFF_SCHEME = "opencode-diff";

export function readSettings(): OpenCodeSettings {
  const cfg = vscode.workspace.getConfiguration("opencode");
  return {
    serverMode: cfg.get<"auto" | "external" | "terminal">("serverMode", "auto"),
    serverUrl: cfg.get<string>("serverUrl", ""),
    serverPassword: cfg.get<string>("serverPassword", ""),
    binaryPath: cfg.get<string>("binaryPath", "opencode"),
    autoStartServer: cfg.get<boolean>("autoStartServer", true),
    sendWorkspaceContext: cfg.get<boolean>("sendWorkspaceContext", true),
    defaultAgent: cfg.get<string>("defaultAgent", ""),
    defaultModel: cfg.get<string>("defaultModel", ""),
    defaultTarget: cfg.get<"sidebar" | "panel" | "terminal">("defaultTarget", "sidebar"),
  };
}

export function getActiveEditorContext(sendWorkspaceContext: boolean): EditorContextInfo {
  const activeEditor = vscode.window.activeTextEditor;
  const firstFolder = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  const activeFolder = activeEditor
    ? vscode.workspace.getWorkspaceFolder(activeEditor.document.uri)?.uri.fsPath
    : undefined;
  const workspaceDirectory = sendWorkspaceContext ? (activeFolder ?? firstFolder) : undefined;

  if (!activeEditor) {
    return workspaceDirectory ? { workspaceDirectory } : {};
  }

  const document = activeEditor.document;
  if (document.uri.scheme !== "file") {
    return workspaceDirectory ? { workspaceDirectory } : {};
  }

  const relativePath = vscode.workspace.asRelativePath(document.uri, false).replaceAll("\\", "/");
  const selection = activeEditor.selection;
  let mention = `@${relativePath}`;
  let startLine: number | undefined;
  let endLine: number | undefined;

  if (!selection.isEmpty) {
    startLine = selection.start.line + 1;
    endLine = selection.end.line + 1;
    mention += startLine === endLine ? `#${startLine}` : `#${startLine}-${endLine}`;
  }

  return {
    ...(workspaceDirectory !== undefined ? { workspaceDirectory } : {}),
    activeFile: {
      mention,
      relativePath,
      ...(startLine !== undefined ? { startLine } : {}),
      ...(endLine !== undefined ? { endLine } : {}),
    },
  };
}

export class DiffContentProvider implements vscode.TextDocumentContentProvider {
  private readonly contents = new Map<string, string>();
  private readonly onDidChangeEmitter = new vscode.EventEmitter<vscode.Uri>();
  public readonly onDidChange = this.onDidChangeEmitter.event;

  public setContent(uri: vscode.Uri, text: string): void {
    this.contents.set(uri.toString(), text);
    this.onDidChangeEmitter.fire(uri);
  }

  public provideTextDocumentContent(uri: vscode.Uri): string {
    return this.contents.get(uri.toString()) ?? "";
  }

  public dispose(): void {
    this.onDidChangeEmitter.dispose();
    this.contents.clear();
  }
}

export class OpenCodeController implements vscode.Disposable {
  public readonly store = new SessionStore();
  public readonly diffProvider = new DiffContentProvider();

  private readonly webviews = new Set<vscode.Webview>();
  private readonly statusBar: vscode.StatusBarItem;
  private client: OpenCodeClient | undefined;
  private endpoint: ServerEndpoint | undefined;
  private sseAbort: AbortController | undefined;
  private reconnectTimer: NodeJS.Timeout | undefined;
  private disposed = false;
  private connectingPromise: Promise<void> | undefined;
  private openPanelCallback: (() => Promise<void>) | undefined;
  private openTerminalCallback: (() => Promise<void>) | undefined;

  public constructor() {
    this.statusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 100);
    this.statusBar.command = "opencode.openPanel";
    this.statusBar.show();

    this.store.subscribe((snapshot) => {
      this.updateStatusBar(snapshot);
      this.broadcast({ type: "state", state: snapshot });
    });

    this.refreshEditorContext();
    this.updateStatusBar(this.store.snapshot());
  }

  public setUiCallbacks(callbacks: {
    readonly openPanel: () => Promise<void>;
    readonly openTerminal: () => Promise<void>;
  }): void {
    this.openPanelCallback = callbacks.openPanel;
    this.openTerminalCallback = callbacks.openTerminal;
  }

  public attachWebview(webview: vscode.Webview): vscode.Disposable {
    this.webviews.add(webview);
    const messageDisposable = webview.onDidReceiveMessage((msg: WebviewToExtensionMessage) => {
      void this.handleWebviewMessage(webview, msg);
    });
    const disposeListener = vscode.Disposable.from(messageDisposable, {
      dispose: () => {
        this.webviews.delete(webview);
      },
    });
    return disposeListener;
  }

  public postToAll(message: ExtensionToWebviewMessage): void {
    this.broadcast(message);
  }

  public refreshEditorContext(): void {
    const settings = readSettings();
    this.store.setContext(getActiveEditorContext(settings.sendWorkspaceContext));
  }

  public async connect(force = false): Promise<void> {
    const settings = readSettings();
    if (settings.serverMode === "terminal") {
      this.disconnectSse();
      this.client = undefined;
      this.endpoint = undefined;
      this.store.setConnection("disconnected");
      return;
    }

    if (this.connectingPromise && !force) {
      return this.connectingPromise;
    }

    this.connectingPromise = this.connectInternal(settings).finally(() => {
      this.connectingPromise = undefined;
    });
    return this.connectingPromise;
  }

  public async createNewSession(): Promise<void> {
    await this.ensureConnected();
    if (!this.client) {
      return;
    }
    const settings = readSettings();
    const directory = this.store.getWorkspaceDirectory() ?? vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
    const defaultModel = this.parseConfiguredModel(settings.defaultModel);
    const session = await this.client.createSession({
      directory,
      ...(settings.defaultAgent.trim() ? { agent: settings.defaultAgent.trim() } : {}),
      ...(defaultModel ? { model: defaultModel } : {}),
    });
    this.store.upsertSession(session, true);
    this.store.setActiveSession(session.id, { messages: [], permissions: [], forms: [], diffs: [] });
  }

  public async interruptActiveSession(): Promise<void> {
    const sessionId = this.store.getActiveSessionId();
    if (!this.client || !sessionId) {
      return;
    }
    await this.client.interruptSession(sessionId);
  }

  public dispose(): void {
    this.disposed = true;
    this.disconnectSse();
    this.statusBar.dispose();
    this.diffProvider.dispose();
  }

  private async connectInternal(settings: OpenCodeSettings): Promise<void> {
    this.disconnectSse();
    this.store.setConnection("connecting");

    try {
      const endpoint = await resolveServerEndpoint(settings);
      this.endpoint = endpoint;
      this.client = new OpenCodeClient(endpoint);
      this.store.setConnection("connected", endpoint);
      await this.loadInitialData();
      this.startSseLoop();
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.store.setConnection("error", this.endpoint, message);
    }
  }

  private async ensureConnected(): Promise<void> {
    if (!this.client) {
      await this.connect();
    }
  }

  private async loadInitialData(): Promise<void> {
    if (!this.client) {
      return;
    }
    const directory = this.store.getWorkspaceDirectory();
    const [sessions, agents, models, defaultModel, commands] = await Promise.all([
      this.client.listSessions(directory).catch(() => []),
      this.client.listAgents(directory).catch(() => []),
      this.client.listModels(directory).catch(() => []),
      this.client.getDefaultModel(directory).catch(() => undefined),
      this.client.listCommands(directory).catch(() => []),
    ]);

    this.store.setCatalogs({ agents, models, defaultModel, commands });
    this.store.setSessions(sessions);

    const targetId = this.store.getActiveSessionId() ?? sessions[0]?.id;
    if (targetId) {
      await this.loadSessionDetail(targetId);
    }
  }

  private async loadSessionDetail(sessionId: string): Promise<void> {
    if (!this.client) {
      return;
    }
    const [messages, permissions, forms, diffs, activeMap] = await Promise.all([
      this.client.listMessages(sessionId).catch(() => []),
      this.client.listPermissions(sessionId).catch(() => []),
      this.client.listForms(sessionId).catch(() => []),
      this.client.getSessionDiff(sessionId).catch(() => []),
      this.client
        .listActiveSessions()
        .catch((): Record<string, { readonly type: "running" }> => ({})),
    ]);
    const isActive = Boolean(activeMap[sessionId]);
    this.store.setActiveSession(sessionId, {
      messages,
      permissions,
      forms,
      diffs,
      status: isActive ? { type: "busy" } : { type: "idle" },
    });
  }

  private startSseLoop(attempt = 0): void {
    if (this.disposed || !this.client) {
      return;
    }
    const client = this.client;
    const abort = new AbortController();
    this.sseAbort = abort;

    void client
      .subscribeEvents((event) => {
        const effects = this.store.applyEvent(event);
        void this.handleEventSideEffects(effects);
      }, abort.signal)
      .then(() => {
        if (!abort.signal.aborted && !this.disposed) {
          this.scheduleReconnect(0);
        }
      })
      .catch(() => {
        if (!abort.signal.aborted && !this.disposed) {
          this.scheduleReconnect(attempt + 1);
        }
      });
  }

  private scheduleReconnect(attempt: number): void {
    if (this.disposed) {
      return;
    }
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
    }
    const delayMs = Math.min(15000, 1000 * 2 ** Math.min(attempt, 4));
    this.store.setConnection("connecting", this.endpoint);
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = undefined;
      if (this.disposed || !this.client) {
        return;
      }
      void this.client
        .getInfo()
        .then(() => {
          if (this.endpoint) {
            this.store.setConnection("connected", this.endpoint);
          }
          this.startSseLoop(attempt);
        })
        .catch(() => {
          void this.connect(true);
        });
    }, delayMs);
  }

  private disconnectSse(): void {
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = undefined;
    }
    if (this.sseAbort) {
      this.sseAbort.abort();
      this.sseAbort = undefined;
    }
  }

  private async handleEventSideEffects(effects: ReturnType<SessionStore["applyEvent"]>): Promise<void> {
    if (!this.client) {
      return;
    }
    const directory = this.store.getWorkspaceDirectory();
    const activeId = this.store.getActiveSessionId();

    if (effects.refreshCatalog === "agent") {
      this.store.setCatalogs({ agents: await this.client.listAgents(directory).catch(() => []) });
    } else if (effects.refreshCatalog === "model") {
      const [models, defaultModel] = await Promise.all([
        this.client.listModels(directory).catch(() => []),
        this.client.getDefaultModel(directory).catch(() => undefined),
      ]);
      this.store.setCatalogs({ models, defaultModel });
    } else if (effects.refreshCatalog === "command") {
      this.store.setCatalogs({ commands: await this.client.listCommands(directory).catch(() => []) });
    }

    if (effects.refreshSessions) {
      this.store.setSessions(await this.client.listSessions(directory).catch(() => []));
    }

    if (effects.refreshActiveMessages && activeId) {
      const messages = await this.client.listMessages(activeId).catch(() => undefined);
      if (messages) {
        const snap = this.store.snapshot();
        this.store.setActiveSession(activeId, {
          messages,
          permissions: snap.permissions,
          forms: snap.forms,
          diffs: snap.diffs,
          status: snap.sessionStatus,
        });
      }
    }

    if (effects.refreshDiffs && activeId) {
      const diffs = await this.client.getSessionDiff(activeId).catch(() => undefined);
      if (diffs) {
        this.store.setDiffs(diffs);
      }
    }
  }

  private async handleWebviewMessage(webview: vscode.Webview, msg: WebviewToExtensionMessage): Promise<void> {
    try {
      if (msg.type === "ready") {
        void webview.postMessage({ type: "state", state: this.store.snapshot() } satisfies ExtensionToWebviewMessage);
        if (!this.client && !this.connectingPromise) {
          void this.connect();
        }
        return;
      }

      if (msg.type === "connect") {
        await this.connect(true);
        return;
      }

      if (msg.type === "openSettings") {
        await vscode.commands.executeCommand("workbench.action.openSettings", "@ext:sst-dev.opencode");
        return;
      }

      if (msg.type === "openTerminal") {
        await this.openTerminalCallback?.();
        return;
      }

      if (msg.type === "openEditorPanel") {
        await this.openPanelCallback?.();
        return;
      }

      if (msg.type === "openExternalUrl") {
        await vscode.env.openExternal(vscode.Uri.parse(msg.url));
        return;
      }

      if (msg.type === "openFile") {
        await this.openWorkspaceFile(msg.filePath, msg.line);
        return;
      }

      if (msg.type === "openDiff") {
        await this.openDiffPreview(msg);
        return;
      }

      if (msg.type === "searchFiles") {
        const files = await this.searchWorkspaceFiles(msg.query);
        void webview.postMessage({
          type: "fileSearchResults",
          query: msg.query,
          files,
        } satisfies ExtensionToWebviewMessage);
        return;
      }

      if (msg.type === "attachCurrentFile") {
        const ctx = getActiveEditorContext(true);
        if (ctx.activeFile) {
          void webview.postMessage({
            type: "insertMention",
            mention: ctx.activeFile.mention,
          } satisfies ExtensionToWebviewMessage);
        }
        return;
      }

      await this.ensureConnected();
      if (!this.client) {
        throw new Error("OpenCode server is not connected.");
      }

      if (msg.type === "createSession") {
        await this.createNewSession();
        return;
      }

      if (msg.type === "selectSession") {
        await this.loadSessionDetail(msg.sessionId);
        return;
      }

      if (msg.type === "deleteSession") {
        await this.client.deleteSession(msg.sessionId);
        this.store.setSessions(await this.client.listSessions(this.store.getWorkspaceDirectory()));
        const nextId = this.store.getActiveSessionId();
        if (nextId) {
          await this.loadSessionDetail(nextId);
        } else {
          this.store.setActiveSession(undefined);
        }
        return;
      }

      if (msg.type === "archiveSession") {
        await this.client.updateSession(msg.sessionId, { archived: true });
        this.store.setSessions(await this.client.listSessions(this.store.getWorkspaceDirectory()));
        return;
      }

      if (msg.type === "forkSession") {
        const forked = await this.client.forkSession(msg.sessionId, msg.beforeMessageId);
        this.store.upsertSession(forked, true);
        await this.loadSessionDetail(forked.id);
        return;
      }

      if (msg.type === "renameSession") {
        await this.client.updateSession(msg.sessionId, { title: msg.title });
        return;
      }

      if (msg.type === "sendPrompt") {
        let sessionId = this.store.getActiveSessionId();
        if (!sessionId) {
          await this.createNewSession();
          sessionId = this.store.getActiveSessionId();
        }
        if (!sessionId) {
          throw new Error("Failed to create OpenCode session.");
        }
        const directory = this.store.getWorkspaceDirectory();
        const activeFile = msg.includeActiveFile ? this.store.snapshot().context.activeFile : undefined;
        const promptText =
          activeFile && !msg.text.includes(activeFile.mention)
            ? `${activeFile.mention}\n\n${msg.text}`
            : msg.text;
        await this.client.prompt(sessionId, {
          text: promptText,
          directory,
        });
        return;
      }

      if (msg.type === "runCommand") {
        let sessionId = this.store.getActiveSessionId();
        if (!sessionId) {
          await this.createNewSession();
          sessionId = this.store.getActiveSessionId();
        }
        if (!sessionId) {
          return;
        }
        await this.client.runCommand(sessionId, {
          name: msg.name,
          text: msg.argumentsText,
          directory: this.store.getWorkspaceDirectory(),
        });
        return;
      }

      if (msg.type === "compactSession") {
        const sessionId = this.store.getActiveSessionId();
        if (sessionId) {
          await this.client.compactSession(sessionId);
        }
        return;
      }

      if (msg.type === "interruptSession") {
        await this.interruptActiveSession();
        return;
      }

      if (msg.type === "switchAgent") {
        const sessionId = this.store.getActiveSessionId();
        if (sessionId) {
          await this.client.switchAgent(sessionId, msg.agentId);
        }
        return;
      }

      if (msg.type === "switchModel") {
        const sessionId = this.store.getActiveSessionId();
        if (sessionId) {
          await this.client.switchModel(sessionId, msg.model);
        }
        return;
      }

      if (msg.type === "replyPermission") {
        const sessionId = this.store.getActiveSessionId();
        if (sessionId) {
          await this.client.replyPermission(sessionId, msg.requestId, msg.decision);
        }
        return;
      }

      if (msg.type === "replyForm") {
        const sessionId = this.store.getActiveSessionId();
        if (sessionId) {
          await this.client.replyForm(sessionId, msg.formId, msg.answer);
        }
        return;
      }

      if (msg.type === "cancelForm") {
        const sessionId = this.store.getActiveSessionId();
        if (sessionId) {
          await this.client.cancelForm(sessionId, msg.formId);
        }
        return;
      }

      if (msg.type === "refreshDiffs") {
        const sessionId = this.store.getActiveSessionId();
        if (sessionId) {
          this.store.setDiffs(await this.client.getSessionDiff(sessionId));
        }
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      void webview.postMessage({ type: "actionError", message } satisfies ExtensionToWebviewMessage);
    }
  }

  private async openWorkspaceFile(filePath: string, line?: number): Promise<void> {
    const folder = this.store.getWorkspaceDirectory() ?? vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
    const resolved = path.isAbsolute(filePath)
      ? filePath
      : folder
        ? path.join(folder, filePath)
        : filePath;
    const uri = vscode.Uri.file(resolved);
    const doc = await vscode.workspace.openTextDocument(uri);
    const targetLine = line !== undefined && line > 0 ? line - 1 : 0;
    const range = new vscode.Range(targetLine, 0, targetLine, 0);
    await vscode.window.showTextDocument(doc, {
      selection: range,
      viewColumn: vscode.ViewColumn.One,
      preserveFocus: false,
    });
  }

  private async openDiffPreview(diff: {
    readonly file: string;
    readonly patch: string;
    readonly status: FileDiffInfo["status"];
  }): Promise<void> {
    const { before, after } = splitUnifiedPatch(diff.patch);
    const timestamp = Date.now();
    const safePath = diff.file.replace(/^\/+/, "");
    const leftUri = vscode.Uri.parse(`${DIFF_SCHEME}:/before/${timestamp}/${safePath}`);
    const rightUri = vscode.Uri.parse(`${DIFF_SCHEME}:/after/${timestamp}/${safePath}`);
    this.diffProvider.setContent(leftUri, before);
    this.diffProvider.setContent(rightUri, after);
    await vscode.commands.executeCommand(
      "vscode.diff",
      leftUri,
      rightUri,
      `${path.basename(diff.file)} (${diff.status}) — OpenCode`,
      { preview: true, viewColumn: vscode.ViewColumn.One },
    );
  }

  private async searchWorkspaceFiles(query: string): Promise<ReadonlyArray<string>> {
    const trimmed = query.trim();
    const glob = trimmed ? `**/*${trimmed}*` : "**/*";
    const uris = await vscode.workspace.findFiles(glob, "{**/node_modules/**,**/.git/**,**/dist/**}", 25);
    return uris.map((uri) => vscode.workspace.asRelativePath(uri, false).replaceAll("\\", "/"));
  }

  private parseConfiguredModel(raw: string): ModelRef | undefined {
    const trimmed = raw.trim();
    if (!trimmed) {
      return undefined;
    }
    const slash = trimmed.indexOf("/");
    if (slash <= 0) {
      return undefined;
    }
    const providerID = trimmed.slice(0, slash);
    const rest = trimmed.slice(slash + 1);
    const hash = rest.indexOf("#");
    if (hash === -1) {
      return { providerID, id: rest };
    }
    return { providerID, id: rest.slice(0, hash), variant: rest.slice(hash + 1) };
  }

  private updateStatusBar(snapshot: WebviewStateSnapshot): void {
    if (snapshot.permissions.length > 0) {
      this.statusBar.text = "$(shield) OpenCode: Permission";
      this.statusBar.tooltip = "OpenCode is waiting for permission approval";
      return;
    }
    if (snapshot.forms.length > 0) {
      this.statusBar.text = "$(comment-discussion) OpenCode: Input Needed";
      this.statusBar.tooltip = "OpenCode is waiting for your form input";
      return;
    }
    if (snapshot.connection.phase === "connecting") {
      this.statusBar.text = "$(sync~spin) OpenCode: Connecting";
      this.statusBar.tooltip = "Connecting to OpenCode server";
      return;
    }
    if (snapshot.connection.phase === "error") {
      this.statusBar.text = "$(warning) OpenCode: Disconnected";
      this.statusBar.tooltip = snapshot.connection.error ?? "OpenCode server disconnected";
      return;
    }
    if (snapshot.sessionStatus.type === "busy" || snapshot.sessionStatus.type === "retry") {
      this.statusBar.text = "$(sync~spin) OpenCode: Running";
      this.statusBar.tooltip = "OpenCode session is executing";
      return;
    }
    if (snapshot.connection.phase === "connected") {
      this.statusBar.text = "$(sparkle) OpenCode";
      this.statusBar.tooltip = `OpenCode connected (${snapshot.connection.url ?? "local"})`;
      return;
    }
    this.statusBar.text = "$(terminal) OpenCode";
    this.statusBar.tooltip = "Open OpenCode";
  }

  private broadcast(message: ExtensionToWebviewMessage): void {
    for (const webview of this.webviews) {
      void webview.postMessage(message);
    }
  }
}
