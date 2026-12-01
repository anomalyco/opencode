import type {
  AgentInfo,
  AssistantPart,
  AssistantToolPart,
  CommandInfo,
  ConnectionPhase,
  EditorContextInfo,
  FileDiffInfo,
  FormInfo,
  ModelInfo,
  ModelRef,
  OpenCodeEvent,
  PermissionRequest,
  ServerEndpoint,
  SessionInfo,
  SessionMessage,
  SessionStatusInfo,
  TokenUsageInfo,
  ToolContent,
  WebviewStateSnapshot,
} from "./types.js";

type AssistantMessage = Extract<SessionMessage, { readonly type: "assistant" }>;

export interface SessionStoreListener {
  (snapshot: WebviewStateSnapshot): void;
}

export class SessionStore {
  private connection: WebviewStateSnapshot["connection"] = { phase: "disconnected" };
  private workspaceDirectory: string | undefined;
  private sessions: SessionInfo[] = [];
  private activeSessionId: string | undefined;
  private sessionStatus: SessionStatusInfo = { type: "idle" };
  private messages: SessionMessage[] = [];
  private permissions: PermissionRequest[] = [];
  private forms: FormInfo[] = [];
  private diffs: FileDiffInfo[] = [];
  private agents: AgentInfo[] = [];
  private models: ModelInfo[] = [];
  private defaultModel: ModelInfo | undefined;
  private commands: CommandInfo[] = [];
  private context: EditorContextInfo = {};

  private readonly pendingInbox = new Map<string, SessionMessage>();
  private readonly partSlotByOrdinal = new Map<string, number>();
  private readonly listeners = new Set<SessionStoreListener>();

  public subscribe(listener: SessionStoreListener): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  public snapshot(): WebviewStateSnapshot {
    const activeSession = this.sessions.find((session) => session.id === this.activeSessionId);
    return {
      connection: this.connection,
      ...(this.workspaceDirectory !== undefined ? { workspaceDirectory: this.workspaceDirectory } : {}),
      sessions: [...this.sessions],
      ...(this.activeSessionId !== undefined ? { activeSessionId: this.activeSessionId } : {}),
      ...(activeSession !== undefined ? { activeSession } : {}),
      sessionStatus: this.sessionStatus,
      messages: [...this.messages],
      permissions: [...this.permissions],
      forms: [...this.forms],
      diffs: [...this.diffs],
      agents: [...this.agents],
      models: [...this.models],
      ...(this.defaultModel !== undefined ? { defaultModel: this.defaultModel } : {}),
      commands: [...this.commands],
      context: this.context,
    };
  }

  public getActiveSessionId(): string | undefined {
    return this.activeSessionId;
  }

  public getWorkspaceDirectory(): string | undefined {
    return this.workspaceDirectory;
  }

  public setWorkspaceDirectory(directory: string | undefined): void {
    if (this.workspaceDirectory === directory) {
      return;
    }
    this.workspaceDirectory = directory;
    this.emit();
  }

  public setContext(context: EditorContextInfo): void {
    this.context = context;
    this.workspaceDirectory = context.workspaceDirectory;
    this.emit();
  }

  public setConnection(
    phase: ConnectionPhase,
    endpoint?: Pick<ServerEndpoint, "url" | "version" | "source">,
    error?: string,
  ): void {
    this.connection = {
      phase,
      ...(endpoint?.url !== undefined ? { url: endpoint.url } : {}),
      ...(endpoint?.version !== undefined ? { version: endpoint.version } : {}),
      ...(endpoint?.source !== undefined ? { source: endpoint.source } : {}),
      ...(error !== undefined ? { error } : {}),
    };
    this.emit();
  }

  public setCatalogs(input: {
    readonly agents?: ReadonlyArray<AgentInfo>;
    readonly models?: ReadonlyArray<ModelInfo>;
    readonly defaultModel?: ModelInfo;
    readonly commands?: ReadonlyArray<CommandInfo>;
  }): void {
    if (input.agents !== undefined) {
      this.agents = [...input.agents];
    }
    if (input.models !== undefined) {
      this.models = [...input.models];
    }
    if (input.defaultModel !== undefined) {
      this.defaultModel = input.defaultModel;
    }
    if (input.commands !== undefined) {
      this.commands = [...input.commands];
    }
    this.emit();
  }

  public setSessions(sessions: ReadonlyArray<SessionInfo>): void {
    this.sessions = [...sessions].sort((a, b) => b.time.updated - a.time.updated);
    if (this.activeSessionId && !this.sessions.some((item) => item.id === this.activeSessionId)) {
      this.activeSessionId = this.sessions[0]?.id;
    }
    this.emit();
  }

  public upsertSession(session: SessionInfo, makeActive = false): void {
    const filtered = this.sessions.filter((item) => item.id !== session.id);
    this.sessions = [session, ...filtered].sort((a, b) => b.time.updated - a.time.updated);
    if (makeActive) {
      this.activeSessionId = session.id;
    }
    this.emit();
  }

  public setActiveSession(
    sessionId: string | undefined,
    data?: {
      readonly messages?: ReadonlyArray<SessionMessage>;
      readonly permissions?: ReadonlyArray<PermissionRequest>;
      readonly forms?: ReadonlyArray<FormInfo>;
      readonly diffs?: ReadonlyArray<FileDiffInfo>;
      readonly status?: SessionStatusInfo;
    },
  ): void {
    this.activeSessionId = sessionId;
    this.pendingInbox.clear();
    this.partSlotByOrdinal.clear();
    this.messages = data?.messages ? [...data.messages] : [];
    this.permissions = data?.permissions ? [...data.permissions] : [];
    this.forms = data?.forms ? [...data.forms] : [];
    this.diffs = data?.diffs ? [...data.diffs] : [];
    this.sessionStatus = data?.status ?? { type: "idle" };
    this.emit();
  }

  public setDiffs(diffs: ReadonlyArray<FileDiffInfo>): void {
    this.diffs = [...diffs];
    this.emit();
  }

  public applyEvent(event: OpenCodeEvent): {
    readonly refreshCatalog?: "agent" | "model" | "command";
    readonly refreshDiffs?: boolean;
    readonly refreshSessions?: boolean;
    readonly refreshActiveMessages?: boolean;
  } {
    const data = event.data;

    if (event.type === "agent.updated") {
      return { refreshCatalog: "agent" };
    }
    if (event.type === "model.updated") {
      return { refreshCatalog: "model" };
    }
    if (event.type === "command.updated") {
      return { refreshCatalog: "command" };
    }

    const sessionId = typeof data["sessionID"] === "string" ? data["sessionID"] : undefined;

    if (event.type === "session.created") {
      return { refreshSessions: true };
    }

    if (event.type === "session.deleted" && sessionId) {
      this.sessions = this.sessions.filter((item) => item.id !== sessionId);
      if (this.activeSessionId === sessionId) {
        this.activeSessionId = this.sessions[0]?.id;
        this.messages = [];
        this.permissions = [];
        this.forms = [];
        this.diffs = [];
        this.sessionStatus = { type: "idle" };
      }
      this.emit();
      return { refreshSessions: true };
    }

    if (event.type === "session.archived" && sessionId) {
      this.sessions = this.sessions.filter((item) => item.id !== sessionId);
      if (this.activeSessionId === sessionId) {
        this.activeSessionId = this.sessions[0]?.id;
        this.messages = [];
      }
      this.emit();
      return {};
    }

    if (event.type === "session.renamed" && sessionId && typeof data["title"] === "string") {
      const title = data["title"];
      this.sessions = this.sessions.map((item) =>
        item.id === sessionId ? { ...item, title, time: { ...item.time, updated: Date.now() } } : item,
      );
      this.emit();
      return {};
    }

    if (event.type === "session.agent.selected" && sessionId && typeof data["agent"] === "string") {
      const agent = data["agent"];
      this.sessions = this.sessions.map((item) => (item.id === sessionId ? { ...item, agent } : item));
      this.emit();
      return {};
    }

    if (event.type === "session.model.selected" && sessionId && isModelRef(data["model"])) {
      const model = data["model"];
      this.sessions = this.sessions.map((item) => (item.id === sessionId ? { ...item, model } : item));
      this.emit();
      return {};
    }

    if (event.type === "session.usage.updated" && sessionId) {
      const cost = typeof data["cost"] === "number" ? data["cost"] : undefined;
      const tokens = isTokenUsage(data["tokens"]) ? data["tokens"] : undefined;
      if (cost !== undefined || tokens !== undefined) {
        this.sessions = this.sessions.map((item) =>
          item.id === sessionId
            ? {
                ...item,
                ...(cost !== undefined ? { cost } : {}),
                ...(tokens !== undefined ? { tokens } : {}),
              }
            : item,
        );
        this.emit();
      }
      return {};
    }

    if (event.type === "form.created") {
      const form = data["form"];
      if (isFormInfo(form) && form.sessionID === this.activeSessionId) {
        this.forms = [...this.forms.filter((existing) => existing.id !== form.id), form];
        this.emit();
      }
      return {};
    }

    if (event.type === "form.replied" || event.type === "form.cancelled") {
      const formId = typeof data["id"] === "string" ? data["id"] : undefined;
      if (formId && (!sessionId || sessionId === this.activeSessionId)) {
        this.forms = this.forms.filter((item) => item.id !== formId);
        this.emit();
      }
      return {};
    }

    if (!sessionId || sessionId !== this.activeSessionId) {
      return {};
    }

    if (event.type === "session.status" && isSessionStatus(data["status"])) {
      this.sessionStatus = data["status"];
      this.emit();
      return data["status"].type === "idle" ? { refreshDiffs: true } : {};
    }

    if (event.type === "session.idle") {
      this.sessionStatus = { type: "idle" };
      this.emit();
      return { refreshDiffs: true };
    }

    if (event.type === "permission.asked" && isPermissionRequest(data)) {
      this.permissions = [...this.permissions.filter((item) => item.id !== data.id), data];
      this.emit();
      return {};
    }

    if (event.type === "permission.replied") {
      const requestId = typeof data["requestID"] === "string" ? data["requestID"] : undefined;
      if (requestId) {
        this.permissions = this.permissions.filter((item) => item.id !== requestId);
        this.emit();
      }
      return {};
    }

    if (event.type === "session.inbox.enqueued") {
      const inboxId = typeof data["inboxID"] === "string" ? data["inboxID"] : undefined;
      const item = data["item"];
      if (inboxId && typeof item === "object" && item !== null) {
        const itemRecord = item as Record<string, unknown>;
        const payload = itemRecord["payload"];
        if (itemRecord["type"] === "user" && typeof payload === "object" && payload !== null) {
          const payloadRecord = payload as Record<string, unknown>;
          if (typeof payloadRecord["text"] === "string") {
            const msgId = inboxId.replace(/^evt_/, "msg_");
            this.pendingInbox.set(inboxId, {
              id: msgId,
              type: "user",
              text: payloadRecord["text"],
              time: { created: Date.now() },
            });
          }
        }
      }
      return {};
    }

    if (event.type === "session.inbox.delivered") {
      const inboxId = typeof data["inboxID"] === "string" ? data["inboxID"] : undefined;
      const queued = inboxId ? this.pendingInbox.get(inboxId) : undefined;
      if (inboxId && queued) {
        this.pendingInbox.delete(inboxId);
        if (!this.messages.some((msg) => msg.id === queued.id)) {
          this.messages = [...this.messages, queued];
          this.emit();
        }
        return {};
      }
      return { refreshActiveMessages: true };
    }

    if (event.type === "session.inbox.cancelled") {
      const inboxId = typeof data["inboxID"] === "string" ? data["inboxID"] : undefined;
      if (inboxId) {
        this.pendingInbox.delete(inboxId);
      }
      return {};
    }

    if (event.type === "session.execution.started") {
      this.sessionStatus = { type: "busy" };
      this.emit();
      return {};
    }

    if (
      event.type === "session.execution.succeeded" ||
      event.type === "session.execution.failed" ||
      event.type === "session.execution.interrupted"
    ) {
      this.sessionStatus = { type: "idle" };
      this.emit();
      return { refreshDiffs: true, refreshSessions: true };
    }

    if (event.type === "session.step.started") {
      const assistantId = typeof data["assistantMessageID"] === "string" ? data["assistantMessageID"] : undefined;
      const agent = typeof data["agent"] === "string" ? data["agent"] : "build";
      const model = isModelRef(data["model"]) ? data["model"] : { providerID: "unknown", id: "unknown" };
      const started = typeof data["started"] === "number" ? data["started"] : Date.now();
      if (assistantId && !this.messages.some((msg) => msg.id === assistantId)) {
        const message: AssistantMessage = {
          id: assistantId,
          type: "assistant",
          agent,
          model,
          content: [],
          time: { created: started },
        };
        this.messages = [...this.messages, message];
        this.emit();
      }
      return {};
    }

    if (event.type === "session.step.ended") {
      const assistantId = typeof data["assistantMessageID"] === "string" ? data["assistantMessageID"] : undefined;
      if (assistantId) {
        this.updateAssistantMessage(assistantId, (msg) => ({
          ...msg,
          ...(typeof data["finish"] === "string" ? { finish: data["finish"] } : {}),
          ...(typeof data["cost"] === "number" ? { cost: data["cost"] } : {}),
          ...(isTokenUsage(data["tokens"]) ? { tokens: data["tokens"] } : {}),
          time: { ...msg.time, completed: Date.now() },
        }));
      }
      return { refreshDiffs: true };
    }

    if (event.type === "session.step.failed") {
      const assistantId = typeof data["assistantMessageID"] === "string" ? data["assistantMessageID"] : undefined;
      const error = isSessionError(data["error"]) ? data["error"] : undefined;
      if (assistantId) {
        this.updateAssistantMessage(assistantId, (msg) => ({
          ...msg,
          ...(error !== undefined ? { error } : {}),
          ...(typeof data["cost"] === "number" ? { cost: data["cost"] } : {}),
          ...(isTokenUsage(data["tokens"]) ? { tokens: data["tokens"] } : {}),
          time: { ...msg.time, completed: Date.now() },
        }));
      }
      return {};
    }

    if (event.type === "session.retry.scheduled") {
      const assistantId = typeof data["assistantMessageID"] === "string" ? data["assistantMessageID"] : undefined;
      const attempt = typeof data["attempt"] === "number" ? data["attempt"] : 1;
      const at = typeof data["at"] === "number" ? data["at"] : Date.now();
      const error = isSessionError(data["error"]) ? data["error"] : undefined;
      if (assistantId && error) {
        this.updateAssistantMessage(assistantId, (msg) => ({
          ...msg,
          retry: { attempt, at, error },
        }));
      }
      return {};
    }

    if (
      event.type === "session.text.started" ||
      event.type === "session.text.delta" ||
      event.type === "session.text.ended"
    ) {
      const assistantId = typeof data["assistantMessageID"] === "string" ? data["assistantMessageID"] : undefined;
      const ordinal = typeof data["ordinal"] === "number" ? data["ordinal"] : 0;
      if (!assistantId) {
        return {};
      }
      this.ensureAssistantMessage(assistantId);
      const slotKey = `${assistantId}:text:${ordinal}`;
      this.updateAssistantMessage(assistantId, (msg) => {
        const content = [...msg.content];
        let index = this.partSlotByOrdinal.get(slotKey);
        if (index === undefined) {
          index = content.length;
          this.partSlotByOrdinal.set(slotKey, index);
          content.push({ type: "text", text: "" });
        }
        const existing = content[index];
        const prevText = existing && existing.type === "text" ? existing.text : "";
        let nextText = prevText;
        if (event.type === "session.text.delta" && typeof data["delta"] === "string") {
          nextText = prevText + data["delta"];
        } else if (event.type === "session.text.ended" && typeof data["text"] === "string") {
          nextText = data["text"];
        }
        content[index] = { type: "text", text: nextText };
        return { ...msg, content };
      });
      return {};
    }

    if (
      event.type === "session.reasoning.started" ||
      event.type === "session.reasoning.delta" ||
      event.type === "session.reasoning.ended"
    ) {
      const assistantId = typeof data["assistantMessageID"] === "string" ? data["assistantMessageID"] : undefined;
      const ordinal = typeof data["ordinal"] === "number" ? data["ordinal"] : 0;
      if (!assistantId) {
        return {};
      }
      this.ensureAssistantMessage(assistantId);
      const slotKey = `${assistantId}:reasoning:${ordinal}`;
      this.updateAssistantMessage(assistantId, (msg) => {
        const content = [...msg.content];
        let index = this.partSlotByOrdinal.get(slotKey);
        if (index === undefined) {
          index = content.length;
          this.partSlotByOrdinal.set(slotKey, index);
          content.push({ type: "reasoning", text: "" });
        }
        const existing = content[index];
        const prevText = existing && existing.type === "reasoning" ? existing.text : "";
        let nextText = prevText;
        if (event.type === "session.reasoning.delta" && typeof data["delta"] === "string") {
          nextText = prevText + data["delta"];
        } else if (event.type === "session.reasoning.ended" && typeof data["text"] === "string") {
          nextText = data["text"];
        }
        content[index] = { type: "reasoning", text: nextText };
        return { ...msg, content };
      });
      return {};
    }

    if (event.type.startsWith("session.tool.")) {
      const assistantId = typeof data["assistantMessageID"] === "string" ? data["assistantMessageID"] : undefined;
      const toolId = typeof data["id"] === "string" ? data["id"] : undefined;
      if (!assistantId || !toolId) {
        return {};
      }
      this.ensureAssistantMessage(assistantId);
      this.updateAssistantTool(assistantId, toolId, event.type, data);
      return event.type === "session.tool.success" ? { refreshDiffs: true } : {};
    }

    if (event.type === "session.compaction.ended") {
      this.messages = [
        ...this.messages,
        {
          id: event.id ?? `cmp_${Date.now()}`,
          type: "compaction",
          reason: data["reason"] === "manual" ? "manual" : "auto",
          ...(typeof data["text"] === "string" ? { text: data["text"] } : {}),
          time: { created: Date.now() },
        },
      ];
      this.emit();
      return {};
    }

    if (event.type === "session.shell.started" || event.type === "session.shell.ended") {
      return { refreshActiveMessages: true };
    }

    return {};
  }

  private ensureAssistantMessage(assistantId: string): void {
    if (this.messages.some((msg) => msg.id === assistantId)) {
      return;
    }
    this.messages = [
      ...this.messages,
      {
        id: assistantId,
        type: "assistant",
        agent: "build",
        model: { providerID: "unknown", id: "unknown" },
        content: [],
        time: { created: Date.now() },
      },
    ];
  }

  private updateAssistantMessage(assistantId: string, updater: (msg: AssistantMessage) => AssistantMessage): void {
    let changed = false;
    this.messages = this.messages.map((msg) => {
      if (msg.id !== assistantId || msg.type !== "assistant") {
        return msg;
      }
      changed = true;
      return updater(msg);
    });
    if (changed) {
      this.emit();
    }
  }

  private updateAssistantTool(
    assistantId: string,
    toolId: string,
    eventType: string,
    data: Record<string, unknown>,
  ): void {
    this.updateAssistantMessage(assistantId, (msg) => {
      const content: AssistantPart[] = [...msg.content];
      let index = content.findIndex((part) => part.type === "tool" && part.id === toolId);
      if (index === -1) {
        const name = typeof data["name"] === "string" ? data["name"] : "tool";
        const created: AssistantToolPart = {
          type: "tool",
          id: toolId,
          name,
          state: { status: "streaming", input: "" },
          time: { created: Date.now() },
        };
        index = content.length;
        content.push(created);
      }

      const existing = content[index] as AssistantToolPart;
      if (eventType === "session.tool.input.started") {
        content[index] = {
          ...existing,
          name: typeof data["name"] === "string" ? data["name"] : existing.name,
          state: { status: "streaming", input: "" },
        };
      } else if (eventType === "session.tool.input.delta") {
        const delta = typeof data["delta"] === "string" ? data["delta"] : "";
        const prev = existing.state.status === "streaming" ? existing.state.input : "";
        content[index] = {
          ...existing,
          state: { status: "streaming", input: prev + delta },
        };
      } else if (eventType === "session.tool.input.ended") {
        const text = typeof data["text"] === "string" ? data["text"] : "";
        content[index] = {
          ...existing,
          state: { status: "streaming", input: text },
        };
      } else if (eventType === "session.tool.called") {
        const input = isRecord(data["input"]) ? data["input"] : {};
        content[index] = {
          ...existing,
          executed: typeof data["executed"] === "boolean" ? data["executed"] : existing.executed,
          state: { status: "running", input, metadata: {} },
          time: { created: existing.time?.created ?? Date.now(), ran: Date.now() },
        };
      } else if (eventType === "session.tool.progress") {
        const input = existing.state.status !== "streaming" ? existing.state.input : {};
        const metadata = isRecord(data["metadata"]) ? data["metadata"] : {};
        content[index] = {
          ...existing,
          state: { status: "running", input, metadata },
        };
      } else if (eventType === "session.tool.success") {
        const input = existing.state.status !== "streaming" ? existing.state.input : {};
        const rawContent = Array.isArray(data["content"]) ? (data["content"] as ReadonlyArray<ToolContent>) : [];
        const metadata = isRecord(data["metadata"]) ? data["metadata"] : undefined;
        content[index] = {
          ...existing,
          executed: typeof data["executed"] === "boolean" ? data["executed"] : true,
          state: {
            status: "completed",
            input,
            content: rawContent.length > 0 ? rawContent : [{ type: "text", text: "" }],
            ...(metadata !== undefined ? { metadata } : {}),
          },
          time: { created: existing.time?.created ?? Date.now(), completed: Date.now() },
        };
      } else if (eventType === "session.tool.failed") {
        const input = existing.state.status !== "streaming" ? existing.state.input : {};
        const error = isSessionError(data["error"]) ? data["error"] : { type: "error", message: "Tool failed" };
        const rawContent = Array.isArray(data["content"]) ? (data["content"] as ReadonlyArray<ToolContent>) : undefined;
        const metadata = isRecord(data["metadata"]) ? data["metadata"] : undefined;
        content[index] = {
          ...existing,
          executed: typeof data["executed"] === "boolean" ? data["executed"] : true,
          state: {
            status: "error",
            input,
            error,
            ...(rawContent !== undefined ? { content: rawContent } : {}),
            ...(metadata !== undefined ? { metadata } : {}),
          },
          time: { created: existing.time?.created ?? Date.now(), completed: Date.now() },
        };
      }

      return { ...msg, content };
    });
  }

  private emit(): void {
    const snap = this.snapshot();
    for (const listener of this.listeners) {
      listener(snap);
    }
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isModelRef(value: unknown): value is ModelRef {
  return (
    isRecord(value) &&
    typeof value["providerID"] === "string" &&
    typeof value["id"] === "string"
  );
}

function isTokenUsage(value: unknown): value is TokenUsageInfo {
  return isRecord(value) && typeof value["input"] === "number" && typeof value["output"] === "number";
}

function isSessionStatus(value: unknown): value is SessionStatusInfo {
  return isRecord(value) && typeof value["type"] === "string";
}

function isSessionError(value: unknown): value is { readonly type: string; readonly message: string } {
  return isRecord(value) && typeof value["type"] === "string" && typeof value["message"] === "string";
}

function isPermissionRequest(value: unknown): value is PermissionRequest {
  return (
    isRecord(value) &&
    typeof value["id"] === "string" &&
    typeof value["sessionID"] === "string" &&
    typeof value["action"] === "string" &&
    Array.isArray(value["resources"])
  );
}

function isFormInfo(value: unknown): value is FormInfo {
  return (
    isRecord(value) &&
    typeof value["id"] === "string" &&
    typeof value["sessionID"] === "string" &&
    typeof value["title"] === "string" &&
    Array.isArray(value["fields"])
  );
}
