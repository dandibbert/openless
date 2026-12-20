import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

const read = (path) => readFile(new URL(path, import.meta.url), 'utf8');
const desktopShortcuts = await read('../../desktop/src/shortcuts.rs');
assert.match(desktopShortcuts, /openless_desktop_host::native_audio_cue::play_start\(\)/);
assert.match(desktopShortcuts, /openless_desktop_host::native_audio_cue::stop\(\)/);
const desktopOutput = await read('../../desktop/src/output.rs');
assert.match(desktopOutput, /crate::persistence::acquire_recording_archive_lease\(&path\)/);
const mobileHistory = await read('../src-tauri/src/commands/history.rs');
assert.match(
  mobileHistory,
  /pub async fn retranscribe_recording\([^]*?let path = existing_recording_path\(&session_id\)\?;\s*let _lease = crate::persistence::acquire_recording_archive_lease\(&path\);\s*retranscription::retranscribe_recording_with_options_and_path\(\s*&core,\s*session_id,\s*channel_id,\s*audio_optimization,\s*\|_\| Ok\(path\),\s*\)\s*\.await/,
);
const macCoreAdapters = await read('../../macos/host/src/core_adapters.rs');
assert.match(macCoreAdapters, /context\.requires_deferred_chinese_script_conversion\(\)/);
assert.match(macCoreAdapters, /fn review_before_insert\(/);
assert.match(desktopShortcuts, /hold_dispatches_concurrently/);
const desktopGeneralSettings = await read('../../desktop/ui/src/settings/general.rs');
assert.match(desktopGeneralSettings, /"\/reviewBeforeInsert"/);
const desktopTermReplace = await read('../../desktop/ui/src/capsule/term_replace.rs');
assert.match(desktopTermReplace, /fn open_term_replace_review\(/);
assert.match(desktopTermReplace, /platform::pin_review\(w\)/);
const applePanel = await read('../../desktop/ui/src/capsule/apple.m');
const review = applePanel.split('void ol_review_pin')[1].split('void ol_panel_prepare')[0];
assert.match(review, /window.level = NSFloatingWindowLevel/);
assert.match(review, /window.hidesOnDeactivate = NO/);
assert.match(review, /NSWindowCollectionBehaviorCanJoinAllSpaces/);
assert.match(macCoreAdapters, /context\.insertion\.streaming\s*&& !std::iter::once\(&context\.asr\)[^]*?doubao_ime::MODEL[^]*?switch_to_ascii/);
console.log(
  'fork GPUI native cue, history archive leases, macOS script conversion, Hold dispatch and pre-insertion term replacement contract passed',
);
