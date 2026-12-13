// The extension never runs a repository-selected executable before trust.

import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { test } from 'node:test';

test('an untrusted workspace cannot choose or execute tondo', () => {
  const root = path.resolve(__dirname, '../..');
  const manifest = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')) as {
    capabilities: { untrustedWorkspaces: { supported: boolean } };
    contributes: { configuration: { properties: Record<string, { scope?: string }> } };
  };
  assert.equal(manifest.capabilities.untrustedWorkspaces.supported, false);
  assert.equal(manifest.contributes.configuration.properties['tondo.path'].scope, 'machine');

  const source = fs.readFileSync(path.join(root, 'src/extension.ts'), 'utf8');
  const resolution = source.slice(source.indexOf('export function tondo'), source.indexOf('export async function activate'));
  assert.match(
    resolution,
    /if \(!vscode\.workspace\.isTrusted\) \{\s*throw new Error\('Tondo does not run executables in an untrusted workspace\.'\);\s*\}/,
  );
  const activation = source.slice(source.indexOf('export async function activate'), source.indexOf('/** A position'));
  const trust = activation.indexOf('if (!vscode.workspace.isTrusted)');
  assert.ok(trust >= 0 && trust < activation.indexOf('void checkVersion();'));
});
