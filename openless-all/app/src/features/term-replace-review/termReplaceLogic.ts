export interface ReplaceResult {
  text: string;
  replacedCount: number;
}

export interface SingleReplaceResult extends ReplaceResult {
  nextSelectionStart: number;
  nextSelectionEnd: number;
}

export function extractSelectedSearchQuery(
  text: string,
  selectionStart: number | null | undefined,
  selectionEnd: number | null | undefined,
): string | null {
  if (
    typeof selectionStart !== 'number' ||
    typeof selectionEnd !== 'number' ||
    selectionEnd <= selectionStart
  ) {
    return null;
  }
  const selected = text.slice(selectionStart, selectionEnd);
  if (!selected || selected.trim().length === 0) {
    return null;
  }
  return selected;
}

export function countTermMatches(text: string, query: string): number {
  if (!query) return 0;
  let count = 0;
  let index = 0;
  while (index <= text.length) {
    const found = text.indexOf(query, index);
    if (found < 0) break;
    count += 1;
    index = found + query.length;
  }
  return count;
}

export function replaceAllTermOccurrences(
  text: string,
  query: string,
  replacement: string,
): ReplaceResult {
  if (!query) {
    return { text, replacedCount: 0 };
  }
  const parts = text.split(query);
  const replacedCount = parts.length - 1;
  if (replacedCount <= 0) {
    return { text, replacedCount: 0 };
  }
  return {
    text: parts.join(replacement),
    replacedCount,
  };
}

export function replaceSelectedOccurrence(
  text: string,
  query: string,
  replacement: string,
  selectionStart: number,
  selectionEnd: number,
): SingleReplaceResult {
  if (
    !query ||
    selectionStart < 0 ||
    selectionEnd > text.length ||
    selectionEnd <= selectionStart ||
    text.slice(selectionStart, selectionEnd) !== query
  ) {
    return {
      text,
      replacedCount: 0,
      nextSelectionStart: selectionStart,
      nextSelectionEnd: selectionEnd,
    };
  }
  const nextText = text.slice(0, selectionStart) + replacement + text.slice(selectionEnd);
  const nextSelectionEnd = selectionStart + replacement.length;
  return {
    text: nextText,
    replacedCount: 1,
    nextSelectionStart: selectionStart,
    nextSelectionEnd,
  };
}
