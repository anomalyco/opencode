export type ServerMode = "auto" | "external" | "terminal";
export type OpenTarget = "sidebar" | "panel" | "terminal";

export interface OpenCodeSettings {
  readonly serverMode: ServerMode;
  readonly serverUrl: string;
  readonly serverPassword: string;
  readonly binaryPath: string;
  readonly autoStartServer: boolean;
  readonly sendWorkspaceContext: boolean;
  readonly defaultAgent: string;
  readonly defaultModel: string;
  readonly defaultTarget: OpenTarget;
}

export interface ServerEndpoint {
  readonly url: string;
  readonly password?: string;
  readonly source: "discovered" | "started" | "external";
  readonly version?: string;
  readonly pid?: number;
}

export interface ServiceRegistration {
  readonly id?: string;
  readonly version?: string;
  readonly url: string;
  readonly pid: number;
  readonly password?: string;
}

export interface ServerInfo {
  readonly version: string;
  readonly pid: number;
  readonly hostname?: string;
  readonly urls: ReadonlyArray<string>;
  readonly paths: {
    readonly tmp: string;
  };
  readonly capabilities?: {
    readonly persistentPty?: boolean;
  };
}

export interface ModelRef {
  readonly providerID: string;
  readonly id: string;
  readonly variant?: string;
}

export interface ModelVariant {
  readonly id: string;
}

export interface ModelInfo {
  readonly id: string;
  readonly modelID: string;
  readonly providerID: string;
  readonly name: string;
  readonly type?: string;
  readonly status: "alpha" | "beta" | "deprecated" | "active";
  readonly enabled: boolean;
  readonly variants: ReadonlyArray<ModelVariant>;
  readonly limit: {
    readonly context: number;
    readonly input?: number;
    readonly output: number;
  };
}

export interface AgentInfo {
  readonly id: string;
  readonly name: string;
  readonly description?: string;
  readonly mode: "subagent" | "primary" | "all";
  readonly hidden: boolean;
  readonly color?: string;
  readonly model?: ModelRef;
}

export interface CommandInfo {
  readonly name: string;
  readonly description?: string;
}

export interface TokenUsageInfo {
  readonly input: number;
  readonly output: number;
  readonly reasoning?: number;
  readonly cache?: {
    readonly read: number;
    readonly write: number;
  };
}

export interface SessionErrorInfo {
  readonly type: string;
  readonly message: string;
  readonly status?: number;
  readonly retryAfterMs?: number;
}

export type SessionStatusInfo =
  | { readonly type: "idle" }
  | { readonly type: "busy" }
  | {
      readonly type: "retry";
      readonly attempt: number;
      readonly message: string;
      readonly next: number;
      readonly action?: {
        readonly reason: string;
        readonly provider: string;
        readonly title: string;
        readonly message: string;
        readonly label: string;
        readonly link?: string;
      };
    };

export interface SessionInfo {
  readonly id: string;
  readonly parentID?: string;
  readonly projectID: string;
  readonly agent?: string;
  readonly model?: ModelRef;
  readonly cost: number;
  readonly tokens: TokenUsageInfo;
  readonly outcome?: "succeeded" | "failed" | "interrupted";
  readonly title?: string;
  readonly location: {
    readonly directory: string;
  };
  readonly subpath?: string;
  readonly time: {
    readonly created: number;
    readonly updated: number;
    readonly busy?: number;
    readonly idle?: number;
    readonly viewed?: number;
    readonly archived?: number;
  };
}

export type ToolContent =
  | { readonly type: "text"; readonly text: string }
  | { readonly type: "file"; readonly uri: string; readonly mime: string; readonly name?: string; readonly description?: string };

export type ToolState =
  | { readonly status: "streaming"; readonly input: string }
  | { readonly status: "running"; readonly input: Record<string, unknown>; readonly metadata: Record<string, unknown> }
  | {
      readonly status: "completed";
      readonly input: Record<string, unknown>;
      readonly content: ReadonlyArray<ToolContent>;
      readonly metadata?: Record<string, unknown>;
    }
  | {
      readonly status: "error";
      readonly input: Record<string, unknown>;
      readonly error: SessionErrorInfo;
      readonly content?: ReadonlyArray<ToolContent>;
      readonly metadata?: Record<string, unknown>;
    };

export interface AssistantTextPart {
  readonly type: "text";
  readonly text: string;
}

export interface AssistantReasoningPart {
  readonly type: "reasoning";
  readonly text: string;
}

export interface AssistantToolPart {
  readonly type: "tool";
  readonly id: string;
  readonly name: string;
  readonly executed?: boolean;
  readonly state: ToolState;
  readonly time?: {
    readonly created: number;
    readonly ran?: number;
    readonly completed?: number;
  };
}

export type AssistantPart = AssistantTextPart | AssistantReasoningPart | AssistantToolPart;

export type SessionMessage =
  | {
      readonly id: string;
      readonly type: "user";
      readonly text: string;
      readonly files?: ReadonlyArray<{ readonly name?: string; readonly uri?: string }>;
      readonly time: { readonly created: number };
    }
  | {
      readonly id: string;
      readonly type: "synthetic";
      readonly text: string;
      readonly description?: string;
      readonly time: { readonly created: number };
    }
  | {
      readonly id: string;
      readonly type: "system";
      readonly text: string;
      readonly description?: string;
      readonly time: { readonly created: number };
    }
  | {
      readonly id: string;
      readonly type: "skill";
      readonly skill: string;
      readonly name: string;
      readonly text: string;
      readonly time: { readonly created: number };
    }
  | {
      readonly id: string;
      readonly type: "shell";
      readonly shellID: string;
      readonly command: string;
      readonly status: string;
      readonly exit?: number;
      readonly output?: { readonly text?: string; readonly combined?: string };
      readonly time: { readonly created: number; readonly completed?: number };
    }
  | {
      readonly id: string;
      readonly type: "assistant";
      readonly agent: string;
      readonly model: ModelRef;
      readonly content: ReadonlyArray<AssistantPart>;
      readonly finish?: string;
      readonly cost?: number;
      readonly tokens?: TokenUsageInfo;
      readonly error?: SessionErrorInfo;
      readonly retry?: {
        readonly attempt: number;
        readonly at: number;
        readonly error: SessionErrorInfo;
      };
      readonly time: {
        readonly created: number;
        readonly firstToken?: number;
        readonly streamed?: number;
        readonly completed?: number;
      };
    }
  | {
      readonly id: string;
      readonly type: "compaction";
      readonly reason?: "auto" | "manual";
      readonly text?: string;
      readonly error?: SessionErrorInfo;
      readonly time: { readonly created: number };
    }
  | {
      readonly id: string;
      readonly type: "agent-switched";
      readonly agent: string;
      readonly time: { readonly created: number };
    }
  | {
      readonly id: string;
      readonly type: "model-switched";
      readonly model: ModelRef;
      readonly time: { readonly created: number };
    }
  | {
      readonly id: string;
      readonly type: "location-switched";
      readonly location: { readonly directory: string };
      readonly time: { readonly created: number };
    }
  | {
      readonly id: string;
      readonly type: "idle";
      readonly time: { readonly created: number };
    };

export interface FileDiffInfo {
  readonly file: string;
  readonly patch: string;
  readonly additions: number;
  readonly deletions: number;
  readonly status: "added" | "deleted" | "modified";
}

export type PermissionReplyDecision = "once" | "always" | "reject";

export interface PermissionRequest {
  readonly id: string;
  readonly sessionID: string;
  readonly action: string;
  readonly resources: ReadonlyArray<string>;
  readonly save?: ReadonlyArray<string>;
  readonly metadata?: Record<string, unknown>;
  readonly message?: string;
}

export interface FormOption {
  readonly value: string;
  readonly label: string;
  readonly description?: string;
}

export interface FormWhen {
  readonly key: string;
  readonly op: "eq" | "neq";
  readonly value: string | number | boolean;
}

export type FormField =
  | {
      readonly type: "string";
      readonly key: string;
      readonly title?: string;
      readonly description?: string;
      readonly required?: boolean;
      readonly hidden?: boolean;
      readonly placeholder?: string;
      readonly default?: string;
      readonly options?: ReadonlyArray<FormOption>;
      readonly custom?: boolean;
      readonly when?: ReadonlyArray<FormWhen>;
    }
  | {
      readonly type: "number" | "integer";
      readonly key: string;
      readonly title?: string;
      readonly description?: string;
      readonly required?: boolean;
      readonly hidden?: boolean;
      readonly minimum?: number;
      readonly maximum?: number;
      readonly default?: number;
      readonly when?: ReadonlyArray<FormWhen>;
    }
  | {
      readonly type: "boolean";
      readonly key: string;
      readonly title?: string;
      readonly description?: string;
      readonly required?: boolean;
      readonly hidden?: boolean;
      readonly default?: boolean;
      readonly when?: ReadonlyArray<FormWhen>;
    }
  | {
      readonly type: "multiselect";
      readonly key: string;
      readonly title?: string;
      readonly description?: string;
      readonly required?: boolean;
      readonly hidden?: boolean;
      readonly options: ReadonlyArray<FormOption>;
      readonly custom?: boolean;
      readonly default?: ReadonlyArray<string>;
      readonly when?: ReadonlyArray<FormWhen>;
    }
  | {
      readonly type: "external";
      readonly key: string;
      readonly url: string;
      readonly title?: string;
      readonly description?: string;
    };

export interface FormInfo {
  readonly id: string;
  readonly sessionID: string;
  readonly title: string;
  readonly metadata?: Record<string, unknown>;
  readonly fields: ReadonlyArray<FormField>;
}

export interface OpenCodeEvent {
  readonly id?: string;
  readonly type: string;
  readonly data: Record<string, unknown>;
}

export interface EditorContextInfo {
  readonly workspaceDirectory?: string;
  readonly activeFile?: {
    readonly mention: string;
    readonly relativePath: string;
    readonly startLine?: number;
    readonly endLine?: number;
  };
}

export type ConnectionPhase = "disconnected" | "connecting" | "connected" | "error";

export interface WebviewStateSnapshot {
  readonly connection: {
    readonly phase: ConnectionPhase;
    readonly url?: string;
    readonly version?: string;
    readonly source?: ServerEndpoint["source"];
    readonly error?: string;
  };
  readonly workspaceDirectory?: string;
  readonly sessions: ReadonlyArray<SessionInfo>;
  readonly activeSessionId?: string;
  readonly activeSession?: SessionInfo;
  readonly sessionStatus: SessionStatusInfo;
  readonly messages: ReadonlyArray<SessionMessage>;
  readonly permissions: ReadonlyArray<PermissionRequest>;
  readonly forms: ReadonlyArray<FormInfo>;
  readonly diffs: ReadonlyArray<FileDiffInfo>;
  readonly agents: ReadonlyArray<AgentInfo>;
  readonly models: ReadonlyArray<ModelInfo>;
  readonly defaultModel?: ModelInfo;
  readonly commands: ReadonlyArray<CommandInfo>;
  readonly context: EditorContextInfo;
}

export type ExtensionToWebviewMessage =
  | { readonly type: "state"; readonly state: WebviewStateSnapshot }
  | { readonly type: "insertMention"; readonly mention: string }
  | { readonly type: "focusComposer" }
  | { readonly type: "fileSearchResults"; readonly query: string; readonly files: ReadonlyArray<string> }
  | { readonly type: "actionError"; readonly message: string }
  | { readonly type: "toast"; readonly message: string };

export type WebviewToExtensionMessage =
  | { readonly type: "ready" }
  | { readonly type: "connect"; readonly forceRestart?: boolean }
  | { readonly type: "createSession" }
  | { readonly type: "selectSession"; readonly sessionId: string }
  | { readonly type: "deleteSession"; readonly sessionId: string }
  | { readonly type: "archiveSession"; readonly sessionId: string }
  | { readonly type: "forkSession"; readonly sessionId: string; readonly beforeMessageId?: string }
  | { readonly type: "renameSession"; readonly sessionId: string; readonly title: string }
  | { readonly type: "sendPrompt"; readonly text: string; readonly includeActiveFile: boolean }
  | { readonly type: "runCommand"; readonly name: string; readonly argumentsText: string }
  | { readonly type: "compactSession" }
  | { readonly type: "interruptSession" }
  | { readonly type: "switchAgent"; readonly agentId: string }
  | { readonly type: "switchModel"; readonly model: ModelRef }
  | { readonly type: "replyPermission"; readonly requestId: string; readonly decision: PermissionReplyDecision }
  | { readonly type: "replyForm"; readonly formId: string; readonly answer: Record<string, unknown> }
  | { readonly type: "cancelForm"; readonly formId: string }
  | { readonly type: "refreshDiffs" }
  | { readonly type: "openDiff"; readonly file: string; readonly patch: string; readonly status: FileDiffInfo["status"] }
  | { readonly type: "openFile"; readonly filePath: string; readonly line?: number }
  | { readonly type: "searchFiles"; readonly query: string }
  | { readonly type: "attachCurrentFile" }
  | { readonly type: "openSettings" }
  | { readonly type: "openTerminal" }
  | { readonly type: "openEditorPanel" }
  | { readonly type: "openExternalUrl"; readonly url: string };
