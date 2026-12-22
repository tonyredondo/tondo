// Every process the extension starts is `tondo`, and starts here: a run
// whose output is read, a task's in a terminal, the debugger, the language
// server and the one of tools for agents. None starts before the folder is
// trusted, as `tondo` runs what a project holds: its generators, its tests,
// and `git` and `curl` for its dependencies. src/test/process.test.ts holds
// the other files to it.

import { ChildProcessWithoutNullStreams, SpawnOptionsWithoutStdio, spawn } from 'node:child_process';
import * as vscode from 'vscode';
import { Executable } from 'vscode-languageclient/node';
import { findTondo, misconfigured } from './binary';

/** The `tondo` executable, or an error that says how to get it, or that the
 *  folder is not trusted. */
function tondo(): string {
  if (!vscode.workspace.isTrusted) {
    throw new Error('Tondo runs nothing in a folder that is not trusted: *Workspaces: Manage Workspace Trust* trusts it.');
  }
  const configured = vscode.workspace.getConfiguration('tondo').get<string>('path', '');
  const found = findTondo(configured);
  if (!found && configured.trim()) {
    throw new Error(`Tondo: ${misconfigured(configured)}`);
  }
  if (!found) {
    throw new Error(
      'Tondo is not installed: run `sh dist/install.sh` from its repository (Tondo: Install tondo), or set `tondo.path` to its executable.',
    );
  }
  return found;
}

/** Runs `tondo`, for its output to be read. */
export function start(args: string[], options?: SpawnOptionsWithoutStdio): ChildProcessWithoutNullStreams {
  return spawn(tondo(), args, options);
}

/** `tondo` as a task runs it, in a terminal. */
export function execution(args: string[], options: vscode.ProcessExecutionOptions): vscode.ProcessExecution {
  return new vscode.ProcessExecution(tondo(), args, options);
}

/** `tondo` as the debugger of a session. */
export function debugAdapter(args: string[]): vscode.DebugAdapterDescriptor {
  return new vscode.DebugAdapterExecutable(tondo(), args);
}

/** `tondo` as the language server. */
export function languageServer(): Executable {
  return { command: tondo(), args: ['lsp'] };
}

/** `tondo` as the server of tools for VS Code's agents. */
export function toolServer(): vscode.McpServerDefinition {
  return new vscode.McpStdioServerDefinition('Tondo', tondo(), ['mcp']);
}
