import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import yaml from 'js-yaml';

const workflow = (name) =>
  yaml.load(readFileSync(new URL(`../../../.github/workflows/${name}`, import.meta.url), 'utf8'));
const release = workflow('release.yml');
const build = workflow('build.yml');
const preflight = release.jobs.preflight.steps;
const tagStep = preflight.find((step) => step.id === 'meta');
assert.match(tagStep?.run ?? '', /git merge-base --is-ancestor/);
assert.match(tagStep?.run ?? '', /remote_tag_sha/);
const signingStep = preflight.find((step) => step.env?.TAURI_SIGNING_PRIVATE_KEY);
assert(signingStep?.env?.TAURI_SIGNING_PRIVATE_KEY);
assert.match(signingStep.run, /TAURI_SIGNING_PRIVATE_KEY:\?/);
assert(preflight.indexOf(tagStep) < preflight.indexOf(signingStep));
assert.equal(release.jobs.packages.uses, './.github/workflows/build.yml');
assert.equal(release.jobs.packages.with.release_signing, true);
assert.equal(release.jobs.packages.with.mode, 'release');
assert(
  build.jobs.macos.steps.some((step) =>
    step.run?.includes('scripts/cicd/cli.mjs'),
  ),
);
const publishStep = release.jobs.publish.steps.find(
  (step) => step.name === 'Consolidate updater-signatures.json + SHA256SUMS & upload to Draft',
);
assert.match(publishStep?.run ?? '', /scripts\/cicd\/cli\.mjs release publish/);
assert.match(publishStep?.run ?? '', /--updater-dir/);
const bootstrap = workflow('test-macos-audio-fix.yml');
assert.deepEqual(bootstrap.on.workflow_dispatch.inputs.macos_runner.options, [
  'macos-latest',
  'macos-15',
]);
assert.equal(
  bootstrap.jobs['macos-arm64']['runs-on'],
  "${{ inputs.macos_runner || 'macos-latest' }}",
);
const testBuild = bootstrap.jobs['macos-arm64'].steps;
assert(testBuild.some((step) => step.run === 'node scripts/verify-updater-signing.mjs'));
assert(
  testBuild.find((step) => step.run === 'bash ../macos/scripts/build-mac.sh').env
    .TAURI_SIGNING_PRIVATE_KEY,
);
const stage = testBuild.find((step) => step.name === 'Verify and stage updater manifests');
assert.equal(stage.env.OPENLESS_UPDATE_TARGET, 'darwin');
assert.equal(stage.env.OPENLESS_UPDATE_ARCH, 'aarch64');
assert.match(stage.run, /node scripts\/write-updater-manifest\.mjs/);
assert.match(stage.run, /sourceSha: process\.env\.GITHUB_SHA/);
assert.match(stage.run, /OPENLESS_RELEASE_TAG="v\$\{version%%\+\*\}-tauri"/);
const upload = testBuild.find((step) => step.name === 'Upload signed updater bundle');
assert.match(upload.with.path, /latest-darwin-aarch64\*\.json/);
assert.match(upload.with.path, /updater-build-provenance\.json/);
assert(testBuild.indexOf(stage) < testBuild.indexOf(upload));
assert(
  testBuild.indexOf(testBuild.find((step) => step.name === 'Configure macOS')) <
    testBuild.findIndex((step) => step.uses?.startsWith('swatinem/rust-cache@')),
);
assert(
  !testBuild.some((step) => step.uses?.includes('action-gh-release')),
  'test builds must not be published',
);
console.log('updater-workflow-contract.test.mjs passed');
