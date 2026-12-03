// @ts-nocheck — Node runtime harness; application builds do not include Node types.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  countTermMatches,
  extractSelectedSearchQuery,
  replaceAllTermOccurrences,
  replaceSelectedOccurrence,
} from './termReplaceLogic';

await test('extracts non-blank selection into search query', () => {
  const text = '今天我们在 OpenLess 上测试语音转写，OpenLess 很好用。';
  const start = text.indexOf('OpenLess');
  const end = start + 'OpenLess'.length;
  assert.equal(extractSelectedSearchQuery(text, start, end), 'OpenLess');
  assert.equal(extractSelectedSearchQuery(text, 0, 0), null);
  assert.equal(extractSelectedSearchQuery('   hello', 0, 3), null);
});

await test('counts and replaces all occurrences cleanly across multiple terms', () => {
  const initial = '可劳德 很擅长写代码，我平时经常用 可劳德 和 基洛。';
  assert.equal(countTermMatches(initial, '可劳德'), 2);
  assert.equal(countTermMatches(initial, ''), 0);

  const step1 = replaceAllTermOccurrences(initial, '可劳德', 'Claude');
  assert.equal(step1.replacedCount, 2);
  assert.equal(step1.text, 'Claude 很擅长写代码，我平时经常用 Claude 和 基洛。');

  const step2 = replaceAllTermOccurrences(step1.text, '基洛', 'Kiro');
  assert.equal(step2.replacedCount, 1);
  assert.equal(step2.text, 'Claude 很擅长写代码，我平时经常用 Claude 和 Kiro。');
});

await test('supports replacing a single selected occurrence', () => {
  const text = 'foo bar foo';
  const secondStart = text.lastIndexOf('foo');
  const result = replaceSelectedOccurrence(text, 'foo', 'baz', secondStart, secondStart + 3);
  assert.equal(result.replacedCount, 1);
  assert.equal(result.text, 'foo bar baz');
  assert.equal(result.nextSelectionStart, secondStart);
  assert.equal(result.nextSelectionEnd, secondStart + 3);
});
