use tempfile::TempDir;

use super::*;
use crate::common::ffmpeg_utils::{FfmpegAvailability, check_ffmpeg_availability};

const LEVELS: Levels = [-20.0, -30.0, -36.0, -46.0, -58.0, -77.0];
const NO_HIGH: Levels = [-20.0, -30.0, -36.0, -60.0, -90.0, -110.0];

// Hashes are the same as names
fn sounds(list: &[(&str, usize, Levels, f64)], partly_different: &[(usize, usize)]) -> Sounds {
    let to_sound = |(name, kind, levels, bitrate): &(&str, usize, Levels, f64)| {
        let sound = Sound {
            kind: *kind,
            correlation: 0.98,
            bitrate: Some(*bitrate),
            levels: Some(*levels),
        };
        ((*name).to_string(), sound)
    };
    Sounds {
        by_hash: list.iter().map(to_sound).collect(),
        partly_different: partly_different.iter().copied().collect(),
    }
}

fn describe(sounds: &Sounds, files: &[&str]) -> Vec<String> {
    let to_track = |hash: char| Track {
        hash: hash.to_string(),
        bitrate: None,
    };
    let files = files
        .iter()
        .map(|tracks| tracks.chars().map(to_track).collect())
        .collect::<Vec<_>>();
    describe_sounds(&files, sounds)
        .into_iter()
        .map(|description| description.map_or_default(|(_, text)| text))
        .collect()
}

#[test]
fn quality_is_compared_only_for_the_same_soundtrack() {
    let sounds = sounds(
        &[
            ("a", 0, LEVELS, 128.0),
            ("b", 0, LEVELS, 100.0),
            ("c", 0, NO_HIGH, 320.0),
            ("d", 0, LEVELS, 30.0),
            ("e", 1, NO_HIGH, 10.0),
        ],
        &[],
    );
    let (better, worse) = (
        flc!("core_video_sound_better_quality"),
        flc!("core_video_sound_worse_quality"),
    );
    assert_eq!(
        describe(&sounds, &["a", "a"]),
        vec![flc!("core_video_sound_identical"); 2]
    );
    assert_eq!(
        describe(&sounds, &["a", "b"]),
        vec![flc!("core_video_sound_similar_quality"); 2]
    );
    assert_eq!(
        describe(&sounds, &["a", "c"]),
        [&*better, &*worse],
        "frequencies are missing"
    );
    assert_eq!(describe(&sounds, &["d", "a"]), [&*worse, &*better], "low bitrate");
    assert_eq!(describe(&sounds, &["a", "", "c"]), [&*better, "", &*worse], "no audio");
    assert_eq!(
        describe(&sounds, &["a", "e"]),
        vec![flc!("core_video_sound_different"); 2]
    );
    let similar = flc!("core_video_sound_similar_quality");
    assert_eq!(
        describe(&sounds, &["ae", "be"]),
        vec![similar; 2],
        "tracks of other kinds"
    );
}

#[test]
fn different_soundtracks_are_numbered_in_big_groups() {
    let sounds = sounds(
        &[
            ("a", 0, LEVELS, 1.0),
            ("b", 1, LEVELS, 1.0),
            ("c", 2, LEVELS, 1.0),
            ("d", 0, NO_HIGH, 1.0),
        ],
        &[(0, 1)],
    );
    let different = flc!("core_video_sound_different");
    let partly = flc!("core_video_sound_partly_different");
    assert_eq!(describe(&sounds, &["b", "a"]), vec![partly.clone(); 2]);
    assert_eq!(
        describe(&sounds, &["a", "b", "c", "d"]),
        [
            format!("{partly} #1, {}", flc!("core_video_sound_better_quality")),
            format!("{partly} #2"),
            format!("{different} #3"),
            format!("{partly} #1, {}", flc!("core_video_sound_worse_quality")),
        ]
    );
    assert_eq!(describe(&sounds, &["a", "ac"]), vec![partly; 2], "additional track");
}

fn ffmpeg(dir: &TempDir, args: &str) -> PathBuf {
    let status = Command::new("ffmpeg")
        .current_dir(dir.path())
        .args(["-nostdin", "-v", "error"])
        .args(args.split(' '))
        .status()
        .unwrap();
    assert!(status.success(), "{args}");
    dir.path().join(args.rsplit(' ').next().unwrap())
}

#[test]
fn encoded_files_are_compared_as_they_are_heard() {
    if check_ffmpeg_availability() != FfmpegAvailability::Available {
        return;
    }
    let stop_flag = Arc::new(AtomicBool::new(false));
    let dir = TempDir::new().unwrap();
    let noise = "-f lavfi -i anoisesrc=color=pink:amplitude=0.2:seed=1:duration=4";
    // Cannot be heard, and is removed by some codecs
    let rumble = "-f lavfi -i sine=frequency=20:duration=4 -filter_complex [1:a]volume=6[r];[0:a][r]amix=normalize=0";
    let original = ffmpeg(&dir, &format!("{noise} {rumble} original.wav"));
    let encoded = ffmpeg(&dir, &format!("{noise} -c:a aac -b:a 128k encoded.m4a"));
    let muffled = ffmpeg(&dir, &format!("{noise} -af lowpass=f=5000,lowpass=f=5000 muffled.wav"));

    let samples = |path: &Path| read_sound(path, 0, &stop_flag).unwrap();
    let is_same = |path: &Path| matches!(compare(&samples(&original), &samples(path)), Similarity::Same(_));
    assert!(is_same(&encoded) && is_same(&muffled));
    let levels = |path: &Path| read_levels(path, 0, 4.0, &stop_flag).unwrap();
    assert!(!has_lost_levels(&levels(&encoded), &levels(&original)));
    assert!(has_lost_levels(&levels(&muffled), &levels(&original)));
}
