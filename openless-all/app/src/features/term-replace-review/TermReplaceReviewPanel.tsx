import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from 'react';
import { useTranslation } from 'react-i18next';
import { Check, Copy, Replace, Undo2 } from 'lucide-react';
import { ToolWindowHeader } from '../../components/ui/ToolWindowHeader';
import { Button } from '../../ui/controls/Button';
import { useModalActive } from '../../ui/layout/AppViewport';
import {
  cancelTermReplaceReview,
  getTermReplaceReviewState,
  listenTermReplaceReviewShown,
  submitTermReplaceReview,
  type TermReplaceReviewSnapshot,
} from '../../api/term-replace-review';
import {
  countTermMatches,
  extractSelectedSearchQuery,
  replaceAllTermOccurrences,
  replaceSelectedOccurrence,
} from './termReplaceLogic';
import './term-replace-review.css';

interface ReplaceHistoryEntry {
  previousText: string;
  from: string;
  to: string;
  count: number;
}

interface SelectionRange {
  start: number;
  end: number;
}

export function TermReplaceReviewPanel() {
  const { t } = useTranslation();
  const modalActive = useModalActive();
  const [snapshot, setSnapshot] = useState<TermReplaceReviewSnapshot | null>(null);
  const [text, setText] = useState('');
  const [findQuery, setFindQuery] = useState('');
  const [replaceValue, setReplaceValue] = useState('');
  const [selectionRange, setSelectionRange] = useState<SelectionRange | null>(null);
  const [undoStack, setUndoStack] = useState<ReplaceHistoryEntry[]>([]);
  const [copied, setCopied] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const generation = useRef(0);
  const acting = useRef(false);
  const editorRef = useRef<HTMLTextAreaElement | null>(null);
  const replaceInputRef = useRef<HTMLInputElement | null>(null);
  const copyTimerRef = useRef<number | null>(null);

  const applySnapshot = useCallback((next: TermReplaceReviewSnapshot | null) => {
    generation.current += 1;
    acting.current = false;
    setBusy(false);
    setError(null);
    setSnapshot(next);
    setText(next?.text ?? '');
    setFindQuery('');
    setReplaceValue('');
    setSelectionRange(null);
    setUndoStack([]);
    setCopied(false);
  }, []);

  useEffect(() => {
    let stop: (() => void) | undefined;
    let disposed = false;
    const load = async () => {
      const request = ++generation.current;
      try {
        const current = await getTermReplaceReviewState();
        if (disposed || request !== generation.current) return;
        applySnapshot(current);
      } catch (reason) {
        if (!disposed && request === generation.current) {
          setError(String(reason));
        }
      }
    };

    void listenTermReplaceReviewShown((next) => {
      if (!disposed) applySnapshot(next);
    })
      .then((remove) => {
        if (disposed) {
          remove();
        } else {
          stop = remove;
          void load();
        }
      })
      .catch((reason) => {
        if (!disposed) setError(String(reason));
      });

    return () => {
      disposed = true;
      generation.current += 1;
      acting.current = false;
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      stop?.();
    };
  }, [applySnapshot]);

  const invokeAction = useCallback(async (action: () => Promise<void>) => {
    if (acting.current) return;
    acting.current = true;
    const request = generation.current;
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (reason) {
      if (request === generation.current) {
        acting.current = false;
        setBusy(false);
        setError(String(reason));
      }
    }
  }, []);

  const handleCancel = useCallback(() => {
    void invokeAction(() => cancelTermReplaceReview(snapshot?.sessionId));
  }, [invokeAction, snapshot?.sessionId]);

  const handleConfirm = useCallback(() => {
    if (!snapshot) return;
    void invokeAction(() => submitTermReplaceReview(snapshot.sessionId, text));
  }, [invokeAction, snapshot, text]);

  const cancelRef = useRef(handleCancel);
  cancelRef.current = handleCancel;
  const confirmRef = useRef(handleConfirm);
  confirmRef.current = handleConfirm;

  useEffect(() => {
    if (modalActive) return;
    const onKeydown = (event: KeyboardEvent) => {
      if (event.isComposing || event.defaultPrevented) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        cancelRef.current();
        return;
      }
      if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
        event.preventDefault();
        confirmRef.current();
      }
    };
    window.addEventListener('keydown', onKeydown);
    return () => window.removeEventListener('keydown', onKeydown);
  }, [modalActive]);

  const syncSelectionFromEditor = useCallback((focusReplaceOnMatch: boolean) => {
    const editor = editorRef.current;
    if (!editor) return;
    const start = editor.selectionStart;
    const end = editor.selectionEnd;
    if (typeof start === 'number' && typeof end === 'number' && end > start) {
      setSelectionRange({ start, end });
    } else {
      setSelectionRange(null);
    }
    const query = extractSelectedSearchQuery(editor.value, start, end);
    if (query !== null) {
      setFindQuery(query);
      if (focusReplaceOnMatch) {
        window.requestAnimationFrame(() => {
          replaceInputRef.current?.focus();
          replaceInputRef.current?.select();
        });
      }
    }
  }, []);

  const matchCount = useMemo(() => countTermMatches(text, findQuery), [text, findQuery]);

  const selectionMatchesQuery = useMemo(() => {
    if (!selectionRange || !findQuery) return false;
    return text.slice(selectionRange.start, selectionRange.end) === findQuery;
  }, [findQuery, selectionRange, text]);

  const handleReplaceAll = useCallback(() => {
    if (!findQuery || busy) return;
    const result = replaceAllTermOccurrences(text, findQuery, replaceValue);
    if (result.replacedCount <= 0) return;
    setUndoStack((prev) => [
      ...prev,
      {
        previousText: text,
        from: findQuery,
        to: replaceValue,
        count: result.replacedCount,
      },
    ]);
    setText(result.text);
    setFindQuery('');
    setReplaceValue('');
    setSelectionRange(null);
    window.requestAnimationFrame(() => {
      editorRef.current?.focus();
    });
  }, [busy, findQuery, replaceValue, text]);

  const handleReplaceSelected = useCallback(() => {
    if (!selectionRange || !findQuery || busy) return;
    const result = replaceSelectedOccurrence(
      text,
      findQuery,
      replaceValue,
      selectionRange.start,
      selectionRange.end,
    );
    if (result.replacedCount <= 0) return;
    setUndoStack((prev) => [
      ...prev,
      {
        previousText: text,
        from: findQuery,
        to: replaceValue,
        count: 1,
      },
    ]);
    setText(result.text);
    setFindQuery('');
    setReplaceValue('');
    setSelectionRange(null);
    window.requestAnimationFrame(() => {
      editorRef.current?.focus();
    });
  }, [busy, findQuery, replaceValue, selectionRange, text]);

  const handleUndo = useCallback(() => {
    if (busy || undoStack.length === 0) return;
    const last = undoStack[undoStack.length - 1];
    setUndoStack((prev) => prev.slice(0, -1));
    setText(last.previousText);
    setFindQuery(last.from);
    setReplaceValue(last.to);
    setSelectionRange(null);
  }, [busy, undoStack]);

  const handleCopy = useCallback(async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        setCopied(false);
        copyTimerRef.current = null;
      }, 1500);
    } catch (reason) {
      setError(String(reason));
    }
  }, [text]);

  const handleReplaceInputKeyDown = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (
      event.key === 'Enter' &&
      !event.metaKey &&
      !event.ctrlKey &&
      !event.shiftKey &&
      !event.altKey &&
      !event.nativeEvent.isComposing
    ) {
      event.preventDefault();
      handleReplaceAll();
    }
  };

  const description = snapshot
    ? snapshot.polished
      ? t('termReplaceReview.descriptionPolished')
      : t('termReplaceReview.descriptionRaw')
    : t('termReplaceReview.descriptionWaiting');

  return (
    <main
      className="ol-tool-window ol-term-replace-window"
      aria-label={t('termReplaceReview.title')}
    >
      <ToolWindowHeader
        icon={<Replace />}
        title={t('termReplaceReview.title')}
        description={description}
        onClose={handleCancel}
        closeLabel={t('common.close')}
        closeDisabled={busy}
      />

      {!snapshot ? (
        <section className="ol-term-replace-empty">{t('termReplaceReview.waiting')}</section>
      ) : (
        <section className="ol-term-replace-body">
          <div className="ol-term-replace-editor-col">
            <div className="ol-term-replace-label-row">
              <label className="ol-term-replace-label" htmlFor="ol-term-replace-textarea">
                {t('termReplaceReview.editorLabel')}
              </label>
              <span className="ol-term-replace-hint">{t('termReplaceReview.selectHint')}</span>
            </div>
            <textarea
              id="ol-term-replace-textarea"
              ref={editorRef}
              className="ol-tool-editor ol-term-replace-editor"
              value={text}
              disabled={busy}
              onChange={(event) => {
                setText(event.target.value);
                setSelectionRange(null);
              }}
              onMouseUp={() => syncSelectionFromEditor(true)}
              onKeyUp={() => syncSelectionFromEditor(false)}
              onSelect={() => syncSelectionFromEditor(false)}
            />
          </div>

          <aside className="ol-term-replace-sidebar">
            <div className="ol-term-replace-panel">
              <div className="ol-term-replace-field">
                <div className="ol-term-replace-field-head">
                  <label className="ol-term-replace-label" htmlFor="ol-term-find-input">
                    {t('termReplaceReview.findLabel')}
                  </label>
                  <span className={`ol-term-replace-badge${matchCount > 0 ? ' has-matches' : ''}`}>
                    {t('termReplaceReview.matchCount', { count: matchCount })}
                  </span>
                </div>
                <input
                  id="ol-term-find-input"
                  className="ol-term-replace-input"
                  type="text"
                  value={findQuery}
                  disabled={busy}
                  placeholder={t('termReplaceReview.findPlaceholder')}
                  onChange={(event) => setFindQuery(event.target.value)}
                />
              </div>

              <div className="ol-term-replace-field">
                <label className="ol-term-replace-label" htmlFor="ol-term-replace-input">
                  {t('termReplaceReview.replaceLabel')}
                </label>
                <input
                  id="ol-term-replace-input"
                  ref={replaceInputRef}
                  className="ol-term-replace-input"
                  type="text"
                  value={replaceValue}
                  disabled={busy}
                  placeholder={t('termReplaceReview.replacePlaceholder')}
                  onChange={(event) => setReplaceValue(event.target.value)}
                  onKeyDown={handleReplaceInputKeyDown}
                />
              </div>

              <div className="ol-term-replace-actions">
                <Button
                  variant="primary"
                  size="sm"
                  disabled={busy || !findQuery || matchCount === 0}
                  onClick={handleReplaceAll}
                >
                  {t('termReplaceReview.replaceAll')}
                </Button>
                {selectionMatchesQuery && matchCount > 1 && (
                  <Button
                    variant="secondary"
                    size="sm"
                    disabled={busy}
                    onClick={handleReplaceSelected}
                  >
                    {t('termReplaceReview.replaceSelected')}
                  </Button>
                )}
              </div>
            </div>

            <div className="ol-term-replace-history">
              <div className="ol-term-replace-label-row">
                <span className="ol-term-replace-label">
                  {t('termReplaceReview.historyLabel', { count: undoStack.length })}
                </span>
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busy || undoStack.length === 0}
                  onClick={handleUndo}
                >
                  <Undo2 size={13} />
                  <span>{t('termReplaceReview.undo')}</span>
                </Button>
              </div>
              {undoStack.length > 0 && (
                <div className="ol-term-replace-chips">
                  {[...undoStack].reverse().map((item, idx) => (
                    <div
                      key={`${undoStack.length - idx}-${item.from}-${item.to}`}
                      className="ol-term-replace-chip"
                    >
                      <span className="ol-term-replace-chip-text">
                        {item.from} → {item.to || t('termReplaceReview.emptyReplacement')}
                      </span>
                      <span className="ol-term-replace-chip-count">×{item.count}</span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </aside>
        </section>
      )}

      {error && (
        <div className="ol-tool-error" style={{ margin: '0 20px 10px' }}>
          {error}
        </div>
      )}

      <footer className="ol-tool-footer ol-term-replace-footer">
        <div className="ol-term-replace-footer-group">
          <Button
            variant="ghost"
            size="sm"
            disabled={busy || !snapshot || !text}
            onClick={() => void handleCopy()}
          >
            {copied ? <Check size={14} /> : <Copy size={14} />}
            <span>{copied ? t('common.copied') : t('termReplaceReview.copyAll')}</span>
          </Button>
        </div>
        <div className="ol-term-replace-footer-group">
          <Button variant="secondary" size="sm" disabled={busy} onClick={handleCancel}>
            {t('termReplaceReview.cancel')}
          </Button>
          <Button variant="primary" size="sm" disabled={busy || !snapshot} onClick={handleConfirm}>
            {t('termReplaceReview.confirmAndInsert')}
          </Button>
        </div>
      </footer>
    </main>
  );
}
