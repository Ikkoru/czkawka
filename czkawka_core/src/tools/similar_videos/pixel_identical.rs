#![expect(
    clippy::indexing_slicing,
    reason = "Groups have only indexes of the entries they were created from"
)]

use std::{
    collections::{BTreeMap, HashSet},
    mem,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use crossbeam_channel::Sender;
use fun_time::fun_time;
use humansize::{BINARY, format_size};
use log::debug;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    common::{
        cache::{CACHE_VERSION, load_and_split_cache_generalized_by_path, save_and_connect_cache_generalized_by_path},
        model::WorkContinueStatus,
        progress_data::{ProgressData, SimilarVideosMode, SimilarVideosStage, ToolStage},
        progress_stop_handler::{check_if_stop_received, prepare_thread_handler_common},
        traits::ResultEntry,
    },
    flc,
    tools::similar_videos::{
        SimilarVideos, VideosEntry,
        differences::{VideoDetails, compare_sounds, find_differences},
        file_hash::{hash_ends, hash_whole_file},
        frames_hash::{FfmpegHasher, Step, VideoHash},
    },
};

const MAX_DECODING_THREADS: usize = 16;
// Every step costs more than the previous one, but is done for much fewer files. The first one is almost only opening
// of the file, the next ones are for videos that start with the same black frames or intro
const FIRST_FRAMES: [u32; 3] = [3, 50, 300];
// Only for videos that would be decoded to the end, which can take hours
const FRAMES_BEFORE_DECODING: u32 = 1500;

/// A video file with hashes from the steps in which it still matched another file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoPixelsEntry {
    pub path: PathBuf,
    pub size: u64,
    pub modified_date: u64,
    pub hashes: BTreeMap<Step, VideoHash>,
}

impl ResultEntry for VideoPixelsEntry {
    fn get_path(&self) -> &Path {
        &self.path
    }
    fn get_modified_date(&self) -> u64 {
        self.modified_date
    }
    fn get_size(&self) -> u64 {
        self.size
    }
}

impl VideosEntry {
    fn into_pixels_entry(self) -> VideoPixelsEntry {
        VideoPixelsEntry {
            path: self.path,
            size: self.size,
            modified_date: self.modified_date,
            hashes: BTreeMap::new(),
        }
    }
}

impl VideoPixelsEntry {
    fn to_videos_entry(&self) -> VideosEntry {
        VideosEntry::new(self.path.clone(), self.size, self.modified_date)
    }

    fn hash(&self, step: Step) -> Option<&VideoHash> {
        self.hashes.get(&step)
    }

    fn set_hash(&mut self, step: Step, hash: VideoHash) {
        if let Step::FirstFrames(frames) = step
            && hash.length < u64::from(frames)
        {
            // The video ended earlier, so all its frames are already compared
            self.hashes.insert(Step::AllFrames, hash.clone());
        }
        self.hashes.insert(step, hash);
    }
}

impl Step {
    fn stage(self) -> SimilarVideosStage {
        match self {
            Self::FileEnds | Self::WholeFile => SimilarVideosStage::FindingExactCopies,
            Self::FirstFrames(_) => SimilarVideosStage::ComparingFirstFrames,
            Self::EncodedStream => SimilarVideosStage::ComparingEncodedVideo,
            Self::AllFrames => SimilarVideosStage::ComparingAllFrames,
        }
    }
}

// Indexes of entries that still can be identical
type Group = Vec<usize>;

fn split_groups<K: Ord>(groups: Vec<Group>, key: impl Fn(usize) -> Option<K>) -> Vec<Group> {
    groups
        .into_iter()
        .flat_map(|group| {
            let mut parts: BTreeMap<K, Group> = BTreeMap::new();
            for idx in group {
                if let Some(key) = key(idx) {
                    parts.entry(key).or_default().push(idx);
                }
            }
            parts.into_values().filter(|part| part.len() > 1)
        })
        .collect()
}

fn log_groups(entries: &[VideoPixelsEntry], groups: &[Group], step: Step) {
    let files = groups.iter().flatten();
    debug!(
        "Pixel-identical videos - {step:?}: still matching are {} files ({}) in {} groups",
        files.clone().count(),
        format_size(files.map(|idx| entries[*idx].size).sum::<u64>(), BINARY),
        groups.len()
    );
}

fn without_copies(files: Group, copies: &[Group]) -> Group {
    let to_skip = copies.iter().flat_map(|group| &group[1..]).collect::<HashSet<_>>();
    files.into_iter().filter(|idx| !to_skip.contains(idx)).collect()
}

fn missing_hashes(entries: &[VideoPixelsEntry], groups: &[Group], step: Step) -> Vec<usize> {
    groups
        .iter()
        .flatten()
        .copied()
        .filter(|idx| entries[*idx].hash(step).is_none())
        .collect()
}

// Parts of a group with the same encoded video, which always gives the same frames
fn same_encoded_streams(entries: &[VideoPixelsEntry], group: &Group) -> Vec<Group> {
    let mut parts: BTreeMap<Option<&VideoHash>, Group> = BTreeMap::new();
    for idx in group {
        parts
            .entry(entries[*idx].hash(Step::EncodedStream))
            .or_default()
            .push(*idx);
    }
    parts.into_values().collect()
}

// Decoding is slow, so it is done only for one file with the same encoded video, and only if there is something to compare it with
fn files_to_decode(entries: &[VideoPixelsEntry], groups: &[Group], step: Step) -> Vec<usize> {
    groups
        .iter()
        .map(|group| same_encoded_streams(entries, group))
        .filter(|parts| parts.len() > 1)
        .flatten()
        .filter(|part| part.iter().all(|idx| entries[*idx].hash(step).is_none()))
        .map(|part| part[0])
        .collect()
}

fn share_decoded_hashes(entries: &mut [VideoPixelsEntry], groups: &[Group], step: Step) {
    for group in groups {
        for part in same_encoded_streams(entries, group) {
            if let Some(hash) = part.iter().find_map(|idx| entries[*idx].hash(step).cloned()) {
                for idx in part {
                    entries[idx].set_hash(step, hash.clone());
                }
            }
        }
    }
}

impl SimilarVideos {
    #[fun_time(message = "find_pixel_identical_videos", level = "debug")]
    pub(crate) fn find_pixel_identical_videos(
        &mut self,
        stop_flag: &Arc<AtomicBool>,
        progress_sender: Option<&Sender<ProgressData>>,
    ) -> WorkContinueStatus {
        let to_check = mem::take(&mut self.videos_to_check)
            .into_iter()
            .map(|(path, entry)| (path, entry.into_pixels_entry()))
            .collect();
        let (loaded_hash_map, cached, non_cached) =
            load_and_split_cache_generalized_by_path(&get_similar_videos_pixels_cache_file(), to_check, self);
        let mut entries = cached
            .into_values()
            .chain(non_cached.into_values())
            .collect::<Vec<VideoPixelsEntry>>();

        let groups = self.group_by_pixels(&mut entries, stop_flag, progress_sender);

        save_and_connect_cache_generalized_by_path(
            &get_similar_videos_pixels_cache_file(),
            &entries,
            loaded_hash_map,
            self,
        );

        let Some((groups, hidden)) = groups else {
            return WorkContinueStatus::Stop;
        };
        if hidden > 0 {
            let message = flc!("core_hidden_bit_identical_videos", files = hidden);
            self.common_data.text_messages.messages.push(message);
        }
        let groups = groups
            .into_iter()
            .map(|group| group.into_iter().map(|idx| entries[idx].clone()).collect())
            .collect();
        let Some(similar_vectors) = self.describe_groups(groups, stop_flag, progress_sender) else {
            return WorkContinueStatus::Stop;
        };
        self.similar_vectors = similar_vectors;

        let status = self.create_thumbnails(progress_sender, stop_flag);
        self.remove_from_reference_folders();
        self.count_groups();
        status
    }

    // Returns also the number of skipped exact copies, None when stopped
    fn group_by_pixels(
        &mut self,
        entries: &mut [VideoPixelsEntry],
        stop_flag: &Arc<AtomicBool>,
        progress_sender: Option<&Sender<ProgressData>>,
    ) -> Option<(Vec<Group>, usize)> {
        let ffmpeg = FfmpegHasher::new(stop_flag)?;
        // The first of exact copies is left, so it should be the one that cannot be deleted
        let mut files = (0..entries.len()).collect::<Group>();
        files.sort_by_cached_key(|idx| {
            let entry = &entries[*idx];
            let referenced = self.common_data.directories.is_in_referenced_directory(&entry.path);
            (!referenced, entry.modified_date, entry.path.clone())
        });
        let mut calculate = |entries: &mut [VideoPixelsEntry], missing, step| {
            self.calculate_hashes(entries, missing, step, &ffmpeg, stop_flag, progress_sender)
        };

        let mut copies = split_groups(vec![files.clone()], |idx| Some(entries[idx].size));
        for step in [Step::FileEnds, Step::WholeFile] {
            calculate(entries, missing_hashes(entries, &copies, step), step)?;
            copies = split_groups(copies, |idx| entries[idx].hash(step).cloned());
            log_groups(entries, &copies, step);
        }
        let mut groups = vec![without_copies(files, &copies)];

        for step in FIRST_FRAMES.map(Step::FirstFrames) {
            calculate(entries, missing_hashes(entries, &groups, step), step)?;
            groups = split_groups(groups, |idx| entries[idx].hash(step).cloned());
            log_groups(entries, &groups, step);
        }

        let step = Step::EncodedStream;
        calculate(entries, missing_hashes(entries, &groups, step), step)?;
        // The same frames can be stored in many ways, so this only tells which files must be decoded
        groups = split_groups(groups, |idx| entries[idx].hash(step).map(|_| ()));

        for step in [Step::FirstFrames(FRAMES_BEFORE_DECODING), Step::AllFrames] {
            calculate(entries, files_to_decode(entries, &groups, step), step)?;
            share_decoded_hashes(entries, &groups, step);
            groups = split_groups(groups, |idx| {
                let entry = &entries[idx];
                entry.hash(step).or_else(|| entry.hash(Step::EncodedStream)).cloned()
            });
            log_groups(entries, &groups, step);
        }
        let hidden = copies.iter().map(|group| group.len() - 1).sum();
        Some((groups, hidden))
    }

    // None when stopped, hashes calculated before it are kept
    fn calculate_hashes(
        &mut self,
        entries: &mut [VideoPixelsEntry],
        indexes: Vec<usize>,
        step: Step,
        ffmpeg: &FfmpegHasher,
        stop_flag: &Arc<AtomicBool>,
        progress_sender: Option<&Sender<ProgressData>>,
    ) -> Option<()> {
        if indexes.is_empty() {
            return (!check_if_stop_received(stop_flag)).then_some(());
        }
        let progress_handler = prepare_thread_handler_common(
            progress_sender,
            ToolStage::SimilarVideos(SimilarVideosMode::PixelIdentical, step.stage()),
            indexes.len(),
            indexes.iter().map(|idx| entries[*idx].size).sum(),
        );
        let threads = (rayon::current_num_threads() / indexes.len()).clamp(1, MAX_DECODING_THREADS);

        let results = indexes
            .into_par_iter()
            .with_max_len(1)
            .filter_map(|idx| {
                let entry = &entries[idx];
                let result = match step {
                    Step::FileEnds => hash_ends(&entry.path),
                    Step::WholeFile => hash_whole_file(&entry.path, stop_flag)?,
                    _ => ffmpeg.hash_video(&entry.path, step, threads, stop_flag)?,
                };
                progress_handler.increase_items(1);
                progress_handler.increase_size(entry.size);
                Some((idx, result))
            })
            .collect::<Vec<_>>();
        progress_handler.join_thread();

        for (idx, result) in results {
            match result {
                Ok(hash) => entries[idx].set_hash(step, hash),
                // ffmpeg reads this file later and explains better what is wrong
                Err(_) if matches!(step, Step::FileEnds | Step::WholeFile) => {}
                Err(reason) => self.common_data.text_messages.warnings.push(flc!(
                    "core_failed_to_compare_video",
                    file = entries[idx].path.to_string_lossy(),
                    reason = reason
                )),
            }
        }
        (!check_if_stop_received(stop_flag)).then_some(())
    }

    // None when stopped
    fn describe_groups(
        &mut self,
        groups: Vec<Vec<VideoPixelsEntry>>,
        stop_flag: &Arc<AtomicBool>,
        progress_sender: Option<&Sender<ProgressData>>,
    ) -> Option<Vec<Vec<VideosEntry>>> {
        let progress_handler = prepare_thread_handler_common(
            progress_sender,
            ToolStage::SimilarVideos(
                SimilarVideosMode::PixelIdentical,
                SimilarVideosStage::FindingDifferences,
            ),
            groups.iter().map(Vec::len).sum(),
            0,
        );
        let results = groups
            .into_par_iter()
            .with_max_len(1)
            .map(|group| {
                let described = describe_group(&group, stop_flag);
                progress_handler.increase_items(group.len());
                described
            })
            .collect::<Vec<_>>();
        progress_handler.join_thread();
        if check_if_stop_received(stop_flag) {
            return None;
        }

        let mut similar_vectors = Vec::new();
        for (group, warnings) in results {
            self.common_data.text_messages.warnings.extend(warnings);
            similar_vectors.push(group);
        }
        Some(similar_vectors)
    }
}

fn describe_group(group: &[VideoPixelsEntry], stop_flag: &Arc<AtomicBool>) -> (Vec<VideosEntry>, Vec<String>) {
    let mut videos = Vec::new();
    let mut warnings = Vec::new();
    let mut described = Vec::new();
    let mut details = Vec::new();
    for (idx, entry) in group.iter().enumerate() {
        videos.push(SimilarVideos::read_video_properties(entry.to_videos_entry()));
        let encoded_stream = entry.hash(Step::EncodedStream).map_or_default(|e| e.hash.clone());
        match VideoDetails::read(&entry.path, encoded_stream, stop_flag) {
            Ok(file_details) => {
                described.push(idx);
                details.push(file_details);
            }
            Err(reason) => warnings.push(flc!(
                "core_failed_to_compare_video",
                file = entry.path.to_string_lossy(),
                reason = reason
            )),
        }
    }
    if details.len() > 1 {
        let paths = described
            .iter()
            .map(|idx| group[*idx].path.as_path())
            .collect::<Vec<_>>();
        if let Err((path, reason)) = compare_sounds(&paths, &mut details, stop_flag) {
            warnings.push(flc!(
                "core_failed_to_compare_video",
                file = path.to_string_lossy(),
                reason = reason
            ));
        }
        for (idx, differences) in described.into_iter().zip(find_differences(&details)) {
            videos[idx].differences = differences;
        }
    }
    (videos, warnings)
}

pub fn get_similar_videos_pixels_cache_file() -> String {
    format!("cache_similar_videos_pixels_{CACHE_VERSION}.bin")
}

#[cfg(test)]
mod tests;
