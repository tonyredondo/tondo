// What runs inside VS Code: every command of the extension is there, and those
// of the project do what they say, with what they ask answered here.

import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import * as vscode from 'vscode';

export const manifest = () => {
  const root = path.resolve(__dirname, '../..');
  return JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')) as {
    contributes: { commands: { command: string }[] };
  };
};

const folder = () => vscode.workspace.workspaceFolders![0].uri.fsPath;

// Keep the pages VS Code receives. A tab alone does not say whether its
// editor rendered the profile or left it blank.
const panels = new Map<string, vscode.WebviewPanel>();

/** The page of the editor of a file, once it is given. */
export const pageOf = (file: string) => panels.get(file)?.webview.html;

/** Activates the extension, with its editors watched from before: `make`
 *  puts in the folder what would activate it by itself. */
export async function activated(make: () => void): Promise<void> {
  const window: Pick<typeof vscode.window, 'registerCustomEditorProvider'> = vscode.window;
  const register = window.registerCustomEditorProvider;
  window.registerCustomEditorProvider = (type, provider, options) => {
    if ('resolveCustomEditor' in provider) {
      const resolve = provider.resolveCustomEditor.bind(provider);
      provider.resolveCustomEditor = async (document, panel, token) => {
        await resolve(document, panel, token);
        panels.set(document.uri.fsPath, panel);
      };
    }
    return register(type, provider, options);
  };
  try {
    make();
    const extension = vscode.extensions.all.find((one) => one.packageJSON.name === 'tondo');
    await extension!.activate();
  } finally {
    window.registerCustomEditorProvider = register;
  }
}

async function activate(): Promise<void> {
  await activated(() => {
    fs.mkdirSync(path.join(folder(), 'src'));
    fs.writeFileSync(path.join(folder(), 'tondo.toml'), '[package]\nname = "app"\n');
    fs.writeFileSync(path.join(folder(), 'src/main.to'), `import std.console

fn nobody() {}

fn main() {
    console.println("hello")
}
`);
    fs.writeFileSync(path.join(folder(), 'src/main_test.to'), `fn fib(n: Int): Int {
    if n < 2 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

test slow {
    assert(fib(35) == 9227465)
}
`);
  });
}

/** What the window asks next is answered by these, in order. */
function answering(answers: string[]): () => void {
  const window = vscode.window as { showQuickPick: unknown; showInputBox: unknown };
  const { showQuickPick, showInputBox } = window;
  const next = async (items?: unknown) => {
    const answer = answers.shift();
    const offered = (await items) as { label: string }[] | undefined;
    return offered?.find?.((item) => item.label === answer) ?? answer;
  };
  window.showQuickPick = next;
  window.showInputBox = next;
  return () => Object.assign(window, { showQuickPick, showInputBox });
}

/** Runs a command, answering what it asks. */
async function execute(command: string, answers: string[] = []): Promise<void> {
  const restore = answering(answers);
  try {
    await vscode.commands.executeCommand(command);
  } finally {
    restore();
  }
}

/** What the document a command opened says. */
async function shown(command: string, answers: string[] = []): Promise<string> {
  const before = vscode.window.activeTextEditor?.document;
  await execute(command, answers);
  const opened = () => vscode.window.activeTextEditor?.document;
  const document = await until(() => (opened() !== before ? opened() : undefined), command);
  return document.getText();
}

export async function until<T>(found: () => T | undefined, what: string, seconds = 60): Promise<T> {
  const end = Date.now() + seconds * 1000;
  for (;;) {
    const value = found();
    if (value) {
      return value;
    }
    if (Date.now() > end) {
      throw new Error(`nothing came of ${what}`);
    }
    await new Promise((done) => setTimeout(done, 100));
  }
}

/** What a promise gives, or a failure that names what never came. */
export async function within<T>(promise: Promise<T>, what: string, seconds = 60): Promise<T> {
  let timer: NodeJS.Timeout | undefined;
  const late = new Promise<never>((_, fail) => {
    timer = setTimeout(() => fail(new Error(`${what} did not come within ${seconds} s`)), seconds * 1000);
  });
  try {
    return await Promise.race([promise, late]);
  } finally {
    clearTimeout(timer);
  }
}

/** The exit code of the task a command starts. */
async function ended(command: string, answers: string[] = []): Promise<number | undefined> {
  const code = new Promise<number | undefined>((done) => {
    const listening = vscode.tasks.onDidEndTaskProcess((event) => {
      listening.dispose();
      done(event.exitCode);
    });
  });
  await execute(command, answers);
  return within(code, `the end of the task of ${command}`);
}

const openMain = async () => {
  const document = await vscode.workspace.openTextDocument(path.join(folder(), 'src/main.to'));
  await vscode.window.showTextDocument(document);
  return document;
};

const tests: [string, () => Promise<void>][] = [
  [
    'every command is registered',
    async () => {
      await activate();
      const known = new Set(await vscode.commands.getCommands(true));
      const missing = manifest().contributes.commands.map(({ command }) => command).filter((command) => !known.has(command));
      assert.deepEqual(missing, []);
    },
  ],
  [
    'the extension says what the language looks like',
    async () => {
      const contributed = vscode.extensions.all.find((one) => one.packageJSON.name === 'tondo')!.packageJSON;
      const root = path.resolve(__dirname, '../..');
      const language = contributed.contributes.languages[0];
      for (const icon of [contributed.icon, language.icon.light, language.icon.dark]) {
        assert.ok(fs.existsSync(path.join(root, icon)), icon);
      }
    },
  ],
  [
    'the language server marks a problem',
    async () => {
      const document = await openMain();
      const editor = vscode.window.activeTextEditor!;
      await editor.edit((edit) => edit.insert(new vscode.Position(5, 4), 'let unused = 1\n    '));
      await until(() => vscode.languages.getDiagnostics(document.uri).find((one) => String(one.message).includes('unused')), 'a warning');
      await vscode.commands.executeCommand('workbench.action.revertAndCloseActiveEditor');
    },
  ],
  [
    'the guide and the API',
    async () => {
      assert.match(await shown('tondo.guide', ['runbooks']), /# Runbooks/);
      await openMain();
      assert.match(await shown('tondo.showApi', ['std.cli']), /pub fn markup/);
      await openMain();
      assert.match(await shown('tondo.showPrivateApi', ['std.cli']), /fn markup/);
      await openMain();
      assert.match(await shown('tondo.searchApi', ['table', 'table']), /pub fn table/);
    },
  ],
  [
    'what a project is made of',
    async () => {
      await openMain();
      assert.match(await shown('tondo.compact'), /console\.println/);
      await openMain();
      assert.match(await shown('tondo.exportGraph', ['dot']), /digraph/);
    },
  ],
  [
    'a folder can be checked, formatted or shown compactly with its subfolders',
    async () => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tondo-format-'));
      fs.mkdirSync(path.join(dir, 'nested'));
      const file = path.join(dir, 'nested/one.to');
      fs.writeFileSync(file, 'fn one(){}\n');
      const window: Pick<typeof vscode.window, 'showOpenDialog'> = vscode.window;
      const original = window.showOpenDialog;
      window.showOpenDialog = async () => [vscode.Uri.file(dir)];
      try {
        assert.equal(await ended('tondo.formatFolder', ['Format', 'This folder only']), 0);
        assert.equal(await ended('tondo.formatFolder', ['Check', 'Include subfolders']), 1);
        assert.equal(fs.readFileSync(file, 'utf8'), 'fn one(){}\n');
        assert.equal(await ended('tondo.formatFolder', ['Format', 'Include subfolders']), 0);
        assert.equal(await shown('tondo.formatFolder', ['Show in Compact Form', 'Include subfolders']), 'fn one(){}\n');
        assert.equal(fs.readFileSync(file, 'utf8'), 'fn one() {}\n');
      } finally {
        window.showOpenDialog = original;
      }
    },
  ],
  [
    'what a release build makes of the code',
    async () => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tondo-told-'));
      const code = 'import std.console\n\nfn main() {\n    let n = 3\n    console.println("{[n, n]}")\n}\n';
      fs.writeFileSync(path.join(dir, 'told.to'), code);
      await vscode.window.showTextDocument(await vscode.workspace.openTextDocument(path.join(dir, 'told.to')));
      const told = await vscode.commands.executeCommand<number | undefined>('tondo.showOptimizations');
      assert.ok(told && told > 0, `${told} lines told`);
      await execute('tondo.clearOptimizations');
      const machine = await vscode.commands.executeCommand<string | undefined>('tondo.showMachineCode', 'main');
      assert.match(machine ?? '', /^main \(\d+ bytes/);
    },
  ],
  [
    'what nothing reaches is marked',
    async () => {
      const document = await openMain();
      await execute('tondo.unreached');
      await until(() => vscode.languages.getDiagnostics(document.uri).find((one) => one.message.includes('nobody')), 'a mark');
    },
  ],
  [
    'Profile Test, the saved profile opened as a file, and Show a Profile',
    async () => {
      const file = path.join(folder(), 'target/profiles/app.unit.app.slow.cpu.pprof');
      const window: Pick<typeof vscode.window, 'createWebviewPanel' | 'showOpenDialog' | 'tabGroups'> = vscode.window;
      const { createWebviewPanel, showOpenDialog } = window;
      let panel: vscode.WebviewPanel | undefined;
      window.createWebviewPanel = (...args) => (panel = createWebviewPanel(...args));
      window.showOpenDialog = async () => [vscode.Uri.file(file)];
      const profile = (html: string) => {
        assert.match(html, /<svg [^>]*role="img"/);
        assert.match(html, /<h2>Functions<\/h2>[\s\S]*<code>fib<\/code>/);
      };
      try {
        await vscode.commands.executeCommand('testing.refreshTests');
        await execute('tondo.profileTest');
        const first = await until(() => panel, 'Profile Test');
        profile(first.webview.html);
        first.dispose();
        panel = undefined;
        const saved = fs.readFileSync(file);
        await vscode.commands.executeCommand('vscode.open', vscode.Uri.file(file));
        const tab = await until(() => {
          const current = window.tabGroups.activeTabGroup.activeTab;
          return current?.label === path.basename(file) ? current : undefined;
        }, 'the profile tab');
        assert.ok(tab.input instanceof vscode.TabInputCustom);
        assert.equal(tab.input.uri.fsPath, file);
        profile(await until(() => pageOf(file), 'the saved flame graph'));
        assert.deepEqual(fs.readFileSync(file), saved);
        await window.tabGroups.close(tab);
        await execute('tondo.showProfile');
        profile((await until(() => panel, 'Show a Profile')).webview.html);
      } finally {
        Object.assign(window, { createWebviewPanel, showOpenDialog });
        await execute('tondo.clearProfile');
      }
    },
  ],
  [
    'a file that is not a profile says why it cannot be opened',
    async () => {
      const file = path.join(folder(), 'broken.pprof');
      fs.writeFileSync(file, 'not a profile');
      await vscode.commands.executeCommand('vscode.open', vscode.Uri.file(file));
      const page = await until(() => pageOf(file), 'the profile error');
      assert.match(page, /broken\.pprof is not a profile in pprof's format/);
      assert.doesNotMatch(page, /<svg/);
      await vscode.commands.executeCommand('workbench.action.closeActiveEditor');
    },
  ],
  [
    'dependencies and caches, in a terminal',
    async () => {
      await openMain();
      fs.mkdirSync(path.join(folder(), 'lib/src'), { recursive: true });
      fs.writeFileSync(path.join(folder(), 'lib/tondo.toml'), '[package]\nname = "lib"\n');
      fs.writeFileSync(path.join(folder(), 'lib/src/lib.to'), 'pub fn one(): Int {\n    1\n}\n');
      assert.equal(await ended('tondo.addDependency', ['path', 'lib', 'lib']), 0);
      assert.match(fs.readFileSync(path.join(folder(), 'tondo.toml'), 'utf8'), /lib/);
      assert.equal(await ended('tondo.removeDependency', ['lib']), 0);
      assert.equal(await ended('tondo.updateDependencies'), 0);
      assert.equal(await ended('tondo.clean', ['The cache of builds']), 0);
    },
  ],
  [
    'a library for C, and bindings of a header',
    async () => {
      const dir = path.join(folder(), 'clib');
      fs.mkdirSync(path.join(dir, 'src'), { recursive: true });
      fs.writeFileSync(path.join(dir, 'tondo.toml'), '[package]\nname = "clib"\n');
      const code = 'import std.ffi\n\npub extern fn add_one(value: ffi.CInt): ffi.CInt {\n    value + 1\n}\n';
      fs.writeFileSync(path.join(dir, 'src/lib.to'), code);
      fs.writeFileSync(path.join(dir, 'demo.h'), 'int demo(int value);\n');
      const document = await vscode.workspace.openTextDocument(path.join(dir, 'src/lib.to'));
      await vscode.window.showTextDocument(document);
      assert.equal(await ended('tondo.buildLibrary'), 0);
      assert.equal(await ended('tondo.bind', ['demo.h --output src/demo.to']), 0);
      assert.match(fs.readFileSync(path.join(dir, 'src/demo.to'), 'utf8'), /extern fn demo/);
    },
  ],
  [
    'a folder becomes a project',
    async () => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'tondo-bare-'));
      fs.writeFileSync(path.join(dir, 'one.to'), 'fn main() {}\n');
      const document = await vscode.workspace.openTextDocument(path.join(dir, 'one.to'));
      await vscode.window.showTextDocument(document);
      assert.equal(await ended('tondo.initProject', ['bare']), 0);
      assert.ok(fs.existsSync(path.join(dir, 'tondo.toml')));
    },
  ],
  [
    'a program runs and is debugged',
    async () => {
      await openMain();
      assert.equal(await ended('tondo.run'), 0);
      const session = new Promise<void>((done) => {
        const listening = vscode.debug.onDidTerminateDebugSession(() => {
          listening.dispose();
          done();
        });
      });
      const program = path.join(folder(), 'src/main.to');
      const config = { type: 'tondo', name: 'run', request: 'launch', program };
      assert.equal(await vscode.debug.startDebugging(vscode.workspace.workspaceFolders![0], config), true);
      await within(session, 'the end of the debug session');
    },
  ],
  [
    'what a machine needs',
    async () => {
      await openMain();
      assert.equal(await ended('tondo.targetPack', [path.join(folder(), 'packs')]), 0);
      await execute('tondo.dumpPlugin', ['gdb']);
      assert.match(await vscode.env.clipboard.readText(), /^source /);
    },
  ],
  [
    'any command of the command line',
    async () => {
      await openMain();
      assert.equal(await ended('tondo.runCommand', ['version']), 0);
      assert.equal(await ended('tondo.runCommand', ['explain P0001']), 0);
    },
  ],
];

export async function run(): Promise<void> {
  const failed: string[] = [];
  for (const [name, test] of tests) {
    try {
      // A step that waits for what never comes fails, named, rather than
      // keep the run waiting.
      await within(test(), `the end of the step "${name}"`, 300);
      console.log(`ok ${name}`);
    } catch (error) {
      console.log(`FAILED ${name}: ${String(error)}`);
      failed.push(name);
    }
  }
  if (failed.length > 0) {
    throw new Error(`${failed.length} failed: ${failed.join(', ')}`);
  }
}
