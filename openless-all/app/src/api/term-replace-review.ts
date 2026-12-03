import { invokeOrPreview, listenTauriEvent } from '../runtime/transport';

export interface TermReplaceReviewSnapshot {
  sessionId: string;
  text: string;
  rawText: string;
  polished: boolean;
}

export function getTermReplaceReviewState(): Promise<TermReplaceReviewSnapshot | null> {
  return invokeOrPreview<TermReplaceReviewSnapshot | null>(
    'get_term_replace_review_state',
    undefined,
    () => null,
  );
}

export function submitTermReplaceReview(sessionId: string, text: string): Promise<void> {
  return invokeOrPreview<void>('submit_term_replace_review', { sessionId, text }, () => undefined);
}

export function cancelTermReplaceReview(sessionId?: string): Promise<void> {
  return invokeOrPreview<void>(
    'cancel_term_replace_review',
    sessionId ? { sessionId } : {},
    () => undefined,
  );
}

export function listenTermReplaceReviewShown(
  onShown: (snapshot: TermReplaceReviewSnapshot) => void,
): Promise<() => void> {
  return listenTauriEvent<TermReplaceReviewSnapshot>('term-replace-review:show', onShown);
}
