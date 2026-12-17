import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = fileURLToPath(new URL('../../..', import.meta.url));
const currentRepo = 'dandibbert/openless';
const legacyRepo = 'appergb/openless';

const repositoryReferences = [
  '.github/ISSUE_TEMPLATE/config.yml',
  '.github/workflows/build.yml',
  '.github/workflows/ci.yml',
  '.github/workflows/distribute.yml',
  '.github/workflows/release.yml',
  'Casks/openless.rb',
  'README.md',
  'README.zh.md',
  'USAGE.md',
  'scripts/cicd/lib/release/manifest.mjs',
  'openless-all/app/src-tauri/src/android/updater_logic.rs',
  'openless-all/app/src-tauri/src/commands/mod.rs',
  'openless-all/app/src-tauri/src/commands/settings.rs',
  'openless-all/app/src-tauri/src/update_source.rs',
  'openless-all/app/src-tauri/src/update_source/android.rs',
  'openless-all/app/src-tauri/tauri.conf.json',
  'openless-all/desktop/src/update_source.rs',
  'openless-all/desktop/src/updates.rs',
  'openless-all/desktop/ui/src/updates.rs',
  'openless-all/desktop/ui/src/settings/about.rs',
  'openless-all/desktop/ui/src/settings/mod.rs',
  'openless-all/app/src/features/settings/shell/SettingsModal.tsx',
  'openless-all/app/src/features/settings/sections/AboutSection.tsx',
];

for (const relativePath of repositoryReferences) {
  const content = await readFile(join(repoRoot, relativePath), 'utf8');
  assert(
    !content.includes(legacyRepo),
    `${relativePath} still references the pre-transfer repository`,
  );
}

const tauriConfig = JSON.parse(
  await readFile(join(repoRoot, 'openless-all/app/src-tauri/tauri.conf.json'), 'utf8'),
);
const updaterEndpoints = tauriConfig?.plugins?.updater?.endpoints;
assert(
  Array.isArray(updaterEndpoints) && updaterEndpoints.length > 0,
  'desktop updater endpoints are missing',
);

// This fork publishes update manifests to its own GitHub Releases. Protect the
// fork against silently switching users to the upstream project's update CDN.
for (const relativePath of [
  'openless-all/app/src-tauri/src/update_source.rs',
  'openless-all/app/src-tauri/src/update_source/android.rs',
  'openless-all/desktop/src/update_source.rs',
  'openless-all/desktop/src/updates.rs',
  'openless-all/app/crates/openless-desktop-host/src/update_source/artifact_fallback.rs',
]) {
  const updateSource = await readFile(join(repoRoot, relativePath), 'utf8');
  assert(updateSource.includes(currentRepo), `${relativePath} must use the current fork`);
  assert(
    !updateSource.includes('api.github.com/repos/Open-Less/openless'),
    `${relativePath} must not query upstream GitHub Releases`,
  );
  assert(
    !updateSource.includes('Some("dl.aeoform.com")'),
    `${relativePath} must not allowlist the upstream CDN`,
  );
}
const desktopPubkey = (
  await readFile(join(repoRoot, 'openless-all/desktop/updater.pub'), 'utf8')
).trim();
assert.equal(
  desktopPubkey,
  tauriConfig.plugins.updater.pubkey,
  'GPUI desktop updater.pub fork signing key changed',
);
for (const endpoint of updaterEndpoints) {
  assert(
    endpoint.includes(currentRepo) && endpoint.includes('/releases/latest/download/'),
    `desktop updater endpoint must point at the fork release: ${endpoint}`,
  );
  assert(
    endpoint.includes('{{target}}') && endpoint.includes('{{arch}}'),
    `desktop updater endpoint must keep the {{target}}/{{arch}} placeholders: ${endpoint}`,
  );
}

console.log('repository-owner-contract.test.mjs passed');
