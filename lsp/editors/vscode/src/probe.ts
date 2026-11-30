import * as path from 'node:path';
import * as vscode from 'vscode';
import { probeReport } from './pure/probeView';
import { parseProbeResult } from './pure/protocol';
import { describeRequestError, isCancellation } from './pure/requestErrors';
import { activeLpDocument, lpRequest } from './views/lpClient';

async function probe(): Promise<void> {
  const document = activeLpDocument();
  if (document === undefined) {
    return;
  }
  try {
    const raw = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title: `Probing ${path.basename(document.uri.path)}`, cancellable: true },
      (_progress, token) => lpRequest('lp/probe', { textDocument: { uri: document.uri.toString() } }, token),
    );
    const result = parseProbeResult(raw);
    if (result === undefined) {
      throw new Error('The server returned an unreadable probe.');
    }
    const report = await vscode.workspace.openTextDocument({
      language: 'markdown',
      content: probeReport(path.basename(document.uri.path), result),
    });
    await vscode.window.showTextDocument(report, { preview: true, viewColumn: vscode.ViewColumn.Beside });
  } catch (error) {
    if (!isCancellation(error)) {
      void vscode.window.showWarningMessage(`LP: ${error instanceof Error && !('code' in error) ? error.message : describeRequestError(error)}`);
    }
  }
}

/** Registers `lp.probe`. Its `enablement` in package.json hides it until the server advertises `lp/probe`. */
export function registerProbe(context: vscode.ExtensionContext): void {
  context.subscriptions.push(vscode.commands.registerCommand('lp.probe', probe));
}
