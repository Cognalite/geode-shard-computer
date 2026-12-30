export interface HelperReleaseManifest {
  version: string;
  releaseTag: string;
  assetName: string;
  downloadUrl: string;
  /** 64-character lowercase hex SHA-256 digest of the pinned release binary. */
  sha256: string;
}

export const HELPER_RELEASE_MANIFEST: HelperReleaseManifest = {
  version: '1.0.0',
  releaseTag: 'v1.0.0',
  assetName: 'geode-computer-host-win32-x64.exe',
  downloadUrl:
    'https://github.com/Cognalite/geode-shard-computer/releases/download/v1.0.0/geode-computer-host-win32-x64.exe',
  sha256: '455025cb8b4b1deec51f204d3b603b582af13c3b4ae24ea596be49837d7a9f9f',
};
