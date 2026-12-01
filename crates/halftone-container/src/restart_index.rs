//! The restart index evidence source (`restart_index`): one question, "does this JPEG
//! carry a table of where its restart markers are, and is the table true of the
//! bytes?"
//!
//! A JPEG encoder can cut the picture data into intervals that decode on their own,
//! with a restart marker (`FF D0` to `FF D7`) between each two. Apple's camera does
//! that with one interval per row of blocks, and adds a segment that says where each
//! marker is: APP10, beginning `AROT`. With it a decoder can start at any row
//! without reading the rows before it.
//!
//! The layout, as measured (it is not documented anywhere this was written from):
//!
//! ```text
//! "AROT"  2 bytes (zero)  count: u32 big-endian  count × offset: u32 little-endian  2 bytes
//! ```
//!
//! Each offset counts from the first byte of the picture data (the byte after the
//! scan header) to the `FF` of a restart marker, in order.
//!
//! Measured on three camera JPEGs of one iPad (iPad Pro, iPadOS 18.7.3, 06-phones,
//! 2026-11-30): 4032×3024, a restart interval of 252 blocks (one row), 188 restart
//! markers, 188 entries, and every entry is the offset of its marker. ExifTool 13.59
//! shows the same segment as `AROT:HDRGainCurve` with `HDRGainCurveSize` 188; on
//! these files its entries are restart offsets and nothing else.
//!
//! What changes the answer, measured on copies of one of those files:
//!
//! - Metadata edited in place with ExifTool (a field added, the MakerNote removed):
//!   the table still agrees. The offsets count from the picture data, not from the
//!   start of the file, so metadata in front of it can grow or shrink.
//! - A lossless rewrite with jpegtran that keeps every segment (`-copy all`: plain
//!   copy, `-optimize`, `-rotate 180`, `-crop`): the segment is still there, the
//!   restart markers are not, and no entry is the offset of one.
//! - The same rewrite told to restart every row (`-restart 252B`): the picture data
//!   comes out byte for byte as the camera wrote it, and the table agrees again.
//!
//! So disagreement is the finding: picture data that was written again by something
//! that carried the camera's segments along. Agreement says less. The table is
//! unsigned, and whoever rewrites the picture can rewrite it.
//!
//! Companion to [`crate::mpf::MpfIndex`] and
//! [`crate::gcontainer::ContainerDirectory`]: like them it reads one table and checks
//! it against the bytes it describes.
//!
//! Status semantics:
//! - `Present`: the table is there and every entry is the offset of a restart marker,
//!   one entry per marker.
//! - `Absent`: no such segment. Most JPEGs have none; nothing follows from that.
//! - `Inconclusive`: the table is there and does not agree with the picture data, or
//!   could not be read. A contradiction is reported as one, not as an accusation: it
//!   does not say what was changed or by whom.

use halftone_core::{Asset, Evidence, EvidenceSource, Layer, Modality, SourceId, Status};
use serde::Serialize;

/// What an `AROT` segment begins with.
const MAGIC: &[u8; 4] = b"AROT";

/// More entries than this and the table is not read: a picture of 65,535 rows of
/// blocks is the most a JPEG can hold, and a count beyond that is not a table.
const MOST_ENTRIES: usize = 65_535;

/// A restart index and what the picture data says about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestartIndex {
    /// Entries in the table.
    pub entries: usize,
    /// The restart interval the file declares (DRI), in blocks; `None` without one.
    pub restart_interval: Option<u16>,
    /// Restart markers found in the picture data.
    pub restart_markers: usize,
    /// Entries that are the offset of the restart marker in the same position.
    pub entries_matching: usize,
    /// The first entry that is not, counted from 0.
    pub first_mismatch: Option<usize>,
}

impl RestartIndex {
    /// True when the table and the picture data say the same: one entry per restart
    /// marker, each at its marker.
    pub fn agrees(&self) -> bool {
        self.entries == self.restart_markers && self.entries_matching == self.entries
    }
}

/// The segments in front of the picture data that this source reads.
struct Header {
    /// The `AROT` payload, magic included.
    table: Option<(usize, usize)>,
    restart_interval: Option<u16>,
    /// First byte of the picture data.
    scan: usize,
}

/// Walk the segments up to the first scan. `None` when the bytes are not a JPEG that
/// gets as far as its picture data.
fn header(b: &[u8]) -> Option<Header> {
    if b.get(..2) != Some(&[0xFF, 0xD8]) {
        return None;
    }
    let mut at = 2;
    let mut table = None;
    let mut restart_interval = None;
    loop {
        if *b.get(at)? != 0xFF {
            return None;
        }
        let marker = *b.get(at + 1)?;
        // Fill bytes before a marker, and markers that stand alone.
        if marker == 0xFF {
            at += 1;
            continue;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            at += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([*b.get(at + 2)?, *b.get(at + 3)?]));
        if len < 2 {
            return None;
        }
        let (body, end) = (at + 4, at + 2 + len);
        if end > b.len() {
            return None;
        }
        match marker {
            0xEA if table.is_none() && b[body..end].starts_with(MAGIC) => {
                table = Some((body, end));
            }
            0xDD if len >= 4 => {
                restart_interval = Some(u16::from_be_bytes([b[body], b[body + 1]]));
            }
            0xDA => {
                return Some(Header {
                    table,
                    restart_interval,
                    scan: end,
                });
            }
            _ => {}
        }
        at = end;
    }
}

/// Offsets of the restart markers in the picture data that starts at `scan`, counted
/// from `scan`. Stops at the first marker that is not a restart marker: the end of
/// the image, or the next scan of a progressive file.
fn restart_markers(b: &[u8], scan: usize) -> Vec<usize> {
    let mut found = Vec::new();
    let mut at = scan;
    while at + 1 < b.len() {
        if b[at] != 0xFF {
            at += 1;
            continue;
        }
        match b[at + 1] {
            // A stuffed FF that is data, and fill before a marker.
            0x00 => at += 2,
            0xFF => at += 1,
            0xD0..=0xD7 => {
                found.push(at - scan);
                at += 2;
            }
            _ => break,
        }
    }
    found
}

/// Read a JPEG's restart index and check it against the picture data. `Ok(None)`
/// when the file has none; `Err` when it has one that cannot be read.
pub fn analyze(b: &[u8]) -> Result<Option<RestartIndex>, String> {
    let Some(h) = header(b) else {
        return Ok(None);
    };
    let Some((start, end)) = h.table else {
        return Ok(None);
    };
    let t = &b[start..end];
    // Magic, two bytes, the count.
    let count = t
        .get(6..10)
        .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]) as usize)
        .ok_or("the segment ends before its entry count")?;
    if count > MOST_ENTRIES {
        return Err(format!(
            "it claims {count} entries, more than a JPEG has rows"
        ));
    }
    let listed = t
        .get(10..10 + 4 * count)
        .ok_or_else(|| format!("it claims {count} entries and holds fewer"))?;
    let entries: Vec<usize> = listed
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as usize)
        .collect();
    let markers = restart_markers(b, h.scan);
    let same = |i: &usize| markers.get(*i) == entries.get(*i);
    let entries_matching = (0..entries.len()).filter(same).count();
    let first_mismatch = (0..entries.len().max(markers.len())).find(|i| !same(i));
    Ok(Some(RestartIndex {
        entries: entries.len(),
        restart_interval: h.restart_interval,
        restart_markers: markers.len(),
        entries_matching,
        first_mismatch,
    }))
}

/// The restart index evidence source (`restart_index`).
#[derive(Debug, Default)]
pub struct RestartIndexSource;

impl EvidenceSource for RestartIndexSource {
    fn id(&self) -> SourceId {
        SourceId {
            name: "restart_index".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }
    fn layer(&self) -> Layer {
        Layer::Container
    }
    fn supports(&self, a: &Asset) -> bool {
        a.modality == Modality::Image && a.mime == "image/jpeg"
    }
    fn assess(&self, a: &Asset) -> halftone_core::Result<Evidence> {
        const UNSIGNED: &str = "The table is unsigned: a tool that rewrites the picture can \
            write a table to fit, so agreement does not show the picture is as the camera \
            left it.";
        let (status, rationale, details) = match analyze(&a.bytes) {
            Ok(None) => (
                Status::Absent,
                "No restart index (the APP10 `AROT` segment in which Apple's camera lists \
                 where each restart marker of the picture data is). Most JPEGs have none; \
                 its absence says nothing about origin, and a copy that lost the segment \
                 reads the same."
                    .to_string(),
                serde_json::json!({ "table": false }),
            ),
            Err(e) => (
                Status::Inconclusive,
                format!(
                    "The file has a restart index (APP10 `AROT`), but it could not be read: {e}."
                ),
                serde_json::json!({ "table": true, "error": e }),
            ),
            Ok(Some(r)) => {
                let mut details = serde_json::to_value(&r).unwrap_or(serde_json::Value::Null);
                details["table"] = true.into();
                let interval = match r.restart_interval {
                    Some(n) => format!("a restart interval of {n} blocks"),
                    None => "no restart interval".to_string(),
                };
                if r.agrees() {
                    (
                        Status::Present,
                        format!(
                            "A restart index (the APP10 `AROT` segment; ExifTool shows it as \
                             `HDRGainCurve`) lists {} offsets into the picture data, and each \
                             is where a restart marker sits: the table and the picture data \
                             agree. The file declares {interval}. This is how an Apple camera \
                             writes its JPEGs (measured on one iPad), and it shows the \
                             picture data is laid out as the table says. {UNSIGNED}",
                            r.entries
                        ),
                        details,
                    )
                } else {
                    (
                        Status::Inconclusive,
                        format!(
                            "A restart index (the APP10 `AROT` segment; ExifTool shows it as \
                             `HDRGainCurve`) lists {} offsets into the picture data, and {} \
                             of them {} where a restart marker sits; the picture data has {} \
                             restart marker{}, and the file declares {interval}. The table \
                             and the picture data do not agree. That is what is left when \
                             the picture data is written again by a tool that carries the \
                             camera's segments along (measured: jpegtran's lossless copy, \
                             optimisation, rotation and crop). It does not say what was \
                             changed, or that anything in the picture was.",
                            r.entries,
                            r.entries_matching,
                            if r.entries_matching == 1 { "is" } else { "are" },
                            r.restart_markers,
                            if r.restart_markers == 1 { "" } else { "s" },
                        ),
                        details,
                    )
                }
            }
        };
        Ok(Evidence {
            layer: self.layer(),
            source: self.id(),
            status,
            statistic: None,
            calibration: None,
            rationale,
            details,
            duration_ms: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG as far as this source reads one: an optional `AROT` table, an optional
    /// restart interval, a scan header, and picture data cut into `intervals` pieces
    /// by restart markers. Returns the bytes and the offset of each marker, counted
    /// from the picture data. Nothing in it decodes; nothing here decodes it.
    fn jpeg(
        table: Option<&[u8]>,
        interval: Option<u16>,
        intervals: &[&[u8]],
    ) -> (Vec<u8>, Vec<u32>) {
        let mut v = vec![0xFF, 0xD8];
        let mut segment = |marker: u8, body: &[u8]| {
            v.extend_from_slice(&[0xFF, marker]);
            v.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
            v.extend_from_slice(body);
        };
        segment(0xE1, b"Exif\0\0");
        if let Some(t) = table {
            segment(0xEA, t);
        }
        if let Some(n) = interval {
            segment(0xDD, &n.to_be_bytes());
        }
        segment(0xDA, &[1, 1, 0, 0, 63, 0]);
        let scan = v.len();
        let mut markers = Vec::new();
        for (i, piece) in intervals.iter().enumerate() {
            if i > 0 {
                markers.push((v.len() - scan) as u32);
                v.extend_from_slice(&[0xFF, 0xD0 + ((i - 1) % 8) as u8]);
            }
            v.extend_from_slice(piece);
        }
        v.extend_from_slice(&[0xFF, 0xD9]);
        (v, markers)
    }

    /// An `AROT` payload for these offsets, in the layout measured.
    fn table(offsets: &[u32]) -> Vec<u8> {
        let mut t = MAGIC.to_vec();
        t.extend_from_slice(&[0, 0]);
        t.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
        for o in offsets {
            t.extend_from_slice(&o.to_le_bytes());
        }
        t.extend_from_slice(&[0, 0]);
        t
    }

    /// Four intervals of picture data; the second holds a stuffed `FF 00`, which is
    /// data and not a marker.
    const PIECES: [&[u8]; 4] = [b"abcdef", &[1, 0xFF, 0x00, 2], b"ghi", b"jklmnopq"];

    /// The file a camera would write for [`PIECES`]: the table lists the markers.
    fn camera() -> (Vec<u8>, Vec<u32>) {
        let (_, markers) = jpeg(None, Some(4), &PIECES);
        (jpeg(Some(&table(&markers)), Some(4), &PIECES).0, markers)
    }

    fn assess(bytes: Vec<u8>) -> Evidence {
        let a = Asset::from_bytes(bytes, None).unwrap();
        assert!(RestartIndexSource.supports(&a));
        RestartIndexSource.assess(&a).unwrap()
    }

    #[test]
    fn a_table_that_is_true_of_the_bytes_is_present_and_says_what_that_shows() {
        let (bytes, markers) = camera();
        assert_eq!(markers, [6, 12, 17]);
        let ev = assess(bytes);
        assert_eq!(ev.status, Status::Present, "{}", ev.rationale);
        assert_eq!(ev.details["table"], true);
        assert_eq!(ev.details["entries"], 3);
        assert_eq!(ev.details["restart_markers"], 3);
        assert_eq!(ev.details["entries_matching"], 3);
        assert_eq!(ev.details["restart_interval"], 4);
        assert_eq!(ev.details["first_mismatch"], serde_json::Value::Null);
        for said in [
            "lists 3 offsets",
            "a restart interval of 4 blocks",
            "HDRGainCurve",
            "measured on one iPad",
            "unsigned",
            "does not show the picture is as the camera left it",
        ] {
            assert!(ev.rationale.contains(said), "{said}: {}", ev.rationale);
        }
    }

    #[test]
    fn metadata_in_front_of_the_picture_data_does_not_move_the_offsets() {
        // The same file with a longer segment in front: every byte of the picture
        // data sits further into the file, and the table still agrees.
        let (plain, markers) = camera();
        let mut grown = plain[..2].to_vec();
        grown.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x42]);
        grown.extend_from_slice(&[b'x'; 0x40]);
        grown.extend_from_slice(&plain[2..]);
        let r = analyze(&grown).unwrap().unwrap();
        assert!(r.agrees(), "{r:?}");
        assert_eq!(r.entries, markers.len());
    }

    #[test]
    fn picture_data_written_again_without_its_markers_is_inconclusive_not_an_accusation() {
        // What jpegtran -copy all leaves: the camera's table, picture data in one
        // piece, no restart interval.
        let (_, markers) = camera();
        let (rewritten, none) = jpeg(
            Some(&table(&markers)),
            None,
            &[b"abcdef\x01\xFF\x00\x02ghijklmnopq"],
        );
        assert!(none.is_empty());
        let ev = assess(rewritten);
        assert_eq!(ev.status, Status::Inconclusive, "{}", ev.rationale);
        assert_eq!(ev.details["entries"], 3);
        assert_eq!(ev.details["restart_markers"], 0);
        assert_eq!(ev.details["entries_matching"], 0);
        assert_eq!(ev.details["first_mismatch"], 0);
        assert_eq!(ev.details["restart_interval"], serde_json::Value::Null);
        for said in [
            "0 of them are where a restart marker sits",
            "has 0 restart markers",
            "no restart interval",
            "do not agree",
            "jpegtran",
            "does not say what was changed, or that anything in the picture was",
        ] {
            assert!(ev.rationale.contains(said), "{said}: {}", ev.rationale);
        }
    }

    #[test]
    fn one_entry_off_and_a_different_count_both_disagree() {
        let (_, markers) = camera();
        // The middle entry is one byte out.
        let mut off = markers.clone();
        off[1] += 1;
        let r = analyze(&jpeg(Some(&table(&off)), Some(4), &PIECES).0)
            .unwrap()
            .unwrap();
        assert!(!r.agrees());
        assert_eq!((r.entries_matching, r.first_mismatch), (2, Some(1)));
        let ev = assess(jpeg(Some(&table(&off)), Some(4), &PIECES).0);
        assert!(
            ev.rationale.contains("2 of them are where"),
            "{}",
            ev.rationale
        );

        // One entry too few: every entry is right and a marker is not listed.
        let short = &markers[..2];
        let r = analyze(&jpeg(Some(&table(short)), Some(4), &PIECES).0)
            .unwrap()
            .unwrap();
        assert!(!r.agrees());
        assert_eq!((r.entries, r.restart_markers), (2, 3));
        assert_eq!((r.entries_matching, r.first_mismatch), (2, Some(2)));

        // One entry too many: it points past the last marker.
        let mut long = markers.clone();
        long.push(99);
        let r = analyze(&jpeg(Some(&table(&long)), Some(4), &PIECES).0)
            .unwrap()
            .unwrap();
        assert!(!r.agrees());
        assert_eq!((r.entries_matching, r.first_mismatch), (3, Some(3)));
        let ev = assess(jpeg(Some(&table(&markers[..1])), Some(4), &PIECES).0);
        assert!(
            ev.rationale.contains("1 of them is where"),
            "{}",
            ev.rationale
        );
    }

    #[test]
    fn only_the_picture_data_is_searched() {
        // Bytes after the end of the image that look like restart markers (a clip or
        // a second image appended to the file) are not this picture's.
        let (mut bytes, _) = camera();
        bytes.extend_from_slice(&[0xFF, 0xD0, 0, 0xFF, 0xD1]);
        assert!(analyze(&bytes).unwrap().unwrap().agrees());
    }

    #[test]
    fn a_file_without_the_segment_is_absent() {
        // No APP10 at all, and an APP10 that is something else.
        for bytes in [
            jpeg(None, Some(4), &PIECES).0,
            jpeg(Some(b"OTHER\0\0\0\0\x03"), Some(4), &PIECES).0,
        ] {
            assert_eq!(analyze(&bytes), Ok(None));
            let ev = assess(bytes);
            assert_eq!(ev.status, Status::Absent);
            assert_eq!(ev.details["table"], false);
            assert!(
                ev.rationale.contains("says nothing about origin"),
                "{}",
                ev.rationale
            );
        }
    }

    #[test]
    fn a_table_that_cannot_be_read_is_inconclusive_and_says_why() {
        let (_, markers) = camera();
        let whole = table(&markers);
        // Cut inside the entries, cut before the count, and a count no JPEG can have.
        let mut absurd = whole.clone();
        absurd[6..10].copy_from_slice(&70_000u32.to_be_bytes());
        for (t, why) in [
            (&whole[..15], "claims 3 entries and holds fewer"),
            (&whole[..8], "ends before its entry count"),
            (&absurd[..], "more than a JPEG has rows"),
        ] {
            let ev = assess(jpeg(Some(t), Some(4), &PIECES).0);
            assert_eq!(ev.status, Status::Inconclusive, "{}", ev.rationale);
            assert_eq!(ev.details["table"], true);
            assert!(ev.rationale.contains(why), "{why}: {}", ev.rationale);
        }
    }

    #[test]
    fn only_jpeg_is_looked_at() {
        let png = crate::embedded::testutil::png(&[]);
        let a = Asset::from_bytes(png, None).unwrap();
        assert!(!RestartIndexSource.supports(&a));
        // Not a JPEG, or one that never reaches its picture data: nothing to read.
        assert_eq!(analyze(b"not a jpeg"), Ok(None));
        assert_eq!(analyze(&[0xFF, 0xD8, 0xFF, 0xEA, 0x00, 0x08]), Ok(None));
    }
}
