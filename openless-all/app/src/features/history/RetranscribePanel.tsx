import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { DictationSession } from '../../api/contracts';
import {
  inspectHistoryRecording,
  retranscribeRecording,
  type AudioInspection,
  type HistoryRetranscriptionResult,
  type RetranscribeAudioOptimization,
} from '../../api/history';
import {
  listChannels,
  listProviderDescriptors,
  readCredential,
  type Channel,
  type ProviderDescriptor,
} from '../../api/providers';
import { SelectLite } from '../../components/ui/SelectLite';
import { retranscriptionErrorKey } from '../../lib/history-retranscribe';
import { Button as Btn } from '../../ui/controls/Button';
import { Pill } from '../../ui/controls/Pill';
import { presetLabel } from '../providers/channelCatalog';
import { HistoryResultCard } from './RepolishPanel';
import { errorMessage, formatStepDuration, isUserCancelled } from './presentation';

const OPTIMIZATION_OPTIONS: RetranscribeAudioOptimization[] = [
  'auto',
  'original',
  'first_burst_attenuate',
  'gain_and_limit',
  'normalize',
  'dsp_enhance',
];

interface ChannelChoice {
  value: string;
  label: string;
}

export function RetranscribePanel({
  session,
  locale,
  onClose,
  onAudioMissing,
  onSuccess,
}: {
  session: DictationSession;
  locale: string;
  onClose: () => void;
  onAudioMissing: () => void;
  onSuccess?: (result: HistoryRetranscriptionResult) => void;
}) {
  const { t } = useTranslation();
  const [channels, setChannels] = useState<Channel[]>([]);
  const [descriptors, setDescriptors] = useState<ProviderDescriptor[]>([]);
  const [channelModels, setChannelModels] = useState<Record<string, string>>({});
  const [selectedChannelId, setSelectedChannelId] = useState<string>('');
  const [optimization, setOptimization] = useState<RetranscribeAudioOptimization>('auto');
  const [inspection, setInspection] = useState<AudioInspection | null>(null);
  const [inspecting, setInspecting] = useState(true);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastResult, setLastResult] = useState<HistoryRetranscriptionResult | null>(null);

  useEffect(() => {
    let alive = true;
    setInspecting(true);
    setInspection(null);
    setOptimization('auto');
    setError(null);
    setLastResult(null);

    void Promise.all([
      listChannels('asr').catch(() => [] as Channel[]),
      listProviderDescriptors('asr').catch(() => [] as ProviderDescriptor[]),
    ]).then(async ([list, descs]) => {
      if (!alive) return;
      const sorted = [...list].sort((a, b) => a.order - b.order);
      setChannels(sorted);
      setDescriptors(descs);
      const modelEntries = await Promise.all(
        sorted.map(async (channel) => {
          try {
            const model = await readCredential('asr.model', channel.id);
            return [channel.id, model?.trim() ?? ''] as const;
          } catch {
            return [channel.id, ''] as const;
          }
        }),
      );
      if (!alive) return;
      setChannelModels(Object.fromEntries(modelEntries));
      const firstEnabled = sorted.find((channel) => channel.enabled) ?? sorted[0];
      setSelectedChannelId((current) => current || firstEnabled?.id || 'omni');
    });

    void inspectHistoryRecording(session.id)
      .then((info) => {
        if (!alive) return;
        setInspection(info);
        if (info.recommendedOptimization !== 'auto') {
          setOptimization(info.recommendedOptimization);
        }
      })
      .catch(() => {
        if (!alive) return;
        setInspection(null);
      })
      .finally(() => {
        if (alive) setInspecting(false);
      });

    return () => {
      alive = false;
    };
  }, [session.id]);

  const channelChoices = useMemo<ChannelChoice[]>(() => {
    const items: ChannelChoice[] = [];
    let enabledRank = 0;
    for (const channel of channels) {
      const providerName = presetLabel('asr', channel.providerType, t, descriptors);
      const displayName = channel.name.trim() || providerName;
      const model = channelModels[channel.id];
      const rankTag = channel.enabled
        ? enabledRank++ === 0
          ? t('settings.channels.current')
          : t('settings.channels.failoverRank', {
              rank: enabledRank - 1,
              defaultValue: 'Backup {{rank}}',
            })
        : t('settings.channels.disabled');
      const details = [channel.name.trim() ? providerName : '', model || '', rankTag]
        .filter(Boolean)
        .join(' · ');
      items.push({
        value: channel.id,
        label: details ? `${displayName} (${details})` : displayName,
      });
    }
    if (!channels.some((channel) => channel.providerType === 'omni')) {
      items.push({
        value: 'omni',
        label: t('history.retranscribePanel.omniOption', 'Multimodal (Omni)'),
      });
    }
    return items;
  }, [channels, channelModels, descriptors, t]);

  const optimizationChoices = useMemo(() => {
    const recommended = inspection?.recommendedOptimization;
    return OPTIMIZATION_OPTIONS.map((value) => {
      const baseLabel = t(`history.retranscribePanel.opt.${value}`, {
        defaultValue:
          value === 'auto'
            ? 'Auto recovery'
            : value === 'original'
              ? 'Original audio (no processing)'
              : value === 'first_burst_attenuate'
                ? 'Attenuate opening burst (-28 dB)'
                : value === 'gain_and_limit'
                  ? 'Boost quiet speech (+13 dB + limiter)'
                  : value === 'normalize'
                    ? 'Normalize loudness + limiter'
                    : 'Built-in denoise & voice enhance',
      });
      const label =
        recommended && recommended === value && value !== 'auto'
          ? `${baseLabel} · ${t('history.retranscribePanel.recommended', 'Recommended')}`
          : baseLabel;
      return { value, label };
    });
  }, [inspection, t]);

  const runRetranscribe = async () => {
    if (running) return;
    setRunning(true);
    setError(null);
    try {
      const result = await retranscribeRecording(session.id, {
        channelId: selectedChannelId || undefined,
        audioOptimization: optimization,
      });
      setLastResult(result);
      onSuccess?.(result);
    } catch (err) {
      const message = errorMessage(err);
      const reasonKey = retranscriptionErrorKey(message);
      if (reasonKey === 'history.retranscribeErrors.Missing') {
        onAudioMissing();
      }
      if (!isUserCancelled(message)) {
        setError(t('history.retranscribeFailed', { err: t(reasonKey) }));
      }
    } finally {
      setRunning(false);
    }
  };

  return (
    <div style={{ marginTop: 14, paddingTop: 14, borderTop: '0.5px solid var(--ol-line-soft)' }}>
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 10,
          flexWrap: 'wrap',
          marginBottom: 10,
        }}
      >
        <span
          style={{
            display: 'inline-flex',
            alignItems: 'center',
            gap: 6,
            fontSize: 12,
            fontWeight: 'var(--ol-font-weight-semibold)',
            color: 'var(--ol-ink-2)',
          }}
        >
          {t('history.retranscribePanel.title', 'Retranscribe options')}
        </span>
        <Btn size="sm" variant="ghost" onClick={onClose}>
          {t('common.close')}
        </Btn>
      </div>

      {/* Audio inspection summary pills */}
      <div
        style={{
          display: 'flex',
          flexWrap: 'wrap',
          alignItems: 'center',
          gap: 6,
          marginBottom: 12,
        }}
      >
        {inspecting ? (
          <span style={{ fontSize: 11.5, color: 'var(--ol-ink-4)' }}>
            {t('history.retranscribePanel.inspecting', 'Inspecting audio…')}
          </span>
        ) : inspection ? (
          <>
            {inspection.peakDbfs != null && (
              <Pill size="sm" tone="outline">
                {t('history.retranscribePanel.peakLabel', {
                  value: inspection.peakDbfs.toFixed(1),
                  defaultValue: 'Peak {{value}} dBFS',
                })}
              </Pill>
            )}
            {inspection.upperRmsDbfs != null && (
              <Pill size="sm" tone="outline">
                {t('history.retranscribePanel.loudnessLabel', {
                  value: inspection.upperRmsDbfs.toFixed(1),
                  defaultValue: 'Loudness {{value}} dBFS',
                })}
              </Pill>
            )}
            {inspection.burstStartMs != null && (
              <Pill size="sm" tone="blue">
                {t('history.retranscribePanel.burstDetected', {
                  seconds: (inspection.burstStartMs / 1000).toFixed(2),
                  defaultValue: 'Opening burst at {{seconds}}s',
                })}
              </Pill>
            )}
            {!inspection.hasSpeech && (
              <Pill size="sm" tone="outline">
                {t('history.retranscribePanel.lowSpeechHint', 'Low speech energy detected')}
              </Pill>
            )}
          </>
        ) : null}
      </div>

      <div
        style={{
          display: 'grid',
          gridTemplateColumns: 'repeat(auto-fit, minmax(220px, 1fr))',
          gap: 10,
          marginBottom: 12,
        }}
      >
        <label style={{ display: 'flex', flexDirection: 'column', gap: 5, minWidth: 0 }}>
          <span style={{ fontSize: 11.5, color: 'var(--ol-ink-3)' }}>
            {t('history.retranscribePanel.modelLabel', 'Model / channel')}
          </span>
          <SelectLite
            value={selectedChannelId}
            options={
              channelChoices.length > 0
                ? channelChoices
                : [
                    {
                      value: '',
                      label: t('history.retranscribePanel.currentDefault', 'Current active ASR'),
                    },
                  ]
            }
            onChange={setSelectedChannelId}
            disabled={running}
          />
        </label>

        <label style={{ display: 'flex', flexDirection: 'column', gap: 5, minWidth: 0 }}>
          <span style={{ fontSize: 11.5, color: 'var(--ol-ink-3)' }}>
            {t('history.retranscribePanel.optimizationLabel', 'Audio optimization')}
          </span>
          <SelectLite
            value={optimization}
            options={optimizationChoices}
            onChange={(value) => setOptimization(value as RetranscribeAudioOptimization)}
            disabled={running}
          />
        </label>
      </div>

      <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
        <Btn
          size="sm"
          variant="primary"
          icon="refresh"
          disabled={running}
          onClick={() => void runRetranscribe()}
        >
          {running
            ? t('history.retranscribing')
            : t('history.retranscribePanel.run', 'Start retranscription')}
        </Btn>
        <span style={{ fontSize: 11.5, color: 'var(--ol-ink-4)' }}>
          {t(
            'history.retranscribePanel.hint',
            'Applies only to this retranscription without changing your default ASR or original WAV.',
          )}
        </span>
      </div>

      {error && (
        <p role="alert" className="ol-history-detail-error" style={{ marginTop: 10 }}>
          {error}
        </p>
      )}

      {lastResult && (
        <div style={{ marginTop: 12 }}>
          <HistoryResultCard
            title={[
              t('history.retranscribe'),
              [lastResult.asrProvider, lastResult.asrModel].filter(Boolean).join(' · '),
              lastResult.asrMs != null ? formatStepDuration(lastResult.asrMs, t, locale) : '',
            ]
              .filter(Boolean)
              .join(' · ')}
            text={lastResult.text}
          />
        </div>
      )}
    </div>
  );
}
