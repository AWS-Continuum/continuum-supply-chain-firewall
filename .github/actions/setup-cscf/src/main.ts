import * as core from '@actions/core';
import * as tc from '@actions/tool-cache';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { clean, maxSatisfying, rcompare } from 'semver';

// cscf is released from this public repo (open-source, GitHub-native).
export const OWNER = 'AWS-Continuum';
export const REPO = 'continuum-supply-chain-firewall';

export interface Target {
  triple: string;
  ext: 'tar.gz' | 'zip';
}

// The six targets the cscf release publishes, keyed by Node's process.platform / process.arch.
export const TARGETS: Record<string, Record<string, Target>> = {
  linux: {
    x64: { triple: 'x86_64-unknown-linux-musl', ext: 'tar.gz' },
    arm64: { triple: 'aarch64-unknown-linux-musl', ext: 'tar.gz' },
  },
  darwin: {
    x64: { triple: 'x86_64-apple-darwin', ext: 'tar.gz' },
    arm64: { triple: 'aarch64-apple-darwin', ext: 'tar.gz' },
  },
  win32: {
    x64: { triple: 'x86_64-pc-windows-msvc', ext: 'zip' },
    arm64: { triple: 'aarch64-pc-windows-msvc', ext: 'zip' },
  },
};

export interface Release {
  tag_name: string;
  draft: boolean;
  prerelease: boolean;
  assets: Array<{ name: string; browser_download_url: string }>;
}

export function resolveTarget(
  platform: string = process.platform,
  arch: string = process.arch,
): Target {
  const target = TARGETS[platform]?.[arch];
  if (!target) {
    throw new Error(
      `unsupported platform: ${platform}/${arch}. ` +
        'cscf ships for Linux, macOS and Windows on x86_64 and arm64.',
    );
  }
  return target;
}

// Newest non-prerelease release whose version satisfies `range` ("latest" = newest of all).
export function pickRelease(releases: Release[], range: string): Release {
  const byVersion = new Map<string, Release>();
  for (const r of releases) {
    if (r.draft || r.prerelease) continue;
    const v = clean(r.tag_name.replace(/^v/, ''));
    if (v && !byVersion.has(v)) byVersion.set(v, r);
  }
  const versions = [...byVersion.keys()];
  const picked =
    range === 'latest' ? versions.sort(rcompare)[0] : maxSatisfying(versions, range);
  if (!picked) {
    throw new Error(
      `no cscf release matches "${range}" (available: ${versions.join(', ') || 'none'})`,
    );
  }
  return byVersion.get(picked)!;
}

export function verifyChecksum(file: string, assetName: string, sha256sums: string): void {
  const expected = sha256sums
    .split('\n')
    .map((line) => line.trim().split(/\s+/))
    .find(([, name]) => name?.replace(/^\*/, '') === assetName)?.[0]
    ?.toLowerCase();
  if (!expected) {
    throw new Error(`SHA256SUMS has no entry for ${assetName}`);
  }
  const actual = createHash('sha256').update(readFileSync(file)).digest('hex');
  if (expected !== actual) {
    throw new Error(`checksum mismatch for ${assetName}: expected ${expected}, got ${actual}`);
  }
}

async function listReleases(token: string): Promise<Release[]> {
  const res = await fetch(`https://api.github.com/repos/${OWNER}/${REPO}/releases?per_page=100`, {
    headers: {
      accept: 'application/vnd.github+json',
      'user-agent': 'setup-cscf',
      'x-github-api-version': '2022-11-28',
      ...(token ? { authorization: `Bearer ${token}` } : {}),
    },
  });
  if (!res.ok) {
    throw new Error(`GitHub releases API returned ${res.status} ${res.statusText}`);
  }
  return (await res.json()) as Release[];
}

export async function run(): Promise<void> {
  const range = core.getInput('version') || '1.x';
  const failClosed = /^(1|true|yes|on)$/i.test(core.getInput('fail-closed'));
  const endpoint = core.getInput('endpoint');
  const token = core.getInput('token');

  const target = resolveTarget();
  const release = pickRelease(await listReleases(token), range);
  const version = clean(release.tag_name.replace(/^v/, ''))!;

  // Reuse the tool cache if this version/target is already installed on the runner.
  let dir = tc.find('cscf', version, target.triple);
  if (!dir) {
    // Real asset names embed the version, e.g. cscf-1.0.1-x86_64-unknown-linux-musl.tar.gz
    const assetName = `cscf-${version}-${target.triple}.${target.ext}`;
    const asset = release.assets.find((a) => a.name === assetName);
    const sums = release.assets.find((a) => a.name === 'SHA256SUMS');
    if (!asset || !sums) {
      throw new Error(`release ${release.tag_name} is missing ${assetName} or SHA256SUMS`);
    }

    const auth = token ? `Bearer ${token}` : undefined;
    const archive = await tc.downloadTool(asset.browser_download_url, undefined, auth);
    const sumsFile = await tc.downloadTool(sums.browser_download_url, undefined, auth);

    // Integrity gate: a mismatch stops the job (this is NOT the cscf fail-closed posture).
    verifyChecksum(archive, assetName, readFileSync(sumsFile, 'utf8'));

    const extracted =
      target.ext === 'zip' ? await tc.extractZip(archive) : await tc.extractTar(archive);
    // NOTE: assumes the `cscf` binary sits at the archive root. Confirm the archive's
    // internal layout against a real asset; if it is nested, cache that subdirectory instead.
    dir = await tc.cacheDir(extracted, 'cscf', version, target.triple);
  }

  core.addPath(dir);
  if (failClosed) core.exportVariable('CSCF_FAIL_CLOSED', '1');
  if (endpoint) core.exportVariable('AWS_ENDPOINT_URL_CONTINUUM', endpoint);
  core.setOutput('version', version);
  core.setOutput('path', dir);

  const bin = process.platform === 'win32' ? 'cscf.exe' : 'cscf';
  core.info(execFileSync(bin, ['--version'], { encoding: 'utf8' }).trim());
}

// Execute only as the action entrypoint, not when imported by tests.
if (require.main === module) {
  run().catch((err: unknown) => core.setFailed(err instanceof Error ? err.message : String(err)));
}
