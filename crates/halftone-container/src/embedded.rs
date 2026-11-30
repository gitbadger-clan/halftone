//! The metadata a file carries in its own fields, read once for the sources that
//! list such fields (`rights_statements`, `embedded_identifiers`, `vendor_ai_flag`):
//!
//! - XMP, from the same packets `marking_metadata` reads ([`crate::marking::packets`]);
//! - EXIF, through `kamadak-exif` (JPEG, PNG `eXIf`, WebP, HEIF);
//! - IPTC IIM record 2, from the Photoshop image-resource block of a JPEG or from a
//!   raw IPTC profile in a PNG text chunk ([`crate::pngtext`]);
//! - PNG text chunks (`tEXt`, `zTXt`, `iTXt`), compressed or not;
//! - the embedded ICC colour profile's header and description ([`crate::icc`]; JPEG,
//!   PNG, WebP).
//!
//! Reading only: nothing here judges a value. Every value is returned as written,
//! trimmed and bounded. Not read, and the sources say so: EXIF MakerNotes other than
//! the listed fields of Apple's ([`crate::apple_makernote`]), values
//! inside a C2PA manifest, and XMP or IIM in containers that keep them somewhere this
//! module does not look. A compressed PNG text chunk that cannot be inflated is
//! named in [`Embedded::png_text_unread`], so "not found" is not taken for "not
//! there".

use std::io::Cursor;

use exif::{In, Tag};
use halftone_core::Asset;

use crate::marking::{Form, find_property, packets, prefix_bound, xmp_text};

/// Longest value kept, in characters. A longer one is cut and ends in `…`.
pub const MAX_VALUE: usize = 256;

/// One XMP property occurrence with the namespace its prefix is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmpValue {
    /// Prefix as written.
    pub prefix: String,
    /// Namespace URI the prefix is bound to in the packet, when declared.
    pub namespace: Option<String>,
    /// The value, trimmed and bounded.
    pub value: String,
    /// Where the value sat.
    pub form: Form,
}

/// Everything read from one asset.
#[derive(Default)]
pub struct Embedded {
    /// XMP packets as text, in file order.
    pub xmp: Vec<String>,
    /// JPEG only: ExtendedXMP was present but could not be fully reassembled.
    pub xmp_extended_incomplete: bool,
    /// HEIF only: XMP items whose bytes could not be read.
    pub xmp_items_unreadable: Vec<String>,
    /// A C2PA manifest container is present (not read here).
    pub manifest_container_present: bool,
    /// EXIF was found and parsed (possibly partially).
    pub has_exif: bool,
    exif: Option<exif::Exif>,
    /// IIM record-2 datasets: (dataset number, text), in file order.
    pub iim: Vec<(u8, String)>,
    /// PNG text chunks: (keyword, text), in file order. Without the XMP packet and
    /// the raw IPTC profile, which are read as what they hold.
    pub png_text: Vec<(String, String)>,
    /// Keywords of compressed PNG text chunks that could not be inflated.
    pub png_text_unread: Vec<String>,
    /// The embedded ICC colour profile: read, absent, or there and unreadable.
    pub icc: crate::icc::Found,
}

impl std::fmt::Debug for Embedded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Embedded")
            .field("xmp_packets", &self.xmp.len())
            .field("has_exif", &self.has_exif)
            .field("iim", &self.iim)
            .field("png_text", &self.png_text)
            .field("icc", &self.icc.state())
            .finish_non_exhaustive()
    }
}

/// Trim, collapse inner whitespace runs, and bound a value.
pub fn tidy(s: &str) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > MAX_VALUE {
        let mut cut: String = t.chars().take(MAX_VALUE).collect();
        cut.push('…');
        cut
    } else {
        t
    }
}

/// Decode the XML character references in an XMP value: the five named entities
/// and numeric references (`&#34;`, `&#x22;`). Anything else is left as written.
pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "quot" => Some('"'),
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "apos" => Some('\''),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .map(|h| u32::from_str_radix(h, 16))
                    .or_else(|| name.strip_prefix('#').map(str::parse::<u32>))
                    .and_then(Result::ok)
                    .and_then(char::from_u32),
            };
            c.map(|c| (c, end + 1))
        });
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A value that stands for "nothing": what cameras and tools write into a field they
/// have no value for. Such a value identifies nobody and is not listed.
pub fn is_placeholder(v: &str) -> bool {
    let t = v.trim().to_ascii_lowercase();
    t.is_empty()
        || matches!(
            t.as_str(),
            "n/a" | "na" | "none" | "unknown" | "null" | "-" | "--"
        )
        || t.chars().all(|c| c == '0')
}

/// The namespace URI bound to `prefix` in an XMP packet (`xmlns:prefix="…"`).
pub fn namespace_of(text: &str, prefix: &str) -> Option<String> {
    let key = format!("xmlns:{prefix}=");
    let at = text.find(&key)? + key.len();
    let rest = &text[at..];
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let end = rest[1..].find(quote)?;
    Some(rest[1..1 + end].to_string())
}

impl Embedded {
    /// Read an asset. `Err` only when the container itself cannot be walked; a
    /// format this module does not know yields an empty result.
    pub fn read(a: &Asset) -> Result<Self, String> {
        let mut e = Embedded::default();
        if matches!(
            a.mime.as_str(),
            "image/jpeg" | "image/png" | "image/webp" | "image/heif"
        ) {
            let (pk, scan) = packets(&a.mime, &a.bytes)?;
            e.xmp = pk.iter().map(|p| xmp_text(p)).collect();
            e.xmp_extended_incomplete = scan.xmp_extended_incomplete;
            e.xmp_items_unreadable = scan.xmp_items_unreadable;
            e.manifest_container_present = scan.manifest_container_present;
        }
        let mut reader = exif::Reader::new();
        reader.continue_on_error(true);
        e.exif = match reader.read_from_container(&mut Cursor::new(a.bytes.as_slice())) {
            Ok(x) => Some(x),
            Err(exif::Error::PartialResult(pr)) => Some(pr.into_inner().0),
            Err(_) => None,
        };
        e.has_exif = e.exif.is_some();
        match a.mime.as_str() {
            "image/jpeg" => {
                if let Ok(m) = halftone_formats::jpeg::metadata(&a.bytes) {
                    // A later block with IIM replaces an earlier one.
                    for irb in &m.photoshop_irb {
                        if let Some(sets) = irb_iim(irb) {
                            e.iim = sets;
                        }
                    }
                }
            }
            "image/png" => {
                let text = png_text(&a.bytes);
                e.png_text = text.text;
                e.png_text_unread = text.unread;
                if let Some(sets) = text.iim {
                    e.iim = sets;
                }
            }
            _ => {}
        }
        e.icc = crate::icc::read(a);
        Ok(e)
    }

    /// True when some XMP could not be read completely, so "not found" is not
    /// "not there".
    pub fn xmp_incomplete(&self) -> bool {
        self.xmp_extended_incomplete || !self.xmp_items_unreadable.is_empty()
    }

    /// What was there and could not be read, as a phrase for a rationale ("some XMP
    /// and a compressed text chunk"), with `also` for what only the calling source
    /// reads. `None` when everything was read: only then is "not found" a finding.
    pub fn unread(&self, also: Option<&str>) -> Option<String> {
        let mut parts = Vec::new();
        if self.xmp_incomplete() {
            parts.push("some XMP");
        }
        if !self.png_text_unread.is_empty() {
            parts.push("a compressed text chunk");
        }
        parts.extend(also);
        match parts.as_slice() {
            [] => None,
            [one] => Some((*one).to_string()),
            [first @ .., last] => Some(format!("{} and {last}", first.join(", "))),
        }
    }

    /// Every occurrence of the XMP property `name` whose prefix is bound to `ns`, or
    /// is the conventional `prefix` when the packet binds it to nothing else known.
    /// `nested` reads values held in child elements (language alternatives, bags).
    pub fn xmp_values(&self, ns: &str, prefix: &str, name: &str, nested: bool) -> Vec<XmpValue> {
        let mut out = Vec::new();
        for text in &self.xmp {
            for v in find_property(text, name, nested) {
                if prefix_bound(text, &v.prefix, ns) || v.prefix == prefix {
                    out.push(XmpValue {
                        namespace: namespace_of(text, &v.prefix),
                        prefix: v.prefix,
                        value: tidy(&unescape(&v.raw)),
                        form: v.form,
                    });
                }
            }
        }
        out
    }

    /// Every occurrence of the XMP property `name` under any prefix.
    pub fn xmp_any(&self, name: &str) -> Vec<XmpValue> {
        let mut out = Vec::new();
        for text in &self.xmp {
            for v in find_property(text, name, false) {
                out.push(XmpValue {
                    namespace: namespace_of(text, &v.prefix),
                    prefix: v.prefix,
                    value: tidy(&unescape(&v.raw)),
                    form: v.form,
                });
            }
        }
        out
    }

    /// The non-empty parts of an EXIF text field of the primary image. An ASCII field
    /// can hold several NUL-separated strings (the copyright tag: photographer, then
    /// editor) and cameras pad with empty ones; those are dropped.
    pub fn exif_parts(&self, tag: Tag) -> Vec<String> {
        let Some(f) = self
            .exif
            .as_ref()
            .and_then(|x| x.get_field(tag, In::PRIMARY))
        else {
            return Vec::new();
        };
        let parts: Vec<String> = match &f.value {
            exif::Value::Ascii(parts) => parts
                .iter()
                .map(|p| tidy(&String::from_utf8_lossy(p)))
                .collect(),
            _ => vec![tidy(f.display_value().to_string().trim().trim_matches('"'))],
        };
        parts.into_iter().filter(|p| !p.is_empty()).collect()
    }

    /// The listed fields of Apple's MakerNote ([`crate::apple_makernote`]). `None`
    /// when the EXIF block has no MakerNote or it is another maker's.
    pub fn apple_makernote(&self) -> Option<crate::apple_makernote::AppleMakerNote> {
        let f = self.exif.as_ref()?.get_field(Tag::MakerNote, In::PRIMARY)?;
        match &f.value {
            exif::Value::Undefined(bytes, _) => crate::apple_makernote::parse(bytes),
            _ => None,
        }
    }

    /// The whole numbers of an EXIF field of the primary image (a `SHORT`, `LONG` or
    /// `BYTE` field), in order; `None` when the field is absent or holds something
    /// else. Bounded: no field read this way has more than a handful of values.
    pub fn exif_numbers(&self, tag: Tag) -> Option<Vec<u32>> {
        const MOST: usize = 16;
        let f = self.exif.as_ref()?.get_field(tag, In::PRIMARY)?;
        let v: Vec<u32> = (0..MOST).map_while(|i| f.value.get_uint(i)).collect();
        (!v.is_empty()).then_some(v)
    }

    /// An EXIF text field of the primary image, its parts joined with `; `; `None`
    /// when absent or empty.
    pub fn exif_text(&self, tag: Tag) -> Option<String> {
        let parts = self.exif_parts(tag);
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    /// The GPS position EXIF states, as decimal degrees with the hemisphere letters
    /// (`47.37690 N, 8.54170 E`). `None` unless both coordinates are present and are
    /// numbers: cameras without a fix write the tags with zero denominators or all
    /// zeros, which is not a position.
    pub fn exif_gps(&self) -> Option<String> {
        let x = self.exif.as_ref()?;
        let degrees = |t: Tag| -> Option<f64> {
            match &x.get_field(t, In::PRIMARY)?.value {
                exif::Value::Rational(v) if v.len() >= 3 && v.iter().all(|r| r.denom != 0) => {
                    Some(v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0)
                }
                _ => None,
            }
            .filter(|d| d.is_finite())
        };
        let hemi = |t: Tag| -> String {
            match x.get_field(t, In::PRIMARY).map(|f| &f.value) {
                Some(exif::Value::Ascii(p)) => p
                    .first()
                    .and_then(|s| s.first())
                    .filter(|c| c.is_ascii_alphabetic())
                    .map(|c| format!(" {}", *c as char))
                    .unwrap_or_default(),
                _ => String::new(),
            }
        };
        let (lat, lon) = (degrees(Tag::GPSLatitude)?, degrees(Tag::GPSLongitude)?);
        if lat == 0.0 && lon == 0.0 {
            return None;
        }
        Some(format!(
            "{lat:.5}{}, {lon:.5}{}",
            hemi(Tag::GPSLatitudeRef),
            hemi(Tag::GPSLongitudeRef)
        ))
    }

    /// Every non-empty value of IIM dataset `2:<dataset>`, in file order.
    pub fn iim_values(&self, dataset: u8) -> Vec<String> {
        self.iim
            .iter()
            .filter(|(d, v)| *d == dataset && !v.is_empty())
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// Every non-empty PNG text chunk with this keyword (ASCII case-insensitive).
    pub fn png_values(&self, keyword: &str) -> Vec<String> {
        self.png_text
            .iter()
            .filter(|(k, v)| k.eq_ignore_ascii_case(keyword) && !v.is_empty())
            .map(|(_, v)| v.clone())
            .collect()
    }
}

/// The listing behind `ht inspect --metadata`: every field the listing sources found
/// (`rights_statements`, `embedded_identifiers`, `vendor_ai_flag`,
/// `data_mining_reservation`), one per line with its value as written. Identifier
/// values and free-text rights values are masked unless the sources ran revealed. Reads the sources' `details`;
/// adds no judgement. Empty when none of them ran.
pub fn render_listing(evidence: &[halftone_core::Evidence]) -> String {
    let details = |name: &str| {
        evidence
            .iter()
            .find(|e| e.source.name == name)
            .map(|e| &e.details)
    };
    let text = |v: &serde_json::Value, key: &str| v[key].as_str().unwrap_or("").to_string();
    let mut sections: Vec<(&str, Vec<(String, String)>)> = Vec::new();
    let mut ran = false;
    let mut section = |title: &'static str,
                       source: &str,
                       list: &str,
                       row: &dyn Fn(&serde_json::Value) -> (String, String)| {
        if let Some(d) = details(source) {
            ran = true;
            let rows: Vec<(String, String)> =
                d[list].as_array().into_iter().flatten().map(row).collect();
            if !rows.is_empty() {
                sections.push((title, rows));
            }
        }
    };
    // A value as listed: itself, or its length when the source masked it.
    let cell = |v: &serde_json::Value| match v["value"].as_str() {
        Some(x) => x.to_string(),
        None => match v["length"].as_u64().unwrap_or(0) {
            1 => "[masked, 1 character]".to_string(),
            n => format!("[masked, {n} characters]"),
        },
    };
    section(
        "rights statements",
        "rights_statements",
        "statements",
        &|s| (text(s, "field"), cell(s)),
    );
    section("identifiers", "embedded_identifiers", "identifiers", &|i| {
        (
            format!(
                "{} ({})",
                text(i, "field"),
                text(i, "kind").replace('_', " ")
            ),
            cell(i),
        )
    });
    section("vendor AI flags", "vendor_ai_flag", "flags", &|f| {
        (
            format!("{}:{}", text(f, "prefix"), text(f, "field")),
            text(f, "value"),
        )
    });
    section("data mining", "data_mining_reservation", "values", &|v| {
        (format!("{}:DataMining", text(v, "prefix")), text(v, "code"))
    });
    if !ran {
        return String::new();
    }
    let mut out = String::from("  metadata fields (as written; unsigned)\n");
    if sections.is_empty() {
        out.push_str("    none of the listed fields is present\n");
    }
    for (title, rows) in sections {
        out.push_str(&format!("    {title}\n"));
        let width = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
        for (field, value) in rows {
            out.push_str(&format!("      {field:<width$}  {value}\n"));
        }
    }
    out
}

/// IIM text: UTF-8 when valid, otherwise Latin-1, the two encodings writers use.
fn iim_text(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => tidy(s),
        Err(_) => tidy(&b.iter().map(|&c| c as char).collect::<String>()),
    }
}

/// Record-2 datasets from a Photoshop image-resource block (resource `0x0404`).
/// `None` when the block holds no IIM resource.
fn irb_iim(b: &[u8]) -> Option<Vec<(u8, String)>> {
    let mut i = 0;
    while i + 12 <= b.len() {
        if &b[i..i + 4] != b"8BIM" {
            return None;
        }
        let id = u16::from_be_bytes([b[i + 4], b[i + 5]]);
        // Pascal-string name, padded to an even length including its length byte.
        let name_len = b[i + 6] as usize;
        let mut p = i + 7 + name_len;
        if (1 + name_len) % 2 == 1 {
            p += 1;
        }
        let size = u32::from_be_bytes(b.get(p..p + 4)?.try_into().ok()?) as usize;
        let start = p + 4;
        let end = start.checked_add(size).filter(|&e| e <= b.len())?;
        if id == 0x0404 {
            return Some(iim_datasets(&b[start..end]));
        }
        i = end + (size % 2);
    }
    None
}

/// Decode IIM datasets `0x1C record dataset size(u16) data`; record 2 only, extended
/// sizes end the walk.
fn iim_datasets(b: &[u8]) -> Vec<(u8, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 5 <= b.len() && b[i] == 0x1C {
        let (record, dataset) = (b[i + 1], b[i + 2]);
        let size = u16::from_be_bytes([b[i + 3], b[i + 4]]);
        if size & 0x8000 != 0 {
            break;
        }
        let start = i + 5;
        let end = start + size as usize;
        if end > b.len() {
            break;
        }
        if record == 2 {
            out.push((dataset, iim_text(&b[start..end])));
        }
        i = end;
    }
    out
}

/// What a PNG's text chunks hold for this module.
#[derive(Default)]
struct PngText {
    /// (keyword, text) of ordinary text chunks, in file order.
    text: Vec<(String, String)>,
    /// IIM datasets from the first raw IPTC profile that holds any.
    iim: Option<Vec<(u8, String)>>,
    /// Keywords of chunks that could not be inflated.
    unread: Vec<String>,
}

/// Read every text chunk ([`crate::pngtext`]). The XMP packet is left to
/// [`crate::marking::packets`]; a raw IPTC profile becomes IIM datasets; anything
/// malformed is skipped.
fn png_text(b: &[u8]) -> PngText {
    use crate::pngtext;
    let mut out = PngText::default();
    for chunk in pngtext::chunks(b) {
        if chunk.keyword == pngtext::XMP_KEYWORD {
            continue;
        }
        let Ok(bytes) = &chunk.text else {
            out.unread.push(chunk.keyword);
            continue;
        };
        if pngtext::IPTC_PROFILE_KEYWORDS.contains(&chunk.keyword.as_str()) {
            let sets = pngtext::raw_profile(bytes).and_then(|profile| {
                if profile.starts_with(b"8BIM") {
                    irb_iim(&profile)
                } else if profile.first() == Some(&0x1C) {
                    Some(iim_datasets(&profile))
                } else {
                    None
                }
            });
            // The first profile that holds IIM is the one read (ExifTool's `IPTC`
            // group; it reports a second as `IPTC2`).
            if out.iim.is_none() {
                out.iim = sets;
            }
            continue;
        }
        out.text.push((chunk.keyword, iim_text(bytes)));
    }
    out
}

#[cfg(test)]
pub(crate) mod testutil {
    //! Builders for the sources' tests: a JPEG with chosen XMP, EXIF text fields and
    //! IIM datasets; a PNG with text chunks.

    use crate::jpeg::testutil::synth_jpeg;

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut s = vec![0xFF, marker];
        s.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        s.extend_from_slice(payload);
        s
    }

    /// A little-endian EXIF block with ASCII tags in IFD0 (`ifd0`) and in the Exif
    /// sub-IFD (`sub`).
    pub fn exif(ifd0: &[(u16, &str)], sub: &[(u16, &str)]) -> Vec<u8> {
        exif_with(ifd0, sub, &[])
    }

    /// As [`exif`], with byte-string (`UNDEFINED`) tags in the Exif sub-IFD as well:
    /// a MakerNote is one (`0x927C`).
    pub fn exif_with(ifd0: &[(u16, &str)], sub: &[(u16, &str)], blobs: &[(u16, &[u8])]) -> Vec<u8> {
        let raw = blobs
            .iter()
            .map(|(t, d)| (*t, 7u16, d.len() as u32, d.to_vec()))
            .collect();
        exif_raw(ifd0, sub, raw)
    }

    /// An EXIF block whose Exif sub-IFD holds the given `SHORT` tags and nothing
    /// else: `CompositeImage` (`0xA460`) is one.
    pub fn exif_numbers(shorts: &[(u16, &[u16])]) -> Vec<u8> {
        let raw = shorts
            .iter()
            .map(|(t, v)| {
                let data = v.iter().flat_map(|n| n.to_le_bytes()).collect();
                (*t, 3u16, v.len() as u32, data)
            })
            .collect();
        exif_raw(&[], &[], raw)
    }

    /// The builder behind the three above: ASCII tags, plus entries for the Exif
    /// sub-IFD given whole as (tag, type, count, little-endian data).
    fn exif_raw(
        ifd0: &[(u16, &str)],
        sub: &[(u16, &str)],
        raw: Vec<(u16, u16, u32, Vec<u8>)>,
    ) -> Vec<u8> {
        fn ifd(entries: &[(u16, u16, u32, Vec<u8>)], at: u32, next: u32) -> Vec<u8> {
            // entries: (tag, type, count, data). Data over 4 bytes goes after the IFD.
            let mut dir = (entries.len() as u16).to_le_bytes().to_vec();
            let mut extra: Vec<u8> = Vec::new();
            let data_at = at + 2 + 12 * entries.len() as u32 + 4;
            for (tag, ty, count, data) in entries {
                dir.extend_from_slice(&tag.to_le_bytes());
                dir.extend_from_slice(&ty.to_le_bytes());
                dir.extend_from_slice(&count.to_le_bytes());
                if data.len() <= 4 {
                    let mut v = data.clone();
                    v.resize(4, 0);
                    dir.extend_from_slice(&v);
                } else {
                    dir.extend_from_slice(&(data_at + extra.len() as u32).to_le_bytes());
                    extra.extend_from_slice(data);
                    if extra.len() % 2 == 1 {
                        extra.push(0);
                    }
                }
            }
            dir.extend_from_slice(&next.to_le_bytes());
            dir.extend(extra);
            dir
        }
        let ascii = |list: &[(u16, &str)]| -> Vec<(u16, u16, u32, Vec<u8>)> {
            list.iter()
                .map(|(t, s)| {
                    let mut d = s.as_bytes().to_vec();
                    d.push(0);
                    (*t, 2u16, d.len() as u32, d)
                })
                .collect()
        };
        let mut e0 = ascii(ifd0);
        let mut sub_entries = ascii(sub);
        sub_entries.extend(raw);
        sub_entries.sort_by_key(|e| e.0);
        // Size IFD0 first with a placeholder pointer to learn where the sub-IFD goes.
        if !sub_entries.is_empty() {
            e0.push((0x8769, 4, 1, 0u32.to_le_bytes().to_vec()));
        }
        e0.sort_by_key(|e| e.0);
        let first = ifd(&e0, 8, 0);
        let sub_at = 8 + first.len() as u32;
        if let Some(p) = e0.iter_mut().find(|e| e.0 == 0x8769) {
            p.3 = sub_at.to_le_bytes().to_vec();
        }
        let mut tiff = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        tiff.extend(ifd(&e0, 8, 0));
        if !sub_entries.is_empty() {
            tiff.extend(ifd(&sub_entries, sub_at, 0));
        }
        let mut out = b"Exif\0\0".to_vec();
        out.extend(tiff);
        out
    }

    /// A JPEG carrying the given XMP packet, EXIF block and IIM record-2 datasets.
    pub fn jpeg(xmp: Option<&str>, exif: Option<&[u8]>, iim: &[(u8, &[u8])]) -> Vec<u8> {
        let base = synth_jpeg([1; 64]);
        let mut v = vec![0xFF, 0xD8];
        if let Some(e) = exif {
            v.extend(segment(0xE1, e));
        }
        if let Some(x) = xmp {
            let mut p = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
            p.extend_from_slice(x.as_bytes());
            v.extend(segment(0xE1, &p));
        }
        if !iim.is_empty() {
            let mut sets = Vec::new();
            for (ds, val) in iim {
                sets.extend_from_slice(&[0x1C, 2, *ds]);
                sets.extend_from_slice(&(val.len() as u16).to_be_bytes());
                sets.extend_from_slice(val);
            }
            let mut irb = b"Photoshop 3.0\08BIM\x04\x04\0\0".to_vec();
            irb.extend_from_slice(&(sets.len() as u32).to_be_bytes());
            irb.extend_from_slice(&sets);
            if sets.len() % 2 == 1 {
                irb.push(0);
            }
            v.extend(segment(0xED, &irb));
        }
        v.extend_from_slice(&base[2..]);
        v
    }

    /// An XMP packet with the given namespace declarations and property lines.
    pub fn packet(xmlns: &str, properties: &str) -> String {
        format!(
            "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF \
             xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
             <rdf:Description rdf:about='' {xmlns}>{properties}</rdf:Description>\
             </rdf:RDF></x:xmpmeta>"
        )
    }

    /// A PNG with the given `tEXt` chunks.
    pub fn png(text: &[(&str, &str)]) -> Vec<u8> {
        fn chunk(ty: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut v = (data.len() as u32).to_be_bytes().to_vec();
            v.extend_from_slice(ty);
            v.extend_from_slice(data);
            v.extend_from_slice(&[0; 4]);
            v
        }
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        out.extend(chunk(b"IHDR", &[0; 13]));
        for (k, v) in text {
            let mut d = k.as_bytes().to_vec();
            d.push(0);
            d.extend_from_slice(v.as_bytes());
            out.extend(chunk(b"tEXt", &d));
        }
        out.extend(chunk(b"IEND", &[]));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    fn read(bytes: Vec<u8>) -> Embedded {
        Embedded::read(&Asset::from_bytes(bytes, None).unwrap()).unwrap()
    }

    #[test]
    fn reads_all_four_places() {
        let x = packet(
            "xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:q='http://ns.adobe.com/photoshop/1.0/'",
            "<dc:rights><rdf:Alt><rdf:li xml:lang='x-default'>(c)  A.  Person</rdf:li></rdf:Alt></dc:rights>\
             <q:Credit>Agency</q:Credit>",
        );
        let e = read(jpeg(
            Some(&x),
            Some(&exif(
                &[(0x013B, "A. Person"), (0x8298, "(c) A. Person")],
                &[(0xA431, "SN123")],
            )),
            &[
                (116, b"(c) A. Person"),
                (80, b"A. Person"),
                (80, b"B. Person"),
            ],
        ));
        let rights = e.xmp_values("http://purl.org/dc/elements/1.1/", "dc", "rights", true);
        assert_eq!(
            rights[0].value, "(c) A. Person",
            "language alternative, whitespace tidied"
        );
        assert_eq!(
            rights[0].namespace.as_deref(),
            Some("http://purl.org/dc/elements/1.1/")
        );
        // Found through the namespace although the prefix is not the usual one.
        let credit = e.xmp_values(
            "http://ns.adobe.com/photoshop/1.0/",
            "photoshop",
            "Credit",
            false,
        );
        assert_eq!(
            (credit[0].prefix.as_str(), credit[0].value.as_str()),
            ("q", "Agency")
        );
        assert_eq!(e.exif_text(Tag::Artist).as_deref(), Some("A. Person"));
        assert_eq!(
            e.exif_text(Tag::Copyright).as_deref(),
            Some("(c) A. Person")
        );
        assert_eq!(e.exif_text(Tag::BodySerialNumber).as_deref(), Some("SN123"));
        assert_eq!(e.exif_text(Tag::CameraOwnerName), None);
        assert_eq!(e.iim_values(116), ["(c) A. Person"]);
        assert_eq!(e.iim_values(80), ["A. Person", "B. Person"]);
        assert!(e.exif_gps().is_none());

        let p = read(png(&[
            ("Copyright", "(c) Someone"),
            ("Author", "Someone"),
            ("author", ""),
        ]));
        assert_eq!(p.png_values("copyright"), ["(c) Someone"]);
        assert_eq!(p.png_values("Author"), ["Someone"]);
    }

    #[test]
    fn values_are_bounded_and_latin1_iim_is_decoded() {
        let long = "x".repeat(MAX_VALUE + 50);
        let e = read(jpeg(
            None,
            None,
            &[(116, long.as_bytes()), (110, b"Caf\xE9 Press")],
        ));
        let v = &e.iim_values(116)[0];
        assert_eq!(v.chars().count(), MAX_VALUE + 1);
        assert!(v.ends_with('…'));
        assert_eq!(e.iim_values(110), ["Café Press"]);
    }

    #[test]
    fn the_listing_groups_fields_by_source_and_quotes_values() {
        use halftone_core::EvidenceSource;
        let x = packet(
            "xmlns:plus='http://ns.useplus.org/ldf/xmp/1.0/' xmlns:pdf='http://ns.adobe.com/pdf/1.3/' \
             xmlns:v='urn:vendor'",
            "<plus:DataMining>http://ns.useplus.org/ldf/vocab/DMI-PROHIBITED</plus:DataMining>\
             <pdf:Author>Some Person</pdf:Author><v:ContainsAiGeneratedContent>Yes</v:ContainsAiGeneratedContent>",
        );
        let a = Asset::from_bytes(
            jpeg(Some(&x), Some(&exif(&[(0x8298, "(c) Someone")], &[])), &[]),
            None,
        )
        .unwrap();
        let ev = vec![
            crate::rights::RightsStatements { reveal: true }
                .assess(&a)
                .unwrap(),
            crate::identifiers::EmbeddedIdentifiers { reveal: true }
                .assess(&a)
                .unwrap(),
            crate::vendor_ai::VendorAiFlag.assess(&a).unwrap(),
            crate::data_mining::DataMiningReservation { reveal: true }
                .assess(&a)
                .unwrap(),
        ];
        let out = render_listing(&ev);
        let expected = "  metadata fields (as written; unsigned)\n    rights statements\n      \
            exif:Copyright  (c) Someone\n    identifiers\n      pdf:Author (person)  Some Person\n    \
            vendor AI flags\n      v:ContainsAiGeneratedContent  Yes\n    data mining\n      \
            plus:DataMining  DMI-PROHIBITED\n";
        assert_eq!(out, expected);

        let masked = vec![
            crate::identifiers::EmbeddedIdentifiers::default()
                .assess(&a)
                .unwrap(),
        ];
        assert_eq!(
            render_listing(&masked),
            "  metadata fields (as written; unsigned)\n    identifiers\n      \
             pdf:Author (person)  [masked, 11 characters]\n"
        );

        let plain = Asset::from_bytes(jpeg(None, None, &[]), None).unwrap();
        let ev = vec![
            crate::rights::RightsStatements { reveal: true }
                .assess(&plain)
                .unwrap(),
        ];
        assert!(render_listing(&ev).contains("none of the listed fields is present"));
        assert_eq!(
            render_listing(&[]),
            "",
            "no listing source ran: say nothing"
        );
    }

    #[test]
    fn xml_character_references_are_decoded() {
        assert_eq!(
            unescape(
                "{&quot;doc&quot;:&quot;D1&quot;,&quot;n&quot;:1} &amp; &lt;b&gt; &apos;x&apos;"
            ),
            "{\"doc\":\"D1\",\"n\":1} & <b> 'x'"
        );
        assert_eq!(unescape("&#34;a&#x22; &#xe9;"), "\"a\" é");
        // Not a reference: left exactly as written.
        assert_eq!(
            unescape("AT&T &unknown; &; a & b &#zz;"),
            "AT&T &unknown; &; a & b &#zz;"
        );
        let x = packet(
            "xmlns:Attrib='http://ns.attribution.com/ads/1.0/'",
            "<Attrib:Data>{&quot;u&quot;:1}</Attrib:Data>",
        );
        let e = read(jpeg(Some(&x), None, &[]));
        let v = e.xmp_values(
            "http://ns.attribution.com/ads/1.0/",
            "Attrib",
            "Data",
            false,
        );
        assert_eq!(v[0].value, "{\"u\":1}");
    }

    #[test]
    fn padded_exif_text_and_placeholders() {
        // A serial number followed by NUL padding, as a GoPro writes it.
        let e = read(jpeg(
            None,
            Some(&exif(&[(0x8298, "A\0B\0\0")], &[(0xA431, "C322\0\0\0\0")])),
            &[],
        ));
        assert_eq!(e.exif_text(Tag::BodySerialNumber).as_deref(), Some("C322"));
        assert_eq!(e.exif_parts(Tag::Copyright), ["A", "B"]);
        assert_eq!(e.exif_text(Tag::Copyright).as_deref(), Some("A; B"));
        for v in ["N/A", "n/a", "Unknown", "0000000", "-", " "] {
            assert!(is_placeholder(v), "{v}");
        }
        for v in ["000023990c", "SN-0", "NA-1"] {
            assert!(!is_placeholder(v), "{v}");
        }
    }

    #[test]
    fn namespace_of_reads_either_quote() {
        let t = "<a xmlns:p='urn:one' xmlns:q=\"urn:two\">";
        assert_eq!(namespace_of(t, "p").as_deref(), Some("urn:one"));
        assert_eq!(namespace_of(t, "q").as_deref(), Some("urn:two"));
        assert_eq!(namespace_of(t, "r"), None);
    }

    #[test]
    fn hostile_input_never_panics() {
        let ok = jpeg(
            Some(&packet("", "<a:b>c</a:b>")),
            Some(&exif(&[(0x8298, "c")], &[(0xA430, "o")])),
            &[(116, b"c")],
        );
        for n in 0..ok.len() {
            if let Ok(a) = Asset::from_bytes(ok[..n].to_vec(), None) {
                let _ = Embedded::read(&a);
            }
        }
        let p = png(&[("Copyright", "c")]);
        for n in 0..p.len() {
            let _ = png_text(&p[..n]);
        }
        assert!(irb_iim(b"8BIM\x04\x04\xFF").is_none());
    }
}

#[cfg(test)]
mod png_profile_tests {
    use super::*;
    use crate::pngtext::testutil::{iim, irb, png, raw_profile_text, text, ztxt, ztxt_damaged};

    fn read(bytes: Vec<u8>) -> Embedded {
        Embedded::read(&Asset::from_bytes(bytes, None).unwrap()).unwrap()
    }

    fn profile(bytes: &[u8]) -> Vec<u8> {
        raw_profile_text("IPTC profile", bytes)
    }

    #[test]
    fn iim_is_read_from_a_png_raw_profile() {
        let sets = iim(&[
            (116, b"(c) A. Person"),
            (110, b"Agency"),
            (80, b"A. Person"),
        ]);
        // ExifTool's own layout: `zTXt`, a Photoshop image-resource block inside.
        let e = read(png(&[(
            b"zTXt",
            ztxt("Raw profile type iptc", &profile(&irb(&sets))),
        )]));
        assert_eq!(e.iim_values(116), ["(c) A. Person"]);
        assert_eq!(e.iim_values(110), ["Agency"]);
        assert_eq!(e.iim_values(80), ["A. Person"]);
        assert!(e.png_text_unread.is_empty());
        // The profile is not also listed as a text value under its keyword.
        assert!(e.png_values("Raw profile type iptc").is_empty());

        // Uncompressed, bare IIM, and under the other keyword ExifTool reads.
        for (keyword, body) in [
            ("Raw profile type iptc", sets.clone()),
            ("Raw profile type 8bim", irb(&sets)),
        ] {
            let e = read(png(&[(b"tEXt", text(keyword, &profile(&body)))]));
            assert_eq!(e.iim_values(110), ["Agency"], "{keyword}");
        }
    }

    #[test]
    fn png_profiles_are_read_as_exiftool_reads_them() {
        // Measured against ExifTool 13.64 (DIFFERENTIAL.md D-021).
        let one = iim(&[(110, b"First Agency")]);
        let two = iim(&[(110, b"Second Agency")]);
        // Two profiles: the first is the file's IPTC.
        let e = read(png(&[
            (b"zTXt", ztxt("Raw profile type iptc", &profile(&irb(&one)))),
            (b"zTXt", ztxt("Raw profile type iptc", &profile(&irb(&two)))),
        ]));
        assert_eq!(e.iim_values(110), ["First Agency"]);

        // A block that starts with the JPEG segment's `Photoshop 3.0` header is not read.
        let mut ps3 = b"Photoshop 3.0\0".to_vec();
        ps3.extend(irb(&one));
        let e = read(png(&[(
            b"zTXt",
            ztxt("Raw profile type iptc", &profile(&ps3)),
        )]));
        assert!(e.iim_values(110).is_empty());

        // A length line that does not match the data is not a reason to read nothing.
        let mut wrong = String::from_utf8(profile(&irb(&one))).unwrap();
        wrong = wrong.replacen(&format!("{:8}", irb(&one).len()), "       7", 1);
        let e = read(png(&[(
            b"tEXt",
            text("Raw profile type iptc", wrong.as_bytes()),
        )]));
        assert_eq!(e.iim_values(110), ["First Agency"]);

        // A character that is not a hex digit: nothing is read.
        let junk = String::from_utf8(profile(&irb(&one)))
            .unwrap()
            .replacen("38", "3g", 1);
        let e = read(png(&[(
            b"tEXt",
            text("Raw profile type iptc", junk.as_bytes()),
        )]));
        assert!(e.iim_values(110).is_empty());
    }

    #[test]
    fn compressed_text_values_are_read_and_unread_chunks_are_kept_apart() {
        let e = read(png(&[
            (b"zTXt", ztxt("Copyright", b"(c) Someone")),
            (
                b"zTXt",
                ztxt_damaged("Author", b"Someone Else, at some length"),
            ),
        ]));
        assert_eq!(e.png_values("Copyright"), ["(c) Someone"]);
        assert!(e.png_values("Author").is_empty());
        assert_eq!(e.png_text_unread, ["Author"]);
        assert_eq!(e.unread(None).as_deref(), Some("a compressed text chunk"));
        assert_eq!(
            e.unread(Some("the colour profile")).as_deref(),
            Some("a compressed text chunk and the colour profile")
        );

        let whole = read(png(&[(b"zTXt", ztxt("Copyright", b"(c) Someone"))]));
        assert_eq!(whole.unread(None), None);
        assert_eq!(
            whole.unread(Some("the colour profile")).as_deref(),
            Some("the colour profile")
        );
    }
}
