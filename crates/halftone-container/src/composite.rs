//! The composite statement (`composite_statement`): one question, "does the file's
//! EXIF say the picture was put together from more than one image?", answered from
//! one field.
//!
//! Exif 2.32 (2019) added `CompositeImage` (tag `0xA460`) so that a writer can say
//! whether a picture is a single exposure or a merge:
//!
//! | Value | Exif's meaning |
//! |---|---|
//! | 0 | unknown |
//! | 1 | not a composite image |
//! | 2 | a general composite image |
//! | 3 | a composite image captured while shooting |
//!
//! With it came `SourceImageNumberOfCompositeImage` (`0xA461`): how many source
//! images there were and how many were used. It is reported when present.
//!
//! Measured on the whole corpus (ground truth of 2026-11-27, every stratum):
//!
//! - An iPad Pro on iPadOS 18.7.3 writes 2 on all six camera files, HEIC and JPEG
//!   alike, with no source count (06-phones).
//! - A Pixel 5 (Pixel Camera 9.2.113, Android 14) writes 3 on all six camera files
//!   (06-phones).
//! - ExifTool's public `Google.jpg`, from a Pixel 8 Pro, says 3, with no source
//!   count (02-exiftool).
//! - The seven Pixel 5 files from which ExifTool removed the GPS fields still say 3
//!   (07-editors): a tool that rewrites a file's metadata can leave the field as it
//!   was, so the field outlives a change to the file.
//! - No file of the Pixel 9 Pro Fold carries the field, camera original or edited
//!   copy. What that phone says about its multi-frame capture is in its signed
//!   manifest (`computationalCapture`), not in EXIF.
//! - No other file in the corpus carries it: no generator output, no screenshot, no
//!   messaging copy.
//!
//! Not measured: which other cameras write the field, which camera settings change
//! it, and what an editor that re-encodes the picture does with it.
//!
//! This is a statement about how many images went into the picture. It is not the
//! IPTC source type (`marking_metadata`), it says nothing about generative AI, and a
//! phone that merges frames for every photo sets it on every photo. It is also the
//! unsigned counterpart of something a manifest can sign, and the two need not come
//! together: the Fold signs the statement and leaves the field out, the Pixel 5 and
//! the iPad write the field and sign nothing.
//!
//! Status semantics:
//! - `Present`: the field says 2 or 3.
//! - `Absent`: no such field (or no EXIF at all), or the field says 1. Not "a single
//!   exposure": the field is optional and most writers leave it out.
//! - `Inconclusive`: the field says 0, or a value Exif does not define.
//!
//! Unsigned, like every EXIF field: any tool that writes EXIF can set or remove it.

use exif::Tag;
use halftone_core::{Asset, Evidence, EvidenceSource, Layer, Modality, SourceId, Status};

use crate::embedded::Embedded;

/// What Exif 2.32 says a `CompositeImage` value means; `None` for a value it does
/// not define.
pub fn meaning(value: u32) -> Option<&'static str> {
    Some(match value {
        0 => "unknown",
        1 => "not a composite image",
        2 => "general composite image",
        3 => "composite image captured while shooting",
        _ => return None,
    })
}

/// The composite-statement evidence source (`composite_statement`).
#[derive(Debug, Default)]
pub struct CompositeStatement;

impl EvidenceSource for CompositeStatement {
    fn id(&self) -> SourceId {
        SourceId {
            name: "composite_statement".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }
    fn layer(&self) -> Layer {
        Layer::Container
    }
    fn supports(&self, a: &Asset) -> bool {
        a.modality == Modality::Image
            && matches!(
                a.mime.as_str(),
                "image/jpeg" | "image/png" | "image/webp" | "image/heif"
            )
    }
    fn assess(&self, a: &Asset) -> halftone_core::Result<Evidence> {
        let e = Embedded::read(a).map_err(halftone_core::Error::Parse)?;
        let value = e
            .exif_numbers(Tag::CompositeImage)
            .and_then(|v| v.first().copied());
        // Two numbers: source images, and how many of them were used.
        let sources = e
            .exif_numbers(Tag::SourceImageNumberOfCompositeImage)
            .filter(|v| v.len() == 2);

        const NOT_AI: &str = "A camera that merges several exposures into one photo can say so \
            with this field, and so can an editor that assembles a picture; the field does not \
            say which, and it is not a statement about generative AI.";
        const AT_CAPTURE: &str = "The field describes how the picture was captured, and a tool \
            that changes the file afterwards can leave it in place: it says nothing about what \
            happened to the picture since. It is not a statement about generative AI.";
        const UNSIGNED: &str = "Unsigned: any tool that writes EXIF can set or remove it.";
        let counted = sources
            .as_ref()
            .map(|s| format!(" It names {} source images, {} of them used.", s[0], s[1]))
            .unwrap_or_default();

        let (status, rationale) = match value {
            Some(v @ 2) => (
                Status::Present,
                format!(
                    "EXIF CompositeImage = {v} ({}): the file states that it was made from \
                     more than one image.{counted} {NOT_AI} {UNSIGNED}",
                    meaning(v).unwrap_or_default()
                ),
            ),
            Some(v @ 3) => (
                Status::Present,
                format!(
                    "EXIF CompositeImage = {v} ({}): the file states that the device combined \
                     more than one exposure when the picture was taken.{counted} {AT_CAPTURE} \
                     {UNSIGNED}",
                    meaning(v).unwrap_or_default()
                ),
            ),
            Some(v @ 1) => (
                Status::Absent,
                format!(
                    "EXIF CompositeImage = {v} ({}): the file states that it is a single image. \
                     {UNSIGNED}",
                    meaning(v).unwrap_or_default()
                ),
            ),
            Some(v @ 0) => (
                Status::Inconclusive,
                format!(
                    "EXIF CompositeImage = {v} ({}): the writer set the field and did not say \
                     either way.",
                    meaning(v).unwrap_or_default()
                ),
            ),
            Some(v) => (
                Status::Inconclusive,
                format!(
                    "EXIF CompositeImage = {v}, a value Exif 2.32 does not define. Reported as \
                     written, not interpreted."
                ),
            ),
            None if e.has_exif => (
                Status::Absent,
                "No EXIF CompositeImage field. The field is optional and dates from Exif 2.32 \
                 (2019): a file without it may still be a merge of several frames, and nothing \
                 here says it is a single exposure."
                    .to_string(),
            ),
            None => (
                Status::Absent,
                "No EXIF block, which is where a composite statement would be. A file whose \
                 EXIF was removed reads the same, and nothing here says it is a single exposure."
                    .to_string(),
            ),
        };
        Ok(Evidence {
            layer: self.layer(),
            source: self.id(),
            status,
            statistic: None,
            calibration: None,
            rationale,
            details: serde_json::json!({
                "field": "exif:CompositeImage",
                "has_exif": e.has_exif,
                "value": value,
                "meaning": value.and_then(meaning),
                "source_images": sources,
            }),
            duration_ms: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedded::testutil::{exif, exif_numbers, jpeg, png};

    fn assess(bytes: Vec<u8>) -> Evidence {
        let a = Asset::from_bytes(bytes, None).unwrap();
        assert!(CompositeStatement.supports(&a));
        CompositeStatement.assess(&a).unwrap()
    }

    fn with(value: u16) -> Evidence {
        assess(jpeg(None, Some(&exif_numbers(&[(0xA460, &[value])])), &[]))
    }

    #[test]
    fn a_composite_is_present_with_exifs_own_wording_and_both_caveats() {
        // The iPad's value and the Pixel's.
        let general = with(2);
        assert_eq!(general.status, Status::Present);
        assert_eq!(general.details["value"], 2);
        assert_eq!(general.details["meaning"], "general composite image");
        assert!(
            general
                .rationale
                .starts_with("EXIF CompositeImage = 2 (general composite image)"),
            "{}",
            general.rationale
        );
        let shot = with(3);
        assert_eq!(shot.status, Status::Present);
        assert_eq!(
            shot.details["meaning"],
            "composite image captured while shooting"
        );
        assert!(
            shot.rationale.contains("when the picture was taken"),
            "{}",
            shot.rationale
        );
        // Value 2 leaves open who merged the images; value 3 says it was the device,
        // at capture, so the sentence about an editor is not repeated for it.
        assert!(general.rationale.contains("does not say which"));
        for not_said in ["an editor", "does not say which"] {
            assert!(!shot.rationale.contains(not_said), "{}", shot.rationale);
        }
        // Measured: files a tool rewrote afterwards still carry the camera's 3.
        assert!(
            shot.rationale
                .contains("says nothing about what happened to the picture since"),
            "{}",
            shot.rationale
        );
        for ev in [&general, &shot] {
            for said in ["not a statement about generative AI", "Unsigned"] {
                assert!(ev.rationale.contains(said), "{said}: {}", ev.rationale);
            }
            assert_eq!(ev.details["source_images"], serde_json::Value::Null);
        }
    }

    #[test]
    fn the_source_count_is_reported_when_the_file_gives_both_numbers() {
        let ev = assess(jpeg(
            None,
            Some(&exif_numbers(&[(0xA460, &[3]), (0xA461, &[9, 7])])),
            &[],
        ));
        assert_eq!(ev.status, Status::Present);
        assert_eq!(ev.details["source_images"], serde_json::json!([9, 7]));
        assert!(
            ev.rationale
                .contains("It names 9 source images, 7 of them used."),
            "{}",
            ev.rationale
        );
        // One number alone is not the pair the field is defined as.
        let ev = assess(jpeg(
            None,
            Some(&exif_numbers(&[(0xA460, &[2]), (0xA461, &[9])])),
            &[],
        ));
        assert_eq!(ev.details["source_images"], serde_json::Value::Null);
        assert!(!ev.rationale.contains("source images,"), "{}", ev.rationale);
    }

    #[test]
    fn says_no_is_absent_with_the_value_and_absence_is_not_a_single_exposure() {
        let no = with(1);
        assert_eq!(no.status, Status::Absent);
        assert_eq!(no.details["value"], 1);
        assert!(no.rationale.contains("single image"), "{}", no.rationale);

        // EXIF without the field, and no EXIF at all.
        let without = assess(jpeg(None, Some(&exif(&[(0x010F, "Apple")], &[])), &[]));
        assert_eq!(without.status, Status::Absent);
        assert_eq!(without.details["has_exif"], true);
        assert_eq!(without.details["value"], serde_json::Value::Null);
        assert!(
            without
                .rationale
                .starts_with("No EXIF CompositeImage field")
        );
        let bare = assess(jpeg(None, None, &[]));
        assert_eq!(bare.status, Status::Absent);
        assert_eq!(bare.details["has_exif"], false);
        assert!(bare.rationale.starts_with("No EXIF block"));
        for ev in [&without, &bare] {
            assert!(
                ev.rationale
                    .contains("nothing here says it is a single exposure"),
                "{}",
                ev.rationale
            );
        }
    }

    #[test]
    fn unknown_and_undefined_values_are_inconclusive_and_quoted() {
        let unknown = with(0);
        assert_eq!(unknown.status, Status::Inconclusive);
        assert_eq!(unknown.details["meaning"], "unknown");
        let odd = with(7);
        assert_eq!(odd.status, Status::Inconclusive);
        assert_eq!(odd.details["value"], 7);
        assert_eq!(odd.details["meaning"], serde_json::Value::Null);
        assert!(
            odd.rationale
                .contains("= 7, a value Exif 2.32 does not define"),
            "{}",
            odd.rationale
        );
    }

    #[test]
    fn every_defined_value_has_a_meaning_and_no_other_has() {
        for v in 0..=3 {
            assert!(meaning(v).is_some(), "{v}");
        }
        for v in [4, 255, 65_535] {
            assert_eq!(meaning(v), None);
        }
    }

    #[test]
    fn a_png_is_supported_and_a_png_without_exif_is_absent() {
        let ev = assess(png(&[]));
        assert_eq!(ev.status, Status::Absent);
        assert_eq!(ev.details["has_exif"], false);
    }
}
