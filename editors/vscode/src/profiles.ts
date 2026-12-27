// Profiles in the editor: `tondo profile` of a program, `tondo test
// --profile` of tests and benchmarks, or any pprof file opened. The share
// of each hot line of the program shows at its end, and the flame graph of
// `tondo profile show --html` in a panel; the instructions of the hottest
// function, each with its share, from `tondo profile show --asm`.

import * as fs from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';
import * as vscode from 'vscode';
import { exec, programFor, settings, temporary } from './cli';
import { execution } from './process';
import { hotLines, share } from './report';

/** What shows a profile: given the project's directory and the file. */
export type ShowProfile = (dir: string, file: string) => Promise<void>;

/** The page of a profile in a folder that is not trusted: `tondo` reads it,
 *  and with it the executable that it names. */
const UNTRUSTED =
  '<h1>This profile opens once you trust the folder</h1><p>Tondo runs nothing in a folder that is not trusted. <em>Workspaces: Manage Workspace Trust</em>, in the command palette, trusts it, and the flame graph shows here.</p>';

function folder(uri: vscode.Uri): string {
  return vscode.workspace.getWorkspaceFolder(uri)?.uri.fsPath ?? path.dirname(uri.fsPath);
}

async function readProfile(dir: string, file: string, token?: vscode.CancellationToken) {
  // Two editors may open at once, each with its own flame graph.
  const temp = await fs.mkdtemp(path.join(os.tmpdir(), 'tondo-flame-'));
  try {
    const html = path.join(temp, 'profile.html');
    const ran = await exec(['profile', 'show', file, '--json', '--top', '500', '--html', html], dir, token);
    if (!ran.stdout) {
      throw new Error(ran.stderr.trim() || `Tondo cannot read the profile ${file}`);
    }
    return { hot: hotLines(ran.stdout), page: await fs.readFile(html, 'utf8') };
  } finally {
    await fs.rm(temp, { recursive: true, force: true });
  }
}

export function registerProfiles(context: vscode.ExtensionContext, output: vscode.LogOutputChannel): ShowProfile {
  const decoration = vscode.window.createTextEditorDecorationType({
    after: { margin: '0 0 0 2em', color: new vscode.ThemeColor('editorCodeLens.foreground') },
  });
  // The lines of the profile shown, by file, with what the compiler made
  // of each.
  let shown = new Map<string, { line: number; text: string; said: string[] }[]>();
  let panel: vscode.WebviewPanel | undefined;
  // The profile shown last, and the project it is of.
  let last: { dir: string; file: string } | undefined;
  const decorate = (editors: readonly vscode.TextEditor[]) => {
    for (const editor of editors) {
      const lines = shown.get(editor.document.uri.fsPath) ?? [];
      editor.setDecorations(
        decoration,
        lines
          .filter(({ line }) => line <= editor.document.lineCount)
          .map(({ line, text, said }) => {
            const range = editor.document.lineAt(line - 1).range;
            const hover = said.length ? new vscode.MarkdownString(said.map((text) => `- ${text}`).join('\n')) : undefined;
            return { range, hoverMessage: hover, renderOptions: { after: { contentText: text } } };
          }),
      );
    }
  };

  const show = async (dir: string, file: string, editor?: vscode.WebviewPanel, token?: vscode.CancellationToken) => {
    let profile;
    try {
      profile = await readProfile(dir, file, token);
    } catch (error) {
      if (token?.isCancellationRequested) {
        return;
      }
      const message = (error as Error).message;
      if (editor) {
        const detail = message.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');
        editor.webview.html = `<h1>Tondo could not open this profile</h1><p>${detail}</p><p>Choose a pprof file, such as one saved by Profile Test in <code>target/profiles</code>.</p>`;
      } else {
        void vscode.window.showErrorMessage(message);
      }
      return;
    }
    if (token?.isCancellationRequested) {
      return;
    }
    const { hot, page } = profile;
    const lines: typeof shown = new Map();
    for (const line of hot.lines) {
      const text = share(line.flat, line.cum, hot.total, hot.unit);
      if (text) {
        const file = path.resolve(dir, line.file);
        lines.set(file, [...(lines.get(file) ?? []), { line: line.line, text, said: line.said }]);
      }
    }
    const select = () => {
      last = { dir, file };
      shown = lines;
      decorate(vscode.window.visibleTextEditors);
      void vscode.commands.executeCommand('setContext', 'tondo.profiled', true);
    };
    output.info(`profile ${file}: ${hot.type}, ${hot.lines.length} lines of the program`);
    if (hot.noRemarks) {
      output.info(`what the compiler made of each line is not shown: ${hot.noRemarks}`);
    }
    if (editor) {
      editor.webview.html = page;
      editor.onDidChangeViewState(() => {
        if (editor.active) {
          select();
        }
      });
      if (editor.active) {
        select();
      }
      return;
    }
    select();
    if (!panel) {
      panel = vscode.window.createWebviewPanel('tondoProfile', 'Tondo Profile', vscode.ViewColumn.Beside, {});
      panel.onDidDispose(() => (panel = undefined));
    }
    panel.title = `Profile: ${path.basename(file)}`;
    panel.webview.html = page;
    panel.reveal(vscode.ViewColumn.Beside, true);
  };

  context.subscriptions.push(
    decoration,
    vscode.window.onDidChangeVisibleTextEditors(decorate),
    vscode.window.registerCustomEditorProvider('tondo.profile', {
      openCustomDocument: (uri) => ({ uri, dispose() {} }),
      resolveCustomEditor: async (document, editor, token) => {
        const [dir, file] = [folder(document.uri), document.uri.fsPath];
        if (vscode.workspace.isTrusted) {
          return show(dir, file, editor, token);
        }
        editor.webview.html = UNTRUSTED;
        const closed = new vscode.CancellationTokenSource();
        const trusted = vscode.workspace.onDidGrantWorkspaceTrust(() => void show(dir, file, editor, closed.token));
        editor.onDidDispose(() => {
          trusted.dispose();
          closed.cancel();
        });
      },
    }),
    // A program profiled until it ends, in a terminal it can be stopped in.
    vscode.commands.registerCommand('tondo.profile', async (uri?: vscode.Uri) => {
      const file = uri?.scheme === 'file' ? uri.fsPath : vscode.window.activeTextEditor?.document.uri.fsPath;
      if (!file?.endsWith('.to')) {
        void vscode.window.showInformationMessage('Open a Tondo file to profile its program.');
        return;
      }
      await vscode.workspace.saveAll(false);
      const { program, cwd } = await programFor(file);
      const profile = await temporary('program.pprof');
      if (!profile) {
        return;
      }
      const run = settings('run', file);
      const kind = vscode.workspace.getConfiguration('tondo').get<string>('profile.kind', 'cpu');
      const profiled = execution(['profile', `--${kind}`, '--output', profile, '--', program, ...run.args], { cwd, env: run.env });
      const folder = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(file));
      const task = new vscode.Task({ type: 'tondo', command: 'profile' }, folder ?? vscode.TaskScope.Workspace, `profile ${path.basename(program)}`, 'tondo', profiled);
      task.presentationOptions = { focus: true, panel: vscode.TaskPanelKind.Dedicated, clear: true };
      const started = await vscode.tasks.executeTask(task);
      const ended = vscode.tasks.onDidEndTaskProcess(async (event) => {
        if (event.execution === started) {
          ended.dispose();
          await show(cwd, profile);
        }
      });
      context.subscriptions.push(ended);
    }),
    vscode.commands.registerCommand('tondo.showProfile', async () => {
      const picked = await vscode.window.showOpenDialog({ filters: { Profiles: ['pprof', 'pb.gz', 'prof'] }, openLabel: 'Show the Profile' });
      if (picked?.[0]) {
        await show(folder(picked[0]), picked[0].fsPath);
      }
    }),
    vscode.commands.registerCommand('tondo.showProfileInstructions', async () => {
      if (!last) {
        void vscode.window.showInformationMessage('Profile a program or a test first, or show a profile.');
        return undefined;
      }
      const ran = await exec(['profile', 'show', last.file, '--asm'], last.dir);
      if (ran.code !== 0) {
        void vscode.window.showErrorMessage(ran.stderr.trim() || 'tondo profile show --asm failed');
        return undefined;
      }
      const document = await vscode.workspace.openTextDocument({ content: ran.stdout, language: 'plaintext' });
      await vscode.window.showTextDocument(document, { viewColumn: vscode.ViewColumn.Beside, preview: true });
      return ran.stdout;
    }),
    vscode.commands.registerCommand('tondo.clearProfile', () => {
      shown = new Map();
      decorate(vscode.window.visibleTextEditors);
      panel?.dispose();
      void vscode.commands.executeCommand('setContext', 'tondo.profiled', false);
    }),
  );
  return show;
}
