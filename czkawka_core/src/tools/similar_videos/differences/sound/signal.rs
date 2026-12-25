use std::{
    path::Path,
    process::Command,
    sync::{Arc, atomic::AtomicBool},
};

use itertools::Itertools;

use crate::common::process_utils::run_command_interruptible_binary;

// Frequencies up to half of it are enough to recognize speech, and are changed the least by lossy codecs
pub(super) const SAMPLE_RATE: usize = 4000;
pub(super) const WINDOW: usize = SAMPLE_RATE / 2;
// Codecs and containers can shift sound a little, a bigger shift can be noticed when watching
pub(super) const MAX_CODEC_SHIFT: usize = SAMPLE_RATE * 3 / 10;
const MAX_SHIFT: usize = SAMPLE_RATE * 3;
const SHIFT_WINDOWS: usize = 20;
// Mean square of samples, -60 dB
const SILENCE: f64 = 1074.0;
// The same sound has usually above 0.95, but the worst encoders only a little above this
const MIN_MEDIAN: f64 = 0.85;
// Every window can differ from the median by this, or more if the encoding is bad
const MIN_DEVIATION: f64 = 0.1;
const MAX_DEVIATION: f64 = 0.25;
// Unrelated sounds do not reach it, and the same music with other speech has it at least between words
const RELATED_CORRELATION: f64 = 0.3;
const MIN_RELATED_WINDOWS: f64 = 0.05;

const LEVELS_RATE: usize = 48000;
const LEVELS_PARTS: f64 = 20.0;
const LEVELS_COUNT: usize = 6;
// Lossy codecs change levels only by a few dB
const LOST_LEVEL: f64 = 10.0;
const NOISE_LEVEL: f64 = -80.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Similarity {
    /// The same soundtrack, only encoded in another way, with a correlation up to 1
    Same(f64),
    /// For example other speech with the same music, or sound shifted against the video
    Partly,
    Different,
}

/// In dB: low frequencies, difference between left and right, and higher and higher frequencies.
pub(super) type Levels = [f64; LEVELS_COUNT];

pub(super) fn read_sound(path: &Path, track: usize, stop_flag: &Arc<AtomicBool>) -> Result<Vec<i16>, String> {
    let mut command = Command::new("ffmpeg");
    command
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", &format!("0:a:{track}")])
        // Sound can start later than video, or have gaps. Some codecs remove the lowest frequencies, which cannot be heard
        .args(["-af", "aresample=async=1:first_pts=0,highpass=f=120,highpass=f=120"])
        .args(["-ac", "1", "-ar", &SAMPLE_RATE.to_string(), "-f", "s16le", "-"]);
    let output = run(command, stop_flag)?;
    let (samples, _) = output.as_chunks::<2>();
    Ok(samples.iter().map(|bytes| i16::from_le_bytes(*bytes)).collect())
}

/// Levels are measured in one second of every part of the video, because it is enough to notice missing frequencies.
pub(super) fn read_levels(
    path: &Path,
    track: usize,
    seconds: f64,
    stop_flag: &Arc<AtomicBool>,
) -> Result<Levels, String> {
    let part = (seconds / LEVELS_PARTS).max(1.0);
    let filter = format!(
        "[0:a:{track}]aresample={LEVELS_RATE},aformat=channel_layouts=stereo,aselect='lt(mod(t,{part}),1)',asplit=2[a][b];\
         [a]pan=mono|c0=0.5*c0-0.5*c1[side];\
         [b]pan=mono|c0=0.5*c0+0.5*c1,acrossover=split=4000 8000 12000 16000 20000:order=8th[l0][l1][l2][l3][l4][l5];\
         [l5]anullsink;[l0][side][l1][l2][l3][l4]amerge=inputs={LEVELS_COUNT}[out]"
    );
    let mut command = Command::new("ffmpeg");
    command.args(["-nostdin", "-v", "error", "-i"]).arg(path).args([
        "-filter_complex",
        &filter,
        "-map",
        "[out]",
        "-f",
        "f32le",
        "-",
    ]);
    let output = run(command, stop_flag)?;
    let (samples, _) = output.as_chunks::<4>();
    let mut energy = [0.0; LEVELS_COUNT];
    for (channel, bytes) in (0..LEVELS_COUNT).cycle().zip(samples) {
        if let Some(sum) = energy.get_mut(channel) {
            *sum += f64::from(f32::from_le_bytes(*bytes)).powi(2);
        }
    }
    let count = (samples.len() / LEVELS_COUNT).max(1) as f64;
    Ok(energy.map(|sum| 10.0 * (sum / count + 1e-12).log10()))
}

fn run(command: Command, stop_flag: &Arc<AtomicBool>) -> Result<Vec<u8>, String> {
    let output = run_command_interruptible_binary(command, stop_flag).unwrap_or_else(|| Err("stopped".to_string()))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(output.stderr.lines().join(" "))
    }
}

/// Whether high frequencies or stereo of the other sound are missing. General volume does not matter.
pub(super) fn has_lost_levels(levels: &Levels, other: &Levels) -> bool {
    let [low, rest @ ..] = levels;
    let [other_low, other_rest @ ..] = other;
    rest.iter()
        .zip(other_rest)
        .any(|(level, other)| *other > NOISE_LEVEL && (other - other_low) - (level - low) > LOST_LEVEL)
}

pub(super) fn compare(first: &[i16], second: &[i16]) -> Similarity {
    let similarity = compare_shifted(first, second, find_shift(first, second, MAX_CODEC_SHIFT));
    if similarity != Similarity::Different {
        return similarity;
    }
    match compare_shifted(first, second, find_shift(first, second, MAX_SHIFT)) {
        Similarity::Different => Similarity::Different,
        _ => Similarity::Partly,
    }
}

fn compare_shifted(first: &[i16], second: &[i16], shift: isize) -> Similarity {
    let first = first.get(shift.max(0) as usize..).unwrap_or_default();
    let second = second.get((-shift).max(0) as usize..).unwrap_or_default();
    // The last window is skipped, because codecs can cut the end
    let windows = (first.len().max(second.len()) / WINDOW).max(1);
    let correlations = (0..windows)
        .map(|window| window * WINDOW)
        .filter_map(|start| correlation(window_at(first, start), window_at(second, start)))
        .sorted_by(f64::total_cmp)
        .collect::<Vec<_>>();
    let (Some(worst), Some(median)) = (correlations.first(), correlations.get(correlations.len() / 2)) else {
        // Both are silent
        return Similarity::Same(1.0);
    };
    let deviation = (3.0 * (1.0 - median)).clamp(MIN_DEVIATION, MAX_DEVIATION);
    if *median > MIN_MEDIAN && *worst > median - deviation {
        return Similarity::Same(*median);
    }
    let related = correlations
        .iter()
        .filter(|value| **value > RELATED_CORRELATION)
        .count();
    if related as f64 >= MIN_RELATED_WINDOWS * correlations.len() as f64 {
        Similarity::Partly
    } else {
        Similarity::Different
    }
}

fn window_at(sound: &[i16], start: usize) -> &[i16] {
    sound.get(start..(start + WINDOW).min(sound.len())).unwrap_or_default()
}

fn dot(first: &[i16], second: &[i16]) -> i64 {
    first
        .iter()
        .zip(second)
        .map(|(a, b)| i64::from(i32::from(*a) * i32::from(*b)))
        .sum()
}

// From 0 to 1, None when both are silent. It does not depend on volume
fn correlation(first: &[i16], second: &[i16]) -> Option<f64> {
    let (first_energy, second_energy) = (dot(first, first) as f64, dot(second, second) as f64);
    let samples = first.len().max(second.len()) as f64;
    if first_energy.max(second_energy) <= SILENCE * samples {
        return None;
    }
    let energy = (first_energy * second_energy).sqrt();
    Some(if energy > 0.0 {
        dot(first, second).abs() as f64 / energy
    } else {
        0.0
    })
}

/// How many samples of the first sound (or of the second, when negative) must be skipped, to have the same moments in both.
pub(super) fn find_shift(first: &[i16], second: &[i16], max_shift: usize) -> isize {
    let part = (first.len() / SHIFT_WINDOWS).max(WINDOW);
    let loudest = (0..first.len())
        .step_by(part)
        .filter_map(|start| {
            (start..(start + part).min(first.len()))
                .step_by(WINDOW)
                .max_by_key(|start| dot(window_at(first, *start), window_at(first, *start)))
        })
        .collect::<Vec<_>>();
    let max_shift = max_shift as isize;
    (-max_shift..=max_shift)
        .max_by_key(|shift| {
            let sum: i64 = loudest
                .iter()
                .map(|start| {
                    let (skipped, second_start) = match start.checked_add_signed(-shift) {
                        Some(second_start) => (0, second_start),
                        None => (shift.unsigned_abs() - start, 0),
                    };
                    let window = window_at(first, *start).get(skipped..).unwrap_or_default();
                    dot(window, second.get(second_start..).unwrap_or_default())
                })
                .sum();
            (sum.abs(), -shift.abs())
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
