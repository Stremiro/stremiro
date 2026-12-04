import { expect, test } from 'bun:test';
import * as fs from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { runInNewContext } from 'node:vm';

function runRelease(
  args: string[],
  draft = false,
  redistributionReady = true,
  includeSources = true,
) {
  const root = fs.mkdtempSync(path.join(tmpdir(), 'stremiro-release-test-'));
  try {
    const scripts = path.join(root, 'scripts');
    const bundle = path.join(root, 'src-tauri', 'target', 'release', 'bundle', 'nsis');
    fs.mkdirSync(bundle, { recursive: true });
    const lib = path.join(root, 'src-tauri', 'lib');
    fs.mkdirSync(lib);
    fs.writeFileSync(
      path.join(lib, 'PROVENANCE.txt'),
      `Public redistribution: ${redistributionReady ? 'ready' : 'blocked'}\r\n`,
    );
    fs.writeFileSync(
      path.join(root, 'src-tauri', 'tauri.conf.json'),
      JSON.stringify({
        productName: 'Stremiro',
        version: '1.2.3',
        plugins: {
          updater: {
            endpoints: ['https://github.com/example/app/releases/latest/download/latest.json'],
          },
        },
      }),
    );
    const installer = 'Stremiro_1.2.3_x64-setup.exe';
    if (includeSources) {
      fs.writeFileSync(path.join(bundle, 'Stremiro_1.2.3_native-sources.tar.xz'), 'sources');
      fs.writeFileSync(path.join(bundle, 'Stremiro_1.2.3_native-dependencies.tar'), 'dependencies');
    }
    fs.writeFileSync(path.join(bundle, installer), 'fixture');
    fs.writeFileSync(
      path.join(bundle, `${installer}.sig`),
      Buffer.from('trusted comment: fixture\tversion:1.2.3\n').toString('base64'),
    );
    const notesPath = path.join(root, 'notes.md');
    fs.writeFileSync(notesPath, 'Updated release notes\n');
    const calls: string[][] = [];
    let exitCode = 0;
    let error = '';
    const exit = new Error('release exited');
    const source = fs
      .readFileSync(path.join(import.meta.dirname, 'release-github.mjs'), 'utf8')
      .replace(/^import .*;\r?\n/gm, '')
      .replace('import.meta.dirname', JSON.stringify(scripts));
    try {
      runInNewContext(source, {
        fs,
        path,
        Buffer,
        execFileSync: (command: string, commandArgs: string[]) => {
          calls.push([command, ...commandArgs]);
          return commandArgs[0] === 'release' && commandArgs[1] === 'view' ? String(draft) : '';
        },
        process: {
          argv: [
            'bun',
            'release-github.mjs',
            ...args.map((arg) => (arg === 'notes.md' ? notesPath : arg)),
          ],
          exit: (code: number) => {
            exitCode = code;
            throw exit;
          },
        },
        console: {
          log: () => {},
          error: (message: string) => {
            error = message;
          },
        },
      });
    } catch (caught) {
      if (caught !== exit) throw caught;
    }
    const manifestPath = path.join(bundle, 'latest.json');
    return {
      exitCode,
      error,
      calls,
      manifest: fs.existsSync(manifestPath)
        ? JSON.parse(fs.readFileSync(manifestPath, 'utf8'))
        : null,
    };
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
}

test.each([false, true])(
  'release notes update an existing release while preserving draft=%s',
  (draft) => {
    const result = runRelease(
      ['publish', '--notes', 'notes.md', ...(draft ? ['--draft'] : [])],
      draft,
    );
    expect(result.exitCode, result.error).toBe(0);
    expect(result.manifest.notes).toBe('Updated release notes');
    const upload = result.calls.find((call) => call[1] === 'release' && call[2] === 'upload');
    expect(upload?.some((arg) => arg.endsWith('Stremiro_1.2.3_native-sources.tar.xz'))).toBe(true);
    expect(upload?.some((arg) => arg.endsWith('Stremiro_1.2.3_native-dependencies.tar'))).toBe(
      true,
    );
    const edit = result.calls.find((call) => call[1] === 'release' && call[2] === 'edit');
    expect(edit).toContain('--notes-file');
    expect(edit?.some((arg) => arg.endsWith('notes.md'))).toBe(true);
    expect(edit?.includes('--draft=false')).toBe(!draft);
    expect(edit?.includes('--latest')).toBe(!draft);
  },
);

test('republishing without supplied notes preserves the existing release body', () => {
  const result = runRelease(['publish']);
  expect(result.exitCode, result.error).toBe(0);
  const edit = result.calls.find((call) => call[1] === 'release' && call[2] === 'edit');
  expect(edit).toContain('--draft=false');
  expect(edit).not.toContain('--notes');
  expect(edit).not.toContain('--notes-file');
});

test('an unsupported publish flag has no release side effects', () => {
  const result = runRelease(['publish', '--help']);
  expect(result.exitCode).toBe(1);
  expect(result.error).toContain('Usage:');
  expect(result.calls).toEqual([]);
  expect(result.manifest).toBeNull();
});

test.each([false, true])('a distribution hold blocks publish with draft=%s', (draft) => {
  const result = runRelease(['publish', ...(draft ? ['--draft'] : [])], false, false);
  expect(result.exitCode).toBe(1);
  expect(result.error).toContain('redistribution is on hold');
  expect(result.calls).toEqual([]);
  expect(result.manifest).toBeNull();
});

test('a distribution hold still allows a local manifest', () => {
  const result = runRelease(['manifest'], false, false);
  expect(result.exitCode).toBe(0);
  expect(result.manifest.version).toBe('v1.2.3');
  expect(result.calls).toEqual([]);
});

test('publish requires the native source archive before writing anything', () => {
  const result = runRelease(['publish'], false, true, false);
  expect(result.exitCode).toBe(1);
  expect(result.error).toContain('Missing native source archive');
  expect(result.calls).toEqual([]);
  expect(result.manifest).toBeNull();
});

test.each([['--notes'], ['--notes', '--draft'], ['--notes', 'missing.md']])(
  'invalid release notes %j fail before any command or manifest write',
  (...args) => {
    const result = runRelease(['publish', ...args]);
    expect(result.exitCode).toBe(1);
    expect(result.error).toContain('Provide an existing notes file');
    expect(result.calls).toEqual([]);
    expect(result.manifest).toBeNull();
  },
);
