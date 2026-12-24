use super::*;

const FRAMES: &str =
    "#format: frame checksums\n#dimensions 0: 4x2\n#sar 0: 1/1\n0, 0, 0, 1, 12, aa\n0, 1, 1, 1, 12, bb\n";

#[test]
fn hash_needs_at_least_one_frame() {
    let hash = parse_frames_hash(
        "MURMUR3=abc\n",
        "frame=3\nfps=0.0\nprogress=continue\nframe=20\nprogress=end\n",
    );
    assert_eq!(
        hash,
        Some(FramesHash {
            hash: "abc".to_string(),
            frames: 20
        })
    );
    assert_eq!(parse_frames_hash("MURMUR3=abc\n", "frame=0\nprogress=end\n"), None);
    assert_eq!(parse_frames_hash("", "frame=1\n"), None);
}

#[test]
fn separate_frames_ignore_times_but_not_dimensions() {
    let frames = parse_separate_frames(FRAMES).unwrap();
    assert_eq!(frames.frames, 2);
    assert_eq!(
        parse_separate_frames(&FRAMES.replace("0, 1, 1, 1, 12", "0, 40, 40, 40, 12")),
        Some(frames.clone())
    );
    assert_ne!(
        parse_separate_frames(&FRAMES.replace("4x2", "2x4")),
        Some(frames.clone())
    );
    assert_ne!(parse_separate_frames(&FRAMES.replace("bb", "cc")), Some(frames));
    assert_eq!(parse_separate_frames("#dimensions 0: 4x2\n"), None);
}

#[test]
fn only_errors_are_left_without_progress() {
    let stderr = "frame=0\nout_time_us=N/A\n[mov @ 1] moov atom not found\nprogress=end\nInvalid data, code = 5\n";
    assert_eq!(
        without_progress(stderr),
        "[mov @ 1] moov atom not found Invalid data, code = 5"
    );
}
