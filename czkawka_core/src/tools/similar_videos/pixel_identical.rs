#![expect(
    clippy::indexing_slicing,
    reason = "Groups have only indexes of the entries they were created from"
)]

use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    mem,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use crossbeam_channel::Sender;
use fun_time::fun_time;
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
        frames_hash::{FfmpegHasher, FramesHash, Step},
    },
};

const MAX_DECODING_THREADS: usize = 16;
const FILE_BUFFER_SIZE: usize = 1024 * 1024;

/// Hashes of a video file, every next one is calculated only when the previous ones match another file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoPixelsEntry {
    pub path: PathBuf,
    pub size: u64,
    pub modified_date: u64,
    pub short_start: Option<FramesHash>,
    pub long_start: Option<FramesHash>,
    pub encoded_stream: Option<FramesHash>,
    pub all_frames: Option<FramesHash>,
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
            short_start: None,
            long_start: None,
            encoded_stream: None,
            all_frames: None,
        }
    }
}

impl VideoPixelsEntry {
    fn to_videos_entry(&self) -> VideosEntry {
        VideosEntry::new(self.path.clone(), self.size, self.modified_date)
    }

    fn hash(&self, step: Step) -> Option<&FramesHash> {
        match step {
            Step::ShortStart => self.short_start.as_ref(),
            Step::LongStart => self.long_start.as_ref(),
            Step::EncodedStream => self.encoded_stream.as_ref(),
            Step::AllFrames => self.all_frames.as_ref(),
        }
    }

    fn set_hash(&mut self, step: Step, hash: FramesHash) {
        let place = match step {
            Step::ShortStart => &mut self.short_start,
            Step::LongStart => &mut self.long_start,
            Step::EncodedStream => &mut self.encoded_stream,
            Step::AllFrames => &mut self.all_frames,
        };
        *place = Some(hash);
    }
}

impl Step {
    fn stage(self) -> SimilarVideosStage {
        match self {
            Self::ShortStart | Self::LongStart => SimilarVideosStage::ComparingFirstFrames,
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
    let mut parts: BTreeMap<Option<&FramesHash>, Group> = BTreeMap::new();
    for idx in group {
        parts
            .entry(entries[*idx].encoded_stream.as_ref())
            .or_default()
            .push(*idx);
    }
    parts.into_values().collect()
}

// Decoding is slow, so it is done only for one file with the same encoded video, and only if there is something to compare it with
fn files_to_decode(entries: &[VideoPixelsEntry], groups: &[Group]) -> Vec<usize> {
    groups
        .iter()
        .map(|group| same_encoded_streams(entries, group))
        .filter(|parts| parts.len() > 1)
        .flatten()
        .filter(|part| part.iter().all(|idx| entries[*idx].all_frames.is_none()))
        .map(|part| part[0])
        .collect()
}

fn share_decoded_hashes(entries: &mut [VideoPixelsEntry], groups: &[Group]) {
    for group in groups {
        for part in same_encoded_streams(entries, group) {
            if let Some(hash) = part.iter().find_map(|idx| entries[*idx].all_frames.clone()) {
                for idx in part {
                    entries[idx].all_frames = Some(hash.clone());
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

        let Some(groups) = groups else {
            return WorkContinueStatus::Stop;
        };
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

    // None when stopped
    fn group_by_pixels(
        &mut self,
        entries: &mut [VideoPixelsEntry],
        stop_flag: &Arc<AtomicBool>,
        progress_sender: Option<&Sender<ProgressData>>,
    ) -> Option<Vec<Group>> {
        let ffmpeg = FfmpegHasher::new(stop_flag)?;
        let mut groups = vec![(0..entries.len()).collect::<Group>()];

        for step in [Step::ShortStart, Step::LongStart, Step::EncodedStream] {
            let missing = missing_hashes(entries, &groups, step);
            self.calculate_hashes(entries, missing, step, &ffmpeg, stop_flag, progress_sender)?;
            groups = split_groups(groups, |idx| match step {
                // The same frames can be stored in many ways, so this only tells which files must be decoded
                Step::EncodedStream => entries[idx].encoded_stream.as_ref().map(|_| None),
                _ => entries[idx].hash(step).cloned().map(Some),
            });
        }

        let to_decode = files_to_decode(entries, &groups);
        self.calculate_hashes(entries, to_decode, Step::AllFrames, &ffmpeg, stop_flag, progress_sender)?;
        share_decoded_hashes(entries, &groups);
        Some(split_groups(groups, |idx| {
            let entry = &entries[idx];
            entry.all_frames.as_ref().or(entry.encoded_stream.as_ref()).cloned()
        }))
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
                let result = ffmpeg.hash_video(&entry.path, step, threads, stop_flag)?;
                progress_handler.increase_items(1);
                progress_handler.increase_size(entry.size);
                Some((idx, result))
            })
            .collect::<Vec<_>>();
        progress_handler.join_thread();

        for (idx, result) in results {
            match result {
                Ok(hash) => entries[idx].set_hash(step, hash),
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
            .map(|mut group| {
                let files = group.len();
                // The first of identical files is left, so it should be the one that cannot be deleted
                group.sort_by_cached_key(|e| {
                    let referenced = self.common_data.directories.is_in_referenced_directory(&e.path);
                    (!referenced, e.modified_date, e.path.clone())
                });
                let group = remove_bit_identical(group, stop_flag);
                let hidden = files - group.len();
                let described = if group.len() > 1 {
                    describe_group(&group, stop_flag)
                } else {
                    (Vec::new(), Vec::new())
                };
                progress_handler.increase_items(files);
                (described, hidden)
            })
            .collect::<Vec<_>>();
        progress_handler.join_thread();
        if check_if_stop_received(stop_flag) {
            return None;
        }

        let mut similar_vectors = Vec::new();
        let mut all_hidden = 0;
        for ((group, warnings), hidden) in results {
            all_hidden += hidden;
            self.common_data.text_messages.warnings.extend(warnings);
            if !group.is_empty() {
                similar_vectors.push(group);
            }
        }
        if all_hidden > 0 {
            let message = flc!("core_hidden_bit_identical_videos", files = all_hidden);
            self.common_data.text_messages.messages.push(message);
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
        let encoded_stream = entry.encoded_stream.as_ref().map_or_default(|e| e.hash.clone());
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

fn remove_bit_identical(group: Vec<VideoPixelsEntry>, stop_flag: &Arc<AtomicBool>) -> Vec<VideoPixelsEntry> {
    let mut files_with_size: BTreeMap<u64, usize> = BTreeMap::new();
    for entry in &group {
        *files_with_size.entry(entry.size).or_default() += 1;
    }
    let mut seen = Vec::new();
    group
        .into_iter()
        .filter(|entry| {
            if files_with_size[&entry.size] == 1 {
                return true;
            }
            // Files that cannot be read are not known to be identical
            let Some(hash) = hash_file(&entry.path, stop_flag) else {
                return true;
            };
            let is_new = !seen.contains(&hash);
            seen.push(hash);
            is_new
        })
        .collect()
}

fn hash_file(path: &Path, stop_flag: &Arc<AtomicBool>) -> Option<blake3::Hash> {
    let mut file = File::open(path).ok()?;
    let mut buffer = vec![0; FILE_BUFFER_SIZE];
    let mut hasher = blake3::Hasher::new();
    loop {
        if check_if_stop_received(stop_flag) {
            return None;
        }
        match file.read(&mut buffer).ok()? {
            0 => return Some(hasher.finalize()),
            read => hasher.update(&buffer[..read]),
        };
    }
}

pub fn get_similar_videos_pixels_cache_file() -> String {
    format!("cache_similar_videos_pixels_{CACHE_VERSION}.bin")
}

#[cfg(test)]
mod tests;
