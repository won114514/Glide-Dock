import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtemp, mkdir, readFile, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { publishCnb } from './publish-cnb.mjs';

const git = (args, cwd) => execFileSync('git', args, { cwd, encoding: 'utf8', timeout: 120000, stdio: ['ignore', 'pipe', 'pipe'] }).trim();
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const pause = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));

export async function mirrorGithubRelease({
  tag, repository, githubRepository = 'won114514/Glide-Dock', token, githubToken, cwd = process.cwd(),
  fetchImpl = fetch, runGit = args => git(args, cwd), publish = publishCnb,
  sleep = pause, attempts = 40, log = console.log, temporaryRoot = os.tmpdir(), publication = 'auto',
}) {
  if (!token) throw new Error('CNB_TOKEN is required to mirror release files.');
  if (!['auto', 'release', 'commit'].includes(publication)) throw new Error('CNB publication must be auto, release, or commit.');
  if (!/^[A-Za-z0-9_.-]+(?:\/[A-Za-z0-9_.-]+)+$/.test(repository ?? '')) throw new Error('Invalid CNB repository.');
  if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(githubRepository)) throw new Error('Invalid GitHub repository.');
  if (!/^v\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?$/.test(tag ?? '')) throw new Error('Invalid version tag.');
  async function request(route, allowMissing = false) {
    const response = await fetchImpl('https://api.github.com/repos/' + githubRepository + route, {
      headers: { Accept: 'application/vnd.github+json', 'User-Agent': 'Glide-Dock-CNB-release-mirror',
        ...(githubToken ? { Authorization: 'Bearer ' + githubToken } : {}), },
      redirect: 'error', signal: AbortSignal.timeout(30000),
    });
    if (allowMissing && response.status === 404) return null;
    if (!response.ok) throw new Error('GitHub release lookup failed (HTTP ' + response.status + ').');
    return response.json();
  }
  let release;
  const executableName = 'Glide-Dock-' + tag + '-Setup.exe';
  const names = [executableName, executableName + '.sha256'];
  for (let attempt = 0; attempt < attempts; attempt++) {
    release = await request('/releases/tags/' + encodeURIComponent(tag), true);
    if (release && !release.draft && names.every(name => release.assets?.some(asset => asset.name === name))) break;
    release = null;
    if (attempt + 1 < attempts) {
      log('Waiting for GitHub installer assets for ' + tag + '...');
      await sleep(30000);
    }
  }
  if (!release || release.tag_name !== tag) throw new Error('GitHub release assets are not ready for ' + tag + '.');
  let remoteObject = (await request('/git/ref/tags/' + encodeURIComponent(tag))).object;
  for (let depth = 0; remoteObject?.type === 'tag' && depth < 4; depth++) {
    remoteObject = (await request('/git/tags/' + remoteObject.sha)).object;
  }
  if (remoteObject?.type !== 'commit' || !/^[a-f0-9]{40}$/.test(remoteObject.sha)) throw new Error('GitHub tag did not resolve to a commit.');
  // Fetch from CNB: its immutable tag must match the GitHub source used to build the installer.
  runGit(['fetch', 'https://cnb.cool/' + repository + '.git', 'refs/tags/' + tag + ':refs/tags/' + tag]);
  const commit = runGit(['rev-parse', 'refs/tags/' + tag + '^{commit}']);
  if (commit !== remoteObject.sha) throw new Error('GitHub and CNB version tags point to different commits.');
  const scratch = await mkdtemp(path.join(temporaryRoot, 'glide-release-mirror-'));
  const assetsDirectory = path.join(scratch, 'assets');
  await mkdir(assetsDirectory);
  const files = new Map();
  async function downloadVerifiedAsset(name) {
    const asset = release.assets.find(asset => asset.name === name);
    if (!asset) throw new Error('GitHub release is missing expected asset: ' + name);
    const url = new URL(asset.browser_download_url);
    if (url.origin !== 'https://github.com' || url.pathname !== '/' + githubRepository + '/releases/download/' + tag + '/' + name) {
      throw new Error('GitHub returned an unexpected installer download URL.');
    }
    // Public downloads may redirect to signed storage. Send neither GitHub nor CNB credentials.
    const response = await fetchImpl(url.href, { signal: AbortSignal.timeout(180000) });
    if (!response.ok) throw new Error('Installer download failed (HTTP ' + response.status + '): ' + name);
    const bytes = Buffer.from(await response.arrayBuffer());
    if (bytes.length !== Number(asset.size)) throw new Error('Downloaded asset size differs from GitHub: ' + name);
    if (asset.digest?.startsWith('sha256:') && asset.digest.slice(7) !== hash(bytes)) throw new Error('GitHub asset digest mismatch: ' + name);
    files.set(name, bytes);
    await writeFile(path.join(assetsDirectory, name), bytes);
    return bytes;
  }
  for (const name of names) await downloadVerifiedAsset(name);
  const checksum = files.get(names[1]).toString('utf8').trim().match(/^([a-fA-F0-9]{64})\s+\*?(.+)$/);
  if (!checksum || checksum[1].toLowerCase() !== hash(files.get(executableName)) || checksum[2] !== executableName) {
    throw new Error('Downloaded installer does not match its SHA-256 file.');
  }
  const fontManifestName = 'Glide-Dock-fonts-manifest.json';
  if (release.assets.some(asset => asset.name === fontManifestName)) {
    const manifestBytes = await downloadVerifiedAsset(fontManifestName);
    let manifest;
    try { manifest = JSON.parse(manifestBytes.toString('utf8')); }
    catch { throw new Error('Downloaded font manifest JSON is invalid.'); }
    if (manifest?.version !== 1 || !Array.isArray(manifest?.fonts)) {
      throw new Error('Downloaded font manifest format is invalid.');
    }
    for (const font of manifest.fonts) {
      if (!/^Glide-Dock-font-[a-z0-9-]+\.zip$/.test(font?.archive ?? '') || !/^[a-fA-F0-9]{64}$/.test(font?.sha256 ?? '')) {
        throw new Error('Downloaded font manifest contains an invalid archive entry.');
      }
      const archiveBytes = await downloadVerifiedAsset(font.archive);
      if (archiveBytes.length !== Number(font.archive_bytes) || hash(archiveBytes) !== font.sha256.toLowerCase()) {
        throw new Error('Downloaded font archive checksum mismatch: ' + font.archive);
      }
    }
  }
  const sourceDirectory = path.join(scratch, 'source');
  runGit(['worktree', 'add', '--detach', sourceDirectory, commit]);
  log('Verified GitHub installer SHA-256: ' + hash(files.get(executableName)));
  // The tag is already in CNB. Do not move main backward when mirroring an older release.
  return publish({ repository, tag, token, cwd: sourceDirectory, assetsDirectory, syncSource: false, publication, fetchImpl, log });
}

async function main() {
  const { values } = parseArgs({ options: { tag: { type: 'string' }, publication: { type: 'string', default: 'auto' } } });
  let tag = values.tag;
  if (!tag && process.env.CNB_IS_TAG === 'true') tag = process.env.CNB_BRANCH;
  if (!tag) {
    const cargo = await readFile('Cargo.toml', 'utf8');
    const version = cargo.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
    if (!version) throw new Error('Cannot read workspace release version.');
    tag = 'v' + version;
  }
  await mirrorGithubRelease({ tag, repository: process.env.CNB_REPO_SLUG ?? process.env.CNB_REPOSITORY,
    githubRepository: process.env.GITHUB_REPOSITORY ?? 'won114514/Glide-Dock', token: process.env.CNB_TOKEN,
    githubToken: process.env.GITHUB_TOKEN ?? process.env.GH_TOKEN, publication: values.publication });
}
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { await main(); }
  catch (error) {
    let message = error instanceof Error ? error.message : String(error);
    for (const credential of [process.env.CNB_TOKEN, process.env.GITHUB_TOKEN, process.env.GH_TOKEN]) {
      if (credential) message = message.replaceAll(credential, '[redacted]');
    }
    console.error(message);
    process.exitCode = 1;
  }
}
