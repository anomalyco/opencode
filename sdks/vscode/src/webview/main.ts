import type {
  AssistantToolPart,
  ExtensionToWebviewMessage,
  FormField,
  FormInfo,
  ModelInfo,
  SessionMessage,
  WebviewStateSnapshot,
  WebviewToExtensionMessage,
} from "../types.js";
import { escapeHtml, renderMarkdown } from "./markdown.js";

interface VsCodeApi {
  postMessage(message: WebviewToExtensionMessage): void;
  getState<T>(): T | undefined;
  setState<T>(state: T): void;
}

declare function acquireVsCodeApi(): VsCodeApi;

interface PersistedDraft {
  readonly text: string;
  readonly includeActiveFile: boolean;
}

const vscodeApi = acquireVsCodeApi();
const root = document.getElementById("app") as HTMLElement;

const persisted = vscodeApi.getState<PersistedDraft>();
let currentState: WebviewStateSnapshot | undefined;
let draftText = persisted?.text ?? "";
let includeActiveFile = persisted?.includeActiveFile ?? true;
let activeTab: "chat" | "changes" = "chat";
let actionBannerError: string | undefined;
let fileSearchResults: ReadonlyArray<string> = [];
let autocompleteMode: "slash" | "at" | undefined;
let autocompleteQuery = "";
let autocompleteIndex = 0;
let autoScroll = true;

const expandedTools = new Set<string>();
const expandedReasoning = new Set<string>();
const formValues = new Map<string, Record<string, unknown>>();

function post(message: WebviewToExtensionMessage): void {
  vscodeApi.postMessage(message);
}

function saveDraft(): void {
  vscodeApi.setState<PersistedDraft>({ text: draftText, includeActiveFile });
}

function formatModelKey(providerID: string, id: string, variant?: string): string {
  return variant ? `${providerID}/${id}#${variant}` : `${providerID}/${id}`;
}

function parseModelKey(key: string): { readonly providerID: string; readonly id: string; readonly variant?: string } | undefined {
  const slash = key.indexOf("/");
  if (slash <= 0) {
    return undefined;
  }
  const providerID = key.slice(0, slash);
  const rest = key.slice(slash + 1);
  const hash = rest.indexOf("#");
  if (hash === -1) {
    return { providerID, id: rest };
  }
  return { providerID, id: rest.slice(0, hash), variant: rest.slice(hash + 1) };
}

function formatCost(cost: number | undefined): string {
  if (cost === undefined || cost <= 0) {
    return "";
  }
  return `$${cost.toFixed(4)}`;
}

function isFieldVisible(field: FormField, answers: Record<string, unknown>): boolean {
  if ("hidden" in field && field.hidden) {
    return false;
  }
  if (!("when" in field) || !field.when || field.when.length === 0) {
    return true;
  }
  return field.when.every((cond) => {
    const current = answers[cond.key];
    if (current === undefined) {
      return false;
    }
    if (Array.isArray(current)) {
      const includes = current.includes(cond.value);
      return cond.op === "eq" ? includes : !includes;
    }
    return cond.op === "eq" ? current === cond.value : current !== cond.value;
  });
}

function defaultFormAnswers(form: FormInfo): Record<string, unknown> {
  const existing = formValues.get(form.id);
  if (existing) {
    return existing;
  }
  const initial: Record<string, unknown> = {};
  for (const field of form.fields) {
    if ("default" in field && field.default !== undefined) {
      initial[field.key] = field.default;
    } else if (field.type === "boolean") {
      initial[field.key] = false;
    } else if (field.type === "multiselect") {
      initial[field.key] = [];
    }
  }
  formValues.set(form.id, initial);
  return initial;
}

function summarizeToolInput(input: Record<string, unknown> | string): string {
  if (typeof input === "string") {
    return input.slice(0, 60);
  }
  for (const key of ["path", "filePath", "command", "pattern", "query", "url"]) {
    const val = input[key];
    if (typeof val === "string" && val.length > 0) {
      return val.length > 72 ? `${val.slice(0, 69)}...` : val;
    }
  }
  return "";
}

function renderToolPart(part: AssistantToolPart): string {
  const key = part.id;
  const openAttr = expandedTools.has(key) ? " open" : "";
  const status = part.state.status;
  const summaryArg = summarizeToolInput(part.state.input);
  let detailBody = "";

  if (part.state.status === "streaming") {
    detailBody = part.state.input;
  } else {
    detailBody = JSON.stringify(part.state.input, null, 2);
    if (part.state.status === "completed") {
      const textContent = part.state.content
        .map((c) => (c.type === "text" ? c.text : `[file: ${c.name ?? c.uri}]`))
        .join("\n")
        .trim();
      if (textContent) {
        detailBody += `\n\n--- Output ---\n${textContent}`;
      }
    } else if (part.state.status === "error") {
      detailBody += `\n\n--- Error ---\n${part.state.error.message}`;
    }
  }

  return `<details class="oc-details" data-tool-key="${escapeHtml(key)}"${openAttr}>
    <summary class="oc-details-summary">
      <span><strong>${escapeHtml(part.name)}</strong>${summaryArg ? ` <code>${escapeHtml(summaryArg)}</code>` : ""}</span>
      <span class="oc-pill ${escapeHtml(status)}">${escapeHtml(status)}</span>
    </summary>
    <div class="oc-details-body">${escapeHtml(detailBody || "(waiting for input...)")}</div>
  </details>`;
}

function renderMessage(msg: SessionMessage): string {
  if (msg.type === "user") {
    const fileBadges =
      msg.files && msg.files.length > 0
        ? `<div class="oc-context-row">${msg.files
            .map((file) => `<span class="oc-context-chip">${escapeHtml(file.name ?? file.uri ?? "file")}</span>`)
            .join("")}</div>`
        : "";
    return `<div class="oc-msg user">
      <div class="oc-msg-role"><span>You</span></div>
      ${fileBadges}
      <div class="oc-msg-body">${renderMarkdown(msg.text)}</div>
    </div>`;
  }

  if (msg.type === "assistant") {
    const partsHtml = msg.content
      .map((part, idx) => {
        if (part.type === "text") {
          return `<div class="oc-msg-body">${renderMarkdown(part.text)}</div>`;
        }
        if (part.type === "reasoning") {
          const rKey = `${msg.id}:r:${idx}`;
          const openAttr = expandedReasoning.has(rKey) ? " open" : "";
          return `<details class="oc-details" data-reasoning-key="${escapeHtml(rKey)}"${openAttr}>
            <summary class="oc-details-summary"><span>Thinking</span><span class="oc-pill">${part.text.length} chars</span></summary>
            <div class="oc-details-body">${escapeHtml(part.text)}</div>
          </details>`;
        }
        return renderToolPart(part);
      })
      .join("");

    const errorHtml = msg.error
      ? `<div class="oc-banner"><span>${escapeHtml(msg.error.message)}</span></div>`
      : "";
    const retryHtml = msg.retry
      ? `<div class="oc-banner info"><span>Retrying (attempt ${msg.retry.attempt}): ${escapeHtml(msg.retry.error.message)}</span></div>`
      : "";

    const metaParts: string[] = [msg.agent, `${msg.model.providerID}/${msg.model.id}`];
    if (msg.tokens) {
      metaParts.push(`${msg.tokens.input + msg.tokens.output} tokens`);
    }
    const costStr = formatCost(msg.cost);
    if (costStr) {
      metaParts.push(costStr);
    }

    return `<div class="oc-msg assistant">
      <div class="oc-msg-role"><span>OpenCode (${escapeHtml(msg.agent)})</span></div>
      ${partsHtml || '<div class="oc-msg-body"><p><em>Thinking...</em></p></div>'}
      ${retryHtml}
      ${errorHtml}
      <div class="oc-msg-meta">${metaParts.map((item) => `<span>${escapeHtml(item)}</span>`).join("")}</div>
    </div>`;
  }

  if (msg.type === "shell") {
    const outputText = msg.output?.combined ?? msg.output?.text ?? "";
    return `<details class="oc-details">
      <summary class="oc-details-summary">
        <span><code>$ ${escapeHtml(msg.command)}</code></span>
        <span class="oc-pill">${escapeHtml(msg.status)}</span>
      </summary>
      <div class="oc-details-body">${escapeHtml(outputText)}</div>
    </details>`;
  }

  if (msg.type === "compaction") {
    return `<div class="oc-divider">Context compacted (${escapeHtml(msg.reason ?? "auto")})</div>`;
  }

  if (msg.type === "synthetic" || msg.type === "system") {
    return `<div class="oc-divider">${escapeHtml(msg.description ?? msg.text.slice(0, 100))}</div>`;
  }

  return "";
}

function renderPendingActions(state: WebviewStateSnapshot): string {
  if (state.permissions.length === 0 && state.forms.length === 0) {
    return "";
  }

  const permissionCards = state.permissions
    .map((req) => {
      const resources = req.resources.map((res) => `<code>${escapeHtml(res)}</code>`).join(", ");
      const msg = req.message ? `<p>${escapeHtml(req.message)}</p>` : "";
      return `<div class="oc-action-card" data-permission-id="${escapeHtml(req.id)}">
        <div class="oc-action-title">Permission requested: ${escapeHtml(req.action)}</div>
        <div>${resources}</div>
        ${msg}
        <div class="oc-action-buttons">
          <button type="button" class="oc-btn primary" data-perm-reply="${escapeHtml(req.id)}" data-decision="once">Allow Once</button>
          <button type="button" class="oc-btn" data-perm-reply="${escapeHtml(req.id)}" data-decision="always">Always Allow</button>
          <button type="button" class="oc-btn danger" data-perm-reply="${escapeHtml(req.id)}" data-decision="reject">Reject</button>
        </div>
      </div>`;
    })
    .join("");

  const formCards = state.forms
    .map((form) => {
      const answers = defaultFormAnswers(form);
      const fieldsHtml = form.fields
        .filter((field) => isFieldVisible(field, answers))
        .map((field) => {
          const title = field.title ?? field.key;
          const desc = field.description ? `<small style="color:var(--oc-muted)">${escapeHtml(field.description)}</small>` : "";
          const val = answers[field.key];

          if (field.type === "external") {
            return `<div class="oc-form-field">
              <label>${escapeHtml(title)}</label>
              ${desc}
              <button type="button" class="oc-btn" data-external-url="${escapeHtml(field.url)}">Open External Link</button>
            </div>`;
          }

          if (field.type === "boolean") {
            const checked = val === true ? " checked" : "";
            return `<div class="oc-form-field">
              <label><input type="checkbox" data-form-id="${escapeHtml(form.id)}" data-field-key="${escapeHtml(field.key)}" data-field-type="boolean"${checked} /> ${escapeHtml(title)}</label>
              ${desc}
            </div>`;
          }

          if (field.type === "multiselect") {
            const selected = Array.isArray(val) ? (val as string[]) : [];
            const checks = field.options
              .map((opt) => {
                const isChecked = selected.includes(opt.value) ? " checked" : "";
                return `<label style="font-weight:normal"><input type="checkbox" data-form-id="${escapeHtml(form.id)}" data-field-key="${escapeHtml(field.key)}" data-field-type="multiselect" value="${escapeHtml(opt.value)}"${isChecked} /> ${escapeHtml(opt.label)}</label>`;
              })
              .join("");
            return `<div class="oc-form-field"><label>${escapeHtml(title)}</label>${desc}${checks}</div>`;
          }

          if (field.type === "string" && field.options && field.options.length > 0) {
            const opts = field.options
              .map((opt) => `<option value="${escapeHtml(opt.value)}"${val === opt.value ? " selected" : ""}>${escapeHtml(opt.label)}</option>`)
              .join("");
            return `<div class="oc-form-field">
              <label>${escapeHtml(title)}</label>
              ${desc}
              <select class="oc-select" data-form-id="${escapeHtml(form.id)}" data-field-key="${escapeHtml(field.key)}" data-field-type="string">${opts}</select>
            </div>`;
          }

          const inputType = field.type === "number" || field.type === "integer" ? "number" : "text";
          const strVal = val !== undefined ? String(val) : "";
          const placeholder = field.type === "string" && field.placeholder ? field.placeholder : "";
          return `<div class="oc-form-field">
            <label>${escapeHtml(title)}</label>
            ${desc}
            <input class="oc-input" type="${inputType}" value="${escapeHtml(strVal)}" placeholder="${escapeHtml(placeholder)}" data-form-id="${escapeHtml(form.id)}" data-field-key="${escapeHtml(field.key)}" data-field-type="${escapeHtml(field.type)}" />
          </div>`;
        })
        .join("");

      return `<div class="oc-action-card" data-form-card="${escapeHtml(form.id)}">
        <div class="oc-action-title">${escapeHtml(form.title)}</div>
        ${fieldsHtml}
        <div class="oc-action-buttons">
          <button type="button" class="oc-btn primary" data-form-submit="${escapeHtml(form.id)}">Submit</button>
          <button type="button" class="oc-btn" data-form-cancel="${escapeHtml(form.id)}">Cancel</button>
        </div>
      </div>`;
    })
    .join("");

  return `<div class="oc-pending-tray">${permissionCards}${formCards}</div>`;
}

function getAutocompleteItems(state: WebviewStateSnapshot): ReadonlyArray<{ readonly label: string; readonly detail: string; readonly insert: string }> {
  if (autocompleteMode === "slash") {
    const builtins = [
      { name: "compact", description: "Compact session context" },
      { name: "new", description: "Start a new session" },
      { name: "fork", description: "Fork active session" },
      { name: "diff", description: "Show changed files" },
    ];
    const combined = [
      ...state.commands.map((cmd) => ({ name: cmd.name, description: cmd.description ?? "Command" })),
      ...builtins.filter((b) => !state.commands.some((c) => c.name === b.name)),
    ];
    const q = autocompleteQuery.toLowerCase();
    return combined
      .filter((item) => item.name.toLowerCase().includes(q))
      .slice(0, 12)
      .map((item) => ({
        label: `/${item.name}`,
        detail: item.description,
        insert: `/${item.name} `,
      }));
  }

  if (autocompleteMode === "at") {
    return fileSearchResults.slice(0, 12).map((file) => ({
      label: `@${file}`,
      detail: "file",
      insert: `@${file} `,
    }));
  }

  return [];
}

function renderAutocomplete(state: WebviewStateSnapshot): string {
  if (!autocompleteMode) {
    return "";
  }
  const items = getAutocompleteItems(state);
  if (items.length === 0) {
    return "";
  }
  if (autocompleteIndex >= items.length) {
    autocompleteIndex = 0;
  }
  return `<div class="oc-autocomplete">
    ${items
      .map(
        (item, idx) =>
          `<button type="button" class="oc-ac-item${idx === autocompleteIndex ? " selected" : ""}" data-ac-insert="${escapeHtml(item.insert)}"><span>${escapeHtml(item.label)}</span><span style="color:var(--oc-muted)">${escapeHtml(item.detail)}</span></button>`,
      )
      .join("")}
  </div>`;
}

function renderModels(state: WebviewStateSnapshot): string {
  const active = state.activeSession?.model;
  const activeProvider = active?.providerID ?? state.defaultModel?.providerID;
  const activeId = active?.id ?? state.defaultModel?.id;
  const activeKey =
    activeProvider && activeId ? formatModelKey(activeProvider, activeId, active?.variant) : "";
  const enabledModels: ReadonlyArray<ModelInfo> = state.models.filter((m) => m.enabled);
  const options: string[] = [];

  for (const model of enabledModels) {
    const key = formatModelKey(model.providerID, model.id);
    options.push(
      `<option value="${escapeHtml(key)}"${activeKey === key ? " selected" : ""}>${escapeHtml(model.name || model.id)} (${escapeHtml(model.providerID)})</option>`,
    );
    for (const variant of model.variants) {
      const vKey = formatModelKey(model.providerID, model.id, variant.id);
      options.push(
        `<option value="${escapeHtml(vKey)}"${activeKey === vKey ? " selected" : ""}>${escapeHtml(model.name || model.id)} #${escapeHtml(variant.id)}</option>`,
      );
    }
  }

  if (options.length === 0) {
    return '<option value="">Default model</option>';
  }
  return options.join("");
}

function renderMainContent(state: WebviewStateSnapshot): string {
  if (activeTab === "changes") {
    if (state.diffs.length === 0) {
      return '<div class="oc-empty"><h3>No file changes recorded</h3><p>Edits made in the active session appear here with side-by-side VS Code diff review.</p></div>';
    }
    return `<div class="oc-diff-list">
      ${state.diffs
        .map(
          (diff, idx) => `<button type="button" class="oc-diff-item" data-diff-idx="${idx}">
            <span>${escapeHtml(diff.file)} <small style="color:var(--oc-muted)">(${escapeHtml(diff.status)})</small></span>
            <span class="oc-diff-stats"><span class="oc-add">+${diff.additions}</span><span class="oc-del">-${diff.deletions}</span></span>
          </button>`,
        )
        .join("")}
    </div>`;
  }

  if (state.messages.length === 0) {
    const serverSummary = state.connection.url
      ? `Connected to ${state.connection.url}${state.connection.version ? ` (v${state.connection.version})` : ""}`
      : "Not connected yet";
    return `<div class="oc-empty">
      <h3>OpenCode in VS Code</h3>
      <p>${escapeHtml(serverSummary)}${state.workspaceDirectory ? `<br />Workspace: <code>${escapeHtml(state.workspaceDirectory)}</code>` : ""}</p>
      <div class="oc-quick-prompts">
        <button type="button" class="oc-btn" data-quick-prompt="Explain what this workspace does and list the main entrypoints.">Explain workspace</button>
        <button type="button" class="oc-btn" data-quick-prompt="Review git status and recent changes in this workspace.">Review changes</button>
        <button type="button" class="oc-btn" data-quick-prompt="Find failing tests or type errors and fix them.">Fix failing checks</button>
      </div>
    </div>`;
  }

  return state.messages.map(renderMessage).join("");
}

function render(): void {
  const state = currentState;
  if (!state) {
    root.innerHTML = '<div class="oc-main"><div class="oc-empty"><h3>Connecting to OpenCode...</h3></div></div>';
    return;
  }

  const prevMain = root.querySelector(".oc-main") as HTMLElement | null;
  const shouldStickBottom =
    autoScroll &&
    (!prevMain || prevMain.scrollHeight - prevMain.scrollTop - prevMain.clientHeight < 60);

  const activeEl = document.activeElement;
  const preserveComposerFocus = activeEl?.id === "oc-prompt-input";
  const selectionStart = preserveComposerFocus ? (activeEl as HTMLTextAreaElement).selectionStart : undefined;
  const selectionEnd = preserveComposerFocus ? (activeEl as HTMLTextAreaElement).selectionEnd : undefined;

  const isBusy = state.sessionStatus.type === "busy" || state.sessionStatus.type === "retry";
  const connLabel =
    state.connection.phase === "connected"
      ? `Connected${state.connection.version ? ` v${state.connection.version}` : ""}`
      : state.connection.phase === "connecting"
        ? "Connecting..."
        : "Disconnected";

  const sessionOptions = state.sessions
    .map(
      (session) =>
        `<option value="${escapeHtml(session.id)}"${session.id === state.activeSessionId ? " selected" : ""}>${escapeHtml(session.title || session.id)}</option>`,
    )
    .join("");

  const agentOptions = state.agents
    .filter((a) => !a.hidden && a.mode !== "subagent")
    .map(
      (agent) =>
        `<option value="${escapeHtml(agent.id)}"${agent.id === state.activeSession?.agent ? " selected" : ""}>${escapeHtml(agent.name || agent.id)}</option>`,
    )
    .join("");

  const bannerHtml =
    state.connection.error || actionBannerError
      ? `<div class="oc-banner">
          <span>${escapeHtml(actionBannerError ?? state.connection.error ?? "")}</span>
          <button type="button" class="oc-btn" data-action="connect">Retry</button>
        </div>`
      : "";

  const activeFileChip = state.context.activeFile
    ? `<label class="oc-context-chip" title="Include active file reference when sending">
        <input type="checkbox" id="oc-include-file"${includeActiveFile ? " checked" : ""} />
        <span>${escapeHtml(state.context.activeFile.mention)}</span>
      </label>`
    : "";

  root.innerHTML = `
    <header class="oc-header">
      <div class="oc-header-row">
        <div class="oc-brand" title="${escapeHtml(state.connection.url ?? connLabel)}">
          <span class="oc-status-dot ${escapeHtml(state.connection.phase)}"></span>
          <span>OpenCode</span>
          <span style="font-weight:normal;font-size:11px;color:var(--oc-muted)">${escapeHtml(connLabel)}</span>
        </div>
        <div class="oc-header-actions">
          <button type="button" class="oc-icon-btn" data-action="new-session" title="New Session">+ New</button>
          <button type="button" class="oc-icon-btn" data-action="open-panel" title="Open in Editor Tab">Tab</button>
          <button type="button" class="oc-icon-btn" data-action="open-terminal" title="Open CLI Terminal">Term</button>
          <button type="button" class="oc-icon-btn" data-action="open-settings" title="Settings">Settings</button>
        </div>
      </div>
      <div class="oc-session-row">
        <select id="oc-session-select" class="oc-select oc-session-select" aria-label="Session">
          ${sessionOptions || '<option value="">New session on send</option>'}
        </select>
        ${
          state.activeSessionId
            ? `<button type="button" class="oc-icon-btn" data-action="fork-session" title="Fork Session">Fork</button>
               <button type="button" class="oc-icon-btn" data-action="delete-session" title="Delete Session">Del</button>`
            : ""
        }
      </div>
    </header>
    <div class="oc-tabs">
      <button type="button" class="oc-tab${activeTab === "chat" ? " active" : ""}" data-tab="chat">Chat</button>
      <button type="button" class="oc-tab${activeTab === "changes" ? " active" : ""}" data-tab="changes">Changes (${state.diffs.length})</button>
    </div>
    ${bannerHtml}
    <main class="oc-main" id="oc-main-scroll">
      ${renderMainContent(state)}
    </main>
    ${renderPendingActions(state)}
    <footer class="oc-composer">
      ${renderAutocomplete(state)}
      <div class="oc-context-row">
        ${activeFileChip}
        <button type="button" class="oc-icon-btn" data-action="attach-current">@ File</button>
      </div>
      <textarea id="oc-prompt-input" class="oc-textarea" placeholder="Ask OpenCode... (/ for commands, @ for files, Enter to send)">${escapeHtml(draftText)}</textarea>
      <div class="oc-controls-row">
        <div class="oc-selectors">
          <select id="oc-agent-select" class="oc-select" aria-label="Agent">
            ${agentOptions || '<option value="build">build</option>'}
          </select>
          <select id="oc-model-select" class="oc-select" aria-label="Model">
            ${renderModels(state)}
          </select>
        </div>
        ${
          isBusy
            ? '<button type="button" class="oc-btn danger" data-action="interrupt">Stop (Esc)</button>'
            : '<button type="button" class="oc-btn primary" data-action="send">Send</button>'
        }
      </div>
    </footer>
  `;

  const mainEl = document.getElementById("oc-main-scroll");
  if (mainEl) {
    if (shouldStickBottom) {
      mainEl.scrollTop = mainEl.scrollHeight;
    }
    mainEl.addEventListener("scroll", () => {
      autoScroll = mainEl.scrollHeight - mainEl.scrollTop - mainEl.clientHeight < 60;
    });
  }

  const promptInput = document.getElementById("oc-prompt-input") as HTMLTextAreaElement | null;
  if (promptInput && preserveComposerFocus) {
    promptInput.focus();
    if (selectionStart !== undefined && selectionEnd !== undefined) {
      promptInput.setSelectionRange(selectionStart, selectionEnd);
    }
  }

  wireDomHandlers();
}

function handleSend(): void {
  const text = draftText.trim();
  if (!text) {
    return;
  }

  if (text.startsWith("/")) {
    const [rawCmd, ...rest] = text.slice(1).split(/\s+/);
    const cmdName = (rawCmd ?? "").trim();
    const argsText = rest.join(" ");
    draftText = "";
    autocompleteMode = undefined;
    saveDraft();
    autoScroll = true;

    if (cmdName === "new") {
      post({ type: "createSession" });
      render();
      return;
    }
    if (cmdName === "compact") {
      post({ type: "compactSession" });
      render();
      return;
    }
    if (cmdName === "fork" && currentState?.activeSessionId) {
      post({ type: "forkSession", sessionId: currentState.activeSessionId });
      render();
      return;
    }
    if (cmdName === "diff") {
      activeTab = "changes";
      post({ type: "refreshDiffs" });
      render();
      return;
    }
    if (cmdName) {
      post({ type: "runCommand", name: cmdName, argumentsText: argsText });
      render();
      return;
    }
  }

  actionBannerError = undefined;
  draftText = "";
  autocompleteMode = undefined;
  saveDraft();
  autoScroll = true;
  post({ type: "sendPrompt", text, includeActiveFile });
  render();
}

function updateAutocompleteFromText(value: string, cursorPos: number): void {
  const before = value.slice(0, cursorPos);
  if (before.startsWith("/") && !before.includes(" ") && !before.includes("\n")) {
    autocompleteMode = "slash";
    autocompleteQuery = before.slice(1);
    autocompleteIndex = 0;
    return;
  }
  const atMatch = /(?:^|\s)@([^\s]*)$/.exec(before);
  if (atMatch) {
    autocompleteMode = "at";
    autocompleteQuery = atMatch[1] ?? "";
    autocompleteIndex = 0;
    post({ type: "searchFiles", query: autocompleteQuery });
    return;
  }
  autocompleteMode = undefined;
  autocompleteQuery = "";
}

function applyAutocomplete(insertText: string): void {
  const promptInput = document.getElementById("oc-prompt-input") as HTMLTextAreaElement | null;
  const cursor = promptInput?.selectionStart ?? draftText.length;
  const before = draftText.slice(0, cursor);
  const after = draftText.slice(cursor);

  let replacedBefore = before;
  if (autocompleteMode === "slash") {
    replacedBefore = insertText;
  } else if (autocompleteMode === "at") {
    replacedBefore = before.replace(/@[^\s]*$/, insertText);
  }
  draftText = replacedBefore + after;
  autocompleteMode = undefined;
  saveDraft();
  render();
  const nextInput = document.getElementById("oc-prompt-input") as HTMLTextAreaElement | null;
  if (nextInput) {
    nextInput.focus();
    nextInput.setSelectionRange(replacedBefore.length, replacedBefore.length);
  }
}

function wireDomHandlers(): void {
  const promptInput = document.getElementById("oc-prompt-input") as HTMLTextAreaElement | null;
  if (promptInput) {
    promptInput.addEventListener("input", () => {
      draftText = promptInput.value;
      saveDraft();
      updateAutocompleteFromText(draftText, promptInput.selectionStart);
      if (autocompleteMode) {
        render();
      }
    });
    promptInput.addEventListener("keydown", (event) => {
      if (autocompleteMode && currentState) {
        const items = getAutocompleteItems(currentState);
        if (items.length > 0) {
          if (event.key === "ArrowDown") {
            event.preventDefault();
            autocompleteIndex = (autocompleteIndex + 1) % items.length;
            render();
            return;
          }
          if (event.key === "ArrowUp") {
            event.preventDefault();
            autocompleteIndex = (autocompleteIndex - 1 + items.length) % items.length;
            render();
            return;
          }
          if (event.key === "Tab" || (event.key === "Enter" && !event.shiftKey)) {
            event.preventDefault();
            const chosen = items[autocompleteIndex];
            if (chosen) {
              applyAutocomplete(chosen.insert);
            }
            return;
          }
        }
        if (event.key === "Escape") {
          event.preventDefault();
          autocompleteMode = undefined;
          render();
          return;
        }
      }

      if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
        event.preventDefault();
        handleSend();
      } else if (event.key === "Escape") {
        const isBusy =
          currentState?.sessionStatus.type === "busy" || currentState?.sessionStatus.type === "retry";
        if (isBusy) {
          event.preventDefault();
          post({ type: "interruptSession" });
        }
      }
    });
  }

  const sessionSelect = document.getElementById("oc-session-select") as HTMLSelectElement | null;
  sessionSelect?.addEventListener("change", () => {
    if (sessionSelect.value) {
      post({ type: "selectSession", sessionId: sessionSelect.value });
    }
  });

  const agentSelect = document.getElementById("oc-agent-select") as HTMLSelectElement | null;
  agentSelect?.addEventListener("change", () => {
    if (agentSelect.value) {
      post({ type: "switchAgent", agentId: agentSelect.value });
    }
  });

  const modelSelect = document.getElementById("oc-model-select") as HTMLSelectElement | null;
  modelSelect?.addEventListener("change", () => {
    const parsed = parseModelKey(modelSelect.value);
    if (parsed) {
      post({ type: "switchModel", model: parsed });
    }
  });

  const includeCheck = document.getElementById("oc-include-file") as HTMLInputElement | null;
  includeCheck?.addEventListener("change", () => {
    includeActiveFile = includeCheck.checked;
    saveDraft();
  });

  root.querySelectorAll<HTMLDetailsElement>("[data-tool-key]").forEach((details) => {
    details.addEventListener("toggle", () => {
      const key = details.dataset["toolKey"];
      if (!key) {
        return;
      }
      if (details.open) {
        expandedTools.add(key);
      } else {
        expandedTools.delete(key);
      }
    });
  });

  root.querySelectorAll<HTMLDetailsElement>("[data-reasoning-key]").forEach((details) => {
    details.addEventListener("toggle", () => {
      const key = details.dataset["reasoningKey"];
      if (!key) {
        return;
      }
      if (details.open) {
        expandedReasoning.add(key);
      } else {
        expandedReasoning.delete(key);
      }
    });
  });

  root.querySelectorAll<HTMLInputElement | HTMLSelectElement>("[data-form-id]").forEach((el) => {
    el.addEventListener("change", () => {
      const formId = el.dataset["formId"];
      const key = el.dataset["fieldKey"];
      const type = el.dataset["fieldType"];
      if (!formId || !key) {
        return;
      }
      const current = formValues.get(formId) ?? {};
      if (type === "boolean") {
        current[key] = (el as HTMLInputElement).checked;
      } else if (type === "multiselect") {
        const list = Array.isArray(current[key]) ? [...(current[key] as string[])] : [];
        const inputEl = el as HTMLInputElement;
        if (inputEl.checked && !list.includes(inputEl.value)) {
          list.push(inputEl.value);
        } else if (!inputEl.checked) {
          current[key] = list.filter((item) => item !== inputEl.value);
          formValues.set(formId, current);
          return;
        }
        current[key] = list;
      } else if (type === "number" || type === "integer") {
        const num = Number(el.value);
        current[key] = Number.isFinite(num) ? num : el.value;
      } else {
        current[key] = el.value;
      }
      formValues.set(formId, current);
    });
  });
}

root.addEventListener("click", (event) => {
  const target = event.target as HTMLElement | null;
  if (!target) {
    return;
  }

  const actionEl = target.closest<HTMLElement>("[data-action]");
  if (actionEl) {
    const action = actionEl.dataset["action"];
    if (action === "connect") {
      actionBannerError = undefined;
      post({ type: "connect" });
    } else if (action === "new-session") {
      post({ type: "createSession" });
    } else if (action === "fork-session" && currentState?.activeSessionId) {
      post({ type: "forkSession", sessionId: currentState.activeSessionId });
    } else if (action === "delete-session" && currentState?.activeSessionId) {
      post({ type: "deleteSession", sessionId: currentState.activeSessionId });
    } else if (action === "open-panel") {
      post({ type: "openEditorPanel" });
    } else if (action === "open-terminal") {
      post({ type: "openTerminal" });
    } else if (action === "open-settings") {
      post({ type: "openSettings" });
    } else if (action === "attach-current") {
      post({ type: "attachCurrentFile" });
    } else if (action === "send") {
      handleSend();
    } else if (action === "interrupt") {
      post({ type: "interruptSession" });
    }
    return;
  }

  const tabEl = target.closest<HTMLElement>("[data-tab]");
  if (tabEl) {
    const tab = tabEl.dataset["tab"];
    if (tab === "chat" || tab === "changes") {
      activeTab = tab;
      if (tab === "changes") {
        post({ type: "refreshDiffs" });
      }
      render();
    }
    return;
  }

  const quickEl = target.closest<HTMLElement>("[data-quick-prompt]");
  if (quickEl?.dataset["quickPrompt"]) {
    draftText = quickEl.dataset["quickPrompt"];
    saveDraft();
    handleSend();
    return;
  }

  const acEl = target.closest<HTMLElement>("[data-ac-insert]");
  if (acEl?.dataset["acInsert"]) {
    applyAutocomplete(acEl.dataset["acInsert"]);
    return;
  }

  const permEl = target.closest<HTMLElement>("[data-perm-reply]");
  if (permEl?.dataset["permReply"] && permEl.dataset["decision"]) {
    const decision = permEl.dataset["decision"];
    if (decision === "once" || decision === "always" || decision === "reject") {
      post({
        type: "replyPermission",
        requestId: permEl.dataset["permReply"],
        decision,
      });
    }
    return;
  }

  const formSubmitEl = target.closest<HTMLElement>("[data-form-submit]");
  if (formSubmitEl?.dataset["formSubmit"]) {
    const formId = formSubmitEl.dataset["formSubmit"];
    const answer = formValues.get(formId) ?? {};
    post({ type: "replyForm", formId, answer });
    return;
  }

  const formCancelEl = target.closest<HTMLElement>("[data-form-cancel]");
  if (formCancelEl?.dataset["formCancel"]) {
    post({ type: "cancelForm", formId: formCancelEl.dataset["formCancel"] });
    return;
  }

  const diffEl = target.closest<HTMLElement>("[data-diff-idx]");
  if (diffEl?.dataset["diffIdx"] && currentState) {
    const diff = currentState.diffs[Number(diffEl.dataset["diffIdx"])];
    if (diff) {
      post({ type: "openDiff", file: diff.file, patch: diff.patch, status: diff.status });
    }
    return;
  }

  const copyEl = target.closest<HTMLElement>("[data-copy-code]");
  if (copyEl?.dataset["copyCode"]) {
    void navigator.clipboard?.writeText(copyEl.dataset["copyCode"]);
    copyEl.textContent = "Copied";
    setTimeout(() => {
      copyEl.textContent = "Copy";
    }, 1200);
    return;
  }

  const fileRefEl = target.closest<HTMLElement>("[data-open-file]");
  if (fileRefEl?.dataset["openFile"]) {
    const lineNum = fileRefEl.dataset["line"] ? Number(fileRefEl.dataset["line"]) : undefined;
    post({
      type: "openFile",
      filePath: fileRefEl.dataset["openFile"],
      ...(lineNum !== undefined && Number.isFinite(lineNum) ? { line: lineNum } : {}),
    });
    return;
  }

  const extEl = target.closest<HTMLElement>("[data-external-url]");
  if (extEl?.dataset["externalUrl"]) {
    event.preventDefault();
    post({ type: "openExternalUrl", url: extEl.dataset["externalUrl"] });
  }
});

window.addEventListener("message", (event: MessageEvent<ExtensionToWebviewMessage>) => {
  const message = event.data;
  if (message.type === "state") {
    currentState = message.state;
    if (message.state.connection.phase === "connected") {
      actionBannerError = undefined;
    }
    render();
  } else if (message.type === "insertMention") {
    const prefix = draftText.length > 0 && !/\s$/.test(draftText) ? " " : "";
    draftText = `${draftText}${prefix}${message.mention} `;
    saveDraft();
    render();
    const input = document.getElementById("oc-prompt-input") as HTMLTextAreaElement | null;
    input?.focus();
  } else if (message.type === "focusComposer") {
    const input = document.getElementById("oc-prompt-input") as HTMLTextAreaElement | null;
    input?.focus();
  } else if (message.type === "fileSearchResults") {
    if (autocompleteMode === "at" && message.query === autocompleteQuery) {
      fileSearchResults = message.files;
      render();
    }
  } else if (message.type === "actionError") {
    actionBannerError = message.message;
    render();
  }
});

post({ type: "ready" });
render();
