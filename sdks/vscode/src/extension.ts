import * as vscode from "vscode";
import { DIFF_SCHEME, OpenCodeController, getActiveEditorContext, readSettings } from "./controller.js";
import { buildWebviewHtml } from "./webviewHtml.js";

const TERMINAL_NAME = "opencode";
const CHAT_VIEW_ID = "opencode.chatView";

let activeController: OpenCodeController | undefined;

export function deactivate(): void {
  activeController?.dispose();
  activeController = undefined;
}

export function activate(context: vscode.ExtensionContext): void {
  const controller = new OpenCodeController();
  activeController = controller;

  let sidebarView: vscode.WebviewView | undefined;
  let editorPanel: vscode.WebviewPanel | undefined;

  const viewProvider: vscode.WebviewViewProvider = {
    resolveWebviewView(webviewView) {
      sidebarView = webviewView;
      webviewView.webview.options = {
        enableScripts: true,
        localResourceRoots: [vscode.Uri.joinPath(context.extensionUri, "dist")],
      };
      webviewView.webview.html = buildWebviewHtml(webviewView.webview, context.extensionUri);
      const binding = controller.attachWebview(webviewView.webview);
      webviewView.onDidDispose(() => {
        binding.dispose();
        if (sidebarView === webviewView) {
          sidebarView = undefined;
        }
      });
    },
  };

  async function openSidebar(): Promise<void> {
    await vscode.commands.executeCommand(`${CHAT_VIEW_ID}.focus`);
    controller.postToAll({ type: "focusComposer" });
  }

  async function openEditorPanel(): Promise<void> {
    if (editorPanel) {
      editorPanel.reveal(vscode.ViewColumn.Beside, false);
      controller.postToAll({ type: "focusComposer" });
      return;
    }

    const panel = vscode.window.createWebviewPanel(
      "opencode.editorPanel",
      "OpenCode",
      { viewColumn: vscode.ViewColumn.Beside, preserveFocus: false },
      {
        enableScripts: true,
        retainContextWhenHidden: true,
        localResourceRoots: [vscode.Uri.joinPath(context.extensionUri, "dist")],
      },
    );

    panel.iconPath = {
      light: vscode.Uri.file(context.asAbsolutePath("images/button-dark.svg")),
      dark: vscode.Uri.file(context.asAbsolutePath("images/button-light.svg")),
    };
    panel.webview.html = buildWebviewHtml(panel.webview, context.extensionUri);
    const binding = controller.attachWebview(panel.webview);
    editorPanel = panel;

    panel.onDidDispose(() => {
      binding.dispose();
      if (editorPanel === panel) {
        editorPanel = undefined;
      }
    });
  }

  function buildTerminalCommand(): string {
    const settings = readSettings();
    const binary = settings.binaryPath.trim() || "opencode";
    const quotedBinary = /\s/.test(binary) ? `"${binary}"` : binary;
    if (settings.serverMode === "external" && settings.serverUrl.trim()) {
      const serverUrl = settings.serverUrl.trim();
      return `${quotedBinary} --server "${serverUrl}"`;
    }
    return quotedBinary;
  }

  async function createNewTerminal(): Promise<void> {
    const settings = readSettings();
    const env: Record<string, string> = {
      OPENCODE_CALLER: "vscode",
    };
    if (settings.serverMode === "external" && settings.serverPassword.trim()) {
      env["OPENCODE_PASSWORD"] = settings.serverPassword.trim();
    }

    const terminal = vscode.window.createTerminal({
      name: TERMINAL_NAME,
      iconPath: {
        light: vscode.Uri.file(context.asAbsolutePath("images/button-dark.svg")),
        dark: vscode.Uri.file(context.asAbsolutePath("images/button-light.svg")),
      },
      location: {
        viewColumn: vscode.ViewColumn.Beside,
        preserveFocus: false,
      },
      env,
    });

    terminal.show();
    terminal.sendText(buildTerminalCommand());
  }

  async function openOrFocusTerminal(): Promise<void> {
    const existingTerminal = vscode.window.terminals.find((t) => t.name === TERMINAL_NAME);
    if (existingTerminal) {
      existingTerminal.show();
      return;
    }
    await createNewTerminal();
  }

  controller.setUiCallbacks({
    openPanel: openEditorPanel,
    openTerminal: openOrFocusTerminal,
  });

  async function openPreferredSurface(): Promise<void> {
    const settings = readSettings();
    if (settings.serverMode === "terminal" || settings.defaultTarget === "terminal") {
      await openOrFocusTerminal();
      return;
    }
    if (settings.defaultTarget === "panel") {
      await openEditorPanel();
      return;
    }
    await openSidebar();
  }

  async function sendFileMention(preferPanel: boolean): Promise<void> {
    const ctx = getActiveEditorContext(true);
    const fileRef = ctx.activeFile?.mention;
    if (!fileRef) {
      return;
    }

    const activeTerminal = vscode.window.activeTerminal;
    if (!preferPanel && activeTerminal && activeTerminal.name === TERMINAL_NAME) {
      activeTerminal.sendText(fileRef, false);
      activeTerminal.show();
      return;
    }

    const settings = readSettings();
    if (settings.serverMode === "terminal" || (!sidebarView && !editorPanel && settings.defaultTarget === "terminal")) {
      const existingTerminal = vscode.window.terminals.find((t) => t.name === TERMINAL_NAME);
      if (existingTerminal) {
        existingTerminal.sendText(fileRef, false);
        existingTerminal.show();
      }
      return;
    }

    if (!sidebarView && !editorPanel) {
      await openPreferredSurface();
    } else if (editorPanel) {
      editorPanel.reveal(editorPanel.viewColumn, false);
    } else {
      await openSidebar();
    }
    controller.postToAll({ type: "insertMention", mention: fileRef });
  }

  async function selectServerInteractive(): Promise<void> {
    const settings = readSettings();
    const pick = await vscode.window.showQuickPick(
      [
        {
          label: "$(server-environment) Auto-discover Local OpenCode Service",
          description: settings.serverMode === "auto" ? "Active" : "",
          action: "auto" as const,
        },
        {
          label: "$(globe) Connect to External / Container Server URL",
          description: settings.serverMode === "external" ? settings.serverUrl : "",
          action: "external" as const,
        },
        {
          label: "$(terminal) Terminal Mode (Integrated CLI)",
          description: settings.serverMode === "terminal" ? "Active" : "",
          action: "terminal" as const,
        },
        {
          label: "$(sync) Reconnect Now",
          description: "Re-probe service and refresh sessions",
          action: "reconnect" as const,
        },
        {
          label: "$(gear) Open OpenCode Settings",
          description: "Configure binaryPath, serverUrl, agents, models",
          action: "settings" as const,
        },
      ],
      { placeHolder: "Choose how OpenCode connects to its backend service" },
    );

    if (!pick) {
      return;
    }

    const cfg = vscode.workspace.getConfiguration("opencode");
    if (pick.action === "auto" || pick.action === "terminal") {
      await cfg.update("serverMode", pick.action, vscode.ConfigurationTarget.Global);
      await controller.connect(true);
    } else if (pick.action === "external") {
      const url = await vscode.window.showInputBox({
        prompt: "Enter the running OpenCode server URL (e.g. http://127.0.0.1:49374)",
        value: settings.serverUrl || "http://127.0.0.1:49374",
      });
      if (!url) {
        return;
      }
      await cfg.update("serverMode", "external", vscode.ConfigurationTarget.Global);
      await cfg.update("serverUrl", url.trim(), vscode.ConfigurationTarget.Global);
      await controller.connect(true);
    } else if (pick.action === "reconnect") {
      await controller.connect(true);
    } else if (pick.action === "settings") {
      await vscode.commands.executeCommand("workbench.action.openSettings", "@ext:sst-dev.opencode");
    }
  }

  context.subscriptions.push(
    controller,
    vscode.workspace.registerTextDocumentContentProvider(DIFF_SCHEME, controller.diffProvider),
    vscode.window.registerWebviewViewProvider(CHAT_VIEW_ID, viewProvider, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.commands.registerCommand("opencode.openPanel", openEditorPanel),
    vscode.commands.registerCommand("opencode.openSidebar", openPreferredSurface),
    vscode.commands.registerCommand("opencode.newSession", async () => {
      await openPreferredSurface();
      await controller.createNewSession();
    }),
    vscode.commands.registerCommand("opencode.interruptSession", async () => {
      await controller.interruptActiveSession();
    }),
    vscode.commands.registerCommand("opencode.sendSelection", async () => {
      await sendFileMention(true);
    }),
    vscode.commands.registerCommand("opencode.selectServer", selectServerInteractive),
    vscode.commands.registerCommand("opencode.openSettings", async () => {
      await vscode.commands.executeCommand("workbench.action.openSettings", "@ext:sst-dev.opencode");
    }),
    vscode.commands.registerCommand("opencode.openTerminal", openOrFocusTerminal),
    vscode.commands.registerCommand("opencode.openNewTerminal", createNewTerminal),
    vscode.commands.registerCommand("opencode.addFilepathToTerminal", async () => {
      await sendFileMention(false);
    }),
    vscode.window.onDidChangeActiveTextEditor(() => controller.refreshEditorContext()),
    vscode.window.onDidChangeTextEditorSelection(() => controller.refreshEditorContext()),
    vscode.workspace.onDidChangeWorkspaceFolders(() => {
      controller.refreshEditorContext();
      void controller.connect(true);
    }),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration("opencode")) {
        controller.refreshEditorContext();
        void controller.connect(true);
      }
    }),
  );

  void controller.connect();
}
