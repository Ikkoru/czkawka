use std::{
    path::Path,
    process::Command,
    sync::{Arc, atomic::AtomicBool},
};

use serde::{Deserialize, Serialize};

use crate::{common::process_utils::run_command_interruptible, flc};

const SHORT_START_FRAMES: u32 = 10;
// Videos often start with the same black frames, so the few that match by them are compared by a longer start
const LONG_START_FRAMES: u32 = 300;

/// Hash of frames, either decoded or as they are stored in the file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FramesHash {
    pub hash: String,
    pub frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    ShortStart,
    LongStart,
    EncodedStream,
    AllFrames,
}

pub(super) struct FfmpegHasher {
    // Without it ffmpeg can duplicate or skip frames, depending on their times
    keep_all_frames: [&'static str; 2],
}

impl FfmpegHasher {
    // ffmpeg older than 5.1 knows only the older name of the option, and newer than 8 only the new one
    pub(super) fn new(stop_flag: &Arc<AtomicBool>) -> Option<Self> {
        let new_option = ["-fps_mode", "passthrough"];
        let mut command = Command::new("ffmpeg");
        command
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=16x16:rate=1",
            ])
            .args(["-frames:v", "1"])
            .args(new_option)
            .args(["-f", "null", "-"]);
        let known = run_command_interruptible(command, stop_flag)?.is_ok_and(|output| output.status.success());
        Some(Self {
            keep_all_frames: if known { new_option } else { ["-vsync", "0"] },
        })
    }

    // None when stopped
    pub(super) fn hash_video(
        &self,
        path: &Path,
        step: Step,
        threads: usize,
        stop_flag: &Arc<AtomicBool>,
    ) -> Option<Result<FramesHash, String>> {
        let mut command = Command::new("ffmpeg");
        command
            .args(["-nostdin", "-v", "error", "-progress", "pipe:2", "-threads"])
            .arg(threads.to_string())
            .arg("-i")
            .arg(path)
            // V is a video without covers
            .args(["-map", "0:V:0"]);
        match step {
            Step::ShortStart => command.args(["-frames:v", &SHORT_START_FRAMES.to_string()]),
            Step::LongStart => command.args(["-frames:v", &LONG_START_FRAMES.to_string()]),
            Step::EncodedStream => command.args(["-c", "copy"]),
            Step::AllFrames => &mut command,
        };
        if step != Step::EncodedStream {
            command.args(self.keep_all_frames);
        }
        let format = if step == Step::ShortStart { "framehash" } else { "hash" };
        command.args(["-f", format, "-hash", "murmur3", "-"]);

        Some(run_command_interruptible(command, stop_flag)?.and_then(|output| {
            if !output.status.success() {
                return Err(without_progress(&output.stderr));
            }
            let hash = if step == Step::ShortStart {
                parse_separate_frames(&output.stdout)
            } else {
                parse_frames_hash(&output.stdout, &output.stderr)
            };
            hash.ok_or_else(|| flc!("core_no_frames_in_video"))
        }))
    }
}

// Times of frames are skipped, but dimensions are needed, because black frames have the same data also when rotated
fn parse_separate_frames(output: &str) -> Option<FramesHash> {
    let dimensions = output.lines().find(|line| line.starts_with("#dimensions"))?;
    let hashes = output
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.rsplit(',').next())
        .collect::<Vec<_>>();
    let mut hasher = blake3::Hasher::new();
    hasher.update(dimensions.trim().as_bytes());
    for hash in &hashes {
        hasher.update(hash.trim().as_bytes());
    }
    (!hashes.is_empty()).then(|| FramesHash {
        hash: hasher.finalize().to_string(),
        frames: hashes.len() as u64,
    })
}

// Hash of nothing is the same for all broken files, so at least one frame is needed
fn parse_frames_hash(hash_output: &str, progress_output: &str) -> Option<FramesHash> {
    let hash = hash_output.trim().split_once('=')?.1.to_string();
    let frames = progress_output
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("frame="))?
        .trim()
        .parse()
        .ok()?;
    (frames > 0).then_some(FramesHash { hash, frames })
}

fn without_progress(stderr: &str) -> String {
    let is_progress = |line: &str| line.split_once('=').is_some_and(|(name, _)| !name.contains(' '));
    let errors = stderr.lines().filter(|line| !is_progress(line)).collect::<Vec<_>>();
    errors.join(" ")
}

#[cfg(test)]
mod tests;
