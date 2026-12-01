import { buildAuthHeaders } from "./serviceDiscovery.js";
import { parseOpenCodeEvent, SseParser } from "./sse.js";
import type {
  AgentInfo,
  CommandInfo,
  FileDiffInfo,
  FormInfo,
  ModelInfo,
  ModelRef,
  OpenCodeEvent,
  PermissionReplyDecision,
  PermissionRequest,
  ServerEndpoint,
  ServerInfo,
  SessionInfo,
  SessionMessage,
} from "./types.js";

export class OpenCodeHttpError extends Error {
  public readonly status: number;
  public readonly body: string;

  public constructor(status: number, message: string, body: string) {
    super(message);
    this.name = "OpenCodeHttpError";
    this.status = status;
    this.body = body;
  }
}

export interface PromptAttachment {
  readonly uri: string;
  readonly source: { readonly type: "uri"; readonly uri: string } | { readonly type: "inline" };
  readonly name?: string;
  readonly description?: string;
}

export class OpenCodeClient {
  private readonly baseUrl: string;
  private readonly password: string | undefined;

  public constructor(endpoint: Pick<ServerEndpoint, "url" | "password">) {
    this.baseUrl = endpoint.url.endsWith("/") ? endpoint.url : `${endpoint.url}/`;
    this.password = endpoint.password;
  }

  public async getInfo(): Promise<ServerInfo> {
    return this.request<ServerInfo>("GET", "/api/info");
  }

  public async listSessions(directory?: string, limit = 50): Promise<ReadonlyArray<SessionInfo>> {
    const query: Record<string, string> = {
      limit: String(limit),
      order: "desc",
      archived: "false",
      parentID: "null",
    };
    if (directory) {
      query["directory"] = directory;
    }
    const response = await this.request<{ readonly data: ReadonlyArray<SessionInfo> }>("GET", "/api/session", {
      query,
      directory,
    });
    return response.data;
  }

  public async getSession(sessionId: string): Promise<SessionInfo> {
    const response = await this.request<{ readonly data: SessionInfo }>(
      "GET",
      `/api/session/${encodeURIComponent(sessionId)}`,
    );
    return response.data;
  }

  public async createSession(input: {
    readonly directory?: string;
    readonly title?: string;
    readonly agent?: string;
    readonly model?: ModelRef;
  }): Promise<SessionInfo> {
    const response = await this.request<{ readonly data: SessionInfo }>("POST", "/api/session", {
      directory: input.directory,
      body: {
        ...(input.title !== undefined ? { title: input.title } : {}),
        ...(input.agent !== undefined ? { agent: input.agent } : {}),
        ...(input.model !== undefined ? { model: input.model } : {}),
        ...(input.directory !== undefined ? { location: { directory: input.directory } } : {}),
      },
    });
    return response.data;
  }

  public async updateSession(
    sessionId: string,
    patch: { readonly title?: string; readonly archived?: boolean },
  ): Promise<void> {
    await this.request<void>("PATCH", `/api/session/${encodeURIComponent(sessionId)}`, {
      body: patch,
    });
  }

  public async deleteSession(sessionId: string): Promise<void> {
    await this.request<void>("DELETE", `/api/session/${encodeURIComponent(sessionId)}`);
  }

  public async forkSession(sessionId: string, before?: string): Promise<SessionInfo> {
    const response = await this.request<{ readonly data: SessionInfo }>(
      "POST",
      `/api/session/${encodeURIComponent(sessionId)}/fork`,
      {
        body: before ? { before } : {},
      },
    );
    return response.data;
  }

  public async listMessages(sessionId: string, limit = 200): Promise<ReadonlyArray<SessionMessage>> {
    const response = await this.request<{ readonly data: ReadonlyArray<SessionMessage> }>(
      "GET",
      `/api/session/${encodeURIComponent(sessionId)}/message`,
      {
        query: {
          limit: String(limit),
          order: "asc",
        },
      },
    );
    return response.data;
  }

  public async prompt(
    sessionId: string,
    input: {
      readonly text: string;
      readonly directory?: string;
      readonly delivery?: "steer" | "queue";
      readonly files?: ReadonlyArray<PromptAttachment>;
    },
  ): Promise<void> {
    await this.request("POST", `/api/session/${encodeURIComponent(sessionId)}/prompt`, {
      directory: input.directory,
      body: {
        text: input.text,
        ...(input.files && input.files.length > 0 ? { files: input.files } : {}),
        ...(input.delivery !== undefined ? { delivery: input.delivery } : {}),
      },
    });
  }

  public async runCommand(
    sessionId: string,
    input: {
      readonly name: string;
      readonly text: string;
      readonly directory?: string;
    },
  ): Promise<void> {
    await this.request<void>("POST", `/api/session/${encodeURIComponent(sessionId)}/command`, {
      directory: input.directory,
      body: {
        name: input.name,
        text: input.text,
      },
    });
  }

  public async compactSession(sessionId: string): Promise<void> {
    await this.request("POST", `/api/session/${encodeURIComponent(sessionId)}/compact`, {
      body: {},
    });
  }

  public async interruptSession(sessionId: string): Promise<{ readonly interrupted: boolean }> {
    return this.request<{ readonly interrupted: boolean }>(
      "POST",
      `/api/session/${encodeURIComponent(sessionId)}/interrupt`,
    );
  }

  public async switchAgent(sessionId: string, agent: string): Promise<void> {
    await this.request<void>("POST", `/api/session/${encodeURIComponent(sessionId)}/agent`, {
      body: { agent },
    });
  }

  public async switchModel(sessionId: string, model: ModelRef): Promise<void> {
    await this.request<void>("POST", `/api/session/${encodeURIComponent(sessionId)}/model`, {
      body: { model },
    });
  }

  public async getSessionDiff(sessionId: string): Promise<ReadonlyArray<FileDiffInfo>> {
    const response = await this.request<{ readonly data: ReadonlyArray<FileDiffInfo> }>(
      "GET",
      `/api/session/${encodeURIComponent(sessionId)}/diff`,
      { query: { context: "3" } },
    );
    return response.data;
  }

  public async listActiveSessions(): Promise<Record<string, { readonly type: "running" }>> {
    const response = await this.request<{ readonly data: Record<string, { readonly type: "running" }> }>(
      "GET",
      "/api/session/active",
    );
    return response.data;
  }

  public async listAgents(directory?: string): Promise<ReadonlyArray<AgentInfo>> {
    const response = await this.request<{ readonly data: ReadonlyArray<AgentInfo> }>("GET", "/api/agent", {
      directory,
      locationQuery: directory,
    });
    return response.data;
  }

  public async listModels(directory?: string): Promise<ReadonlyArray<ModelInfo>> {
    const response = await this.request<{ readonly data: ReadonlyArray<ModelInfo> }>("GET", "/api/model", {
      directory,
      locationQuery: directory,
    });
    return response.data;
  }

  public async getDefaultModel(directory?: string): Promise<ModelInfo | undefined> {
    const response = await this.request<{ readonly data?: ModelInfo }>("GET", "/api/model/default", {
      directory,
      locationQuery: directory,
    });
    return response.data;
  }

  public async listCommands(directory?: string): Promise<ReadonlyArray<CommandInfo>> {
    const response = await this.request<{ readonly data: ReadonlyArray<CommandInfo> }>("GET", "/api/command", {
      directory,
      locationQuery: directory,
    });
    return response.data;
  }

  public async listPermissions(sessionId: string): Promise<ReadonlyArray<PermissionRequest>> {
    const response = await this.request<{ readonly data: ReadonlyArray<PermissionRequest> }>(
      "GET",
      `/api/session/${encodeURIComponent(sessionId)}/permission`,
    );
    return response.data;
  }

  public async replyPermission(
    sessionId: string,
    requestId: string,
    decision: PermissionReplyDecision,
    message?: string,
  ): Promise<void> {
    await this.request<void>(
      "POST",
      `/api/session/${encodeURIComponent(sessionId)}/permission/${encodeURIComponent(requestId)}/reply`,
      {
        body: {
          decision,
          ...(message !== undefined ? { message } : {}),
        },
      },
    );
  }

  public async listForms(sessionId: string): Promise<ReadonlyArray<FormInfo>> {
    const response = await this.request<{ readonly data: ReadonlyArray<FormInfo> }>(
      "GET",
      `/api/session/${encodeURIComponent(sessionId)}/form`,
    );
    return response.data;
  }

  public async replyForm(sessionId: string, formId: string, answer: Record<string, unknown>): Promise<void> {
    await this.request<void>(
      "POST",
      `/api/session/${encodeURIComponent(sessionId)}/form/${encodeURIComponent(formId)}/reply`,
      {
        body: { answer },
      },
    );
  }

  public async cancelForm(sessionId: string, formId: string, message?: string): Promise<void> {
    await this.request<void>(
      "DELETE",
      `/api/session/${encodeURIComponent(sessionId)}/form/${encodeURIComponent(formId)}`,
      {
        query: message !== undefined ? { message } : undefined,
      },
    );
  }

  public async subscribeEvents(
    onEvent: (event: OpenCodeEvent) => void,
    signal: AbortSignal,
  ): Promise<void> {
    const url = new URL("/api/event", this.baseUrl);
    const response = await fetch(url, {
      method: "GET",
      headers: {
        accept: "text/event-stream",
        ...buildAuthHeaders(this.password),
      },
      signal,
    });

    if (!response.ok) {
      const body = await response.text().catch(() => "");
      throw new OpenCodeHttpError(response.status, `Event stream failed (${response.status})`, body);
    }

    if (!response.body) {
      throw new Error("Event stream response had no readable body");
    }

    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    const parser = new SseParser();

    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) {
          break;
        }
        const chunk = decoder.decode(value, { stream: true });
        for (const frame of parser.feed(chunk)) {
          const event = parseOpenCodeEvent(frame);
          if (event) {
            onEvent(event);
          }
        }
      }
      const remaining = decoder.decode();
      if (remaining) {
        for (const frame of parser.feed(remaining)) {
          const event = parseOpenCodeEvent(frame);
          if (event) {
            onEvent(event);
          }
        }
      }
      for (const frame of parser.flush()) {
        const event = parseOpenCodeEvent(frame);
        if (event) {
          onEvent(event);
        }
      }
    } finally {
      reader.releaseLock();
    }
  }

  private async request<T>(
    method: string,
    path: string,
    options: {
      readonly query?: Record<string, string>;
      readonly directory?: string;
      readonly locationQuery?: string;
      readonly body?: unknown;
    } = {},
  ): Promise<T> {
    const url = new URL(path, this.baseUrl);
    if (options.query) {
      for (const [key, value] of Object.entries(options.query)) {
        url.searchParams.set(key, value);
      }
    }
    if (options.locationQuery) {
      url.searchParams.set("location[directory]", options.locationQuery);
    }

    const headers: Record<string, string> = {
      accept: "application/json",
      ...buildAuthHeaders(this.password),
    };
    if (options.directory) {
      headers["x-opencode-directory"] = encodeURIComponent(options.directory);
    }
    if (options.body !== undefined) {
      headers["content-type"] = "application/json";
    }

    const response = await fetch(url, {
      method,
      headers,
      body: options.body !== undefined ? JSON.stringify(options.body) : undefined,
    });

    if (!response.ok) {
      const text = await response.text().catch(() => "");
      let message = `OpenCode API error (${response.status} ${method} ${path})`;
      try {
        const parsed = JSON.parse(text) as { readonly message?: string };
        if (typeof parsed.message === "string" && parsed.message.length > 0) {
          message = parsed.message;
        }
      } catch {
        if (text.trim().length > 0) {
          message = text.trim();
        }
      }
      throw new OpenCodeHttpError(response.status, message, text);
    }

    if (response.status === 204) {
      return undefined as T;
    }

    const text = await response.text();
    if (!text) {
      return undefined as T;
    }
    return JSON.parse(text) as T;
  }
}
