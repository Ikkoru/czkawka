use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    path::Path,
    process::Command,
    sync::{Arc, atomic::AtomicBool},
};

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::{common::process_utils::run_command_interruptible, flc, tools::similar_videos::core::format_bitrate_opt};

const MAX_SHOWN_TAGS: usize = 4;
const MAX_SHOWN_TAG_LENGTH: usize = 60;

/// What can differ in files with exactly the same frames, in the order of showing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoDifferenceKind {
    Audio,
    OtherStreams,
    VideoEncoding,
    Container,
    FrameRate,
    DisplaySettings,
    Metadata,
    /// Nothing else differs, for example only the order of data in the file
    FileStructure,
}

/// A thing that is not the same in all files of a group, with its value in one of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoDifference {
    pub kind: VideoDifferenceKind,
    pub value: String,
}

impl VideoDifferenceKind {
    fn name(self) -> String {
        match self {
            Self::Audio => flc!("core_video_difference_audio"),
            Self::OtherStreams => flc!("core_video_difference_other_streams"),
            Self::VideoEncoding => flc!("core_video_difference_video_encoding"),
            Self::Container => flc!("core_video_difference_container"),
            Self::FrameRate => flc!("core_video_difference_frame_rate"),
            Self::DisplaySettings => flc!("core_video_difference_display_settings"),
            Self::Metadata => flc!("core_video_difference_metadata"),
            Self::FileStructure => flc!("core_video_difference_file_structure"),
        }
    }
}

pub fn format_differences(differences: &[VideoDifference]) -> String {
    differences
        .iter()
        .map(|difference| {
            if difference.value.is_empty() {
                difference.kind.name()
            } else {
                format!("{}: {}", difference.kind.name(), difference.value)
            }
        })
        .join("; ")
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Probe {
    streams: Vec<ProbeStream>,
    chapters: Vec<serde_json::Value>,
    format: ProbeFormat,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ProbeFormat {
    format_name: String,
    tags: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ProbeStream {
    codec_type: String,
    codec_name: String,
    profile: String,
    bit_rate: Option<String>,
    channels: Option<u32>,
    channel_layout: Option<String>,
    avg_frame_rate: String,
    sample_aspect_ratio: Option<String>,
    color_range: Option<String>,
    color_space: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    disposition: BTreeMap<String, i64>,
    tags: BTreeMap<String, String>,
    side_data_list: Vec<ProbeSideData>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ProbeSideData {
    rotation: Option<f64>,
}

impl ProbeStream {
    fn is_main_video(&self) -> bool {
        self.codec_type == "video" && self.disposition.get("attached_pic") != Some(&1)
    }

    fn language(&self) -> Option<&str> {
        let (_, language) = self
            .tags
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("language"))?;
        (language != "und").then_some(language)
    }

    fn describe(&self, details: &[String]) -> String {
        let language = self.language().map(|language| format!("({language})"));
        [self.codec_name.clone()]
            .iter()
            .chain(details)
            .chain(&language)
            .filter(|text| !text.is_empty())
            .join(" ")
    }

    // Matroska does not store it
    fn has_unknown_bitrate(&self) -> bool {
        self.bit_rate.is_none() && (self.codec_type == "audio" || self.is_main_video())
    }

    fn bitrate(&self) -> String {
        format_bitrate_opt(self.bit_rate.as_ref().and_then(|bitrate| bitrate.parse().ok()))
    }
}

// Something that is compared by a key, but shown to the user as a text
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Property {
    key: String,
    text: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct VideoDetails {
    audio: Property,
    other_streams: String,
    video_encoding: Property,
    encoded_stream: String,
    container: String,
    frame_rate: String,
    display_settings: String,
    tags: BTreeMap<String, String>,
}

impl VideoDetails {
    pub(crate) fn read(path: &Path, encoded_stream: String, stop_flag: &Arc<AtomicBool>) -> Result<Self, String> {
        let mut command = Command::new("ffprobe");
        command
            .args(["-v", "error", "-show_format", "-show_streams", "-show_chapters"])
            .args(["-of", "json"])
            .arg(path);
        let output = run(command, stop_flag)?;
        let mut probe = serde_json::from_str::<Probe>(&output).map_err(|e| e.to_string())?;
        if probe.streams.iter().any(ProbeStream::has_unknown_bitrate) {
            let packets = read_packets(path, stop_flag)?;
            set_unknown_bitrates(&mut probe.streams, &packets);
        }
        let has_audio = probe.streams.iter().any(|stream| stream.codec_type == "audio");
        let audio_hashes = if has_audio {
            hash_audio(path, stop_flag)?
        } else {
            Vec::new()
        };
        Ok(Self::from_probe(&probe, &audio_hashes, encoded_stream))
    }

    fn from_probe(probe: &Probe, audio_hashes: &[String], encoded_stream: String) -> Self {
        let video = probe.streams.iter().find(|stream| stream.is_main_video());
        Self {
            audio: describe_audio(probe, audio_hashes),
            other_streams: describe_other_streams(probe),
            video_encoding: video.map_or_default(|video| Property {
                key: format!("{} {}", video.codec_name, video.profile),
                text: video.describe(&[video.profile.clone(), video.bitrate()]),
            }),
            encoded_stream,
            container: container_name(&probe.format.format_name),
            frame_rate: video.map_or_default(|video| describe_frame_rate(&video.avg_frame_rate)),
            display_settings: video.map_or_default(describe_display_settings),
            tags: collect_tags(probe),
        }
    }
}

fn run(command: Command, stop_flag: &Arc<AtomicBool>) -> Result<String, String> {
    let output = run_command_interruptible(command, stop_flag).unwrap_or_else(|| Err("stopped".to_string()))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(output.stderr.lines().join(" "))
    }
}

// Lines with an index of a stream, a duration in seconds and a size in bytes
fn read_packets(path: &Path, stop_flag: &Arc<AtomicBool>) -> Result<String, String> {
    let mut command = Command::new("ffprobe");
    command
        .args(["-v", "error", "-show_entries", "packet=stream_index,duration_time,size"])
        .args(["-of", "csv=p=0"])
        .arg(path);
    run(command, stop_flag)
}

fn set_unknown_bitrates(streams: &mut [ProbeStream], packets: &str) {
    let mut totals: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
    for line in packets.lines() {
        let mut values = line.split(',').map(|value| value.trim().parse::<f64>());
        if let (Some(Ok(index)), Some(Ok(duration)), Some(Ok(size))) = (values.next(), values.next(), values.next()) {
            let (all_seconds, all_bytes) = totals.entry(index as usize).or_default();
            *all_seconds += duration;
            *all_bytes += size;
        }
    }
    for (index, stream) in streams.iter_mut().enumerate() {
        if let Some((seconds, bytes)) = totals.get(&index)
            && *seconds > 0.0
            && stream.has_unknown_bitrate()
        {
            stream.bit_rate = Some(format!("{:.0}", bytes * 8.0 / seconds));
        }
    }
}

// Decoded sound is compared, because the encoded one differs between containers
fn hash_audio(path: &Path, stop_flag: &Arc<AtomicBool>) -> Result<Vec<String>, String> {
    let mut command = Command::new("ffmpeg");
    command.args(["-nostdin", "-v", "error", "-i"]).arg(path).args([
        "-map",
        "0:a",
        "-c:a",
        "pcm_s32le",
        "-f",
        "streamhash",
        "-hash",
        "murmur3",
        "-",
    ]);
    let output = run(command, stop_flag)?;
    let hashes = output.lines().filter_map(|line| line.split_once('='));
    Ok(hashes.map(|(_, hash)| hash.trim().to_string()).collect())
}

fn describe_audio(probe: &Probe, hashes: &[String]) -> Property {
    let streams = || probe.streams.iter().filter(|stream| stream.codec_type == "audio");
    let describe = |stream: &ProbeStream| {
        let channels = stream.channels.map(|channels| format!("{channels}ch"));
        let layout = stream.channel_layout.clone().or(channels).unwrap_or_default();
        stream.describe(&[layout, stream.bitrate()])
    };
    Property {
        key: streams()
            .zip(hashes)
            .map(|(stream, hash)| stream.describe(std::slice::from_ref(hash)))
            .join(" + "),
        text: streams().map(describe).join(" + "),
    }
}

fn describe_other_streams(probe: &Probe) -> String {
    let main_video = probe.streams.iter().position(ProbeStream::is_main_video);
    let streams = probe
        .streams
        .iter()
        .enumerate()
        .filter(|(idx, stream)| Some(*idx) != main_video && stream.codec_type != "audio")
        .map(|(_, stream)| stream.describe(std::slice::from_ref(&stream.codec_type)));
    let chapters = (!probe.chapters.is_empty()).then(|| format!("chapters {}", probe.chapters.len()));
    streams.chain(chapters).join(" + ")
}

fn container_name(format_name: &str) -> String {
    match format_name {
        "mov,mp4,m4a,3gp,3g2,mj2" => "MP4/MOV".to_string(),
        "matroska,webm" => "MKV/WebM".to_string(),
        "mpegts" => "MPEG-TS".to_string(),
        other => other.to_uppercase(),
    }
}

fn describe_frame_rate(avg_frame_rate: &str) -> String {
    let parse = || {
        let (frames, seconds) = avg_frame_rate.split_once('/')?;
        let (frames, seconds) = (frames.parse::<f64>().ok()?, seconds.parse::<f64>().ok()?);
        // Containers round times of frames, so the exact value can differ in the same video
        (frames > 0.0 && seconds > 0.0).then(|| format!("{:.2} fps", frames / seconds))
    };
    parse().unwrap_or_default()
}

fn describe_display_settings(video: &ProbeStream) -> String {
    // The usual values are the same as missing ones
    let aspect_ratio = video
        .sample_aspect_ratio
        .as_deref()
        .filter(|sar| !matches!(*sar, "1:1" | "0:1"));
    let range = video.color_range.as_deref().filter(|range| *range != "tv");
    let colors = [&video.color_primaries, &video.color_transfer, &video.color_space]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .unique()
        .join("/");
    let rotation = video.side_data_list.iter().find_map(|data| data.rotation);
    [
        rotation
            .filter(|rotation| *rotation != 0.0)
            .map(|rotation| format!("rotation {rotation}")),
        aspect_ratio.map(|sar| format!("pixel aspect {sar}")),
        range.map(|range| format!("range {range}")),
        (!colors.is_empty()).then_some(colors),
    ]
    .into_iter()
    .flatten()
    .join(" ")
}

// Written by programs to describe the container or the stream, which are compared in other ways
fn is_technical_tag(name: &str) -> bool {
    const NAMES: [&str; 7] = [
        "duration",
        "language",
        "handler_name",
        "vendor_id",
        "major_brand",
        "minor_version",
        "compatible_brands",
    ];
    const STARTS: [&str; 4] = ["bps", "number_of_", "_statistics_", "source_id"];
    NAMES.contains(&name) || STARTS.iter().any(|start| name.starts_with(start))
}

fn collect_tags(probe: &Probe) -> BTreeMap<String, String> {
    let stream_tags = probe
        .streams
        .iter()
        .flat_map(|stream| stream.tags.iter().map(|tag| (format!("{} ", stream.codec_type), tag)));
    probe
        .format
        .tags
        .iter()
        .map(|tag| (String::new(), tag))
        .chain(stream_tags)
        .map(|(stream, (name, value))| (stream, name.to_lowercase(), value.trim().to_string()))
        .filter(|(_, name, value)| !is_technical_tag(name) && !value.is_empty())
        .map(|(stream, name, value)| (format!("{stream}{name}"), value))
        .collect()
}

/// For every file, its values of the things that are not the same in all files.
pub(crate) fn find_differences(files: &[VideoDetails]) -> Vec<Vec<VideoDifference>> {
    let same = |get: fn(&VideoDetails) -> &String| {
        files
            .iter()
            .map(|file| Property {
                key: get(file).clone(),
                text: get(file).clone(),
            })
            .collect::<Vec<_>>()
    };
    let properties = [
        (
            VideoDifferenceKind::Audio,
            files.iter().map(|file| file.audio.clone()).collect(),
        ),
        (VideoDifferenceKind::OtherStreams, same(|file| &file.other_streams)),
        (VideoDifferenceKind::VideoEncoding, video_encodings(files)),
        (VideoDifferenceKind::Container, same(|file| &file.container)),
        (VideoDifferenceKind::FrameRate, same(|file| &file.frame_rate)),
        (
            VideoDifferenceKind::DisplaySettings,
            same(|file| &file.display_settings),
        ),
        (VideoDifferenceKind::Metadata, different_tags(files)),
    ];

    let mut differences = vec![Vec::new(); files.len()];
    for (kind, properties) in properties {
        if properties.iter().map(|property| &property.key).all_equal() {
            continue;
        }
        for (file, value) in differences.iter_mut().zip(distinct_texts(&properties)) {
            file.push(VideoDifference { kind, value });
        }
    }
    if differences.iter().all(Vec::is_empty) {
        let kind = VideoDifferenceKind::FileStructure;
        differences.fill(vec![VideoDifference {
            kind,
            value: String::new(),
        }]);
    }
    differences
}

// The same encoding in one container means that the data should be the same too, otherwise it was encoded in another way
fn video_encodings(files: &[VideoDetails]) -> Vec<Property> {
    let mut stream_in_container = BTreeMap::new();
    let encoded_again = files.iter().any(|file| {
        *stream_in_container
            .entry(&file.container)
            .or_insert(&file.encoded_stream)
            != &file.encoded_stream
    });
    files
        .iter()
        .map(|file| {
            let mut encoding = file.video_encoding.clone();
            if encoded_again {
                encoding.key.push_str(&file.encoded_stream);
            }
            encoding
        })
        .collect()
}

fn different_tags(files: &[VideoDetails]) -> Vec<Property> {
    let names = files.iter().flat_map(|file| file.tags.keys()).collect::<BTreeSet<_>>();
    let different = names
        .into_iter()
        .filter(|name| !files.iter().map(|file| file.tags.get(*name)).all_equal())
        // The least interesting ones are the last, because only a few are shown
        .sorted_by_key(|name| name.contains("encoder") || name.as_str() == "software")
        .collect::<Vec<_>>();
    files
        .iter()
        .map(|file| {
            let tags = different
                .iter()
                .filter_map(|name| Some((*name, file.tags.get(*name)?)))
                .collect::<Vec<_>>();
            let mut text = tags
                .iter()
                .take(MAX_SHOWN_TAGS)
                .map(|(name, value)| show_tag(name, value))
                .join(", ");
            if tags.len() > MAX_SHOWN_TAGS {
                let _ = write!(text, ", +{}", tags.len() - MAX_SHOWN_TAGS);
            }
            Property {
                key: tags.iter().map(|(name, value)| format!("{name}={value}")).join("\n"),
                text,
            }
        })
        .collect()
}

fn show_tag(name: &str, value: &str) -> String {
    let value = value.split_whitespace().join(" ");
    if value.chars().count() > MAX_SHOWN_TAG_LENGTH {
        format!(
            "{name}={}...",
            value.chars().take(MAX_SHOWN_TAG_LENGTH).collect::<String>()
        )
    } else {
        format!("{name}={value}")
    }
}

// Things that differ, but look the same, are numbered
fn distinct_texts(properties: &[Property]) -> Vec<String> {
    let distinct = properties
        .iter()
        .unique_by(|property| &property.key)
        .collect::<Vec<_>>();
    properties
        .iter()
        .map(|property| {
            let text = if property.text.is_empty() {
                flc!("core_video_difference_none")
            } else {
                property.text.clone()
            };
            let same_text = distinct
                .iter()
                .filter(|other| other.text == property.text)
                .collect::<Vec<_>>();
            match same_text.iter().position(|other| other.key == property.key) {
                Some(number) if same_text.len() > 1 => format!("{text} #{}", number + 1),
                _ => text,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
