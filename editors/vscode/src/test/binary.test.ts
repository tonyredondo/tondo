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

test('those who find the directory gone at once have one among them', async () => {
  const before = path.dirname(await temporaryFile('dump.json'));
  fs.rmSync(before, { recursive: true });
  const files = await Promise.all([1, 2, 3, 4, 5].map(() => temporaryFile('dump.json')));
  assert.equal(new Set(files.map((file) => path.dirname(file))).size, 1);
  assert.equal(new Set(files).size, 5);
  // What has its name since is not the window's, and stays.
  const dir = path.dirname(files[0]);
  fs.renameSync(dir, `${dir}-old`);
  fs.mkdirSync(dir);
  assert.notEqual(path.dirname(await temporaryFile('dump.json')), dir);
  await removeTemporaryFiles();
  fs.rmdirSync(dir);
  fs.rmdirSync(`${dir}-old`);
});

test('a disk that shows another owner keeps the directory, and one that keeps none private says so', async () => {
  const lstat = fs.lstatSync;
  const place = scratch();
  const before = process.env.TMPDIR;
  process.env.TMPDIR = place;
  let asked = 0;
  const shows = (change: (there: fs.Stats) => void) =>
    ((file: string, options: object) => {
      asked += 1;
      assert.ok(asked < 100, 'it asks without end');
      const there = lstat(file, options) as fs.Stats | undefined;
      if (there) {
        change(there);
      }
      return there;
    }) as typeof fs.lstatSync;
  const stats = require('node:fs') as { lstatSync: typeof fs.lstatSync };
  try {
    stats.lstatSync = shows((there) => (there.uid += 1));
    const [one, two] = [await temporaryFile('a'), await temporaryFile('b')];
    assert.equal(path.dirname(one), path.dirname(two));
    await removeTemporaryFiles();
    stats.lstatSync = shows((there) => (there.mode |= 0o077));
    await assert.rejects(temporaryFile('a'), (error: Error) => error.message.includes(place) && error.message.includes('does not keep'));
    let inode = 0;
    stats.lstatSync = shows((there) => (there.ino = inode += 1));
    await assert.rejects(temporaryFile('a'), (error: Error) => error.message.includes(place) && error.message.includes('does not stay'));
  } finally {
    stats.lstatSync = lstat;
    process.env.TMPDIR = before;
    if (before === undefined) {
      delete process.env.TMPDIR;
    }
  }
  // A place that is not there.
  process.env.TMPDIR = path.join(place, 'nowhere');
  try {
    await assert.rejects(temporaryFile('a'), /ENOENT.*TMPDIR/s);
  } finally {
    process.env.TMPDIR = before;
    if (before === undefined) {
      delete process.env.TMPDIR;
    }
  }
  fs.rmSync(place, { recursive: true });
});
