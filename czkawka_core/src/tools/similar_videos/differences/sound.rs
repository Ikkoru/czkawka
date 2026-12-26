use std::{
    collections::{BTreeMap, BTreeSet},
    iter,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::AtomicBool},
};

use itertools::Itertools;

use super::{DifferenceImportance, Probe, ProbeStream, Property, VideoDetails, run};
use crate::{
    flc,
    tools::similar_videos::differences::sound::signal::{
        Levels, SAMPLE_RATE, Similarity, compare, has_lost_levels, read_levels, read_sound,
    },
};

mod signal;

// A codec can need two times lower bitrate than another one for the same quality
const LOW_BITRATE: f64 = 0.4;
const EXACT_CORRELATION: f64 = 0.995;

#[derive(Clone, Debug, Default)]
pub(super) struct Track {
    hash: String,
    bitrate: Option<f64>,
}

#[derive(Clone, Debug)]
struct Sound {
    // The same number for similar soundtracks
    kind: usize,
    correlation: f64,
    bitrate: Option<f64>,
    // Read only when there is something to compare them with
    levels: Option<Levels>,
}

#[derive(Debug, Default)]
struct Sounds {
    by_hash: BTreeMap<String, Sound>,
    // Pairs of kinds
    partly_different: BTreeSet<(usize, usize)>,
}

// Decoded sound is compared, because the encoded one differs between containers
pub(super) fn hash_audio(path: &Path, stop_flag: &Arc<AtomicBool>) -> Result<Vec<String>, String> {
    let mut command = Command::new("ffmpeg");
    command
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a", "-c:a", "pcm_s32le"])
        .args(["-f", "streamhash", "-hash", "murmur3", "-"]);
    let output = run(command, stop_flag)?;
    let hashes = output.lines().filter_map(|line| line.split_once('='));
    Ok(hashes.map(|(_, hash)| hash.trim().to_string()).collect())
}

fn audio_streams(probe: &Probe) -> impl Iterator<Item = &ProbeStream> {
    probe.streams.iter().filter(|stream| stream.codec_type == "audio")
}

pub(super) fn describe_audio(probe: &Probe, hashes: &[String]) -> Property {
    let describe = |stream: &ProbeStream| {
        let channels = stream.channels.map(|channels| format!("{channels}ch"));
        let layout = stream.channel_layout.clone().or(channels).unwrap_or_default();
        stream.describe(&[layout, stream.bitrate()])
    };
    Property {
        key: audio_streams(probe)
            .zip(hashes)
            .map(|(stream, hash)| stream.describe(std::slice::from_ref(hash)))
            .join(" + "),
        text: audio_streams(probe).map(describe).join(" + "),
    }
}

pub(super) fn collect_tracks(probe: &Probe, hashes: &[String]) -> Vec<Track> {
    audio_streams(probe)
        .zip(hashes)
        .map(|(stream, hash)| Track {
            hash: hash.clone(),
            bitrate: stream.bit_rate.as_ref().and_then(|bitrate| bitrate.parse().ok()),
        })
        .collect()
}

/// Adds to descriptions of audio how much it differs from the other files.
///
/// On error returns also the file that failed, and descriptions stay unchanged.
pub(crate) fn compare_sounds(
    paths: &[&Path],
    details: &mut [VideoDetails],
    stop_flag: &Arc<AtomicBool>,
) -> Result<(), (PathBuf, String)> {
    let with_audio = details.iter().filter(|file| !file.tracks.is_empty()).count();
    if with_audio < 2 || details.iter().map(|file| &file.audio.key).all_equal() {
        return Ok(());
    }
    let sounds = read_sounds(paths, details, stop_flag)?;
    let tracks = details.iter().map(|file| file.tracks.clone()).collect::<Vec<_>>();
    for (file, result) in details.iter_mut().zip(describe_sounds(&tracks, &sounds)) {
        if let Some((importance, text)) = result {
            file.sound_importance = Some(importance);
            file.audio.text = format!("{text}, {}", file.audio.text);
        }
    }
    Ok(())
}

fn read_sounds(
    paths: &[&Path],
    details: &[VideoDetails],
    stop_flag: &Arc<AtomicBool>,
) -> Result<Sounds, (PathBuf, String)> {
    let tracks = paths
        .iter()
        .zip(details)
        .flat_map(|(path, file)| {
            file.tracks
                .iter()
                .enumerate()
                .map(move |(idx, track)| (*path, idx, track))
        })
        .unique_by(|(_, _, track)| &track.hash)
        .collect::<Vec<_>>();
    let mut sounds = Sounds::default();
    if let [(_, _, track)] = tracks.as_slice() {
        sounds.add(track, &[], &[]);
        return Ok(sounds);
    }

    let mut kinds: Vec<Vec<i16>> = Vec::new();
    let mut longest = 0;
    for (path, idx, track) in &tracks {
        let samples = read_sound(path, *idx, stop_flag).map_err(|reason| (path.to_path_buf(), reason))?;
        longest = longest.max(samples.len());
        if sounds.add(track, &samples, &kinds) == kinds.len() {
            kinds.push(samples);
        }
    }
    let seconds = longest as f64 / SAMPLE_RATE as f64;
    for (path, idx, track) in tracks {
        if sounds.is_encoded_again(&track.hash)
            && let Some(sound) = sounds.by_hash.get_mut(&track.hash)
        {
            let levels = read_levels(path, idx, seconds, stop_flag).map_err(|reason| (path.to_path_buf(), reason))?;
            sound.levels = Some(levels);
        }
    }
    Ok(sounds)
}

impl Sounds {
    // Returns a kind of the sound, which is a new one when it is not the same as any of the known kinds
    fn add(&mut self, track: &Track, samples: &[i16], kinds: &[Vec<i16>]) -> usize {
        let mut found = (kinds.len(), 1.0);
        let mut related = Vec::new();
        for (kind, other) in kinds.iter().enumerate() {
            match compare(other, samples) {
                Similarity::Same(correlation) => {
                    found = (kind, correlation);
                    related.clear();
                    break;
                }
                Similarity::Partly => related.push(kind),
                Similarity::Different => {}
            }
        }
        let (kind, correlation) = found;
        self.partly_different
            .extend(related.into_iter().map(|other| (other, kind)));
        let sound = Sound {
            kind,
            correlation,
            bitrate: track.bitrate,
            levels: None,
        };
        self.by_hash.insert(track.hash.clone(), sound);
        kind
    }

    fn is_encoded_again(&self, hash: &str) -> bool {
        self.by_hash.get(hash).is_some_and(|sound| {
            let same_kind = self.by_hash.values().filter(|other| other.kind == sound.kind);
            same_kind.count() > 1
        })
    }

    fn of_file<'a>(&'a self, tracks: &'a [Track]) -> impl Iterator<Item = &'a Sound> + Clone {
        tracks.iter().filter_map(|track| self.by_hash.get(&track.hash))
    }

    fn are_related(&self, first: &BTreeSet<usize>, second: &BTreeSet<usize>) -> bool {
        first.iter().cartesian_product(second).any(|(first, second)| {
            first == second
                || self
                    .partly_different
                    .contains(&(*first.min(second), *first.max(second)))
        })
    }

    fn has_worse_quality(&self, tracks: &[Track], other: &[Track]) -> bool {
        self.of_file(tracks)
            .cartesian_product(self.of_file(other))
            .any(|(sound, other)| sound.kind == other.kind && is_worse(sound, other))
    }
}

fn is_worse(sound: &Sound, other: &Sound) -> bool {
    let (Some(levels), Some(other_levels)) = (&sound.levels, &other.levels) else {
        return false;
    };
    let lost = has_lost_levels(levels, other_levels);
    if lost || has_lost_levels(other_levels, levels) {
        return lost && !has_lost_levels(other_levels, levels);
    }
    // Some codecs replace lost sound with noise, so levels stay the same
    let is_exact = sound.correlation.min(other.correlation) > EXACT_CORRELATION;
    let has_low_bitrate = sound
        .bitrate
        .zip(other.bitrate)
        .is_some_and(|(bitrate, other)| bitrate < other * LOW_BITRATE);
    has_low_bitrate && !is_exact
}

type SoundDescription = (DifferenceImportance, String);

// None for files without audio
fn describe_sounds(files: &[Vec<Track>], sounds: &Sounds) -> Vec<Option<SoundDescription>> {
    let kinds = files
        .iter()
        .map(|tracks| sounds.of_file(tracks).map(|sound| sound.kind).collect::<BTreeSet<_>>())
        .collect::<Vec<_>>();
    let distinct = kinds
        .iter()
        .filter(|kinds| !kinds.is_empty())
        .unique()
        .collect::<Vec<_>>();
    files
        .iter()
        .zip(&kinds)
        .map(|(tracks, file_kinds)| {
            let number = distinct.iter().position(|other| *other == file_kinds)?;
            let same_kinds = files
                .iter()
                .zip(&kinds)
                .filter(|(_, other)| *other == file_kinds)
                .map(|(tracks, _)| tracks.as_slice())
                .collect::<Vec<_>>();
            let quality = describe_quality(tracks, &same_kinds, sounds);
            if distinct.len() == 1 {
                let identical = || (DifferenceImportance::IdenticalSound, flc!("core_video_sound_identical"));
                return Some(quality.unwrap_or_else(identical));
            }
            let is_related = distinct
                .iter()
                .any(|other| *other != file_kinds && sounds.are_related(file_kinds, other));
            let (importance, mut text) = if is_related {
                let text = flc!("core_video_sound_partly_different");
                (DifferenceImportance::PartlyDifferentSound, text)
            } else {
                (DifferenceImportance::DifferentSound, flc!("core_video_sound_different"))
            };
            if files.len() > 2 {
                text = format!("{text} #{}", number + 1);
            }
            let quality = quality.map(|(_, quality)| quality);
            Some((importance, iter::once(text).chain(quality).join(", ")))
        })
        .collect()
}

// None when all files have identical sound
fn describe_quality(tracks: &[Track], same_kinds: &[&[Track]], sounds: &Sounds) -> Option<SoundDescription> {
    let hashes = |tracks: &[Track]| tracks.iter().map(|track| track.hash.clone()).collect::<BTreeSet<_>>();
    if same_kinds.iter().map(|tracks| hashes(tracks)).all_equal() {
        return None;
    }
    let is_worse_than_any = |tracks: &[Track]| same_kinds.iter().any(|other| sounds.has_worse_quality(tracks, other));
    Some(if is_worse_than_any(tracks) {
        (
            DifferenceImportance::SoundQuality,
            flc!("core_video_sound_worse_quality"),
        )
    } else if same_kinds.iter().any(|other| is_worse_than_any(other)) {
        (
            DifferenceImportance::SoundQuality,
            flc!("core_video_sound_better_quality"),
        )
    } else {
        (
            DifferenceImportance::SimilarSound,
            flc!("core_video_sound_similar_quality"),
        )
    })
}

#[cfg(test)]
mod tests;
