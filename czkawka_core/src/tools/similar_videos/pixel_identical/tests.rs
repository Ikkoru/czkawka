use std::{fs, process::Command};

use tempfile::TempDir;

use super::*;
use crate::{
    common::{
        ffmpeg_utils::{FfmpegAvailability, check_ffmpeg_availability},
        tool_data::CommonData,
        traits::Search,
    },
    tools::similar_videos::{
        differences::VideoDifferenceKind,
        tests::{make_params_visual, setup_cache_path},
    },
};

fn stop_flag() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

fn entries(hashes: &[(&str, Option<&str>)]) -> Vec<VideoPixelsEntry> {
    let to_hash = |hash: &str| VideoHash {
        hash: hash.to_string(),
        length: 1,
    };
    hashes
        .iter()
        .map(|(encoded, all)| {
            let mut entry = VideosEntry::new(PathBuf::from("missing"), 1, 0).into_pixels_entry();
            entry.set_hash(Step::EncodedStream, to_hash(encoded));
            if let Some(all) = all {
                entry.set_hash(Step::AllFrames, to_hash(all));
            }
            entry
        })
        .collect()
}

#[test]
fn groups_are_split_and_single_files_removed() {
    let keys = [Some(1), Some(2), Some(1), None, Some(3), None, Some(3)];
    let groups = split_groups(vec![vec![0, 1, 2, 3], vec![4, 5, 6]], |idx| keys[idx]);
    assert_eq!(groups, vec![vec![0, 2], vec![4, 6]]);
}

#[test]
fn only_different_encoded_videos_are_decoded() {
    let entries = entries(&[("a", None), ("a", None), ("b", None), ("a", None), ("a", None)]);
    assert_eq!(
        files_to_decode(&entries, &[vec![0, 1, 2], vec![3, 4]], Step::AllFrames),
        vec![0, 2]
    );
}

#[test]
fn hashes_from_cache_are_not_calculated_again() {
    let mut entries = entries(&[("a", None), ("a", Some("x")), ("b", None)]);
    let groups = [vec![0, 1, 2]];
    assert_eq!(files_to_decode(&entries, &groups, Step::AllFrames), vec![2]);
    share_decoded_hashes(&mut entries, &groups, Step::AllFrames);
    assert_eq!(entries[0].hash(Step::AllFrames), entries[1].hash(Step::AllFrames));
    assert_eq!(entries[2].hash(Step::AllFrames), None);
}

#[test]
fn only_the_first_of_exact_copies_is_left() {
    assert_eq!(
        without_copies(vec![3, 0, 2, 1, 4], &[vec![3, 1], vec![2, 4]]),
        vec![3, 0, 2]
    );
}

#[test]
fn videos_that_ended_in_first_frames_are_not_decoded_again() {
    let hash = |length| VideoHash {
        hash: "a".to_string(),
        length,
    };
    let mut entries = entries(&[("a", None), ("b", None)]);
    let step = Step::FirstFrames(10);
    entries[0].set_hash(step, hash(9));
    entries[1].set_hash(step, hash(10));
    assert_eq!(entries[0].hash(Step::AllFrames), Some(&hash(9)));
    assert_eq!(entries[1].hash(Step::AllFrames), None);
}

fn ffmpeg(dir: &TempDir, args: &str) {
    let status = Command::new("ffmpeg")
        .current_dir(dir.path())
        .args(["-nostdin", "-v", "error"])
        .args(args.split(' '))
        .status()
        .unwrap();
    assert!(status.success(), "{args}");
}

fn found_names(videos: &[VideosEntry]) -> Vec<String> {
    let mut names = videos
        .iter()
        .map(|video| video.path.file_name().unwrap().to_string_lossy().to_string())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn finds_videos_with_the_same_frames() {
    if check_ffmpeg_availability() != FfmpegAvailability::Available {
        return;
    }
    setup_cache_path();
    let dir = TempDir::new().unwrap();
    // Encoders that are a part of ffmpeg, so they are always available
    ffmpeg(
        &dir,
        "-f lavfi -i testsrc=size=64x48:rate=10:duration=2 -f lavfi -i sine=duration=2 -pix_fmt yuv422p -c:v ffv1 -c:a flac base.mkv",
    );
    ffmpeg(&dir, "-i base.mkv -c copy -an silent.mkv");
    ffmpeg(&dir, "-i base.mkv -c copy -metadata title=Other title.mkv");
    ffmpeg(&dir, "-i base.mkv -c:v huffyuv -c:a copy encoded_again.mkv");
    ffmpeg(&dir, "-i base.mkv -c:v mpeg4 -c:a copy lossy.mkv");
    ffmpeg(&dir, "-i base.mkv -c:v ffv1 -c:a copy -vf hflip flipped.mkv");
    ffmpeg(&dir, "-i base.mkv -c copy -t 1.5 cut.mkv");
    fs::copy(dir.path().join("title.mkv"), dir.path().join("title_copy.mkv")).unwrap();
    fs::write(dir.path().join("broken.mkv"), "not a video").unwrap();

    let mut finder = SimilarVideos::new(make_params_visual().with_pixel_identical(true));
    finder.set_included_paths(vec![dir.path().to_path_buf()]);
    finder.set_recursive_search(true);
    finder.set_use_cache(false);
    finder.set_minimal_file_size(1);
    finder.search(&stop_flag(), None);

    let groups = finder.get_similar_videos();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].len(), 4);
    let names = found_names(&groups[0]);
    assert!(names[2] == "silent.mkv" && names[3].starts_with("title"), "{names:?}");
    assert_eq!(names[..2], ["base.mkv", "encoded_again.mkv"]);
    for video in &groups[0] {
        let kinds = video.differences.iter().map(|d| d.kind).collect::<Vec<_>>();
        assert!(kinds.contains(&VideoDifferenceKind::Audio));
        assert!(kinds.contains(&VideoDifferenceKind::VideoEncoding));
        assert!(kinds.contains(&VideoDifferenceKind::Metadata));
    }
    assert_eq!(finder.get_text_messages().warnings.len(), 1);
}
