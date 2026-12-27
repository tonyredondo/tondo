// Tondo in VS Code: its language server, debugger, tests, tasks and tools
// for agents, all served by the `tondo` executable.

import * as vscode from 'vscode';
import { Executable, LanguageClient, LanguageClientOptions } from 'vscode-languageclient/node';
import { removeTemporaryFiles } from './binary';
import { exec } from './cli';
import { registerDebugging } from './debugging';
import { registerLive } from './live';
import { registerModules } from './modules';
import { registerObserving } from './observe';
import { registerProject } from './project';
import { registerRefactors } from './refactors';
import { registerOptimizations } from './optimizations';
import { languageServer, toolServer } from './process';
import { ShowProfile, registerProfiles } from './profiles';
import { registerStatus, untrustedStatus } from './status';
import { registerTasks } from './tasks';
import { incompatible } from './report';
import { Served } from './report';
import { registerTesting } from './testing';

let client: LanguageClient | undefined;
/** Takes the tests the language server sends. */
let onTests: (params: Served) => void = () => undefined;

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  const output = vscode.window.createOutputChannel('Tondo', { log: true });
  context.subscriptions.push(output);
  // A saved profile may be what brings the extension here: its page says
  // that it waits for trust too.
  const showProfile = registerProfiles(context, output);
  if (vscode.workspace.isTrusted) {
    return start(context, output, showProfile);
  }
  // In a folder that is not trusted there are the colours, the snippets
  // and the icons, which VS Code reads by itself, and no process runs
  // (process.ts). Trust starts the rest in this window.
  const status = untrustedStatus();
  context.subscriptions.push(
    status,
    vscode.workspace.onDidGrantWorkspaceTrust(() => {
      status.dispose();
      start(context, output, showProfile).catch((error: Error) => void vscode.window.showErrorMessage(`Tondo did not start: ${error.message}`));
    }),
  );
}

/** All the extension does that runs `tondo`, once the folder is trusted. */
async function start(context: vscode.ExtensionContext, output: vscode.LogOutputChannel, showProfile: ShowProfile): Promise<void> {
  void checkVersion();
  registerStatus(context, output);
  registerOptimizations(context, output);
  onTests = registerTesting(context, output, showProfile);
  // Before the language server starts, so that a `tondo.path` fixed after
  // it failed to start starts it.
  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration('tondo.path')) {
        void checkVersion();
        void restartClient(output);
      }
    }),
  );
  await startClient(output);
  registerDebugging(context);
  registerRefactors(context);
  registerLive(context, output);
  registerModules(context);
  registerObserving(context, output);
  registerProject(context);
  void vscode.commands.executeCommand('setContext', 'tondo.active', true);
  registerTasks(context);
  // The tools of `tondo mcp`, for VS Code's agents.
  context.subscriptions.push(
    vscode.lm.registerMcpServerDefinitionProvider('tondo', {
      provideMcpServerDefinitions: () => {
        try {
          return [toolServer()];
        } catch {
          return [];
        }
      },
    }),
    vscode.commands.registerCommand('tondo.restartLanguageServer', () => restartClient(output)),
    // What a code lens of references or implementations opens.
    vscode.commands.registerCommand('tondo.showReferences', (uri: string, at: Point, places: Place[]) =>
      vscode.commands.executeCommand(
        'editor.action.showReferences',
        vscode.Uri.parse(uri),
        new vscode.Position(at.line, at.character),
        places.map((place) => new vscode.Location(vscode.Uri.parse(place.uri), range(place.range))),
      ),
    ),
    // What a diagnostic's code means, which its link opens.
    vscode.workspace.registerTextDocumentContentProvider('tondo-explain', {
      provideTextDocumentContent: async (uri) => {
        const ran = await exec(['explain', uri.path], process.cwd());
        return ran.stdout || ran.stderr;
      },
    }),
  );
}

/** A position and a location as the language server writes them. */
type Point = { line: number; character: number };
type Place = { uri: string; range: { start: Point; end: Point } };

function range(of: Place['range']): vscode.Range {
  return new vscode.Range(of.start.line, of.start.character, of.end.line, of.end.character);
}

export async function deactivate(): Promise<void> {
  await Promise.allSettled([client?.stop(), removeTemporaryFiles()]);
}

/** Says so when the `tondo` found is older than this extension. */
async function checkVersion(): Promise<void> {
  try {
    const ran = await exec(['version', '--json'], process.cwd());
    const problem = incompatible(ran.stdout);
    if (problem) {
      void vscode.window.showWarningMessage(problem);
    }
  } catch {
    // Without tondo, starting the language server says how to get it.
  }
}

async function startClient(output: vscode.LogOutputChannel): Promise<void> {
  let server: Executable;
  try {
    server = languageServer();
  } catch (error) {
    void vscode.window.showErrorMessage((error as Error).message);
    return;
  }
  const options: LanguageClientOptions = {
    documentSelector: [
      { scheme: 'file', language: 'tondo' },
      { scheme: 'untitled', language: 'tondo' },
    ],
    outputChannel: output,
    // Each project's tests as its files change (`tondo/tests`).
    initializationOptions: { tests: true },
  };
  client = new LanguageClient('tondo', 'Tondo', server, options);
  client.onNotification('tondo/tests', (params: Served) => onTests(params));
  try {
    await client.start();
  } catch (error) {
    client = undefined;
    void vscode.window.showErrorMessage(`Tondo: \`${server.command} lsp\` did not start: ${(error as Error).message}`);
  }
}

async function restartClient(output: vscode.LogOutputChannel): Promise<void> {
  await client?.stop();
  client = undefined;
  await startClient(output);
}
