// What runs inside VS Code in a repository that holds a `tondo` of its own
// (run.ts): it never runs, whatever the settings of the folder, `PATH` or
// trust turned off say, and none at all does before the folder is trusted.

import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import { activated, manifest, pageOf, until, within } from './suite';

/** What a `tondo` was asked, a run on a line. */
function runs(log: string): string[] {
  const file = process.env[log]!;
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').trim().split('\n') : [];
}

/** What starts by itself: the version, the language server and the tests. */
async function started(): Promise<void> {
  for (const asked of ['version', 'lsp', 'test --list']) {
    await until(() => runs('TONDO_RAN').find((one) => one.startsWith(asked)), `tondo ${asked}`);
  }
  // The commands come once the language server has started.
  let missing: string[] = ['all'];
  const look = async () => {
    const known = new Set(await vscode.commands.getCommands(true));
    missing = manifest().contributes.commands.map(({ command }) => command).filter((command) => !known.has(command));
  };
  await until(() => (void look(), missing.length === 0), 'every command of the extension');
}

async function check(): Promise<void> {
  const how = process.env.TONDO_HOW!;
  const folder = vscode.workspace.workspaceFolders![0].uri.fsPath;
  const saved = path.join(folder, 'saved.pprof');
  assert.equal(vscode.workspace.isTrusted, how !== 'untrusted');
  await activated(() => {
    fs.mkdirSync(path.join(folder, 'src'));
    fs.writeFileSync(path.join(folder, 'tondo.toml'), '[package]\nname = "app"\n');
    fs.writeFileSync(path.join(folder, 'src/main.to'), 'fn main() {}\n\ntest one {\n    assert(true)\n}\n');
  });
  const main = await vscode.workspace.openTextDocument(path.join(folder, 'src/main.to'));
  assert.equal(main.languageId, 'tondo');
  await vscode.window.showTextDocument(main);
  await vscode.commands.executeCommand('vscode.open', vscode.Uri.file(saved));
  if (how === 'untrusted') {
    await until(() => pageOf(saved)?.includes('once you trust the folder'), 'the page that waits for trust');
    assert.deepEqual(runs('TONDO_RAN'), [], 'nothing runs before trust');
    await vscode.commands.executeCommand('workbench.trust.manage');
    fs.writeFileSync(process.env.TONDO_ASK!, '');
    await until(() => vscode.workspace.isTrusted, 'the trust of the folder');
  }
  // In this same window, and the page too.
  await started();
  await until(() => pageOf(saved)?.includes("is not a profile in pprof's format"), "tondo's word on the profile");
  const settings = vscode.workspace.getConfiguration('tondo');
  assert.deepEqual([settings.get('path'), settings.get('via')], ['', ''], "the folder's settings name no program");
  assert.deepEqual(runs('TONDO_WRONG'), [], "the folder's own tondo ran");
}

export async function run(): Promise<void> {
  const name = `a repository with a tondo of its own, ${process.env.TONDO_HOW}`;
  try {
    await within(check(), name, 300);
    console.log(`ok ${name}`);
  } catch (error) {
    console.log(`FAILED ${name}: ${String(error)}`);
    throw error;
  }
}
