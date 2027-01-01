// Every process starts in process.ts, which starts none before the folder is
// trusted, and nothing the folder holds says which program it is.

import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { test } from 'node:test';

const root = path.resolve(__dirname, '../..');

/** The ways to start a process, of Node and of VS Code, and to find the
 *  program: a terminal and a task of the shell's too. */
const STARTS =
  /child_process|worker_threads|node:cluster|ProcessExecution\(|ShellExecution\(|DebugAdapterExecutable\(|McpStdioServerDefinition\(|createTerminal|sendText|TransportKind|findTondo\(/;

/** The lines of a source that start a process, but for its comments. */
function starting(text: string): string[] {
  return text.split('\n').filter((line) => STARTS.test(line) && !/^\s*(\/\/|\*|\/\*)/.test(line));
}

test('only process.ts starts a process', () => {
  const found: string[] = [];
  for (const file of fs.readdirSync(path.join(root, 'src')).filter((name) => name.endsWith('.ts'))) {
    const text = fs.readFileSync(path.join(root, 'src', file), 'utf8');
    // binary.ts says where the program is, for process.ts to ask.
    const lines = starting(text).filter((line) => !(file === 'binary.ts' && line.startsWith('export function findTondo(')));
    if (file === 'process.ts') {
      assert.ok(lines.length > 4, 'process.ts starts them: does this test still read it?');
    } else {
      found.push(...lines.map((line) => `${file}: ${line.trim()}`));
    }
  }
  assert.deepEqual(found, [], 'start these through process.ts, which asks for trust and for an absolute path first');
  assert.equal(starting("import { spawn } from 'node:child_process';\n// createTerminal\n  new vscode.ShellExecution('x')").length, 2);
});

test('process.ts gives the program only after it asks for trust', () => {
  const text = fs.readFileSync(path.join(root, 'src/process.ts'), 'utf8');
  const [, body] = /function tondo\(\): string \{\n([\s\S]*?)\n\}/.exec(text)!;
  assert.match(body, /^ {2}if \(!vscode\.workspace\.isTrusted\) \{\n {4}throw /);
  for (const line of starting(text).filter((line) => /spawn\(|Execution\(|Executable\(|Definition\(/.test(line))) {
    assert.match(line, /tondo\(\)/, line);
  }
});

test('the folder names no program, and its commands wait for trust', () => {
  const { capabilities, contributes } = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')) as {
    capabilities: { untrustedWorkspaces: { supported: unknown } };
    contributes: {
      configuration: { properties: Record<string, { scope?: string; default?: unknown }> };
      commands: { command: string; enablement?: string }[];
      menus: Record<string, { command: string; when: string }[]>;
    };
  };
  assert.equal(capabilities.untrustedWorkspaces.supported, 'limited');
  const fetchSources = contributes.configuration.properties['tondo.fetchSources'];
  assert.equal(fetchSources.scope, 'machine');
  assert.equal(fetchSources.default, false);
  for (const setting of ['tondo.path', 'tondo.via']) {
    assert.equal(contributes.configuration.properties[setting].scope, 'machine', `${setting} names a program`);
  }
  const waits = (when?: string) => when === 'false' || when === 'isWorkspaceTrusted' || when?.endsWith(' && isWorkspaceTrusted');
  assert.deepEqual(contributes.commands.filter((one) => !waits(one.enablement)), []);
  assert.deepEqual(Object.values(contributes.menus).flat().filter((one) => !waits(one.when) || one.when.includes('||')), []);
});
