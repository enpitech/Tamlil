//! Cut a speech clip where the voice changes, so that a line holds one person.
//!
//! The voice detector ends a clip at a silence, but people answer each other
//! without one. The voice of every two seconds is measured, the measurements are
//! sorted into two groups, and when the groups really are two people the clip is
//! cut where one takes over from the other, at the quietest moment nearby. Judging
//! by groups rather than by neighbouring windows matters: two seconds of the same
//! person can sound quite unlike the next two, the averages do not.

use std::ops::Range;

use super::{cosine, fbank::SAMPLE_RATE};
use crate::audio::vad::SpeechSegment;

/// Audio per measurement. Below about two seconds the voice model is too unsure.
const WINDOW: usize = 2 * SAMPLE_RATE;
const HOP: usize = SAMPLE_RATE / 2;
/// Shortest piece worth its own line; shorter remarks stay in the line they fall in.
const MIN_PIECE: usize = 3 * SAMPLE_RATE / 2;
/// The two groups are different people when their averages are at most this similar.
const TWO_PEOPLE_BELOW: f32 = 0.45;
/// What changing speaker costs, in similarity, so that one odd window is no change.
const SWITCH_COST: f32 = 0.6;
/// How far the cut may move to find a quiet moment.
const QUIET_SEARCH: usize = SAMPLE_RATE / 2;
const QUIET_FRAME: usize = SAMPLE_RATE / 50;

/// The parts of `audio` (16 kHz) spoken by one voice each, in order and covering
/// all of it. A single range when nobody else is heard.
pub fn split_ranges(audio: &[f32], mut embed: impl FnMut(&[f32]) -> Option<Vec<f32>>) -> Vec<Range<usize>> {
    if audio.len() < WINDOW + 2 * HOP {
        return vec![0..audio.len()];
    }
    // (middle of the window, its voice)
    let windows: Vec<(usize, Vec<f32>)> = (0..=audio.len() - WINDOW)
        .step_by(HOP)
        .filter_map(|s| embed(&audio[s..s + WINDOW]).map(|e| (s + WINDOW / 2, e)))
        .collect();
    let mut points = Vec::new();
    changes(&windows, &mut points);
    points.sort_unstable();

    let mut cuts: Vec<usize> = Vec::new();
    for point in points {
        let cut = quietest_near(audio, point);
        if cut >= cuts.last().copied().unwrap_or(0) + MIN_PIECE && audio.len() - cut >= MIN_PIECE {
            cuts.push(cut);
        }
    }
    ranges_of(&cuts, audio.len())
}

/// Collect the points where the speaker changes; each turn found is searched again,
/// for a third person.
fn changes(windows: &[(usize, Vec<f32>)], points: &mut Vec<usize>) {
    let Some(second) = two_people(windows) else { return };
    let mut start = 0;
    for i in 1..=windows.len() {
        if i == windows.len() || second[i] != second[i - 1] {
            if i < windows.len() {
                points.push((windows[i - 1].0 + windows[i].0) / 2);
            }
            changes(&windows[start..i], points);
            start = i;
        }
    }
}

/// For every window, whether it is the second of two people; `None` for one person.
fn two_people(windows: &[(usize, Vec<f32>)]) -> Option<Vec<bool>> {
    if windows.len() < 3 {
        return None;
    }
    // Start from the two windows that are least alike
    let (mut a, mut b, mut least) = (0, 0, f32::INFINITY);
    for i in 0..windows.len() {
        for j in i + 1..windows.len() {
            let sim = cosine(&windows[i].1, &windows[j].1);
            if sim < least {
                (a, b, least) = (i, j, sim);
            }
        }
    }
    let mut voices = (windows[a].1.clone(), windows[b].1.clone());
    let mut second = Vec::new();
    for _ in 0..8 {
        let next = turns(windows, &voices);
        if next == second {
            break;
        }
        second = next;
        voices = (average(windows, &second, false)?, average(windows, &second, true)?);
    }
    (cosine(&voices.0, &voices.1) < TWO_PEOPLE_BELOW).then_some(second)
}

/// The likeliest turns of two known voices, with a price on every change (Viterbi).
fn turns(windows: &[(usize, Vec<f32>)], voices: &(Vec<f32>, Vec<f32>)) -> Vec<bool> {
    let mut score = [0.0f32; 2];
    let mut came_from: Vec<[usize; 2]> = Vec::with_capacity(windows.len());
    for (_, w) in windows {
        let fit = [cosine(w, &voices.0), cosine(w, &voices.1)];
        let from = [0, 1].map(|v| if score[1 - v] - SWITCH_COST > score[v] { 1 - v } else { v });
        score = [0, 1].map(|v| fit[v] + score[from[v]] - if from[v] == v { 0.0 } else { SWITCH_COST });
        came_from.push(from);
    }
    let mut v = (score[1] > score[0]) as usize;
    let mut second = vec![false; windows.len()];
    for i in (0..windows.len()).rev() {
        second[i] = v == 1;
        v = came_from[i][v];
    }
    second
}

/// Average voice of the windows in one group; `None` when it is empty.
fn average(windows: &[(usize, Vec<f32>)], second: &[bool], group: bool) -> Option<Vec<f32>> {
    let mut members = windows.iter().zip(second).filter(|(_, s)| **s == group).map(|((_, w), _)| w);
    let mut sum = members.next()?.clone();
    for w in members {
        sum.iter_mut().zip(w).for_each(|(s, v)| *s += v);
    }
    let norm = sum.iter().map(|v| v * v).sum::<f32>().sqrt().max(f32::EPSILON);
    sum.iter_mut().for_each(|v| *v /= norm);
    Some(sum)
}

fn ranges_of(cuts: &[usize], len: usize) -> Vec<Range<usize>> {
    let mut start = 0;
    let mut ranges = Vec::with_capacity(cuts.len() + 1);
    for &cut in cuts.iter().chain(std::iter::once(&len)) {
        ranges.push(start..cut);
        start = cut;
    }
    ranges
}

/// Middle of the quietest 60 ms within `QUIET_SEARCH` of `point`.
fn quietest_near(audio: &[f32], point: usize) -> usize {
    let from = point.saturating_sub(QUIET_SEARCH);
    let to = (point + QUIET_SEARCH).min(audio.len());
    let width = 3 * QUIET_FRAME;
    (from..to.saturating_sub(width))
        .step_by(QUIET_FRAME)
        .map(|s| (s + width / 2, audio[s..s + width].iter().map(|v| v * v).sum::<f32>()))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(point, |(p, _)| p)
}

/// `segment` cut into `ranges`, with the times that belong to each part.
pub fn cut_segment(segment: SpeechSegment, ranges: &[Range<usize>]) -> Vec<SpeechSegment> {
    if ranges.len() < 2 {
        return vec![segment];
    }
    let ms_per_sample = (segment.end_timestamp_ms - segment.start_timestamp_ms) / segment.samples.len().max(1) as f64;
    ranges
        .iter()
        .map(|r| SpeechSegment {
            samples: segment.samples[r.clone()].to_vec(),
            start_timestamp_ms: segment.start_timestamp_ms + r.start as f64 * ms_per_sample,
            end_timestamp_ms: segment.start_timestamp_ms + r.end as f64 * ms_per_sample,
            confidence: segment.confidence,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A "voice" is the sign of the samples: the embedding is the share of each.
    fn embed(audio: &[f32]) -> Option<Vec<f32>> {
        let a = audio.iter().filter(|v| **v > 0.0).count() as f32;
        let b = audio.iter().filter(|v| **v < 0.0).count() as f32;
        let n = (a * a + b * b).sqrt();
        (n > 0.0).then(|| vec![a / n, b / n])
    }

    fn talk(voice: f32, seconds: f32) -> Vec<f32> {
        vec![voice * 0.1; (seconds * SAMPLE_RATE as f32) as usize]
    }

    #[test]
    fn one_voice_stays_whole() {
        let audio = talk(1.0, 12.0);
        assert_eq!(split_ranges(&audio, embed), vec![0..audio.len()]);
        let short = [talk(1.0, 1.0), talk(-1.0, 1.0)].concat();
        assert_eq!(split_ranges(&short, embed).len(), 1, "too short to judge");
    }

    #[test]
    fn cuts_where_the_voice_changes_and_loses_nothing() {
        // The change is off the half-second grid, with a short breath in it
        let audio = [talk(1.0, 5.2), vec![0.0; SAMPLE_RATE / 10], talk(-1.0, 6.0), talk(1.0, 4.0)].concat();
        let ranges = split_ranges(&audio, embed);
        assert_eq!(ranges.len(), 3, "{:?}", ranges);
        assert!((ranges[0].end as f32 / 16_000.0 - 5.25).abs() < 0.1, "{:?}", ranges);
        assert!((ranges[1].end as f32 / 16_000.0 - 11.3).abs() < 0.6, "{:?}", ranges);
        assert_eq!((ranges[0].start, ranges[2].end), (0, audio.len()));
        assert!(ranges.windows(2).all(|r| r[0].end == r[1].start));

        let segment = SpeechSegment { samples: audio, start_timestamp_ms: 1000.0, end_timestamp_ms: 16_300.0, confidence: 0.9 };
        let parts = cut_segment(segment, &ranges);
        assert_eq!(parts[0].start_timestamp_ms, 1000.0);
        assert!((parts[2].end_timestamp_ms - 16_300.0).abs() < 0.01);
        assert!((parts[1].start_timestamp_ms - 6250.0).abs() < 60.0);
    }

    #[test]
    fn a_short_remark_does_not_break_the_line() {
        let audio = [talk(1.0, 6.0), talk(-1.0, 0.6), talk(1.0, 6.0)].concat();
        assert_eq!(split_ranges(&audio, embed).len(), 1);
    }
}
