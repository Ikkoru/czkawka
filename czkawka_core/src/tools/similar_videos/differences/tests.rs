use super::{tags::MAX_SHOWN_TAG_LENGTH, *};

const BASE: &str = r#"{
    "streams": [
        {"codec_type": "video", "codec_name": "h264", "profile": "High", "avg_frame_rate": "30000/1001",
         "sample_aspect_ratio": "1:1", "disposition": {"attached_pic": 0}, "tags": {"DURATION": "00:01"}},
        {"codec_type": "audio", "codec_name": "aac", "bit_rate": "128000", "channels": 2, "channel_layout": "stereo",
         "tags": {"language": "eng"}}
    ],
    "chapters": [],
    "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "tags": {"title": "First", "major_brand": "isom"}}
}"#;

fn details(json: &str, audio_hash: &str, encoded_stream: &str) -> VideoDetails {
    let probe = serde_json::from_str::<Probe>(json).unwrap();
    VideoDetails::from_probe(&probe, &[audio_hash.to_string()], encoded_stream.to_string())
}

fn base() -> VideoDetails {
    details(BASE, "a", "v")
}

fn with(from: &str, to: &str) -> VideoDetails {
    assert!(BASE.contains(from));
    details(&BASE.replace(from, to), "a", "v")
}

// Differences of the first and the second file
fn compare(first: VideoDetails, second: VideoDetails) -> [Vec<(VideoDifferenceKind, String)>; 2] {
    let differences = find_differences(&[first, second]);
    let to_pairs = |file: &Vec<VideoDifference>| file.iter().map(|d| (d.kind, d.value.clone())).collect();
    [to_pairs(&differences[0]), to_pairs(&differences[1])]
}

fn one(kind: VideoDifferenceKind, first: &str, second: &str) -> [Vec<(VideoDifferenceKind, String)>; 2] {
    [vec![(kind, first.to_string())], vec![(kind, second.to_string())]]
}

#[test]
fn everything_the_same_is_only_another_file_structure() {
    let kind = VideoDifferenceKind::FileStructure;
    assert_eq!(compare(base(), base()), one(kind, "", ""));
    // Tags that only describe the container
    assert_eq!(compare(base(), with("isom", "mp42")), one(kind, "", ""));
    assert_eq!(compare(base(), with("00:01", "00:02")), one(kind, "", ""));
}

#[test]
fn every_difference_is_shown_with_values_of_both_files() {
    let no_audio = with("\"codec_type\": \"audio\"", "\"codec_type\": \"data\"");
    assert_eq!(
        compare(base(), no_audio)[0],
        vec![
            (VideoDifferenceKind::Audio, "aac stereo 128 kbps (eng)".to_string()),
            (VideoDifferenceKind::OtherStreams, flc!("core_video_difference_none")),
        ]
    );
    assert_eq!(
        compare(base(), with("30000/1001", "30/1")),
        one(VideoDifferenceKind::FrameRate, "29.97 fps", "30.00 fps")
    );
    assert_eq!(
        compare(base(), with("mov,mp4,m4a,3gp,3g2,mj2", "matroska,webm")),
        one(VideoDifferenceKind::Container, "MP4/MOV", "MKV/WebM")
    );
    assert_eq!(
        compare(base(), with("First", "Second")),
        one(VideoDifferenceKind::Metadata, "title=First", "title=Second")
    );
    assert_eq!(
        compare(base(), with("\"chapters\": []", "\"chapters\": [{}, {}]")),
        one(
            VideoDifferenceKind::OtherStreams,
            &flc!("core_video_difference_none"),
            "chapters 2"
        )
    );
    assert_eq!(
        compare(
            base(),
            with(
                "\"disposition\"",
                "\"color_range\": \"pc\", \"side_data_list\": [{\"rotation\": 180}], \"disposition\""
            )
        ),
        one(
            VideoDifferenceKind::DisplaySettings,
            &flc!("core_video_difference_none"),
            "rotation 180 range pc"
        )
    );
}

#[test]
fn different_things_that_look_the_same_are_numbered() {
    assert_eq!(
        compare(base(), details(BASE, "b", "v")),
        one(
            VideoDifferenceKind::Audio,
            "aac stereo 128 kbps (eng) #1",
            "aac stereo 128 kbps (eng) #2"
        )
    );
    assert_eq!(
        compare(base(), details(BASE, "a", "w")),
        one(VideoDifferenceKind::VideoEncoding, "h264 High #1", "h264 High #2")
    );
}

#[test]
fn audio_bitrate_written_only_by_some_containers_is_not_a_difference() {
    let kind = VideoDifferenceKind::FileStructure;
    assert_eq!(
        compare(base(), with("\"bit_rate\": \"128000\",", "")),
        one(kind, "", "")
    );
}

#[test]
fn unknown_bitrate_is_calculated_from_packets() {
    let mut probe = serde_json::from_str::<Probe>(BASE).unwrap();
    // The last value can be followed by side data, and a duration can be missing
    let packets = "0,0.5,1000\n1,0.02,100\n0,0.5,3000,\n1,0.02,300,Skip Samples\n0,N/A,9\n";
    set_unknown_bitrates(&mut probe.streams, packets);
    let bitrates = probe.streams.iter().map(|stream| stream.bit_rate.clone().unwrap());
    // Audio has it in the container
    assert_eq!(bitrates.collect::<Vec<_>>(), vec!["32000", "128000"]);

    probe.streams[1].bit_rate = None;
    set_unknown_bitrates(&mut probe.streams, packets);
    assert_eq!(probe.streams[1].bit_rate.as_deref(), Some("80000"));
}

#[test]
fn encoded_video_can_differ_between_containers() {
    let mkv = BASE.replace("mov,mp4,m4a,3gp,3g2,mj2", "matroska,webm");
    assert_eq!(
        compare(base(), details(&mkv, "a", "w")),
        one(VideoDifferenceKind::Container, "MP4/MOV", "MKV/WebM")
    );
}

#[test]
fn only_a_few_short_tags_are_shown() {
    let long = "x".repeat(MAX_SHOWN_TAG_LENGTH + 1);
    let many = with(
        "\"title\": \"First\"",
        &format!(r#""a": "1", "b": "2", "c": "{long}", "encoder": "lavf", "title": "Second""#),
    );
    let [first, second] = compare(base(), many);
    assert_eq!(first[0].1, "title=First");
    assert_eq!(
        second[0].1,
        format!("a=1, b=2, c={}..., title=Second, +1", "x".repeat(MAX_SHOWN_TAG_LENGTH))
    );
}

#[test]
fn tags_set_by_programs_are_less_important_and_shown_last() {
    let saved_again = r#""creation_time": "2020", "encoder": "lavf", "title": "First""#;
    let importance = |tags: &str| {
        let differences = find_differences(&[base(), with("\"title\": \"First\"", tags)]);
        differences[1][0].importance
    };
    assert_eq!(importance(saved_again), DifferenceImportance::MinorMetadata);
    let renamed = saved_again.replace("First", "Second");
    assert_eq!(importance(&renamed), DifferenceImportance::Metadata);
    assert_eq!(
        compare(base(), with("\"title\": \"First\"", &renamed))[1][0].1,
        "title=Second, creation_time=2020, encoder=lavf"
    );
}

#[test]
fn the_most_important_differences_are_shown_first() {
    let json = BASE
        .replace("First", "Second")
        .replace("30000/1001", "30/1")
        .replace("\"High\"", "\"Main\"")
        .replace("mov,mp4,m4a,3gp,3g2,mj2", "matroska,webm")
        .replace("\"chapters\": []", "\"chapters\": [{}]")
        .replace("\"1:1\"", "\"4:3\"");
    let kinds = compare(base(), details(&json, "b", "v"))[0]
        .iter()
        .map(|d| d.0)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        vec![
            VideoDifferenceKind::Audio,
            VideoDifferenceKind::OtherStreams,
            VideoDifferenceKind::DisplaySettings,
            VideoDifferenceKind::FrameRate,
            VideoDifferenceKind::Metadata,
            VideoDifferenceKind::VideoEncoding,
            VideoDifferenceKind::Container,
        ]
    );
}

#[test]
fn differences_are_joined_into_one_text() {
    let difference = |kind: VideoDifferenceKind, value: &str| VideoDifference {
        importance: kind.importance(None, false),
        kind,
        value: value.to_string(),
    };
    let text = format_differences(&[
        difference(VideoDifferenceKind::Container, "AVI"),
        difference(VideoDifferenceKind::FileStructure, ""),
    ]);
    let container = flc!("core_video_difference_container");
    let structure = flc!("core_video_difference_file_structure");
    assert_eq!(text, format!("{container}: AVI; {structure}"));
    assert_eq!(format_differences(&[]), "");
}
