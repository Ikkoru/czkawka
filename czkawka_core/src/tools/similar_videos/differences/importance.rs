use serde::{Deserialize, Serialize};

use super::{VideoDifference, VideoDifferenceKind};

/// How much a difference matters when choosing a file to keep, from the least.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DifferenceImportance {
    FileStructure,
    /// Only tags like the encoder or the creation time
    MinorMetadata,
    IdenticalSound,
    Container,
    VideoEncoding,
    SimilarSound,
    Metadata,
    FrameRate,
    DisplaySettings,
    SoundQuality,
    OtherStreams,
    PartlyDifferentSound,
    DifferentSound,
}

impl VideoDifferenceKind {
    // Sound is None also for files without it
    pub(super) fn importance(self, sound: Option<DifferenceImportance>, only_minor_tags: bool) -> DifferenceImportance {
        match self {
            Self::Audio => sound.unwrap_or(DifferenceImportance::DifferentSound),
            Self::OtherStreams => DifferenceImportance::OtherStreams,
            Self::VideoEncoding => DifferenceImportance::VideoEncoding,
            Self::Container => DifferenceImportance::Container,
            Self::FrameRate => DifferenceImportance::FrameRate,
            Self::DisplaySettings => DifferenceImportance::DisplaySettings,
            Self::Metadata if only_minor_tags => DifferenceImportance::MinorMetadata,
            Self::Metadata => DifferenceImportance::Metadata,
            Self::FileStructure => DifferenceImportance::FileStructure,
        }
    }
}

/// Bigger when the most important difference is more important, and with the same one when the next is.
pub fn importance_of_differences(differences: &[VideoDifference]) -> i32 {
    differences
        .iter()
        .fold(0, |sum, difference| sum | (1 << difference.importance as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_important_difference_decides() {
        let of = |kinds: &[(VideoDifferenceKind, Option<DifferenceImportance>)]| {
            let to_difference = |(kind, sound): &(VideoDifferenceKind, Option<DifferenceImportance>)| VideoDifference {
                kind: *kind,
                importance: kind.importance(*sound, false),
                value: String::new(),
            };
            importance_of_differences(&kinds.iter().map(to_difference).collect::<Vec<_>>())
        };
        let (audio, metadata) = (VideoDifferenceKind::Audio, (VideoDifferenceKind::Metadata, None));
        let container = (VideoDifferenceKind::Container, None);
        let order = [
            of(&[]),
            of(&[(VideoDifferenceKind::FileStructure, None)]),
            of(&[container]),
            of(&[(audio, Some(DifferenceImportance::SimilarSound))]),
            of(&[metadata]),
            of(&[container, metadata]),
            of(&[(VideoDifferenceKind::OtherStreams, None), container, metadata]),
            of(&[(audio, None)]),
        ];
        assert!(order.is_sorted_by(|a, b| a < b), "{order:?}");
    }
}
