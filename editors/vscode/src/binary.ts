// Where `tondo` is, whether a directory is a project, and where a file goes
// for a while. Nothing here needs VS Code, so its tests run with Node alone.

import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';

const NAME = process.platform === 'win32' ? 'tondo.exe' : 'tondo';

/** The `tondo` executable, by an absolute path, as a relative one would be
 *  looked for in the folder that is open: the one configured, one on
 *  `PATH`, or the one `dist/install.sh` puts in `~/.cargo/bin` or
 *  `~/.local/bin`, which an editor started from the desktop may not have on
 *  its `PATH`. The one configured may be the file or the directory it is
 *  in, or the one of a download with its `bin`, from `~`. */
export function findTondo(configured: string, env: NodeJS.ProcessEnv = process.env, home = os.homedir()): string | undefined {
  if (configured.trim()) {
    return places(configured, home).find(isExecutable);
  }
  const dirs = (env.PATH ?? '').split(path.delimiter);
  dirs.push(path.join(home, '.cargo', 'bin'), path.join(home, '.local', 'bin'));
  return dirs.filter((dir) => path.isAbsolute(dir)).map((dir) => path.join(dir, NAME)).find(isExecutable);
}

/** Where the setting may mean `tondo` is, nowhere when it is not an absolute
 *  path: as written without quotes, with `~` as the home, then in it as a
 *  directory, then in its `bin`. */
function places(configured: string, home: string): string[] {
  const given = configured.trim().replace(/^(["'])(.*)\1$/, '$2').replace(/^~(?=$|[\\/])/, home);
  return path.isAbsolute(given) ? [given, path.join(given, NAME), path.join(given, 'bin', NAME)] : [];
}

/** Why `tondo.path` gives no `tondo`, and what to write instead. */
export function misconfigured(configured: string, home = os.homedir()): string {
  const looked = places(configured, home);
  if (looked.length === 0) {
    return `\`tondo.path\` is "${configured}", which is not an absolute path: write it whole, from \`/\` or \`~\`, as /Users/me/tondo/bin/tondo, or leave it empty to use the one on PATH.`;
  }
  const file = looked.find((f) => fs.statSync(f, { throwIfNoEntry: false })?.isFile());
  if (file) {
    return `\`tondo.path\` gives ${file}, which may not be run: make it executable with \`chmod +x ${file}\`.`;
  }
  return `\`tondo.path\` is "${configured}", where there is no tondo: set it to the executable, as /Users/me/tondo/bin/tondo, or to the directory it is in, or leave it empty to use the one on PATH.`;
}

function isExecutable(file: string): boolean {
  try {
    fs.accessSync(file, fs.constants.X_OK);
    return fs.statSync(file).isFile();
  } catch {
    return false;
  }
}

/** Whether a directory is a project: it has `tondo.toml`, `src/main.to`
 *  or `main.to`. */
export function isProject(dir: string): boolean {
  return ['tondo.toml', path.join('src', 'main.to'), 'main.to'].some((file) => fs.existsSync(path.join(dir, file)));
}

let made: Promise<{ dir: string; looks: string }> | undefined;
let files = 0;

/** What tells a directory from another that has its name since: no owner by
 *  itself, as the disk of a container or of the network may show another. */
function looks(dir: string): string | undefined {
  const there = fs.lstatSync(dir, { throwIfNoEntry: false });
  return there?.isDirectory() ? [there.dev, there.ino, there.uid, there.mode].join(':') : undefined;
}

async function make(place: string): Promise<{ dir: string; looks: string }> {
  const dir = await fs.promises.mkdtemp(path.join(place, 'tondo-window-'));
  if ((fs.lstatSync(dir).mode & 0o077) !== 0) {
    await fs.promises.rmdir(dir);
    throw new Error('its disk does not keep a directory to its user');
  }
  return { dir, looks: looks(dir) ?? '' };
}

/** Where a file goes for a while: in a directory that this window made for
 *  itself, as in the temporary one another user may have a file of its name
 *  first, or read what a dump or a trace says of a program. */
export async function temporaryFile(name: string): Promise<string> {
  const place = os.tmpdir();
  let why = 'a directory made there does not stay';
  // A window is open for days, and what cleans the temporary directory may
  // take it: another user may have its name then. Those who find it so at once
  // have one new directory among them.
  for (let tries = 0; tries < 3; tries += 1) {
    const asked = (made ??= make(place));
    try {
      const own = await asked;
      if (looks(own.dir) === own.looks) {
        files += 1;
        return path.join(own.dir, `${files}-${name}`);
      }
    } catch (error) {
      why = (error as Error).message;
      tries = 3;
    }
    if (made === asked) {
      made = undefined;
    }
  }
  throw new Error(`Tondo has nowhere for its temporary files in ${place}: ${why}. Start the editor with TMPDIR set to a directory of yours.`);
}

/** Takes away what `temporaryFile` gave, as the window closes. */
export async function removeTemporaryFiles(): Promise<void> {
  const own = await made?.catch(() => undefined);
  made = undefined;
  if (own && looks(own.dir) === own.looks) {
    await fs.promises.rm(own.dir, { recursive: true, force: true });
  }
}
