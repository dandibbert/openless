//! Pure-Rust acoustic candidate generator for recovering empty transcripts from
//! Soniox `stt-rt-v6` when the realtime session finished cleanly with no text.
//!
//! All analysis and transforms operate on 16 kHz, 16-bit signed little-endian
//! mono PCM, preserving sample rate, channel count, sample count, and timeline.
//! Unmatched inputs (silence, steady noise, ordinary levels, continuous loud
//! onsets) are returned unchanged so no extra ASR request is issued.

use crate::auxiliary::AsrCallLabel;

pub(crate) const RATE: usize = 16_000;
/// 5 ms non-overlapping analysis frame (80 samples at 16 kHz).
pub(crate) const HOP: usize = RATE / 200;
pub(crate) const TARGET_MODEL: &str = "stt-rt-v6";

const RMS_FLOOR: f64 = 1e-14;
const GAIN_DB: f64 = 13.0;
const LIMIT_LINEAR: f64 = 0.830;
const LIMIT_ATTACK_SAMPLES: usize = RATE * 5 / 1_000; // 5 ms = 80 samples
const LIMIT_RELEASE_SAMPLES: usize = RATE * 60 / 1_000; // 60 ms = 960 samples
const BURST_ATTENUATION_DB: f64 = -28.0;
const BURST_SEARCH_FRAMES: usize = 600; // first 3 s
const BURST_PEAK_LOOKAHEAD_FRAMES: usize = 40; // 200 ms
const BURST_MIN_BODY_FRAMES: usize = 10; // 50 ms
const BURST_MAX_BODY_FRAMES: usize = 70; // 350 ms
const BURST_MIN_MARGIN_FRAMES: usize = 20; // 100 ms
const BURST_BEFORE_MEDIAN_FRAMES: usize = 40; // up to 200 ms
const BURST_AFTER_MEDIAN_FRAMES: usize = 20; // 100 ms
const BURST_PAD_BEFORE_FRAMES: usize = 3; // 15 ms
const BURST_PAD_AFTER_FRAMES: usize = 6; // 30 ms

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryStrategy {
    Unchanged,
    GainAndLimit,
    FirstBurstAttenuate { start_ms: u64, end_ms: u64 },
}

impl RecoveryStrategy {
    pub(crate) fn as_log_name(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::GainAndLimit => "gain_and_limit",
            Self::FirstBurstAttenuate { .. } => "first_burst_attenuate",
        }
    }

    pub(crate) fn region_ms(self) -> Option<(u64, u64)> {
        match self {
            Self::FirstBurstAttenuate { start_ms, end_ms } => Some((start_ms, end_ms)),
            Self::Unchanged | Self::GainAndLimit => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RecoveryCandidate {
    pub(crate) pcm: Vec<u8>,
    pub(crate) strategy: RecoveryStrategy,
    pub(crate) upper_rms_dbfs: Option<f64>,
    pub(crate) peak_dbfs: Option<f64>,
}

impl RecoveryCandidate {
    pub(crate) fn is_changed(&self) -> bool {
        self.strategy != RecoveryStrategy::Unchanged
    }
}

/// Returns `true` only when the actual provider that handled the segment is
/// Soniox and its effective model is `stt-rt-v6`.
pub(crate) fn is_eligible(
    provider_type: &str,
    configured_model: Option<&str>,
    call_label: Option<&AsrCallLabel>,
) -> bool {
    let actual_provider = call_label
        .map(|label| label.provider.as_str())
        .unwrap_or(provider_type)
        .trim();
    if !actual_provider.eq_ignore_ascii_case(crate::asr::soniox::PROVIDER_ID) {
        return false;
    }
    let actual_model = call_label
        .and_then(|label| label.model.as_deref())
        .or(configured_model)
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .unwrap_or(crate::asr::soniox::DEFAULT_MODEL);
    actual_model == TARGET_MODEL
}

/// Analyze 16 kHz mono s16le PCM and produce an acoustic retry candidate if one
/// of the documented recovery heuristics matches.
pub(crate) fn prepare_candidate(pcm: &[u8]) -> RecoveryCandidate {
    if pcm.len() < 2 || !pcm.len().is_multiple_of(2) {
        return RecoveryCandidate {
            pcm: pcm.to_vec(),
            strategy: RecoveryStrategy::Unchanged,
            upper_rms_dbfs: None,
            peak_dbfs: None,
        };
    }

    let samples = decode_s16le(pcm);
    let (result_samples, strategy, upper_rms_dbfs, peak_dbfs) = recover_samples(&samples);
    let out_pcm = if strategy == RecoveryStrategy::Unchanged || result_samples == samples {
        pcm.to_vec()
    } else {
        encode_s16le(&result_samples)
    };
    let effective_strategy = if out_pcm == pcm {
        RecoveryStrategy::Unchanged
    } else {
        strategy
    };

    RecoveryCandidate {
        pcm: out_pcm,
        strategy: effective_strategy,
        upper_rms_dbfs,
        peak_dbfs,
    }
}

fn decode_s16le(pcm: &[u8]) -> Vec<i16> {
    pcm.as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| i16::from_le_bytes(pair))
        .collect()
}

fn encode_s16le(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

pub(crate) fn frame_levels(samples: &[i16]) -> Vec<f64> {
    let frames = samples.len() / HOP;
    if frames == 0 {
        return Vec::new();
    }
    let mut levels = Vec::with_capacity(frames);
    for frame in samples[..frames * HOP].as_chunks::<HOP>().0 {
        let mut sum_sq = 0.0_f64;
        for &s in frame {
            let norm = f64::from(s) / 32768.0;
            sum_sq += norm * norm;
        }
        let mean_sq = (sum_sq / (HOP as f64)).max(RMS_FLOOR);
        levels.push(10.0 * mean_sq.log10());
    }
    levels
}

/// Linearly interpolated percentile matching `numpy.percentile(..., method="linear")`.
fn percentile(values: &[f64], q: f64) -> f64 {
    debug_assert!(!values.is_empty());
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    percentile_sorted(&sorted, q)
}

fn percentile_sorted(sorted: &[f64], q: f64) -> f64 {
    let n = sorted.len();
    if n == 1 {
        return sorted[0];
    }
    let pos = (q / 100.0) * ((n - 1) as f64);
    let lo = (pos.floor() as usize).min(n - 1);
    let hi = (pos.ceil() as usize).min(n - 1);
    let frac = pos - (lo as f64);
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

fn median(values: &[f64]) -> f64 {
    percentile(values, 50.0)
}

pub(crate) fn first_burst(levels: &[f64], upper: f64) -> Option<(usize, usize)> {
    let search_end = BURST_SEARCH_FRAMES.min(levels.len());
    let threshold = (-30.0_f64).max(upper - 3.0);
    let hit = levels[..search_end]
        .iter()
        .position(|&level| level >= threshold)?;
    let peak_end = (hit + BURST_PEAK_LOOKAHEAD_FRAMES).min(levels.len());
    let peak = levels[hit..peak_end]
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let boundary = peak - 20.0;

    let mut start = hit;
    while start > 0 && levels[start - 1] >= boundary {
        start -= 1;
    }
    let mut end = hit + 1;
    while end < levels.len() && levels[end] >= boundary {
        end += 1;
    }

    let body = end - start;
    if !(BURST_MIN_BODY_FRAMES..=BURST_MAX_BODY_FRAMES).contains(&body)
        || start < BURST_MIN_MARGIN_FRAMES
        || levels.len() - end < BURST_MIN_MARGIN_FRAMES
    {
        return None;
    }

    let before = median(&levels[start.saturating_sub(BURST_BEFORE_MEDIAN_FRAMES)..start]);
    let after = median(&levels[end..end + BURST_AFTER_MEDIAN_FRAMES]);
    if peak - before < 20.0 || peak - after < 15.0 {
        return None;
    }

    let left = start.saturating_sub(BURST_PAD_BEFORE_FRAMES) * HOP;
    let right = (end + BURST_PAD_AFTER_FRAMES).min(levels.len()) * HOP;
    Some((left, right))
}

fn attenuate_region(samples: &[i16], start: usize, end: usize) -> Vec<i16> {
    let mut result = samples.to_vec();
    let len = end.saturating_sub(start);
    if len == 0 {
        return result;
    }
    let floor = 10_f64.powf(BURST_ATTENUATION_DB / 20.0);
    let fade = HOP.min(len / 2);

    for i in 0..len {
        let gain = if fade > 0 && i < fade {
            if fade == 1 {
                floor
            } else {
                1.0 + (floor - 1.0) * (i as f64) / ((fade - 1) as f64)
            }
        } else if fade > 0 && i >= len - fade {
            let k = i - (len - fade);
            if fade == 1 {
                1.0
            } else {
                floor + (1.0 - floor) * (k as f64) / ((fade - 1) as f64)
            }
        } else {
            floor
        };
        let scaled = (f64::from(samples[start + i]) * gain).round_ties_even();
        result[start + i] = scaled.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
    }
    result
}

/// Apply +13 dB gain followed by a zero-latency lookahead peak limiter
/// matching `volume=13dB,alimiter=limit=0.830:attack=5:release=60:level=false:latency=true`.
fn gain_and_limit(samples: &[i16]) -> Vec<i16> {
    let n = samples.len();
    if n == 0 {
        return Vec::new();
    }

    let pre_gain = 10_f64.powf(GAIN_DB / 20.0);
    let mut gained = Vec::with_capacity(n);
    let mut req = Vec::with_capacity(n);
    for &s in samples {
        let x = (f64::from(s) / 32768.0) * pre_gain;
        let abs_x = x.abs();
        let r = if abs_x > LIMIT_LINEAR {
            LIMIT_LINEAR / abs_x
        } else {
            1.0
        };
        gained.push(x);
        req.push(r);
    }

    let attack = LIMIT_ATTACK_SAMPLES.max(1);
    let release = LIMIT_RELEASE_SAMPLES.max(1) as f64;
    let mut peaks_in_window: usize = req.iter().take(attack.min(n)).filter(|&&r| r < 1.0).count();

    let mut att = 1.0_f64;
    let mut out = Vec::with_capacity(n);

    for i in 0..n {
        if i + attack < n && req[i + attack] < 1.0 {
            peaks_in_window += 1;
        }
        if i > 0 && req[i - 1] < 1.0 {
            peaks_in_window = peaks_in_window.saturating_sub(1);
        }

        if peaks_in_window > 0 {
            let look_end = (i + attack).min(n - 1);
            let mut min_slope = f64::INFINITY;
            let mut min_future_req = req[i];
            for (offset, &future_req) in req[(i + 1)..=look_end].iter().enumerate() {
                let d = (offset + 1) as f64;
                if future_req < min_future_req {
                    min_future_req = future_req;
                }
                let slope = (future_req - att) / d;
                if slope < min_slope {
                    min_slope = slope;
                }
            }

            if min_slope < 0.0 {
                att = (att + min_slope).min(req[i]);
            } else if att < min_future_req {
                let step = (1.0 - att) / release;
                att = (att + step).min(min_future_req).min(1.0);
            } else {
                att = att.min(req[i]);
            }
        } else if att < 1.0 {
            let step = (1.0 - att) / release;
            att = (att + step).min(1.0);
        }

        let y = (gained[i] * att).clamp(-LIMIT_LINEAR, LIMIT_LINEAR);
        let scaled = (y * 32768.0).round_ties_even();
        out.push(scaled.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16);
    }

    out
}

fn recover_samples(samples: &[i16]) -> (Vec<i16>, RecoveryStrategy, Option<f64>, Option<f64>) {
    let levels = frame_levels(samples);
    if levels.is_empty() {
        return (samples.to_vec(), RecoveryStrategy::Unchanged, None, None);
    }

    let mut sorted = levels.clone();
    sorted.sort_by(f64::total_cmp);
    let lower = percentile_sorted(&sorted, 15.0);
    let upper = percentile_sorted(&sorted, 90.0);
    let high = percentile_sorted(&sorted, 95.0);

    let max_abs = samples
        .iter()
        .map(|&s| i32::from(s).abs())
        .max()
        .unwrap_or(0)
        .max(1);
    let peak = 20.0 * (f64::from(max_abs) / 32768.0).log10();

    // Silence and near-constant noise lack speech dynamic range; never amplify noise floor.
    if high >= -45.0 && (high - lower) >= 15.0 && upper <= -26.0 && peak <= -5.0 {
        return (
            gain_and_limit(samples),
            RecoveryStrategy::GainAndLimit,
            Some(upper),
            Some(peak),
        );
    }

    if upper >= -20.0 {
        if let Some((left, right)) = first_burst(&levels, upper) {
            let start_ms = (left as u64) * 1_000 / (RATE as u64);
            let end_ms = (right as u64) * 1_000 / (RATE as u64);
            return (
                attenuate_region(samples, left, right),
                RecoveryStrategy::FirstBurstAttenuate { start_ms, end_ms },
                Some(upper),
                Some(peak),
            );
        }
    }

    (
        samples.to_vec(),
        RecoveryStrategy::Unchanged,
        Some(upper),
        Some(peak),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, peak: f64) -> Vec<i16> {
        let len = frames * HOP;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let t = (i as f64 + 0.5) / (HOP as f64);
            let sample = (peak * (2.0 * std::f64::consts::PI * t).sin()).round_ties_even();
            out.push(sample.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16);
        }
        out
    }

    fn loud_clip(start: usize, width: usize) -> Vec<i16> {
        let mut samples = tone(760, 100.0);
        let burst = tone(width, 20_000.0);
        samples[start * HOP..(start + width) * HOP].copy_from_slice(&burst);
        let speech = tone(150, 13_000.0);
        samples[600 * HOP..750 * HOP].copy_from_slice(&speech);
        samples
    }

    #[test]
    fn silence_and_short_clips_are_identical() {
        for samples in [
            Vec::new(),
            vec![0_i16; RATE],
            (0..(HOP as i16 - 1)).collect::<Vec<_>>(),
        ] {
            let pcm = encode_s16le(&samples);
            let candidate = prepare_candidate(&pcm);
            assert_eq!(candidate.strategy, RecoveryStrategy::Unchanged);
            assert_eq!(candidate.pcm, pcm);
        }

        // Odd byte length is never modified.
        let odd = vec![1_u8, 2, 3];
        let candidate = prepare_candidate(&odd);
        assert_eq!(candidate.strategy, RecoveryStrategy::Unchanged);
        assert_eq!(candidate.pcm, odd);
    }

    #[test]
    fn steady_room_noise_and_ordinary_level_are_identical() {
        for peak in [100.0, 3100.0] {
            let pcm = encode_s16le(&tone(600, peak));
            let candidate = prepare_candidate(&pcm);
            assert_eq!(candidate.strategy, RecoveryStrategy::Unchanged);
            assert_eq!(candidate.pcm, pcm);
        }
    }

    #[test]
    fn first_burst_tracks_shift_and_preserves_first_syllable() {
        let floor = 10_f64.powf(BURST_ATTENUATION_DB / 20.0);
        for start in [72_usize, 136, 295] {
            let samples = loud_clip(start, 36);
            let original = samples.clone();
            let levels = frame_levels(&samples);
            let upper = percentile(&levels, 90.0);
            let region = first_burst(&levels, upper);
            assert_eq!(region, Some(((start - 3) * HOP, (start + 36 + 6) * HOP)));
            let (left, right) = region.unwrap();

            let pcm = encode_s16le(&samples);
            let candidate = prepare_candidate(&pcm);
            assert_eq!(
                candidate.strategy,
                RecoveryStrategy::FirstBurstAttenuate {
                    start_ms: (left as u64) * 1_000 / (RATE as u64),
                    end_ms: (right as u64) * 1_000 / (RATE as u64),
                }
            );
            let output = decode_s16le(&candidate.pcm);
            assert_eq!(output.len(), original.len());
            assert_eq!(&output[..left], &original[..left]);
            assert_eq!(&output[right..], &original[right..]);

            let core_start = start * HOP;
            let core_end = (start + 36) * HOP;
            for idx in core_start..core_end {
                let expected = f64::from(original[idx]) * floor;
                assert!(
                    (f64::from(output[idx]) - expected).abs() <= 0.51,
                    "start={start} idx={idx}: got {} expected {expected}",
                    output[idx]
                );
                assert_ne!(output[idx], 0);
            }

            // Continuity at both edges and smooth ramp at both midpoints.
            for edge in [left, right - 1] {
                assert_eq!(output[edge], original[edge]);
            }
            for mid in [left + HOP / 2, right - HOP / 2] {
                let ratio = f64::from(output[mid]) / f64::from(original[mid]);
                assert!(ratio > 0.2 && ratio < 0.8, "mid={mid} ratio={ratio}");
            }
        }
    }

    #[test]
    fn continuous_onset_is_preserved() {
        let pcm = encode_s16le(&loud_clip(130, 150));
        let candidate = prepare_candidate(&pcm);
        assert_eq!(candidate.strategy, RecoveryStrategy::Unchanged);
        assert_eq!(candidate.pcm, pcm);
    }

    #[test]
    fn immediate_onset_without_quiet_lead_is_preserved() {
        let pcm = encode_s16le(&loud_clip(0, 36));
        let candidate = prepare_candidate(&pcm);
        assert_eq!(candidate.strategy, RecoveryStrategy::Unchanged);
        assert_eq!(candidate.pcm, pcm);
    }

    #[test]
    fn low_dynamic_signal_gets_gain_and_limited_peak() {
        let mut samples = tone(600, 60.0);
        let speech = tone(200, 1400.0);
        samples[120 * HOP..320 * HOP].copy_from_slice(&speech);
        let transient = tone(5, 16_000.0);
        samples[490 * HOP..495 * HOP].copy_from_slice(&transient);
        samples.extend_from_slice(&[1, -2, 3]);

        let pcm = encode_s16le(&samples);
        let candidate = prepare_candidate(&pcm);
        assert_eq!(candidate.strategy, RecoveryStrategy::GainAndLimit);
        let output = decode_s16le(&candidate.pcm);
        assert_eq!(output.len(), samples.len());

        let max_abs = output.iter().map(|&s| i32::from(s).abs()).max().unwrap();
        assert!(
            max_abs <= 27_202,
            "max_abs={max_abs} exceeded limiter ceiling"
        );
        assert!(max_abs > 26_000, "max_abs={max_abs} unexpectedly low");

        let gain = 10_f64.powf(GAIN_DB / 20.0);
        for idx in (150 * HOP)..(300 * HOP) {
            let expected = f64::from(samples[idx]) * gain;
            assert!(
                (f64::from(output[idx]) - expected).abs() <= 1.1,
                "idx={idx}: got {} expected {expected}",
                output[idx]
            );
        }
    }

    #[test]
    fn eligibility_requires_soniox_provider_and_stt_rt_v6_model() {
        let v6 = AsrCallLabel::new("soniox", Some("stt-rt-v6".into()));
        let v5 = AsrCallLabel::new("soniox", Some("stt-rt-v5".into()));
        let local = AsrCallLabel::new("sensevoice", Some("stt-rt-v6".into()));

        assert!(is_eligible("soniox", Some("stt-rt-v6"), Some(&v6)));
        assert!(is_eligible("soniox", Some("stt-rt-v6"), None));
        assert!(!is_eligible("soniox", Some("stt-rt-v5"), Some(&v5)));
        assert!(!is_eligible("soniox", None, None));
        assert!(!is_eligible("volcengine", Some("stt-rt-v6"), None));
        assert!(!is_eligible("soniox", Some("stt-rt-v6"), Some(&local)));
    }
}
