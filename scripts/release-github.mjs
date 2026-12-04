// Generates the `latest.json` updater manifest from the built NSIS bundle
// and publishes it to GitHub Releases. The updater endpoint in
// tauri.conf.json polls `<repo>/releases/latest/download/latest.json`, so a
// release is only visible to clients while it is the repo's latest
// *non-prerelease, non-draft* release — never pass --prerelease to gh.
//
//   bun ./scripts/release-github.mjs manifest [--notes <file>]
//   bun ./scripts/release-github.mjs publish  [--notes <file>] [--draft]
//
// `manifest` writes latest.json next to the installer in
// src-tauri/target/release/bundle/nsis. `publish` additionally creates (or
// updates) the GitHub release via the `gh` CLI and uploads the installer,
// its .sig, latest.json, and the matching native source archives.

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const rootDir = path.resolve(import.meta.dirname, '..');
const tauriConfigPath = path.join(rootDir, 'src-tauri', 'tauri.conf.json');
const bundleDir = path.join(rootDir, 'src-tauri', 'target', 'release', 'bundle', 'nsis');
const usage =
  'Usage: bun ./scripts/release-github.mjs <manifest|publish> [--notes <file>] [--draft]';

function fail(message) {
  console.error(message);
  process.exit(1);
}

const tauriConfig = JSON.parse(fs.readFileSync(tauriConfigPath, 'utf8'));
const version = tauriConfig.version;
const tag = `v${version}`;

// Owner/repo follows the updater endpoint so a fork or rename needs no
// script change.
const endpoint = tauriConfig.plugins?.updater?.endpoints?.[0] ?? '';
const repoMatch = endpoint.match(
  /^https:\/\/github\.com\/([^/]+\/[^/]+)\/releases\/latest\/download\/latest\.json$/,
);
if (!repoMatch) {
  fail(`Cannot derive the releases repo from updater endpoint: ${endpoint}`);
}
const repo = repoMatch[1];

const args = process.argv.slice(2);
const mode = args[0];
const notesFlag = args.indexOf('--notes');
const notesPath = notesFlag >= 0 ? args[notesFlag + 1] : null;
const draft = args.includes('--draft');

if (!['manifest', 'publish'].includes(mode)) {
  fail(usage);
}
if (notesFlag >= 0 && (!notesPath || notesPath.startsWith('--') || !fs.existsSync(notesPath))) {
  fail('Provide an existing notes file after --notes.');
}
for (const [index, arg] of args.entries()) {
  if (index === 0 || index === notesFlag || (notesFlag >= 0 && index === notesFlag + 1)) continue;
  if (arg === '--draft' && mode === 'publish') continue;
  fail(`Unexpected release argument: ${arg}\n${usage}`);
}

function findInstallerAssets() {
  if (!fs.existsSync(bundleDir)) {
    fail(`No NSIS bundle directory at ${bundleDir} — run bun run tauri:build first.`);
  }
  const entries = fs.readdirSync(bundleDir);
  // Match the exact current product+version so a stale installer left in the
  // bundle dir can never be shipped by accident.
  const stem = `${tauriConfig.productName}_${version}_`;
  const installers = entries.filter(
    (name) => name.startsWith(stem) && /_(?:x64|arm64)-setup\.exe$/.test(name),
  );
  if (installers.length > 1) {
    fail(`Multiple ${stem}*-setup.exe installers found in ${bundleDir}.`);
  }
  const installer = installers[0];
  if (!installer) {
    fail(`No ${stem}*-setup.exe found in ${bundleDir}.`);
  }
  const updaterSignature = `${installer}.sig`;
  if (!entries.includes(updaterSignature)) {
    fail(
      `Missing updater signature ${updaterSignature}. Signed artifacts require a signed build (bun run tauri:build, not :unsigned).`,
    );
  }
  const platform = installer.includes('_x64-setup.exe') ? 'windows-x86_64' : 'windows-aarch64';
  return { updaterBundle: installer, updaterSignature, platform };
}

function writeManifest() {
  const { updaterBundle, updaterSignature, platform } = findInstallerAssets();
  const signatureText = fs.readFileSync(path.join(bundleDir, updaterSignature), 'utf8').trim();
  if (!signatureText) {
    fail(`Signature file is empty: ${updaterSignature}`);
  }
  const trustedComment = Buffer.from(signatureText, 'base64')
    .toString('utf8')
    .split('\n')
    .find((line) => line.startsWith('trusted comment: '));
  if (!trustedComment?.trimEnd().split('\t').includes(`version:${version}`)) {
    fail(`Updater signature must include version:${version}. Rebuild the signed installer.`);
  }

  const notes = notesPath ? fs.readFileSync(notesPath, 'utf8').trim() : `Stremiro ${tag}`;

  const manifest = {
    version: tag,
    notes,
    pub_date: new Date().toISOString(),
    platforms: {
      [platform]: {
        signature: signatureText,
        url: `https://github.com/${repo}/releases/download/${tag}/${encodeURIComponent(updaterBundle)}`,
      },
    },
  };

  const manifestPath = path.join(bundleDir, 'latest.json');
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`Wrote ${path.relative(rootDir, manifestPath)} for ${tag} (${platform})`);
  return { updaterBundle, updaterSignature };
}

function publishRelease() {
  const provenancePath = path.join(rootDir, 'src-tauri', 'lib', 'PROVENANCE.txt');
  if (
    !fs.existsSync(provenancePath) ||
    !fs.readFileSync(provenancePath, 'utf8').split(/\r?\n/).includes('Public redistribution: ready')
  ) {
    fail('Native runtime redistribution is on hold. See src-tauri/lib/PROVENANCE.txt.');
  }

  const nativeSources = ['native-sources.tar.xz', 'native-dependencies.tar'].map((name) =>
    path.join(bundleDir, `${tauriConfig.productName}_${version}_${name}`),
  );
  for (const archive of nativeSources) {
    const stat = fs.statSync(archive, { throwIfNoEntry: false });
    if (!stat?.isFile() || stat.size === 0) {
      fail(`Missing native source archive: ${path.basename(archive)}`);
    }
  }

  execFileSync('gh', ['--version'], { stdio: 'ignore' });
  execFileSync('bun', [path.join(rootDir, 'scripts', 'release-version.mjs'), 'check', tag], {
    cwd: rootDir,
    stdio: 'inherit',
  });

  const { updaterBundle, updaterSignature } = writeManifest();
  const assets = [updaterBundle, updaterSignature, 'latest.json'].map((name) =>
    path.join(bundleDir, name),
  );
  assets.push(...nativeSources);
  const notesArgs = notesPath ? ['--notes-file', notesPath] : ['--notes', `Stremiro ${tag}`];

  let isDraft;
  try {
    isDraft =
      execFileSync(
        'gh',
        ['release', 'view', tag, '--repo', repo, '--json', 'isDraft', '--jq', '.isDraft'],
        { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] },
      ).trim() === 'true';
  } catch {
    isDraft = undefined;
  }

  if (isDraft !== undefined) {
    if (draft && !isDraft) fail(`Cannot update published release ${tag} with --draft.`);
    execFileSync('gh', ['release', 'upload', tag, ...assets, '--clobber', '--repo', repo], {
      stdio: 'inherit',
    });
    if (!draft || notesPath) {
      execFileSync(
        'gh',
        [
          'release',
          'edit',
          tag,
          ...(!draft ? ['--draft=false', '--latest'] : []),
          ...(notesPath ? notesArgs : []),
          '--repo',
          repo,
        ],
        {
          stdio: 'inherit',
        },
      );
    }
    console.log(`Updated existing release ${tag}.`);
  } else {
    execFileSync(
      'gh',
      [
        'release',
        'create',
        tag,
        ...assets,
        '--verify-tag',
        '--repo',
        repo,
        '--title',
        `Stremiro ${tag}`,
        ...notesArgs,
        ...(draft ? ['--draft'] : []),
      ],
      { stdio: 'inherit' },
    );
    console.log(`Created release ${tag}.`);
  }

  console.log(
    `Release must stay non-prerelease and latest for the updater endpoint: https://github.com/${repo}/releases/latest/download/latest.json`,
  );
}

if (mode === 'manifest') {
  writeManifest();
} else {
  publishRelease();
}
