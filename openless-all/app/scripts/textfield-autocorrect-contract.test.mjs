import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

const app = new URL('../', import.meta.url);
const textField = (await readFile(new URL('src/ui/controls/TextField.tsx', app), 'utf8')).replace(
  /\r\n/g,
  '\n',
);

// Both non-password TextField inputs (model IDs, endpoints, IDs) and SecretControl
// must disable macOS WKWebView auto-capitalization and autocorrection by default so
// technical strings like `stt-rt-v6` or `https://` are never silently capitalized.
const autoCapMatches = textField.match(/autoCapitalize="none"/g) ?? [];
const autoCorrectMatches = textField.match(/autoCorrect="off"/g) ?? [];
const spellCheckMatches = textField.match(/spellCheck=\{false\}/g) ?? [];

assert(autoCapMatches.length >= 2, 'TextField must set autoCapitalize="none" on both input paths');
assert(autoCorrectMatches.length >= 2, 'TextField must set autoCorrect="off" on both input paths');
assert(spellCheckMatches.length >= 2, 'TextField must set spellCheck={false} on both input paths');

console.log('textfield-autocorrect-contract.test.mjs passed');
