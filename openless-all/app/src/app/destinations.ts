import { lazy } from 'react';
export const loadMainShell = () => import('./shell/FloatingShell');

export const Shell = lazy(() =>
  loadMainShell().then((module) => ({ default: module.FloatingShell })),
);
export const VoiceEditPanel = lazy(() =>
  import('../features/voice-edit/VoiceEditPanel').then((module) => ({
    default: module.VoiceEditPanel,
  })),
);

export const TermReplaceReviewPanel = lazy(() =>
  import('../features/term-replace-review/TermReplaceReviewPanel').then((module) => ({
    default: module.TermReplaceReviewPanel,
  })),
);
