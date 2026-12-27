// Finding `tondo`.

import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { test } from 'node:test';
import { findTondo, misconfigured, removeTemporaryFiles, temporaryFile } from '../binary';

function scratch(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'tondo-vscode-'));
}

function touch(file: string, mode = 0o644): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, '');
  fs.chmodSync(file, mode);
}

test('tondo is the one configured, then one on PATH, then where the installer puts it', () => {
  const home = scratch();
  const bin = path.join(home, 'bin');
  // One configured that is not there is not looked for elsewhere.
  touch(path.join(bin, 'tondo'), 0o755);
  assert.equal(findTondo('/opt/tondo', { PATH: bin }, home), undefined);
  fs.rmSync(path.join(bin, 'tondo'));
  assert.equal(findTondo('', { PATH: bin }, home), undefined);
  touch(path.join(home, '.local', 'bin', 'tondo'), 0o755);
  assert.equal(findTondo('', { PATH: bin }, home), path.join(home, '.local', 'bin', 'tondo'));
  touch(path.join(bin, 'tondo'), 0o755);
  assert.equal(findTondo('', { PATH: bin }, home), path.join(bin, 'tondo'));
});

test('tondo.path may be the file, its directory or a download with its bin, from ~, and says what is wrong', () => {
  const home = scratch();
  const download = path.join(home, 'Downloads', 'tondo-aarch64-macos');
  const tondo = path.join(download, 'bin', 'tondo');
  touch(tondo, 0o755);
  for (const configured of [tondo, path.join(download, 'bin'), download, '~/Downloads/tondo-aarch64-macos/bin/tondo', `"${tondo}"`, ` ${download}/ `]) {
    assert.equal(findTondo(configured, {}, home), tondo, configured);
  }
  assert.equal(findTondo('~/elsewhere', {}, home), undefined);
  assert.match(misconfigured('~/elsewhere', home), /where there is no tondo/);
  fs.chmodSync(tondo, 0o644);
  assert.equal(findTondo(tondo, {}, home), undefined);
  assert.match(misconfigured(download, home), /chmod \+x .*bin\/tondo/);
});

test('a relative path, in the setting or on PATH, is never tondo', () => {
  const home = scratch();
  const here = scratch();
  touch(path.join(here, 'tondo'), 0o755);
  touch(path.join(here, 'bin', 'tondo'), 0o755);
  const before = process.cwd();
  process.chdir(here);
  try {
    for (const PATH of ['.', 'bin', './bin', '', ':bin:', '~/bin']) {
      assert.equal(findTondo('', { PATH }, home), undefined, PATH);
    }
    for (const configured of ['tondo', './tondo', 'bin', '"bin/tondo"', '.', '~elsewhere/tondo']) {
      assert.equal(findTondo(configured, {}, home), undefined, configured);
      assert.match(misconfigured(configured, home), /not an absolute path/);
    }
    // One after it is still found.
    assert.equal(findTondo('', { PATH: `.:bin:${path.join(here, 'bin')}` }, home), path.join(here, 'bin', 'tondo'));
  } finally {
    process.chdir(before);
  }
});

test('a file for a while is in a directory of the window alone, which goes with it', async () => {
  const [one, two] = [await temporaryFile('dump.json'), await temporaryFile('dump.json')];
  const dir = path.dirname(one);
  assert.notEqual(one, two);
  assert.equal(path.dirname(two), dir);
  assert.equal(fs.statSync(dir).mode & 0o777, 0o700);
  fs.writeFileSync(one, '');
  // Taken away meanwhile, it is another.
  fs.rmSync(dir, { recursive: true });
  const again = path.dirname(await temporaryFile('dump.json'));
  assert.ok(again !== dir && fs.existsSync(again));
  await removeTemporaryFiles();
  assert.equal(fs.existsSync(again), false);
  assert.notEqual(path.dirname(await temporaryFile('dump.json')), dir);
  await removeTemporaryFiles();
});
