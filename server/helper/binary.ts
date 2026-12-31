import { createHash } from 'node:crypto';
import { existsSync, readdirSync, statSync } from 'node:fs';
import { copyFile, mkdir, rename, rm, stat } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { findExecutable, runProgram } from '@geode/shard-sdk/server';
import bundledHelperAsset from '../../bin/geode-computer-host-win32-x64.exe' with { type: 'file' };
import type { HelperBinarySource, HelperStatus } from '../../shared/types';
import { HELPER_RELEASE_MANIFEST, type HelperReleaseManifest } from './manifest';

const SHA256_RE = /^[a-f0-9]{64}$/;
const MAX_HELPER_BYTES = 48 * 1024 * 1024; // 48 MiB hard bound
const BUNDLED_HELPER_ASSET_PATH = resolve(dirname(fileURLToPath(import.meta.url)), bundledHelperAsset);

export interface BinaryResolverOptions {
  storagePath: string;
  shardRoot?: string;
  manifest?: HelperReleaseManifest;
  env?: Record<string, string | undefined>;
  fetchFn?: typeof fetch;
  onProgress?: (state: 'downloading' | 'building', detail: string) => void;
}

export interface ResolvedBinary {
  path: string;
  source: HelperBinarySource;
  sourceLabel: string;
  sha256Verified: boolean;
}

export function defaultShardRoot(): string {
  const here = dirname(fileURLToPath(import.meta.url));
  return join(here, '..', '..');
}

export async function computeFileSha256(filePath: string): Promise<string> {
  const file = Bun.file(filePath);
  const hash = createHash('sha256');
  const stream = file.stream();
  for await (const chunk of stream) {
    hash.update(chunk);
  }
  return hash.digest('hex').toLowerCase();
}

export async function verifyFileSha256(filePath: string, expectedSha256: string): Promise<boolean> {
  const normalized = expectedSha256.trim().toLowerCase();
  if (!SHA256_RE.test(normalized)) return false;
  if (!existsSync(filePath)) return false;
  const actual = await computeFileSha256(filePath);
  return actual === normalized;
}

function newestMtimeMs(dir: string): number {
  let latest = 0;
  if (!existsSync(dir)) return 0;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      latest = Math.max(latest, newestMtimeMs(full));
    } else if (entry.isFile()) {
      try {
        latest = Math.max(latest, statSync(full).mtimeMs);
      } catch {}
    }
  }
  return latest;
}

function isLocalBuildStale(helperDir: string, binaryPath: string): boolean {
  if (!existsSync(binaryPath)) return true;
  try {
    const binMtime = statSync(binaryPath).mtimeMs;
    const srcMtime = newestMtimeMs(join(helperDir, 'src'));
    const cargoMtime = existsSync(join(helperDir, 'Cargo.toml'))
      ? statSync(join(helperDir, 'Cargo.toml')).mtimeMs
      : 0;
    const buildRsMtime = existsSync(join(helperDir, 'build.rs'))
      ? statSync(join(helperDir, 'build.rs')).mtimeMs
      : 0;
    return Math.max(srcMtime, cargoMtime, buildRsMtime) > binMtime + 500;
  } catch {
    return true;
  }
}

export class HelperBinaryResolver {
  private readonly storagePath: string;
  private readonly shardRoot: string;
  private readonly hasCustomShardRoot: boolean;
  private readonly manifest: HelperReleaseManifest;
  private readonly env: Record<string, string | undefined>;
  private readonly fetchFn: typeof fetch;
  private readonly onProgress?: (state: 'downloading' | 'building', detail: string) => void;
  private inflight: Promise<ResolvedBinary> | null = null;

  constructor(options: BinaryResolverOptions) {
    this.storagePath = options.storagePath;
    this.hasCustomShardRoot = options.shardRoot !== undefined;
    this.shardRoot = options.shardRoot ?? defaultShardRoot();
    this.manifest = options.manifest ?? HELPER_RELEASE_MANIFEST;
    this.env = options.env ?? process.env;
    this.fetchFn = options.fetchFn ?? fetch;
    this.onProgress = options.onProgress;
  }

  get helperDir(): string {
    return join(this.shardRoot, 'helper');
  }

  get localCargoToml(): string {
    return join(this.helperDir, 'Cargo.toml');
  }

  get localReleaseBinary(): string {
    return join(this.helperDir, 'target', 'release', 'geode-computer-host.exe');
  }

  get bundledReleaseBinary(): string {
    const repoBinary = join(this.shardRoot, 'bin', this.manifest.assetName);
    if (this.hasCustomShardRoot || existsSync(repoBinary)) {
      return repoBinary;
    }
    return BUNDLED_HELPER_ASSET_PATH;
  }

  get cachedReleaseBinary(): string {
    return join(this.storagePath, 'bin', `geode-computer-host-${this.manifest.version}.exe`);
  }

  canBuildLocally(): boolean {
    return existsSync(this.localCargoToml) && !!findExecutable('cargo', { env: this.env });
  }

  /** Non-mutating inspection used by `/ready` and Settings UI status. */
  async inspect(): Promise<HelperStatus> {
    const canBuild = this.canBuildLocally();

    // 1. Explicit env override
    const envPath = this.env.GEODE_COMPUTER_HOST_PATH?.trim();
    if (envPath) {
      if (existsSync(envPath)) {
        return {
          ready: true,
          state: 'ready',
          version: this.manifest.version,
          source: 'env',
          sourceLabel: 'Environment override (GEODE_COMPUTER_HOST_PATH)',
          binaryPath: envPath,
          sha256Verified: false,
          canBuildLocally: canBuild,
          detail: `Using custom helper at ${envPath}`,
        };
      }
      return {
        ready: false,
        state: 'error',
        version: this.manifest.version,
        source: 'missing',
        sourceLabel: 'Missing override binary',
        binaryPath: envPath,
        sha256Verified: false,
        canBuildLocally: canBuild,
        detail: `GEODE_COMPUTER_HOST_PATH does not exist: ${envPath}`,
        error: `GEODE_COMPUTER_HOST_PATH does not exist: ${envPath}`,
      };
    }

    // 2. Local dev checkout release binary
    if (existsSync(this.localCargoToml) && existsSync(this.localReleaseBinary)) {
      const stale = isLocalBuildStale(this.helperDir, this.localReleaseBinary);
      return {
        ready: true,
        state: 'ready',
        version: this.manifest.version,
        source: 'local_cargo',
        sourceLabel: stale ? 'Local Cargo build (rebuild recommended)' : 'Local Cargo build',
        binaryPath: this.localReleaseBinary,
        sha256Verified: false,
        canBuildLocally: canBuild,
        detail: stale
          ? 'Local dev helper is older than helper/src; will rebuild automatically.'
          : 'Local Cargo release build ready.',
      };
    }

    // 3. Cached verified release binary
    const hasPinnedSha = SHA256_RE.test(this.manifest.sha256);
    let cachedTampered = false;
    if (existsSync(this.cachedReleaseBinary) && hasPinnedSha) {
      const ok = await verifyFileSha256(this.cachedReleaseBinary, this.manifest.sha256);
      if (ok) {
        return {
          ready: true,
          state: 'ready',
          version: this.manifest.version,
          source: 'prebuilt_verified',
          sourceLabel: 'Prebuilt (SHA-256 verified)',
          binaryPath: this.cachedReleaseBinary,
          sha256Verified: true,
          canBuildLocally: canBuild,
          detail: `Verified Windows helper v${this.manifest.version} ready.`,
        };
      }
      cachedTampered = true;
    }

    // 4. Bundled verified release binary shipped inside the Shard repo (`bin/<assetName>`).
    if (existsSync(this.bundledReleaseBinary) && hasPinnedSha) {
      const ok = await verifyFileSha256(this.bundledReleaseBinary, this.manifest.sha256);
      if (ok) {
        return {
          ready: true,
          state: 'ready',
          version: this.manifest.version,
          source: 'bundled_verified',
          sourceLabel: 'Bundled (SHA-256 verified)',
          binaryPath: this.bundledReleaseBinary,
          sha256Verified: true,
          canBuildLocally: canBuild,
          detail: `Bundled Windows helper v${this.manifest.version} ready.`,
        };
      }
    }

    if (cachedTampered) {
      return {
        ready: false,
        state: 'setup_needed',
        version: this.manifest.version,
        source: 'missing',
        sourceLabel: 'Integrity mismatch',
        binaryPath: this.cachedReleaseBinary,
        sha256Verified: false,
        canBuildLocally: canBuild,
        detail: 'Cached helper binary failed SHA-256 verification. Repair or redownload it.',
      };
    }

    const canDownload = SHA256_RE.test(this.manifest.sha256) && !!this.manifest.downloadUrl;
    return {
      ready: false,
      state: 'setup_needed',
      version: this.manifest.version,
      source: 'missing',
      sourceLabel: 'Not installed yet',
      binaryPath: null,
      sha256Verified: false,
      canBuildLocally: canBuild,
      detail: canDownload
        ? 'Windows helper binary will download automatically on first use (or click Download / Repair).'
        : canBuild
          ? 'Local Rust helper not built yet (will build automatically via Cargo).'
          : 'Windows helper binary is not installed yet.',
    };
  }

  /** Resolve a runnable helper binary, downloading/verifying or building locally as needed. */
  async ensure(options: { forceRepair?: boolean; forceRebuild?: boolean; signal?: AbortSignal } = {}): Promise<ResolvedBinary> {
    if (this.inflight && !options.forceRepair && !options.forceRebuild) {
      return this.inflight;
    }
    const work = this.ensureInner(options).finally(() => {
      if (this.inflight === work) this.inflight = null;
    });
    this.inflight = work;
    return work;
  }

  private async ensureInner(options: {
    forceRepair?: boolean;
    forceRebuild?: boolean;
    signal?: AbortSignal;
  }): Promise<ResolvedBinary> {
    // 1. Explicit GEODE_COMPUTER_HOST_PATH override (unless user explicitly requested local rebuild).
    const envPath = this.env.GEODE_COMPUTER_HOST_PATH?.trim();
    if (envPath && !options.forceRebuild) {
      if (!existsSync(envPath)) {
        throw new Error(`GEODE_COMPUTER_HOST_PATH does not exist: ${envPath}`);
      }
      return {
        path: envPath,
        source: 'env',
        sourceLabel: 'Environment override',
        sha256Verified: false,
      };
    }

    // 2. Explicit local Cargo rebuild, OR existing local dev release build when not repairing.
    if (existsSync(this.localCargoToml)) {
      const hasCargo = !!findExecutable('cargo', { env: this.env });
      if (options.forceRebuild) {
        await this.buildLocalCargo(options.signal);
        return {
          path: this.localReleaseBinary,
          source: 'local_cargo',
          sourceLabel: 'Local Cargo build',
          sha256Verified: false,
        };
      }
      if (!options.forceRepair && existsSync(this.localReleaseBinary)) {
        if (hasCargo && isLocalBuildStale(this.helperDir, this.localReleaseBinary)) {
          await this.buildLocalCargo(options.signal);
        }
        return {
          path: this.localReleaseBinary,
          source: 'local_cargo',
          sourceLabel: 'Local Cargo build',
          sha256Verified: false,
        };
      }
    }

    const hasPinnedSha = SHA256_RE.test(this.manifest.sha256);
    const hasPinnedRelease = hasPinnedSha && /^https:\/\//i.test(this.manifest.downloadUrl);

    // 3. Cached verified release binary under storage/bin/ (never locks the Shard git folder).
    if (!options.forceRepair && hasPinnedSha && existsSync(this.cachedReleaseBinary)) {
      if (await verifyFileSha256(this.cachedReleaseBinary, this.manifest.sha256)) {
        return {
          path: this.cachedReleaseBinary,
          source: 'prebuilt_verified',
          sourceLabel: 'Prebuilt (SHA-256 verified)',
          sha256Verified: true,
        };
      }
      // Corrupted or tampered cached file: remove before re-staging/re-downloading.
      await rm(this.cachedReleaseBinary, { force: true }).catch(() => {});
    }

    // 4. Bundled verified binary shipped inside the Shard (`bin/<assetName>`).
    // Stage into storage/bin/ atomically so spawning the .exe never locks the Shard git checkout on Windows.
    if (hasPinnedSha && existsSync(this.bundledReleaseBinary)) {
      if (await verifyFileSha256(this.bundledReleaseBinary, this.manifest.sha256)) {
        const binDir = dirname(this.cachedReleaseBinary);
        await mkdir(binDir, { recursive: true });
        const tempFile = join(
          binDir,
          `geode-computer-host-${this.manifest.version}.${crypto.randomUUID()}.tmp`,
        );
        try {
          await copyFile(this.bundledReleaseBinary, tempFile);
          if (!(await verifyFileSha256(tempFile, this.manifest.sha256))) {
            throw new Error('Staged bundled helper binary failed SHA-256 verification.');
          }
          await rename(tempFile, this.cachedReleaseBinary);
          return {
            path: this.cachedReleaseBinary,
            source: 'bundled_verified',
            sourceLabel: 'Bundled (SHA-256 verified)',
            sha256Verified: true,
          };
        } catch (err) {
          await rm(tempFile, { force: true }).catch(() => {});
          // If staging failed (e.g. target busy), fall back to running the verified bundled path directly.
          if (existsSync(this.cachedReleaseBinary) && (await verifyFileSha256(this.cachedReleaseBinary, this.manifest.sha256))) {
            return {
              path: this.cachedReleaseBinary,
              source: 'bundled_verified',
              sourceLabel: 'Bundled (SHA-256 verified)',
              sha256Verified: true,
            };
          }
          return {
            path: this.bundledReleaseBinary,
            source: 'bundled_verified',
            sourceLabel: 'Bundled (SHA-256 verified)',
            sha256Verified: true,
          };
        }
      }
    }

    if (hasPinnedRelease) {
      try {
        return await this.downloadAndVerifyRelease(options.signal);
      } catch (downloadError) {
        // Offline fallback to local Cargo build when available.
        if (this.canBuildLocally()) {
          await this.buildLocalCargo(options.signal);
          return {
            path: this.localReleaseBinary,
            source: 'local_cargo',
            sourceLabel: 'Local Cargo build (offline fallback)',
            sha256Verified: false,
          };
        }
        throw downloadError;
      }
    }

    if (this.canBuildLocally()) {
      await this.buildLocalCargo(options.signal);
      return {
        path: this.localReleaseBinary,
        source: 'local_cargo',
        sourceLabel: 'Local Cargo build',
        sha256Verified: false,
      };
    }

    throw new Error(
      'Windows computer-use helper binary is unavailable: no pinned release SHA-256 is configured and Rust Cargo is not installed.',
    );
  }

  async downloadAndVerifyRelease(signal?: AbortSignal): Promise<ResolvedBinary> {
    const expected = this.manifest.sha256.trim().toLowerCase();
    if (!SHA256_RE.test(expected)) {
      throw new Error('Release manifest is missing a valid pinned SHA-256 digest.');
    }
    if (!/^https:\/\//i.test(this.manifest.downloadUrl)) {
      throw new Error('Release download URL must use HTTPS.');
    }

    this.onProgress?.('downloading', `Downloading Windows helper v${this.manifest.version}…`);
    const binDir = dirname(this.cachedReleaseBinary);
    await mkdir(binDir, { recursive: true });
    const tempFile = join(binDir, `geode-computer-host-${this.manifest.version}.${crypto.randomUUID()}.tmp`);

    try {
      const response = await this.fetchFn(this.manifest.downloadUrl, {
        redirect: 'follow',
        signal: signal ? AbortSignal.any([signal, AbortSignal.timeout(120_000)]) : AbortSignal.timeout(120_000),
      });
      if (!response.ok || !response.body) {
        throw new Error(`Failed to download helper binary (HTTP ${response.status}).`);
      }
      const declared = Number(response.headers.get('content-length') ?? '0');
      if (Number.isFinite(declared) && declared > MAX_HELPER_BYTES) {
        throw new Error(`Helper binary exceeds maximum allowed size (${MAX_HELPER_BYTES} bytes).`);
      }

      const hash = createHash('sha256');
      const chunks: Uint8Array[] = [];
      let total = 0;
      const reader = response.body.getReader();
      try {
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          if (!value?.byteLength) continue;
          total += value.byteLength;
          if (total > MAX_HELPER_BYTES) {
            throw new Error(`Helper binary exceeded ${MAX_HELPER_BYTES} byte limit while downloading.`);
          }
          hash.update(value);
          chunks.push(value);
        }
      } finally {
        reader.releaseLock();
      }

      const actualSha256 = hash.digest('hex').toLowerCase();
      if (actualSha256 !== expected) {
        throw new Error(
          `Helper binary SHA-256 verification failed: expected ${expected}, got ${actualSha256}. Refusing to install unverified binary.`,
        );
      }

      const merged = new Uint8Array(total);
      let offset = 0;
      for (const chunk of chunks) {
        merged.set(chunk, offset);
        offset += chunk.byteLength;
      }

      await Bun.write(tempFile, merged);
      // Verify file written to disk before atomic rename.
      const diskInfo = await stat(tempFile);
      if (diskInfo.size !== total || total < 16) {
        throw new Error('Downloaded helper binary write verification failed.');
      }
      await rename(tempFile, this.cachedReleaseBinary);

      return {
        path: this.cachedReleaseBinary,
        source: 'prebuilt_verified',
        sourceLabel: 'Prebuilt (SHA-256 verified)',
        sha256Verified: true,
      };
    } catch (error) {
      await rm(tempFile, { force: true }).catch(() => {});
      throw error;
    }
  }

  private async buildLocalCargo(signal?: AbortSignal): Promise<void> {
    const cargo = findExecutable('cargo', { env: this.env });
    if (!cargo) {
      throw new Error('Cargo was not found on PATH; cannot build local Windows helper.');
    }
    this.onProgress?.('building', 'Building local Rust helper (cargo build --release)…');
    const result = await runProgram(cargo, ['build', '--release'], {
      cwd: this.helperDir,
      env: this.env,
      signal,
      timeoutMs: 300_000,
    });
    if (result.code !== 0 || result.stopped || result.timedOut) {
      const detail = (result.stderr || result.stdout).trim().slice(-1200);
      throw new Error(`Local Rust helper build failed (exit ${result.code}): ${detail}`);
    }
    if (!existsSync(this.localReleaseBinary)) {
      throw new Error(`Cargo succeeded but binary was not found at ${this.localReleaseBinary}.`);
    }
  }
}
