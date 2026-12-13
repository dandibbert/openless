import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

const read = (path) => readFile(new URL(path, import.meta.url), 'utf8');
const cue = await read('../src/features/capsule/AudioCue.tsx');
assert.match(cue, /host === 'tauri' && os !== 'android' && os !== 'mac'/);
assert.doesNotMatch(cue, /primeAudioCue|play_native_audio_cue/);
assert.match(cue, /await events\.label\(\)\) !== 'capsule'/);
assert.match(cue, /state === 'recording' && previous !== 'recording'/);
const nativeCue = await read('../../macos/src-tauri/src/tauri_coordinator_host.rs');
assert.match(nativeCue, /preferences\.audio_cue_on_record[\s\S]*?native_audio_cue::play_start\(\)/);
assert.match(nativeCue, /native_audio_cue::stop\(\)/);
for (const host of ['app', 'macos', 'windows']) {
  const history = await read(`../../${host}/src-tauri/src/commands/history.rs`);
  assert.match(history, /pub async fn retranscribe_recording\([^]*?let path = existing_recording_path\(&session_id\)\?;\s*let _lease = crate::persistence::acquire_recording_archive_lease\(&path\);\s*retranscription::retranscribe_recording_with_options_and_path\(\s*&core,\s*session_id,\s*channel_id,\s*audio_optimization,\s*\|_\| Ok\(path\),\s*\)\s*\.await/);
}
const host = await read('../../macos/src-tauri/src/lib.rs');
assert.match(host, /mod term_replace_review;/);
assert.match(host, /commands::get_term_replace_review_state/);
assert.match(host, /commands::submit_term_replace_review/);
assert.match(host, /commands::cancel_term_replace_review/);
assert.match(host, /TermReplaceReviewState::default\(\)/);
console.log('fork native cue ownership, history archive leases and term review host contract passed');
