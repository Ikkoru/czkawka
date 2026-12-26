use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use itertools::Itertools;

use super::{Probe, Property, VideoDetails};

const MAX_SHOWN_TAGS: usize = 4;
pub(super) const MAX_SHOWN_TAG_LENGTH: usize = 60;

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

pub(super) fn collect_tags(probe: &Probe) -> BTreeMap<String, String> {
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

// Set by the program that saved the file, so they say nothing about the video
fn is_minor_tag(name: &str) -> bool {
    name.contains("encoder") || name == "software" || name.ends_with("creation_time")
}

fn different_names(files: &[VideoDetails]) -> impl Iterator<Item = &String> {
    let names = files.iter().flat_map(|file| file.tags.keys()).collect::<BTreeSet<_>>();
    names
        .into_iter()
        .filter(|name| !files.iter().map(|file| file.tags.get(*name)).all_equal())
}

pub(super) fn only_minor_tags_differ(files: &[VideoDetails]) -> bool {
    different_names(files).all(|name| is_minor_tag(name))
}

pub(super) fn different_tags(files: &[VideoDetails]) -> Vec<Property> {
    // The least interesting ones are the last, because only a few are shown
    let different = different_names(files)
        .sorted_by_key(|name| is_minor_tag(name))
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
