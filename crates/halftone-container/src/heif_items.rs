//! The HEIF item directory evidence source (`heif_items`): one question, "what
//! pictures does this HEIF or AVIF file declare besides the one it shows, and does
//! the file hold what its directory lists?"
//!
//! A HEIF file is a set of numbered items and a directory of them in its `meta`
//! box: what each item is (`iinf`), where its bytes are (`iloc`), how items refer to
//! each other (`iref`), and what properties each has (`iprp`). One item is the
//! primary image. Others can be the tiles it is assembled from, a thumbnail, an
//! auxiliary image (a gain map, a depth map, an alpha plane, each naming its own
//! type), a further image, or metadata.
//!
//! Companion to [`crate::gcontainer::ContainerDirectory`] and
//! [`crate::mpf::MpfIndex`], which read what a JPEG declares besides its primary
//! image. Like them, this source reads one directory and checks it against the
//! bytes. Nothing is decoded: no HEVC or AV1 payload is touched, so what a
//! thumbnail or an auxiliary image shows is not known here.
//!
//! Measured on three camera files of one iPad (iPad Pro, iPadOS 18.7.3, 06-phones):
//! brand `heic`; the primary image is a grid of 6×8 `hvc1` tiles making 4032×3024;
//! one thumbnail of 320×240; one Exif item; no auxiliary image, so no gain map, and
//! no XMP; 51 items in all.
//!
//! Also measured, on four AVIF files written for the purpose with Pillow 12.3.0
//! (libavif 1.4.2, 2026-12-01): a plain AVIF is one `av01` item and nothing besides;
//! one with transparency adds an auxiliary image whose type is
//! `urn:mpeg:mpegB:cicp:systems:auxiliary:alpha`; EXIF becomes an `Exif` item. That
//! alpha plane is the only auxiliary image read from a real file. No file with a
//! gain map or a depth map was measured, so an auxiliary image is named by the type
//! it gives itself, quoted as written, with no name of this source's own. The other
//! HEIF files read were public samples of a few bytes each (ExifTool's and the EXIF
//! library's test files).
//!
//! A limit that is not this source's: a file is handed to it only when it was
//! recognised as HEIF on loading, which goes by the brands in `ftyp` (`heic`,
//! `heix`, `mif1`, `mif2`, `avif`, `MiHE`, as the major brand or a compatible one).
//! An animated AVIF, major brand `avis`, is recognised by its compatible brands
//! (measured on one written with libavif). Its frames are a movie track, outside the
//! item directory, so it reads `Absent` with a single item: the blind spot the
//! `Absent` rationale names. A file that names none of those brands is not
//! seen here at all; ExifTool's `Mini.avif` (brand `mif3`, no compatible brands, and
//! no item directory) is one.
//!
//! Status semantics:
//! - `Present`: the directory declares a further picture (a thumbnail, an auxiliary
//!   image or another image) and the file holds every item listed.
//! - `Absent`: the directory declares the primary image and its tiles, nothing
//!   besides, and the file holds every item listed. Not a statement that the file
//!   contains no other picture: bytes outside the directory are not looked at.
//! - `Inconclusive`: the directory and the file do not agree (an item placed outside
//!   the file, a reference to an item that is not listed, a grid whose tile count
//!   does not match), or the directory could not be read.

use halftone_core::{Asset, Evidence, EvidenceSource, Layer, Modality, SourceId, Status};
use halftone_formats::heif::{self, HeifStructure, StructItem};

/// Item types that are a picture: coded images and images derived from others.
const IMAGE_TYPES: [&str; 9] = [
    "hvc1", "av01", "avc1", "vvc1", "jpeg", "j2k1", "grid", "iovl", "iden",
];

fn is_image(i: &StructItem) -> bool {
    IMAGE_TYPES.contains(&i.item_type.as_str())
}

/// The directory sorted into what each item is for, with what does not hold.
struct Reading<'a> {
    primary: Option<&'a StructItem>,
    /// The items the primary image is assembled from (`dimg`).
    tiles: Vec<&'a StructItem>,
    thumbnails: Vec<&'a StructItem>,
    auxiliary: Vec<&'a StructItem>,
    /// Pictures that are none of the above and no other item's tile.
    other_images: Vec<&'a StructItem>,
    /// Where the directory and the file disagree, in words.
    problems: Vec<String>,
    /// Items placed with a construction method that was not followed.
    not_checked: usize,
}

fn read(s: &HeifStructure) -> Reading<'_> {
    let find = |id: u32| s.items.iter().find(|i| i.id == id);
    let mut problems = Vec::new();
    let primary = s.primary_item.and_then(find);
    match s.primary_item {
        None => problems.push("it names no primary item".to_string()),
        Some(id) if primary.is_none() => {
            problems.push(format!(
                "the primary item ({id}) is not among the items listed"
            ));
        }
        Some(_) => {}
    }
    for r in &s.references {
        for id in std::iter::once(&r.from).chain(&r.to) {
            if find(*id).is_none() {
                problems.push(format!(
                    "a reference of type `{}` names item {id}, which is not listed",
                    r.kind
                ));
            }
        }
    }
    for i in &s.items {
        match (i.held, i.bytes) {
            (Some(false), _) => problems.push(format!(
                "item {} (`{}`) is placed outside the file",
                i.id, i.item_type
            )),
            // A coded picture has to be somewhere.
            (None, None) if is_image(i) && !matches!(i.item_type.as_str(), "iden" | "iovl") => {
                problems.push(format!("item {} (`{}`) has no location", i.id, i.item_type));
            }
            _ => {}
        }
    }
    let pid = primary.map(|p| p.id);
    let targets = |kind: &str, from: Option<u32>| -> Vec<&StructItem> {
        s.references
            .iter()
            .filter(|r| r.kind == kind && Some(r.from) == from)
            .flat_map(|r| r.to.iter())
            .filter_map(|id| find(*id))
            .collect()
    };
    let pointing_at_primary = |kind: &str| -> Vec<&StructItem> {
        s.references
            .iter()
            .filter(|r| r.kind == kind && pid.is_some_and(|p| r.to.contains(&p)))
            .filter_map(|r| find(r.from))
            .collect()
    };
    let tiles = targets("dimg", pid);
    if let Some(p) = primary.filter(|p| p.item_type == "grid") {
        match p.grid {
            None => {
                problems.push("the primary image is a grid whose layout could not be read".into())
            }
            Some(g) => {
                let cells = usize::from(g.rows) * usize::from(g.columns);
                if cells != tiles.len() {
                    problems.push(format!(
                        "the primary image is a grid of {}×{} and has {} tile{}",
                        g.rows,
                        g.columns,
                        tiles.len(),
                        if tiles.len() == 1 { "" } else { "s" }
                    ));
                }
            }
        }
    }
    let thumbnails = pointing_at_primary("thmb");
    let auxiliary = pointing_at_primary("auxl");
    // Any item some other item is assembled from is a part, not a picture of its own.
    let part_of_another = |id: u32| {
        s.references
            .iter()
            .any(|r| r.kind == "dimg" && r.to.contains(&id))
    };
    let named = |list: &[&StructItem], id: u32| list.iter().any(|i| i.id == id);
    let other_images = s
        .items
        .iter()
        .filter(|i| is_image(i))
        .filter(|i| Some(i.id) != pid && !part_of_another(i.id))
        .filter(|i| !named(&thumbnails, i.id) && !named(&auxiliary, i.id))
        .collect();
    Reading {
        primary,
        tiles,
        thumbnails,
        auxiliary,
        other_images,
        problems,
        not_checked: s
            .items
            .iter()
            .filter(|i| i.bytes.is_some() && i.held.is_none())
            .count(),
    }
}

/// "4032×3024" for an item that states its size.
fn size(i: &StructItem) -> Option<String> {
    i.size.map(|(w, h)| format!("{w}×{h}"))
}

/// The primary image in a few words: its size and how it is stored.
fn describe_primary(r: &Reading<'_>) -> String {
    let Some(p) = r.primary else {
        return "the primary image".into();
    };
    let dims = p
        .grid
        .map(|g| format!("{}×{}", g.width, g.height))
        .or_else(|| size(p));
    let how = match (p.grid, r.tiles.first()) {
        (Some(g), Some(t)) => format!("a grid of {}×{} `{}` tiles", g.rows, g.columns, t.item_type),
        _ => format!("one `{}` item", p.item_type),
    };
    match dims {
        Some(d) => format!("the primary image ({d}, {how})"),
        None => format!("the primary image ({how})"),
    }
}

/// "1 thumbnail (320×240)", "2 auxiliary images (`urn:a`, `urn:b`)".
fn count_of(
    list: &[&StructItem],
    one: &str,
    many: &str,
    say: impl Fn(&StructItem) -> Option<String>,
) -> Option<String> {
    if list.is_empty() {
        return None;
    }
    let said: Vec<String> = list.iter().filter_map(|i| say(i)).collect();
    let noun = if list.len() == 1 { one } else { many };
    Some(match said.is_empty() {
        true => format!("{} {noun}", list.len()),
        false => format!("{} {noun} ({})", list.len(), said.join(", ")),
    })
}

fn item_json(i: &StructItem) -> serde_json::Value {
    serde_json::json!({
        "type": i.item_type,
        "width": i.size.map(|s| s.0),
        "height": i.size.map(|s| s.1),
        "bytes": i.bytes,
        "aux_type": i.aux_type,
    })
}

/// The HEIF item directory evidence source (`heif_items`).
#[derive(Debug, Default)]
pub struct HeifItems;

impl EvidenceSource for HeifItems {
    fn id(&self) -> SourceId {
        SourceId {
            name: "heif_items".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }
    fn layer(&self) -> Layer {
        Layer::Container
    }
    fn supports(&self, a: &Asset) -> bool {
        // HEIF and AVIF share the container and are told apart by brand.
        a.modality == Modality::Image && a.mime == "image/heif"
    }
    fn assess(&self, a: &Asset) -> halftone_core::Result<Evidence> {
        const NOT_DECODED: &str = "Nothing is decoded here, so what a thumbnail or an auxiliary \
            image shows, and whether it still matches the primary image, is not known.";
        const UNSIGNED: &str = "The directory is the file's own unsigned account of itself.";
        let evidence = |status, rationale: String, details| Evidence {
            layer: self.layer(),
            source: self.id(),
            status,
            statistic: None,
            calibration: None,
            rationale,
            details,
            duration_ms: 0,
        };
        let s = match heif::structure(&a.bytes) {
            Ok(s) if s.has_meta => s,
            Ok(s) => {
                return Ok(evidence(
                    Status::Inconclusive,
                    "The file has HEIF brands and no `meta` box, so it has no item directory to \
                     read."
                        .into(),
                    serde_json::json!({ "directory": false, "major_brand": s.major_brand }),
                ));
            }
            Err(e) => {
                return Ok(evidence(
                    Status::Inconclusive,
                    format!("The item directory could not be read: {e}."),
                    serde_json::json!({ "directory": false, "error": e }),
                ));
            }
        };
        let r = read(&s);
        // Metadata items by type; an XMP item is a `mime` item and is counted as one.
        let count = |t: &str| s.items.iter().filter(|i| i.item_type == t).count();
        let details = serde_json::json!({
            "directory": true,
            "major_brand": s.major_brand,
            "compatible_brands": s.compatible_brands,
            "items": s.items.len(),
            "primary": r.primary.map(|p| serde_json::json!({
                "type": p.item_type,
                "width": p.grid.map(|g| g.width).or(p.size.map(|s| s.0)),
                "height": p.grid.map(|g| g.height).or(p.size.map(|s| s.1)),
                "grid": p.grid.map(|g| serde_json::json!({ "rows": g.rows, "columns": g.columns })),
                "tiles": r.tiles.len(),
                "tile_type": r.tiles.first().map(|t| t.item_type.clone()),
                "colour": p.colour,
            })),
            "thumbnails": r.thumbnails.iter().map(|i| item_json(i)).collect::<Vec<_>>(),
            "auxiliary": r.auxiliary.iter().map(|i| item_json(i)).collect::<Vec<_>>(),
            "other_images": r.other_images.iter().map(|i| item_json(i)).collect::<Vec<_>>(),
            "exif_items": count("Exif"),
            "mime_items": count("mime"),
            "references": s.references.len(),
            "placement_not_checked": r.not_checked,
            "problems": r.problems,
        });
        let primary = describe_primary(&r);
        if !r.problems.is_empty() {
            return Ok(evidence(
                Status::Inconclusive,
                format!(
                    "The item directory and the file do not agree: {}. The directory lists {} \
                     item{}. This says the file is not as a writer that follows the format \
                     leaves it; it does not say how it came to be so. {UNSIGNED}",
                    r.problems.join("; "),
                    s.items.len(),
                    if s.items.len() == 1 { "" } else { "s" },
                ),
                details,
            ));
        }
        let held = format!(
            "The file holds every item the directory lists ({} item{}).",
            s.items.len(),
            if s.items.len() == 1 { "" } else { "s" }
        );
        let further: Vec<String> = [
            count_of(&r.thumbnails, "thumbnail", "thumbnails", size),
            count_of(&r.auxiliary, "auxiliary image", "auxiliary images", |i| {
                i.aux_type
                    .as_ref()
                    .map(|t| format!("`{t}`"))
                    .or_else(|| Some("of no stated type".into()))
            }),
            count_of(&r.other_images, "further image", "further images", size),
        ]
        .into_iter()
        .flatten()
        .collect();
        let (status, rationale) = if further.is_empty() {
            (
                Status::Absent,
                format!(
                    "The item directory declares {primary} and no picture besides it: no \
                     thumbnail, no auxiliary image (a gain map, a depth map or an alpha plane \
                     would be one) and no further image. {held} Bytes the directory does not \
                     list are not looked at, so this is not a statement that the file contains \
                     no other picture. {UNSIGNED}"
                ),
            )
        } else {
            (
                Status::Present,
                format!(
                    "Besides {primary}, the item directory declares {}. {held} {NOT_DECODED} \
                     {UNSIGNED}",
                    further.join(", "),
                ),
            )
        };
        Ok(evidence(status, rationale, details))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = (payload.len() as u32 + 8).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    }

    fn full(kind: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![version, 0, 0, 0];
        p.extend_from_slice(payload);
        bx(kind, &p)
    }

    /// A HEIF file to build: items, references, properties and each item's bytes.
    #[derive(Default, Clone)]
    struct File {
        /// (id, type), in directory order.
        items: Vec<(u16, [u8; 4])>,
        primary: u16,
        /// (kind, from, to).
        refs: Vec<([u8; 4], u16, Vec<u16>)>,
        /// The property boxes of `ipco`, in order (indices count from 1).
        properties: Vec<Vec<u8>>,
        /// (item, property indices).
        associations: Vec<(u16, Vec<u8>)>,
        /// (item, bytes): placed in `mdat` and located by `iloc`.
        data: Vec<(u16, Vec<u8>)>,
        /// (item, rows, columns, width, height): grid data, placed in `idat`.
        grid: Option<(u16, u8, u8, u16, u16)>,
        /// An item whose `iloc` entry claims this many bytes more than it has.
        overlong: Option<(u16, u32)>,
    }

    impl File {
        fn bytes(&self) -> Vec<u8> {
            let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
            let meta_with = |mdat_at: u32| {
                let mut kids = full(b"hdlr", 0, b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0");
                kids.extend(full(b"pitm", 0, &self.primary.to_be_bytes()));
                let mut iinf = (self.items.len() as u16).to_be_bytes().to_vec();
                for (id, kind) in &self.items {
                    let mut p = id.to_be_bytes().to_vec();
                    p.extend_from_slice(&[0, 0]);
                    p.extend_from_slice(kind);
                    p.push(0);
                    iinf.extend(full(b"infe", 2, &p));
                }
                kids.extend(full(b"iinf", 0, &iinf));
                let mut iref = Vec::new();
                for (kind, from, to) in &self.refs {
                    let mut p = from.to_be_bytes().to_vec();
                    p.extend_from_slice(&(to.len() as u16).to_be_bytes());
                    for t in to {
                        p.extend_from_slice(&t.to_be_bytes());
                    }
                    iref.extend(bx(kind, &p));
                }
                kids.extend(full(b"iref", 0, &iref));
                let mut ipma = (self.associations.len() as u32).to_be_bytes().to_vec();
                for (id, indices) in &self.associations {
                    ipma.extend_from_slice(&id.to_be_bytes());
                    ipma.push(indices.len() as u8);
                    ipma.extend_from_slice(indices);
                }
                let mut iprp = bx(b"ipco", &self.properties.concat());
                iprp.extend(full(b"ipma", 0, &ipma));
                kids.extend(bx(b"iprp", &iprp));
                // iloc version 1: 4-byte offsets and lengths, a method per item.
                let located = self.data.len() + usize::from(self.grid.is_some());
                let mut iloc = vec![0x44, 0x00];
                iloc.extend_from_slice(&(located as u16).to_be_bytes());
                let mut entry = |id: u16, method: u16, at: u32, len: u32| {
                    iloc.extend_from_slice(&id.to_be_bytes());
                    iloc.extend_from_slice(&method.to_be_bytes());
                    iloc.extend_from_slice(&[0, 0, 0, 1]);
                    iloc.extend_from_slice(&at.to_be_bytes());
                    iloc.extend_from_slice(&len.to_be_bytes());
                };
                let mut at = mdat_at;
                for (id, d) in &self.data {
                    let more = self.overlong.filter(|(i, _)| i == id).map_or(0, |o| o.1);
                    entry(*id, 0, at, d.len() as u32 + more);
                    at += d.len() as u32;
                }
                if let Some((id, rows, columns, w, h)) = self.grid {
                    entry(id, 1, 0, 8);
                    let mut g = vec![0, 0, rows - 1, columns - 1];
                    g.extend_from_slice(&w.to_be_bytes());
                    g.extend_from_slice(&h.to_be_bytes());
                    kids.extend(bx(b"idat", &g));
                }
                kids.extend(full(b"iloc", 1, &iloc));
                full(b"meta", 0, &kids)
            };
            // The item bytes start after ftyp, meta and the mdat header.
            let mdat_at = (ftyp.len() + meta_with(0).len() + 8) as u32;
            let mut out = ftyp;
            out.extend(meta_with(mdat_at));
            let all: Vec<u8> = self.data.iter().flat_map(|(_, d)| d.clone()).collect();
            out.extend(bx(b"mdat", &all));
            out
        }
    }

    fn ispe(w: u32, h: u32) -> Vec<u8> {
        let mut p = w.to_be_bytes().to_vec();
        p.extend_from_slice(&h.to_be_bytes());
        full(b"ispe", 0, &p)
    }

    /// What the iPad's camera writes, in small: a 2×2 grid of four tiles, a
    /// thumbnail and an Exif item.
    fn camera() -> File {
        File {
            items: vec![
                (1, *b"hvc1"),
                (2, *b"hvc1"),
                (3, *b"hvc1"),
                (4, *b"hvc1"),
                (5, *b"grid"),
                (6, *b"hvc1"),
                (7, *b"Exif"),
            ],
            primary: 5,
            refs: vec![
                (*b"dimg", 5, vec![1, 2, 3, 4]),
                (*b"thmb", 6, vec![5]),
                (*b"cdsc", 7, vec![5]),
            ],
            properties: vec![
                ispe(1024, 768),
                ispe(320, 240),
                bx(b"colr", b"prof\0\0\0\0"),
            ],
            associations: vec![(5, vec![1, 3]), (6, vec![2])],
            data: vec![
                (1, vec![1; 10]),
                (2, vec![2; 10]),
                (3, vec![3; 10]),
                (4, vec![4; 10]),
                (6, vec![6; 5]),
                (7, vec![7; 12]),
            ],
            grid: Some((5, 2, 2, 1024, 768)),
            overlong: None,
        }
    }

    /// One coded image and its Exif: nothing besides the primary.
    fn single() -> File {
        File {
            items: vec![(1, *b"hvc1"), (2, *b"Exif")],
            primary: 1,
            refs: vec![(*b"cdsc", 2, vec![1])],
            properties: vec![ispe(64, 48)],
            associations: vec![(1, vec![1])],
            data: vec![(1, vec![1; 20]), (2, vec![2; 8])],
            grid: None,
            overlong: None,
        }
    }

    fn assess(bytes: Vec<u8>) -> Evidence {
        let a = Asset::from_bytes(bytes, None).unwrap();
        assert!(HeifItems.supports(&a), "{}", a.mime);
        HeifItems.assess(&a).unwrap()
    }

    #[test]
    fn a_camera_file_is_present_for_its_thumbnail_and_describes_the_grid() {
        let ev = assess(camera().bytes());
        assert_eq!(ev.status, Status::Present, "{}", ev.rationale);
        let d = &ev.details;
        assert_eq!(d["major_brand"], "heic");
        assert_eq!(d["items"], 7);
        assert_eq!(d["primary"]["type"], "grid");
        assert_eq!(d["primary"]["width"], 1024);
        assert_eq!(d["primary"]["grid"]["rows"], 2);
        assert_eq!(d["primary"]["tiles"], 4);
        assert_eq!(d["primary"]["tile_type"], "hvc1");
        assert_eq!(d["primary"]["colour"][0], "prof");
        assert_eq!(d["thumbnails"][0]["width"], 320);
        assert_eq!(d["thumbnails"][0]["bytes"], 5);
        assert_eq!(d["auxiliary"].as_array().unwrap().len(), 0);
        // The tiles are parts of the primary image, not pictures of their own.
        assert_eq!(d["other_images"].as_array().unwrap().len(), 0);
        assert_eq!(d["exif_items"], 1);
        assert_eq!(d["problems"].as_array().unwrap().len(), 0);
        for said in [
            "the primary image (1024×768, a grid of 2×2 `hvc1` tiles)",
            "1 thumbnail (320×240)",
            "holds every item the directory lists (7 items)",
            "Nothing is decoded",
            "unsigned",
        ] {
            assert!(ev.rationale.contains(said), "{said}: {}", ev.rationale);
        }
    }

    #[test]
    fn one_image_and_its_metadata_is_absent_and_says_what_was_not_looked_at() {
        let ev = assess(single().bytes());
        assert_eq!(ev.status, Status::Absent, "{}", ev.rationale);
        assert_eq!(ev.details["primary"]["type"], "hvc1");
        assert_eq!(ev.details["primary"]["grid"], serde_json::Value::Null);
        for said in [
            "the primary image (64×48, one `hvc1` item)",
            "no thumbnail, no auxiliary image",
            "Bytes the directory does not list are not looked at",
            "not a statement that the file contains no other picture",
        ] {
            assert!(ev.rationale.contains(said), "{said}: {}", ev.rationale);
        }
    }

    #[test]
    fn an_auxiliary_image_is_named_by_the_type_it_gives_itself() {
        let mut f = single();
        f.items.push((3, *b"hvc1"));
        f.refs.push((*b"auxl", 3, vec![1]));
        let mut aux = b"urn:example:aux:gainmap\0".to_vec();
        aux.extend_from_slice(&[0; 2]);
        f.properties.push(full(b"auxC", 0, &aux));
        f.associations.push((3, vec![2]));
        f.data.push((3, vec![3; 9]));
        let ev = assess(f.bytes());
        assert_eq!(ev.status, Status::Present, "{}", ev.rationale);
        assert_eq!(
            ev.details["auxiliary"][0]["aux_type"],
            "urn:example:aux:gainmap"
        );
        // Quoted as written; this source gives the type no name of its own.
        assert!(
            ev.rationale
                .contains("1 auxiliary image (`urn:example:aux:gainmap`)"),
            "{}",
            ev.rationale
        );
    }

    #[test]
    fn a_picture_that_nothing_refers_to_is_a_further_image() {
        let mut f = single();
        f.items.push((3, *b"jpeg"));
        f.data.push((3, vec![3; 30]));
        let ev = assess(f.bytes());
        assert_eq!(ev.status, Status::Present, "{}", ev.rationale);
        assert_eq!(ev.details["other_images"][0]["type"], "jpeg");
        assert!(ev.rationale.contains("1 further image"), "{}", ev.rationale);
    }

    #[test]
    fn a_directory_the_file_does_not_bear_out_is_inconclusive_and_says_where() {
        // The last item is said to run past the end of the file.
        let mut f = camera();
        f.overlong = Some((7, 6));
        let ev = assess(f.bytes());
        assert_eq!(ev.status, Status::Inconclusive, "{}", ev.rationale);
        assert!(
            ev.rationale
                .contains("item 7 (`Exif`) is placed outside the file"),
            "{}",
            ev.rationale
        );
        assert_eq!(ev.details["problems"].as_array().unwrap().len(), 1);

        // A file cut short loses the end of a box, and the directory cannot be
        // walked at all.
        let whole = camera().bytes();
        let ev = assess(whole[..whole.len() - 6].to_vec());
        assert_eq!(ev.status, Status::Inconclusive, "{}", ev.rationale);
        assert_eq!(ev.details["directory"], false);
        assert!(
            ev.rationale.contains("could not be read"),
            "{}",
            ev.rationale
        );

        // A reference to an item that is not listed.
        let mut f = camera();
        f.refs.push((*b"auxl", 9, vec![5]));
        let ev = assess(f.bytes());
        assert_eq!(ev.status, Status::Inconclusive, "{}", ev.rationale);
        assert!(
            ev.rationale
                .contains("a reference of type `auxl` names item 9, which is not listed"),
            "{}",
            ev.rationale
        );

        // A grid of four cells with three tiles.
        let mut f = camera();
        f.refs[0].2 = vec![1, 2, 3];
        let ev = assess(f.bytes());
        assert_eq!(ev.status, Status::Inconclusive, "{}", ev.rationale);
        assert!(
            ev.rationale.contains("a grid of 2×2 and has 3 tiles"),
            "{}",
            ev.rationale
        );
        // A contradiction, stated as one.
        assert!(
            ev.rationale.contains("does not say how it came to be so"),
            "{}",
            ev.rationale
        );

        // The primary item is not among the items.
        let mut f = single();
        f.primary = 4;
        let ev = assess(f.bytes());
        assert_eq!(ev.status, Status::Inconclusive, "{}", ev.rationale);
        assert!(
            ev.rationale.contains("the primary item (4)"),
            "{}",
            ev.rationale
        );

        // A coded picture with no place in the file.
        let mut f = single();
        f.items.push((3, *b"hvc1"));
        let ev = assess(f.bytes());
        assert_eq!(ev.status, Status::Inconclusive, "{}", ev.rationale);
        assert!(
            ev.rationale.contains("item 3 (`hvc1`) has no location"),
            "{}",
            ev.rationale
        );
    }

    #[test]
    fn an_avif_is_read_like_any_other_heif() {
        // The same container under the `avif` brand: recognised on loading and read.
        let mut f = single().bytes();
        f[8..12].copy_from_slice(b"avif");
        let ev = assess(f);
        assert_eq!(ev.status, Status::Absent, "{}", ev.rationale);
        assert_eq!(ev.details["major_brand"], "avif");
    }

    #[test]
    fn loading_and_the_reader_agree_on_which_brands_are_heif() {
        // Two crates each keep the list (the one that loads a file cannot depend on
        // the one that reads HEIF). A file only reaches this source when both say
        // yes, so they are held to the same answer here, brand by brand, as the major
        // brand and as a compatible one.
        let ftyp = |major: &[u8; 4], compatible: &[u8; 4]| {
            let mut v = 20u32.to_be_bytes().to_vec();
            v.extend_from_slice(b"ftyp");
            v.extend_from_slice(major);
            v.extend_from_slice(&[0; 4]);
            v.extend_from_slice(compatible);
            v
        };
        let loaded_as_heif =
            |bytes: Vec<u8>| Asset::from_bytes(bytes, None).is_ok_and(|a| a.mime == "image/heif");
        for brand in [
            b"heic", b"heix", b"mif1", b"mif2", b"avif", b"MiHE", b"avis", b"mif3", b"msf1",
            b"heim", b"isom", b"mp42", b"qt  ",
        ] {
            for bytes in [ftyp(brand, b"isom"), ftyp(b"isom", brand)] {
                assert_eq!(
                    loaded_as_heif(bytes.clone()),
                    heif::is_heif(&bytes),
                    "{}",
                    String::from_utf8_lossy(brand)
                );
            }
        }
    }

    #[test]
    fn a_file_without_a_directory_is_inconclusive() {
        let ev = assess(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic".to_vec());
        assert_eq!(ev.status, Status::Inconclusive);
        assert_eq!(ev.details["directory"], false);
        assert!(ev.rationale.contains("no `meta` box"), "{}", ev.rationale);
    }

    #[test]
    fn never_panics_on_any_prefix_or_single_byte_change() {
        // Every box this source reads is in the camera file: references, properties,
        // locations in the file and in `idat`, a grid.
        let f = camera().bytes();
        let run = |bytes: Vec<u8>| {
            if let Ok(a) = Asset::from_bytes(bytes, None) {
                if HeifItems.supports(&a) {
                    let _ = HeifItems.assess(&a).unwrap();
                }
            }
        };
        for n in 0..f.len() {
            run(f[..n].to_vec());
        }
        for i in 0..f.len() {
            for v in [0x00, 0x01, 0x7F, 0xFF] {
                let mut g = f.clone();
                g[i] = v;
                run(g);
            }
        }
    }

    #[test]
    fn only_heif_is_looked_at() {
        let jpeg = crate::embedded::testutil::jpeg(None, None, &[]);
        let a = Asset::from_bytes(jpeg, None).unwrap();
        assert!(!HeifItems.supports(&a));
    }
}
