import { randomBytes } from "node:crypto";
import * as vscode from "vscode";

export function createNonce(): string {
  return randomBytes(16).toString("hex");
}

export function buildWebviewHtml(webview: vscode.Webview, extensionUri: vscode.Uri): string {
  const scriptUri = webview.asWebviewUri(vscode.Uri.joinPath(extensionUri, "dist", "webview.js"));
  const nonce = createNonce();
  const csp = [
    "default-src 'none'",
    `style-src ${webview.cspSource} 'nonce-${nonce}'`,
    `script-src 'nonce-${nonce}'`,
    `img-src ${webview.cspSource} data:`,
    "font-src 'none'",
  ].join("; ");

  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta http-equiv="Content-Security-Policy" content="${csp}" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>OpenCode</title>
  <style nonce="${nonce}">
    :root {
      color-scheme: light dark;
      --oc-radius: 6px;
      --oc-border: var(--vscode-panel-border, rgba(128, 128, 128, 0.25));
      --oc-surface: var(--vscode-editorWidget-background, var(--vscode-sideBar-background));
      --oc-surface-alt: var(--vscode-textBlockQuote-background, rgba(128, 128, 128, 0.08));
      --oc-muted: var(--vscode-descriptionForeground);
      --oc-accent: var(--vscode-button-background);
      --oc-accent-fg: var(--vscode-button-foreground);
      --oc-danger: var(--vscode-errorForeground, #f14c4c);
      --oc-warn: var(--vscode-editorWarning-foreground, #cca700);
      --oc-ok: var(--vscode-testing-iconPassed, #73c991);
    }

    * {
      box-sizing: border-box;
    }

    html, body {
      margin: 0;
      padding: 0;
      height: 100%;
      width: 100%;
      overflow: hidden;
      background: var(--vscode-sideBar-background, var(--vscode-editor-background));
      color: var(--vscode-foreground);
      font-family: var(--vscode-font-family);
      font-size: var(--vscode-font-size, 13px);
      line-height: 1.45;
    }

    #app {
      display: flex;
      flex-direction: column;
      height: 100%;
      width: 100%;
    }

    .oc-header {
      display: flex;
      flex-direction: column;
      gap: 6px;
      padding: 8px 10px;
      border-bottom: 1px solid var(--oc-border);
      background: var(--vscode-sideBarSectionHeader-background, transparent);
      flex-shrink: 0;
    }

    .oc-header-row {
      display: flex;
      align-items: center;
      gap: 6px;
      justify-content: space-between;
      min-width: 0;
    }

    .oc-brand {
      display: flex;
      align-items: center;
      gap: 6px;
      font-weight: 600;
      min-width: 0;
    }

    .oc-status-dot {
      width: 8px;
      height: 8px;
      border-radius: 50%;
      flex-shrink: 0;
      background: var(--oc-muted);
    }
    .oc-status-dot.connected { background: var(--oc-ok); }
    .oc-status-dot.connecting { background: var(--oc-warn); }
    .oc-status-dot.error { background: var(--oc-danger); }

    .oc-header-actions {
      display: flex;
      align-items: center;
      gap: 4px;
      flex-shrink: 0;
    }

    .oc-icon-btn, .oc-btn {
      background: transparent;
      color: var(--vscode-foreground);
      border: 1px solid var(--oc-border);
      border-radius: 4px;
      padding: 3px 7px;
      font-size: 11px;
      font-family: inherit;
      cursor: pointer;
      display: inline-flex;
      align-items: center;
      gap: 4px;
      white-space: nowrap;
    }
    .oc-icon-btn:hover, .oc-btn:hover {
      background: var(--vscode-toolbar-hoverBackground, rgba(128, 128, 128, 0.16));
    }
    .oc-btn.primary {
      background: var(--oc-accent);
      color: var(--oc-accent-fg);
      border-color: transparent;
    }
    .oc-btn.primary:hover {
      background: var(--vscode-button-hoverBackground, var(--oc-accent));
    }
    .oc-btn.danger {
      color: var(--oc-danger);
      border-color: var(--oc-danger);
    }
    .oc-btn:disabled {
      opacity: 0.5;
      cursor: default;
    }

    .oc-session-row {
      display: flex;
      align-items: center;
      gap: 4px;
      min-width: 0;
    }

    .oc-select {
      background: var(--vscode-dropdown-background, var(--vscode-input-background));
      color: var(--vscode-dropdown-foreground, var(--vscode-input-foreground));
      border: 1px solid var(--vscode-dropdown-border, var(--oc-border));
      border-radius: 4px;
      padding: 3px 6px;
      font-size: 12px;
      font-family: inherit;
      min-width: 0;
      max-width: 100%;
    }
    .oc-session-select {
      flex: 1;
    }

    .oc-tabs {
      display: flex;
      gap: 4px;
      padding: 4px 10px;
      border-bottom: 1px solid var(--oc-border);
      flex-shrink: 0;
    }
    .oc-tab {
      background: transparent;
      border: none;
      color: var(--oc-muted);
      padding: 4px 8px;
      font-size: 12px;
      cursor: pointer;
      border-bottom: 2px solid transparent;
      font-family: inherit;
    }
    .oc-tab.active {
      color: var(--vscode-foreground);
      border-bottom-color: var(--vscode-focusBorder, var(--oc-accent));
      font-weight: 600;
    }

    .oc-banner {
      padding: 8px 10px;
      font-size: 12px;
      border-bottom: 1px solid var(--oc-border);
      background: var(--vscode-inputValidation-errorBackground, rgba(241, 76, 76, 0.12));
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      flex-shrink: 0;
    }
    .oc-banner.info {
      background: var(--vscode-inputValidation-infoBackground, rgba(0, 122, 204, 0.12));
    }

    .oc-main {
      flex: 1;
      overflow-y: auto;
      padding: 10px;
      display: flex;
      flex-direction: column;
      gap: 10px;
    }

    .oc-empty {
      margin: auto 0;
      padding: 16px 12px;
      border: 1px dashed var(--oc-border);
      border-radius: var(--oc-radius);
      display: flex;
      flex-direction: column;
      gap: 10px;
    }
    .oc-empty h3 {
      margin: 0;
      font-size: 14px;
    }
    .oc-empty p {
      margin: 0;
      color: var(--oc-muted);
      font-size: 12px;
    }
    .oc-quick-prompts {
      display: flex;
      flex-wrap: wrap;
      gap: 6px;
    }

    .oc-msg {
      display: flex;
      flex-direction: column;
      gap: 6px;
      padding: 8px 10px;
      border-radius: var(--oc-radius);
      border: 1px solid var(--oc-border);
      background: var(--oc-surface);
      word-break: break-word;
    }
    .oc-msg.user {
      background: var(--vscode-input-background);
      border-color: var(--vscode-focusBorder, var(--oc-border));
    }
    .oc-msg-role {
      font-size: 11px;
      font-weight: 600;
      color: var(--oc-muted);
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 6px;
    }

    .oc-msg-body p {
      margin: 0 0 6px 0;
    }
    .oc-msg-body p:last-child {
      margin-bottom: 0;
    }
    .oc-h1, .oc-h2, .oc-h3, .oc-h4, .oc-h5, .oc-h6 {
      margin: 8px 0 4px 0;
      font-size: 13px;
    }
    .oc-h1 { font-size: 15px; }
    .oc-h2 { font-size: 14px; }
    .oc-list {
      margin: 4px 0;
      padding-left: 18px;
    }
    .oc-quote {
      margin: 4px 0;
      padding: 4px 8px;
      border-left: 3px solid var(--vscode-textBlockQuote-border, var(--oc-accent));
      background: var(--oc-surface-alt);
    }
    .oc-hr {
      border: none;
      border-top: 1px solid var(--oc-border);
      margin: 6px 0;
    }
    .oc-inline-code {
      font-family: var(--vscode-editor-font-family, monospace);
      font-size: 0.92em;
      background: var(--oc-surface-alt);
      padding: 1px 4px;
      border-radius: 3px;
    }
    .oc-code-block {
      border: 1px solid var(--oc-border);
      border-radius: 4px;
      margin: 6px 0;
      overflow: hidden;
      background: var(--vscode-editor-background);
    }
    .oc-code-header {
      display: flex;
      justify-content: space-between;
      align-items: center;
      padding: 3px 8px;
      background: var(--oc-surface-alt);
      border-bottom: 1px solid var(--oc-border);
      font-size: 11px;
    }
    .oc-code-lang {
      color: var(--oc-muted);
      font-family: var(--vscode-editor-font-family, monospace);
    }
    .oc-copy-btn {
      background: transparent;
      border: 1px solid var(--oc-border);
      color: var(--vscode-foreground);
      border-radius: 3px;
      font-size: 10px;
      padding: 1px 6px;
      cursor: pointer;
    }
    .oc-code-block pre {
      margin: 0;
      padding: 8px;
      overflow-x: auto;
      font-family: var(--vscode-editor-font-family, monospace);
      font-size: 12px;
      line-height: 1.4;
    }
    .oc-file-ref {
      background: var(--vscode-badge-background, rgba(128, 128, 128, 0.2));
      color: var(--vscode-textLink-foreground, var(--vscode-badge-foreground));
      border: none;
      border-radius: 3px;
      padding: 0 5px;
      font-size: 11px;
      font-family: var(--vscode-editor-font-family, monospace);
      cursor: pointer;
    }
    .oc-file-ref:hover {
      text-decoration: underline;
    }
    .oc-link {
      color: var(--vscode-textLink-foreground);
      text-decoration: underline;
      cursor: pointer;
    }

    .oc-details {
      border: 1px solid var(--oc-border);
      border-radius: 4px;
      background: var(--oc-surface-alt);
      font-size: 12px;
    }
    .oc-details-summary {
      padding: 5px 8px;
      cursor: pointer;
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 6px;
      user-select: none;
    }
    .oc-details-body {
      padding: 6px 8px;
      border-top: 1px solid var(--oc-border);
      font-family: var(--vscode-editor-font-family, monospace);
      font-size: 11px;
      white-space: pre-wrap;
      max-height: 220px;
      overflow: auto;
    }
    .oc-pill {
      font-size: 10px;
      padding: 1px 5px;
      border-radius: 10px;
      border: 1px solid var(--oc-border);
      color: var(--oc-muted);
    }
    .oc-pill.running, .oc-pill.streaming { color: var(--oc-warn); border-color: var(--oc-warn); }
    .oc-pill.completed { color: var(--oc-ok); border-color: var(--oc-ok); }
    .oc-pill.error { color: var(--oc-danger); border-color: var(--oc-danger); }

    .oc-msg-meta {
      font-size: 11px;
      color: var(--oc-muted);
      display: flex;
      flex-wrap: wrap;
      gap: 8px;
    }

    .oc-divider {
      text-align: center;
      font-size: 11px;
      color: var(--oc-muted);
      padding: 4px 0;
      border-top: 1px dashed var(--oc-border);
      border-bottom: 1px dashed var(--oc-border);
    }

    .oc-pending-tray {
      display: flex;
      flex-direction: column;
      gap: 8px;
      padding: 8px 10px;
      border-top: 1px solid var(--oc-border);
      background: var(--vscode-editorWidget-background, var(--oc-surface));
      max-height: 42vh;
      overflow-y: auto;
      flex-shrink: 0;
    }
    .oc-action-card {
      border: 1px solid var(--vscode-focusBorder, var(--oc-warn));
      border-radius: var(--oc-radius);
      padding: 8px 10px;
      display: flex;
      flex-direction: column;
      gap: 8px;
      background: var(--oc-surface-alt);
    }
    .oc-action-title {
      font-weight: 600;
      font-size: 12px;
    }
    .oc-action-buttons {
      display: flex;
      flex-wrap: wrap;
      gap: 6px;
    }
    .oc-form-field {
      display: flex;
      flex-direction: column;
      gap: 4px;
    }
    .oc-form-field label {
      font-size: 12px;
      font-weight: 500;
    }
    .oc-input {
      background: var(--vscode-input-background);
      color: var(--vscode-input-foreground);
      border: 1px solid var(--vscode-input-border, var(--oc-border));
      border-radius: 4px;
      padding: 4px 6px;
      font-family: inherit;
      font-size: 12px;
      width: 100%;
    }

    .oc-composer {
      border-top: 1px solid var(--oc-border);
      padding: 8px 10px;
      display: flex;
      flex-direction: column;
      gap: 6px;
      position: relative;
      flex-shrink: 0;
      background: var(--vscode-sideBar-background, var(--vscode-editor-background));
    }
    .oc-context-row {
      display: flex;
      align-items: center;
      flex-wrap: wrap;
      gap: 6px;
      font-size: 11px;
    }
    .oc-context-chip {
      display: inline-flex;
      align-items: center;
      gap: 4px;
      padding: 2px 6px;
      border-radius: 4px;
      background: var(--vscode-badge-background);
      color: var(--vscode-badge-foreground);
      font-size: 11px;
    }
    .oc-textarea {
      width: 100%;
      min-height: 54px;
      max-height: 180px;
      resize: vertical;
      background: var(--vscode-input-background);
      color: var(--vscode-input-foreground);
      border: 1px solid var(--vscode-input-border, var(--oc-border));
      border-radius: var(--oc-radius);
      padding: 6px 8px;
      font-family: inherit;
      font-size: 13px;
      line-height: 1.4;
    }
    .oc-textarea:focus {
      outline: 1px solid var(--vscode-focusBorder);
    }
    .oc-controls-row {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 6px;
      flex-wrap: wrap;
    }
    .oc-selectors {
      display: flex;
      align-items: center;
      gap: 4px;
      flex: 1;
      min-width: 0;
    }
    .oc-selectors select {
      max-width: 140px;
    }

    .oc-autocomplete {
      position: absolute;
      bottom: calc(100% - 4px);
      left: 10px;
      right: 10px;
      max-height: 180px;
      overflow-y: auto;
      background: var(--vscode-editorSuggestWidget-background, var(--vscode-editorWidget-background));
      border: 1px solid var(--vscode-editorSuggestWidget-border, var(--oc-border));
      border-radius: var(--oc-radius);
      box-shadow: 0 4px 12px rgba(0, 0, 0, 0.25);
      z-index: 20;
      display: flex;
      flex-direction: column;
    }
    .oc-ac-item {
      padding: 5px 8px;
      background: transparent;
      border: none;
      color: var(--vscode-foreground);
      text-align: left;
      font-family: inherit;
      font-size: 12px;
      cursor: pointer;
      display: flex;
      justify-content: space-between;
      gap: 8px;
    }
    .oc-ac-item:hover, .oc-ac-item.selected {
      background: var(--vscode-list-activeSelectionBackground, rgba(128, 128, 128, 0.2));
      color: var(--vscode-list-activeSelectionForeground, var(--vscode-foreground));
    }

    .oc-diff-list {
      display: flex;
      flex-direction: column;
      gap: 6px;
    }
    .oc-diff-item {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      padding: 7px 9px;
      border: 1px solid var(--oc-border);
      border-radius: 4px;
      background: var(--oc-surface);
      cursor: pointer;
      font-family: var(--vscode-editor-font-family, monospace);
      font-size: 12px;
      text-align: left;
      width: 100%;
      color: var(--vscode-foreground);
    }
    .oc-diff-item:hover {
      border-color: var(--vscode-focusBorder);
    }
    .oc-diff-stats {
      display: flex;
      gap: 6px;
      font-size: 11px;
      flex-shrink: 0;
    }
    .oc-add { color: var(--oc-ok); }
    .oc-del { color: var(--oc-danger); }
  </style>
</head>
<body>
  <div id="app"></div>
  <script nonce="${nonce}" src="${scriptUri}"></script>
</body>
</html>`;
}
