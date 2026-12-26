//! Finds where the gameplay video starts on the recording's clock, from the
//! game sound that both contain.
//!
//! Several stretches of the gameplay sound are looked up in the recording's
//! system audio: first roughly by loudness, then to the sample by waveform.
//! Only stretches that agree count, so repeating music cannot mislead it.

/// Both sounds are compared as mono at this rate.
pub const RATE: usize = 8_000;
/// Loudness is compared in steps of 10 ms.
const STEP: usize = RATE / 100;
const WINDOW_STEPS: usize = 2_000;
const SHORTEST_WINDOW_STEPS: usize = 300;
const WINDOWS: usize = 5;
const CANDIDATES: usize = 4;
/// Waveforms at least this alike are the same sound.
const MIN_MATCH: f64 = 0.35;
/// One stretch alone must match this well.
const SURE_MATCH: f64 = 0.6;
const AGREE_US: i64 = 40_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Alignment {
    /// The recording's time at the start of the gameplay file. Negative when
    /// the file starts before the recording.
    pub offset_us: i64,
    /// How far the matching stretches disagree.
    pub spread_us: i64,
}

fn loudness(sound: &[f32]) -> Vec<f64> {
    sound
        .chunks_exact(STEP)
        .map(|c| {
            let power = c.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() / STEP as f64;
            (power + 1e-7).ln()
        })
        .collect()
}

/// Correlation of two equally long signals, from -1 to 1.
fn correlation(a: impl Iterator<Item = (f64, f64)>) -> f64 {
    let (mut n, mut sa, mut sb, mut saa, mut sbb, mut sab) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (x, y) in a {
        n += 1.0;
        sa += x;
        sb += y;
        saa += x * x;
        sbb += y * y;
        sab += x * y;
    }
    let spread = (n * saa - sa * sa) * (n * sbb - sb * sb);
    if spread <= 1e-12 {
        return 0.0;
    }
    (n * sab - sa * sb) / spread.sqrt()
}

fn variance(values: &[f64]) -> f64 {
    let n = values.len().max(1) as f64;
    let mean = values.iter().sum::<f64>() / n;
    values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n
}

/// The best match for `game[at..]` around `lag` steps, in samples.
fn refine(game: &[f32], recording: &[f32], at: usize, len: usize, lag: i64) -> (f64, i64) {
    // Half a second of the loudest part tells samples apart.
    let len = len.min(RATE);
    let mut best = (0.0, 0);
    let reach = 2 * STEP as i64;
    for shift in lag - reach..=lag + reach {
        let from = at as i64 + shift;
        if from < 0 || from as usize + len > recording.len() {
            continue;
        }
        let from = from as usize;
        let c = correlation(
            game[at..at + len]
                .iter()
                .zip(&recording[from..from + len])
                .map(|(&x, &y)| (f64::from(x), f64::from(y))),
        );
        if c > best.0 {
            best = (c, shift);
        }
    }
    best
}

/// Where in `loud[from..from+len]` the loudest second starts, in steps.
fn loudest_second(loud: &[f64], from: usize, len: usize) -> usize {
    (from..=from + len.saturating_sub(100))
        .step_by(20)
        .max_by(|&a, &b| {
            let level = |i: usize| loud[i..(i + 100).min(loud.len())].iter().sum::<f64>();
            level(a).total_cmp(&level(b))
        })
        .unwrap_or(from)
}

/// `None` when no sound in common was found. `search_us` limits the offsets
/// tried.
pub fn align(
    game: &[f32],
    recording: &[f32],
    search_us: std::ops::Range<i64>,
) -> Option<Alignment> {
    let (g, r) = (loudness(game), loudness(recording));
    let window = WINDOW_STEPS.min(g.len()).min(r.len());
    if window < SHORTEST_WINDOW_STEPS {
        return None;
    }
    let steps = |us: i64| us / 10_000;
    let part = (g.len() - window) / WINDOWS + 1;
    let mut matches: Vec<(f64, i64)> = Vec::new();
    for index in 0..WINDOWS {
        // The liveliest stretch in this part of the file.
        let first = index * part;
        let Some(at) = (first..(first + part).min(g.len() - window + 1))
            .step_by(100)
            .max_by(|&a, &b| variance(&g[a..a + window]).total_cmp(&variance(&g[b..b + window])))
        else {
            continue;
        };
        let from = steps(search_us.start).max(-(at as i64));
        let to = steps(search_us.end).min((r.len() - window) as i64 - at as i64);
        let mut lags: Vec<(f64, i64)> = (from..=to)
            .map(|lag| {
                let start = (at as i64 + lag) as usize;
                let pairs = g[at..at + window].iter().zip(&r[start..start + window]);
                (correlation(pairs.map(|(&x, &y)| (x, y))), lag)
            })
            .collect();
        lags.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut tried: Vec<i64> = Vec::new();
        let sharp = loudest_second(&g, at, window) * STEP;
        let len = RATE.min(game.len() - sharp);
        let mut best = (0.0, 0);
        for (_, lag) in lags {
            if tried.len() == CANDIDATES {
                break;
            }
            if tried.iter().any(|t| (t - lag).abs() <= 3) {
                continue;
            }
            tried.push(lag);
            let found = refine(game, recording, sharp, len, lag * STEP as i64);
            if found.0 > best.0 {
                best = found;
            }
        }
        if best.0 >= MIN_MATCH {
            matches.push((best.0, best.1 * 1_000_000 / RATE as i64));
        }
    }
    // The largest group that agrees.
    let group = |around: i64| -> Vec<(f64, i64)> {
        let near = matches.iter().filter(|m| (m.1 - around).abs() <= AGREE_US);
        near.copied().collect()
    };
    let mut agreed = matches
        .iter()
        .map(|m| group(m.1))
        .max_by_key(|group| group.len())?;
    if agreed.len() < 2 && agreed[0].0 < SURE_MATCH {
        return None;
    }
    agreed.sort_by_key(|m| m.1);
    Some(Alignment {
        offset_us: agreed[agreed.len() / 2].1,
        spread_us: agreed[agreed.len() - 1].1 - agreed[0].1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise in bursts, like steps and shots: the same for the same seed.
    fn sound(seconds: usize, mut seed: u64) -> Vec<f32> {
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        };
        let mut out = Vec::new();
        while out.len() < seconds * RATE {
            let level = next().abs() * 0.5;
            let len = 400 + (next().abs() * 4_000.0) as usize;
            out.extend((0..len).map(|_| next() * level));
        }
        out.truncate(seconds * RATE);
        out
    }

    const SEARCH: std::ops::Range<i64> = -60_000_000..60_000_000;

    #[test]
    fn finds_a_file_that_starts_late_or_early() {
        let full = sound(100, 7);
        // Starts 1.25 s into the recording, quieter and with other sound over it.
        let voice = sound(100, 99);
        let late: Vec<f32> = full[RATE * 5 / 4..RATE * 80]
            .iter()
            .zip(&voice)
            .map(|(a, b)| a * 0.4 + b * 0.1)
            .collect();
        let found = align(&late, &full, SEARCH).unwrap();
        assert_eq!(found.offset_us, 1_250_000);
        assert_eq!(found.spread_us, 0);
        // Starts 2 s before it.
        let found = align(&full, &full[RATE * 2..], SEARCH).unwrap();
        assert_eq!(found.offset_us, -2_000_000);
    }

    #[test]
    fn unrelated_or_silent_sound_is_not_aligned() {
        assert_eq!(align(&sound(60, 7), &sound(60, 8), SEARCH), None);
        assert_eq!(align(&vec![0.0; RATE * 60], &sound(60, 8), SEARCH), None);
        assert_eq!(align(&sound(1, 7), &sound(60, 7), SEARCH), None);
    }

    #[test]
    fn a_short_test_recording_is_enough() {
        let full = sound(12, 3);
        let found = align(&full[RATE / 2..RATE * 9], &full, SEARCH).unwrap();
        assert_eq!(found.offset_us, 500_000);
    }
}
