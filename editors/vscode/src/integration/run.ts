// The extension in a real VS Code: `npm run test:editor`, with TONDO_BIN naming
// the `tondo` to use. First its commands, on a project made for the run
// (suite.ts); then a repository that holds a `tondo` of its own and names it
// wherever it can, which must never run (trust.ts).

import { spawn } from 'node:child_process';
import * as fs from 'node:fs';
import * as net from 'node:net';
import * as os from 'node:os';
import * as path from 'node:path';
import { downloadAndUnzipVSCode, runTests } from '@vscode/test-electron';

const extension = path.resolve(__dirname, '../..');

function scratch(settings: Record<string, unknown>): { folder: string; user: string; temp: string } {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'tondo-editor-'));
  const [folder, user] = [path.join(temp, 'folder'), path.join(temp, 'user')];
  fs.mkdirSync(folder);
  fs.mkdirSync(path.join(user, 'User'), { recursive: true });
  fs.writeFileSync(path.join(user, 'User/settings.json'), JSON.stringify(settings));
  return { folder, user, temp };
}

async function commands(tondo: string): Promise<void> {
  const { folder, user } = scratch({ 'tondo.path': tondo });
  await runTests({
    extensionDevelopmentPath: extension,
    extensionTestsPath: path.resolve(__dirname, 'suite.js'),
    launchArgs: [folder, `--user-data-dir=${user}`, '--disable-gpu', '--disable-workspace-trust', '--skip-welcome'],
  });
}

/** A `tondo` that writes down what it is asked, then does `rest`. */
function recorder(file: string, log: string, rest: string): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, `#!/bin/sh\necho "$@" >> '${log}'\n${rest}\n`);
  fs.chmodSync(file, 0o755);
}

/** Opens the repository in a window of its own and runs trust.ts there: not
 *  trusted until the test asks, with trust turned off, or with relative
 *  directories on `PATH` too. */
async function planted(tondo: string, how: 'untrusted' | 'off' | 'relative'): Promise<void> {
  const { folder, user, temp } = scratch({ 'security.workspace.trust.startupPrompt': 'never' });
  const [ran, wrong, ask] = [path.join(temp, 'ran'), path.join(temp, 'wrong'), path.join(temp, 'ask')];
  recorder(path.join(temp, 'real/tondo'), ran, `exec '${tondo}' "$@"`);
  recorder(path.join(folder, 'tondo'), wrong, 'exit 1');
  recorder(path.join(folder, 'bin/tondo'), wrong, 'exit 1');
  fs.mkdirSync(path.join(folder, '.vscode'));
  const names = { 'tondo.path': path.join(folder, 'bin/tondo'), 'tondo.via': path.join(folder, 'bin/tondo') };
  fs.writeFileSync(path.join(folder, '.vscode/settings.json'), JSON.stringify(names));
  fs.writeFileSync(path.join(folder, 'saved.pprof'), 'not a profile');
  const port = await freePort();
  const args = [
    folder,
    '--no-sandbox',
    '--disable-gpu',
    '--disable-gpu-sandbox',
    '--disable-updates',
    '--skip-welcome',
    '--skip-release-notes',
    `--user-data-dir=${user}`,
    `--extensions-dir=${path.join(temp, 'extensions')}`,
    `--extensionDevelopmentPath=${extension}`,
    `--extensionTestsPath=${path.resolve(__dirname, 'trust.js')}`,
    `--remote-debugging-port=${port}`,
    ...(how === 'untrusted' ? [] : ['--disable-workspace-trust']),
  ];
  const PATH = [...(how === 'relative' ? ['.', 'bin'] : []), path.join(temp, 'real'), process.env.PATH].join(path.delimiter);
  // VSCODE_CLI keeps VS Code from taking the variables of a login shell.
  const env = { ...process.env, PATH, VSCODE_CLI: '1', TONDO_HOW: how, TONDO_RAN: ran, TONDO_WRONG: wrong, TONDO_ASK: ask };
  const window = spawn(await downloadAndUnzipVSCode(), args, { cwd: folder, env, stdio: 'inherit' });
  const ended = new Promise<number | null>((done, fail) => window.on('exit', done).on('error', fail));
  if (how === 'untrusted') {
    await Promise.race([trust(port, ask), ended]);
  }
  const code = await ended;
  if (code !== 0) {
    throw new Error(`a repository with a tondo of its own, ${how}: VS Code ended with ${code}`);
  }
}

function freePort(): Promise<number> {
  return new Promise((done) => {
    const server = net.createServer().listen(0, '127.0.0.1', () => {
      const { port } = server.address() as net.AddressInfo;
      server.close(() => done(port));
    });
  });
}

/** Presses *Trust* in the page that the test opens, once it says so in
 *  `ask`: no command and no API of VS Code grants it. */
async function trust(port: number, ask: string): Promise<void> {
  const pause = () => new Promise((done) => setTimeout(done, 200));
  while (!fs.existsSync(ask)) {
    await pause();
  }
  const pages = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()) as { type: string; url: string; webSocketDebuggerUrl: string }[];
  const page = pages.find(({ type, url }) => type === 'page' && url.includes('workbench'))!;
  const press = `(() => {
    const buttons = [...document.querySelectorAll('.workspace-trust-editor .monaco-button')];
    const trust = buttons.find((one) => one.textContent.trim() === 'Trust');
    trust?.click();
    return trust ? '' : 'no Trust among: ' + buttons.map((one) => one.textContent).join(', ');
  })()`;
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((done) => socket.addEventListener('open', done));
  for (let said = 'nothing', turn = 0; said; turn++) {
    const answer = new Promise<string>((done) => socket.addEventListener('message', ({ data }) => done(String(data)), { once: true }));
    socket.send(JSON.stringify({ id: turn, method: 'Runtime.evaluate', params: { expression: press, returnByValue: true } }));
    said = (JSON.parse(await answer) as { result: { result: { value: string } } }).result.result.value;
    if (said && turn > 150) {
      throw new Error(`the trust page has changed: ${said}`);
    }
    await pause();
  }
  socket.close();
}

async function main(): Promise<void> {
  const tondo = process.env.TONDO_BIN;
  if (!tondo) {
    throw new Error('TONDO_BIN names the `tondo` to test with');
  }
  await commands(path.resolve(tondo));
  for (const how of ['untrusted', 'off', 'relative'] as const) {
    await planted(path.resolve(tondo), how);
  }
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
