//! HEIF (ISO/IEC 23008-12) and AVIF metadata items: the brands in `ftyp`, the
//! item inventory in `meta` (`iinf`/`infe`), and the bytes of each XMP item, located
//! through `iloc` in the file or in `idat`. Also whether a top-level C2PA `uuid`
//! box is present, and ([`structure`]) the whole item directory: each item's
//! properties and place in the file, and the references between items. No pixel
//! decoding: HEVC and AV1 payloads are never touched.
//!
//! Reading only, bounds-checked, never panics. EXIF in HEIF is read by
//! `kamadak-exif` directly and is not duplicated here.

use crate::MAX_XMP_BYTES;
use serde::Serialize;

/// Extended type of the top-level `uuid` box that holds a C2PA manifest store in
/// ISO BMFF files (C2PA 2.x, BMFF embedding).
pub const C2PA_UUID: [u8; 16] = [
    0xD8, 0xFE, 0xC3, 0xD6, 0x1B, 0x0E, 0x48, 0x3C, 0x92, 0x97, 0x58, 0x28, 0x87, 0x7E, 0xC4, 0x81,
];
/// Boxes walked at most per container, so a file of empty boxes cannot spin.
const MAX_BOXES: usize = 4096;
/// Items read at most from `iinf` / `iloc`.
const MAX_ITEMS: usize = 65_536;
/// Extents read at most per item.
const MAX_EXTENTS: usize = 256;

/// One item from `iinf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    /// `item_ID`.
    pub id: u32,
    /// `item_type` (e.g. `hvc1`, `grid`, `Exif`, `mime`, `av01`); empty for `infe`
    /// versions 0 and 1, which have none.
    pub item_type: String,
    /// `content_type` of a `mime` item (`application/rdf+xml` for XMP).
    pub content_type: Option<String>,
    /// `item_name`, often empty.
    pub name: String,
}

/// What a HEIF file's metadata boxes hold, as read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HeifMetadata {
    /// `ftyp` major brand (e.g. `heic`, `mif1`, `avif`).
    pub major_brand: String,
    /// `ftyp` compatible brands, in order.
    pub compatible_brands: Vec<String>,
    /// A top-level `meta` box was found.
    pub has_meta: bool,
    /// `hdlr` handler type of `meta` (`pict` for still images).
    pub handler: Option<String>,
    /// `pitm` primary item ID.
    pub primary_item: Option<u32>,
    /// Every item `iinf` lists, in order.
    pub items: Vec<Item>,
    /// Bytes of each XMP item (`mime` with `application/rdf+xml`), in `iinf` order.
    pub xmp_packets: Vec<Vec<u8>>,
    /// XMP items listed in `iinf` whose bytes could not be read, with why.
    pub xmp_unreadable: Vec<String>,
    /// A top-level `uuid` box with [`C2PA_UUID`] is present.
    pub c2pa_uuid_box: bool,
}

/// One box: its type, the payload (after the header), and the payload's position
/// in the buffer the box was read from.
struct BoxRef<'a> {
    kind: [u8; 4],
    payload: &'a [u8],
    payload_at: usize,
}

/// The boxes of `b`, in order. `base` is `b`'s position in the file, so payload
/// positions come out absolute. A size of 0 runs to the end of `b`.
fn boxes(b: &[u8], base: usize) -> Result<Vec<BoxRef<'_>>, String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < b.len() {
        if out.len() >= MAX_BOXES {
            return Err(format!("more than {MAX_BOXES} boxes in one container"));
        }
        let hdr = b
            .get(i..i + 8)
            .ok_or_else(|| format!("truncated box header at {}", base + i))?;
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (head, size) = match size32 {
            0 => (8usize, (b.len() - i) as u64),
            1 => {
                let l = b
                    .get(i + 8..i + 16)
                    .ok_or_else(|| format!("truncated largesize at {}", base + i))?;
                (16, u64::from_be_bytes(l.try_into().unwrap_or([0; 8])))
            }
            n => (8, u64::from(n)),
        };
        let size = usize::try_from(size).map_err(|_| "box size overflows usize")?;
        if size < head || i.checked_add(size).is_none_or(|e| e > b.len()) {
            return Err(format!(
                "box '{}' at {} has size {size}, outside its container",
                fourcc(&kind),
                base + i
            ));
        }
        out.push(BoxRef {
            kind,
            payload: &b[i + head..i + size],
            payload_at: base + i + head,
        });
        i += size;
    }
    Ok(out)
}

fn fourcc(k: &[u8]) -> String {
    k.iter()
        .map(|&c| {
            if c.is_ascii_graphic() || c == b' ' {
                c as char
            } else {
                '?'
            }
        })
        .collect()
}

/// Big-endian cursor over a box payload.
struct Rd<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, at: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self
            .b
            .get(self.at..self.at.checked_add(n).ok_or("length overflow")?)
            .ok_or("box payload truncated")?;
        self.at += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32, String> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    /// An unsigned integer of 0, 4 or 8 bytes (the `iloc` field sizes).
    fn uint(&mut self, size: u8) -> Result<u64, String> {
        match size {
            0 => Ok(0),
            4 => self.u32().map(u64::from),
            8 => {
                let s = self.take(8)?;
                Ok(u64::from_be_bytes(s.try_into().unwrap_or([0; 8])))
            }
            n => Err(format!("iloc field size {n} (only 0, 4 and 8 are defined)")),
        }
    }
    /// A NUL-terminated UTF-8 string; a missing terminator ends at the payload's end.
    fn cstr(&mut self) -> String {
        let rest = self.b.get(self.at..).unwrap_or(&[]);
        let n = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        self.at += (n + 1).min(rest.len());
        String::from_utf8_lossy(&rest[..n]).into_owned()
    }
    /// Full-box header: (version, flags).
    fn full(&mut self) -> Result<(u8, u32), String> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0x00FF_FFFF))
    }
}

/// One extent from `iloc`, resolved against its construction method.
struct Extent {
    method: u8,
    offset: u64,
    length: u64,
}

/// Is this an ISO BMFF file whose brands say HEIF or AVIF (still image)? Cheap:
/// looks at `ftyp` only.
pub fn is_heif(file: &[u8]) -> bool {
    brands(file).is_some_and(|(major, compat)| {
        std::iter::once(major.as_str())
            .chain(compat.iter().map(String::as_str))
            .any(|b| matches!(b, "heic" | "heix" | "mif1" | "mif2" | "avif" | "MiHE"))
    })
}

/// `ftyp`'s major and compatible brands, when the file starts with one.
fn brands(file: &[u8]) -> Option<(String, Vec<String>)> {
    if file.get(4..8)? != b"ftyp" {
        return None;
    }
    let size = u32::from_be_bytes(file.get(..4)?.try_into().ok()?) as usize;
    let p = file.get(8..size)?;
    if p.len() < 8 {
        return None;
    }
    Some((
        fourcc(&p[..4]),
        p[8..].chunks_exact(4).map(fourcc).collect(),
    ))
}

/// Read the metadata items of a HEIF/AVIF file. `Err`: not ISO BMFF starting with
/// `ftyp`, or a box structure that cannot be walked. A file without `meta` is `Ok`
/// with `has_meta: false`. An XMP item whose bytes cannot be located is recorded
/// in `xmp_unreadable` instead of failing the whole read.
pub fn metadata(file: &[u8]) -> Result<HeifMetadata, String> {
    let top = boxes(file, 0)?;
    let ftyp = top
        .first()
        .filter(|b| &b.kind == b"ftyp" && b.payload.len() >= 8)
        .ok_or("not an ISO BMFF file (no ftyp box first)")?;
    let mut m = HeifMetadata {
        major_brand: fourcc(&ftyp.payload[..4]),
        compatible_brands: ftyp.payload[8..].chunks_exact(4).map(fourcc).collect(),
        ..HeifMetadata::default()
    };
    m.c2pa_uuid_box = top
        .iter()
        .any(|b| &b.kind == b"uuid" && b.payload.starts_with(&C2PA_UUID));

    let Some(meta) = top.iter().find(|b| &b.kind == b"meta") else {
        return Ok(m);
    };
    m.has_meta = true;
    // `meta` is a full box: version/flags, then children.
    let children_at = 4;
    let kids = boxes(
        meta.payload
            .get(children_at..)
            .ok_or("meta box truncated")?,
        meta.payload_at + children_at,
    )?;

    let mut locations: Vec<(u32, Vec<Extent>)> = Vec::new();
    let mut idat: Option<(&[u8], usize)> = None;
    for k in &kids {
        match &k.kind {
            b"hdlr" => {
                let mut r = Rd::new(k.payload);
                r.full()?;
                r.u32()?; // pre_defined
                m.handler = Some(fourcc(r.take(4)?));
            }
            b"pitm" => {
                let mut r = Rd::new(k.payload);
                let (v, _) = r.full()?;
                m.primary_item = Some(if v == 0 {
                    u32::from(r.u16()?)
                } else {
                    r.u32()?
                });
            }
            b"iinf" => m.items = parse_iinf(k)?,
            b"iloc" => locations = parse_iloc(k.payload)?,
            b"idat" => idat = Some((k.payload, k.payload_at)),
            _ => {}
        }
    }

    for item in &m.items {
        let is_xmp = item.item_type == "mime"
            && item
                .content_type
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("application/rdf+xml"));
        if !is_xmp {
            continue;
        }
        let Some((_, extents)) = locations.iter().find(|(id, _)| *id == item.id) else {
            m.xmp_unreadable
                .push(format!("XMP item {} has no iloc entry", item.id));
            continue;
        };
        match item_bytes(extents, file, idat.map(|i| i.0), MAX_XMP_BYTES) {
            Ok(b) => m.xmp_packets.push(b),
            Err(e) => m.xmp_unreadable.push(format!("XMP item {}: {e}", item.id)),
        }
    }
    Ok(m)
}

fn parse_iinf(k: &BoxRef<'_>) -> Result<Vec<Item>, String> {
    let mut r = Rd::new(k.payload);
    let (v, _) = r.full()?;
    let count = if v == 0 {
        u32::from(r.u16()?)
    } else {
        r.u32()?
    } as usize;
    if count > MAX_ITEMS {
        return Err(format!(
            "iinf declares {count} items (at most {MAX_ITEMS} read)"
        ));
    }
    let at = r.at;
    let mut items = Vec::with_capacity(count.min(1024));
    for infe in boxes(&k.payload[at..], k.payload_at + at)? {
        if &infe.kind != b"infe" {
            continue;
        }
        let mut r = Rd::new(infe.payload);
        let (v, _) = r.full()?;
        let item = if v >= 2 {
            let id = if v == 2 {
                u32::from(r.u16()?)
            } else {
                r.u32()?
            };
            r.u16()?; // item_protection_index
            let item_type = fourcc(r.take(4)?);
            let name = r.cstr();
            let content_type = (item_type == "mime").then(|| r.cstr());
            Item {
                id,
                item_type,
                content_type,
                name,
            }
        } else {
            // Versions 0/1: item_ID, protection index, name, content_type, encoding.
            let id = u32::from(r.u16()?);
            r.u16()?;
            let name = r.cstr();
            let content_type = Some(r.cstr()).filter(|s| !s.is_empty());
            Item {
                id,
                item_type: String::new(),
                content_type,
                name,
            }
        };
        items.push(item);
        if items.len() >= MAX_ITEMS {
            break;
        }
    }
    Ok(items)
}

fn parse_iloc(p: &[u8]) -> Result<Vec<(u32, Vec<Extent>)>, String> {
    let mut r = Rd::new(p);
    let (v, _) = r.full()?;
    if v > 2 {
        return Err(format!("iloc version {v} (0 to 2 are defined)"));
    }
    let a = r.u8()?;
    let b = r.u8()?;
    let (offset_size, length_size) = (a >> 4, a & 0xF);
    let (base_offset_size, index_size) = (b >> 4, if v >= 1 { b & 0xF } else { 0 });
    let count = if v < 2 { u32::from(r.u16()?) } else { r.u32()? } as usize;
    if count > MAX_ITEMS {
        return Err(format!(
            "iloc declares {count} items (at most {MAX_ITEMS} read)"
        ));
    }
    let mut out = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let id = if v < 2 { u32::from(r.u16()?) } else { r.u32()? };
        let method = if v >= 1 { (r.u16()? & 0xF) as u8 } else { 0 };
        r.u16()?; // data_reference_index
        let base = r.uint(base_offset_size)?;
        let n = r.u16()? as usize;
        if n > MAX_EXTENTS {
            return Err(format!(
                "iloc item {id} has {n} extents (at most {MAX_EXTENTS} read)"
            ));
        }
        let mut extents = Vec::with_capacity(n);
        for _ in 0..n {
            if index_size > 0 {
                r.uint(index_size)?;
            }
            let off = r.uint(offset_size)?;
            let len = r.uint(length_size)?;
            extents.push(Extent {
                method,
                offset: base.saturating_add(off),
                length: len,
            });
        }
        out.push((id, extents));
    }
    Ok(out)
}

/// Concatenate an item's extents. Method 0 reads from the file, method 1 from
/// `idat`'s payload; method 2 (item offset) is not supported. A zero length means
/// "to the end of the source". Checks every bound before allocating.
fn item_bytes(
    extents: &[Extent],
    file: &[u8],
    idat: Option<&[u8]>,
    cap: usize,
) -> Result<Vec<u8>, String> {
    let mut spans: Vec<&[u8]> = Vec::with_capacity(extents.len());
    let mut total = 0usize;
    for e in extents {
        let src = match e.method {
            0 => file,
            1 => idat.ok_or("construction method 1 but no idat box")?,
            m => return Err(format!("construction method {m} is not supported")),
        };
        let start = usize::try_from(e.offset).map_err(|_| "extent offset overflows")?;
        let end = if e.length == 0 {
            src.len()
        } else {
            start
                .checked_add(usize::try_from(e.length).map_err(|_| "extent length overflows")?)
                .ok_or("extent end overflows")?
        };
        let s = src.get(start..end).ok_or_else(|| {
            format!(
                "extent {start}..{end} lies outside its source ({} bytes)",
                src.len()
            )
        })?;
        total = total.checked_add(s.len()).ok_or("item size overflows")?;
        if total > cap {
            return Err(format!("item is larger than {cap} bytes"));
        }
        spans.push(s);
    }
    if spans.is_empty() {
        return Err("item has no extents".into());
    }
    Ok(spans.concat())
}

/// One `iref` reference: its kind (`dimg`, `thmb`, `auxl`, `cdsc`, ...) and the items
/// it joins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reference {
    /// The reference type.
    pub kind: String,
    /// `from_item_ID`.
    pub from: u32,
    /// `to_item_ID`s, in order.
    pub to: Vec<u32>,
}

/// How an item of type `grid` puts its tiles together, from the item's own data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Grid {
    /// Rows of tiles.
    pub rows: u16,
    /// Columns of tiles.
    pub columns: u16,
    /// Width of the picture the grid makes.
    pub width: u32,
    /// Height of the picture the grid makes.
    pub height: u32,
}

/// One item, with what the directory says about it and whether the file holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StructItem {
    /// `item_ID`.
    pub id: u32,
    /// `item_type`; empty for `infe` versions 0 and 1.
    pub item_type: String,
    /// `ispe`: width and height of the picture the item decodes to.
    pub size: Option<(u32, u32)>,
    /// The `colr` colour types associated with the item (`nclx`, `prof`, `rICC`).
    pub colour: Vec<String>,
    /// `auxC`: the type an auxiliary image gives itself, a URN.
    pub aux_type: Option<String>,
    /// How many bytes `iloc` gives the item. `None`: it has no entry there.
    pub bytes: Option<u64>,
    /// Whether those bytes lie inside the file (or `idat`). `None`: no `iloc` entry,
    /// or a construction method this reader does not follow.
    pub held: Option<bool>,
    /// For a `grid` item whose data could be read: the grid.
    pub grid: Option<Grid>,
}

/// The item directory of a HEIF file: every item with its properties and its place
/// in the file, and the references between items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HeifStructure {
    /// `ftyp` major brand.
    pub major_brand: String,
    /// `ftyp` compatible brands, in order.
    pub compatible_brands: Vec<String>,
    /// A top-level `meta` box was found.
    pub has_meta: bool,
    /// `pitm` primary item ID.
    pub primary_item: Option<u32>,
    /// Every item `iinf` lists, in order.
    pub items: Vec<StructItem>,
    /// Every reference `iref` lists, in order.
    pub references: Vec<Reference>,
}

/// Properties are read at most this many per file, and associations per item.
const MAX_PROPERTIES: usize = 4096;

/// What one property box in `ipco` says, as far as this reader looks.
enum Property {
    Size(u32, u32),
    Colour(String),
    Aux(String),
    Other,
}

/// Read the item directory of a HEIF/AVIF file: items, their properties (`ispe`,
/// `colr`, `auxC`), their place in the file, and the references between them. `Err`
/// as for [`metadata`]. Nothing is decoded, and an item's bytes are only read for a
/// `grid`, whose data is a few bytes of layout.
pub fn structure(file: &[u8]) -> Result<HeifStructure, String> {
    let top = boxes(file, 0)?;
    let ftyp = top
        .first()
        .filter(|b| &b.kind == b"ftyp" && b.payload.len() >= 8)
        .ok_or("not an ISO BMFF file (no ftyp box first)")?;
    let mut s = HeifStructure {
        major_brand: fourcc(&ftyp.payload[..4]),
        compatible_brands: ftyp.payload[8..].chunks_exact(4).map(fourcc).collect(),
        ..HeifStructure::default()
    };
    let Some(meta) = top.iter().find(|b| &b.kind == b"meta") else {
        return Ok(s);
    };
    s.has_meta = true;
    let kids = boxes(
        meta.payload.get(4..).ok_or("meta box truncated")?,
        meta.payload_at + 4,
    )?;

    let mut listed: Vec<Item> = Vec::new();
    let mut locations: Vec<(u32, Vec<Extent>)> = Vec::new();
    let mut idat: Option<&[u8]> = None;
    let mut properties: Vec<Property> = Vec::new();
    let mut associations: Vec<(u32, Vec<usize>)> = Vec::new();
    for k in &kids {
        match &k.kind {
            b"pitm" => {
                let mut r = Rd::new(k.payload);
                let (v, _) = r.full()?;
                s.primary_item = Some(if v == 0 {
                    u32::from(r.u16()?)
                } else {
                    r.u32()?
                });
            }
            b"iinf" => listed = parse_iinf(k)?,
            b"iloc" => locations = parse_iloc(k.payload)?,
            b"idat" => idat = Some(k.payload),
            b"iref" => s.references = parse_iref(k)?,
            b"iprp" => {
                for part in boxes(k.payload, k.payload_at)? {
                    match &part.kind {
                        b"ipco" => properties = parse_ipco(&part)?,
                        b"ipma" => associations.extend(parse_ipma(part.payload)?),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    for item in listed {
        let mut out = StructItem {
            id: item.id,
            item_type: item.item_type,
            size: None,
            colour: Vec::new(),
            aux_type: None,
            bytes: None,
            held: None,
            grid: None,
        };
        // Property indices count from 1; 0 means none.
        for (_, indices) in associations.iter().filter(|(id, _)| *id == out.id) {
            for p in indices
                .iter()
                .filter_map(|i| properties.get(i.wrapping_sub(1)))
            {
                match p {
                    Property::Size(w, h) => out.size = Some((*w, *h)),
                    Property::Colour(c) => out.colour.push(c.clone()),
                    Property::Aux(a) => out.aux_type = Some(a.clone()),
                    Property::Other => {}
                }
            }
        }
        if let Some((_, extents)) = locations.iter().find(|(id, _)| *id == out.id) {
            let (bytes, held) = extents_held(extents, file.len(), idat.map(<[u8]>::len));
            out.bytes = Some(bytes);
            out.held = held;
            if out.item_type == "grid" && held == Some(true) {
                out.grid = item_bytes(extents, file, idat, 64)
                    .ok()
                    .and_then(|d| parse_grid(&d));
            }
        }
        s.items.push(out);
    }
    Ok(s)
}

/// An item's size as `iloc` gives it, and whether every extent lies inside its
/// source. `None` for a construction method that is not followed (2, item offset).
fn extents_held(extents: &[Extent], file: usize, idat: Option<usize>) -> (u64, Option<bool>) {
    let mut total = 0u64;
    let mut held = Some(!extents.is_empty());
    for e in extents {
        let source = match e.method {
            0 => Some(file as u64),
            1 => idat.map(|n| n as u64),
            _ => None,
        };
        let Some(len) = source else {
            // Method 1 without an `idat` is not held; another method is not known.
            held = if e.method == 1 { Some(false) } else { None };
            total = total.saturating_add(e.length);
            continue;
        };
        // A zero length means "to the end of the source".
        let length = if e.length == 0 {
            len.saturating_sub(e.offset)
        } else {
            e.length
        };
        total = total.saturating_add(length);
        let inside = e.offset.checked_add(length).is_some_and(|end| end <= len) && e.offset <= len;
        if !inside && held.is_some() {
            held = Some(false);
        }
    }
    (total, held)
}

/// `iref`: one child box per reference, named by the reference type.
fn parse_iref(k: &BoxRef<'_>) -> Result<Vec<Reference>, String> {
    let mut r = Rd::new(k.payload);
    let (v, _) = r.full()?;
    let wide = v >= 1;
    let mut out = Vec::new();
    for b in boxes(&k.payload[r.at..], k.payload_at + r.at)? {
        let mut r = Rd::new(b.payload);
        let id = |r: &mut Rd<'_>| -> Result<u32, String> {
            if wide {
                r.u32()
            } else {
                r.u16().map(u32::from)
            }
        };
        let from = id(&mut r)?;
        let count = r.u16()? as usize;
        let mut to = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            to.push(id(&mut r)?);
        }
        out.push(Reference {
            kind: fourcc(&b.kind),
            from,
            to,
        });
        if out.len() >= MAX_ITEMS {
            break;
        }
    }
    Ok(out)
}

/// `ipco`: the property boxes, in the order their indices count them.
fn parse_ipco(k: &BoxRef<'_>) -> Result<Vec<Property>, String> {
    let mut out = Vec::new();
    for b in boxes(k.payload, k.payload_at)? {
        if out.len() >= MAX_PROPERTIES {
            return Err(format!("more than {MAX_PROPERTIES} properties in ipco"));
        }
        let mut r = Rd::new(b.payload);
        out.push(match &b.kind {
            b"ispe" => {
                r.full()?;
                Property::Size(r.u32()?, r.u32()?)
            }
            // Not a full box: the colour type comes first.
            b"colr" => Property::Colour(fourcc(r.take(4)?)),
            b"auxC" => {
                r.full()?;
                Property::Aux(r.cstr())
            }
            _ => Property::Other,
        });
    }
    Ok(out)
}

/// `ipma`: which properties each item has, by index into `ipco`.
fn parse_ipma(p: &[u8]) -> Result<Vec<(u32, Vec<usize>)>, String> {
    let mut r = Rd::new(p);
    let (v, flags) = r.full()?;
    let count = r.u32()? as usize;
    if count > MAX_ITEMS {
        return Err(format!(
            "ipma declares {count} items (at most {MAX_ITEMS} read)"
        ));
    }
    let mut out = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let id = if v < 1 { u32::from(r.u16()?) } else { r.u32()? };
        let n = r.u8()? as usize;
        let mut indices = Vec::with_capacity(n);
        for _ in 0..n {
            // The top bit says "essential"; the rest is the index.
            indices.push(if flags & 1 == 1 {
                usize::from(r.u16()? & 0x7FFF)
            } else {
                usize::from(r.u8()? & 0x7F)
            });
        }
        out.push((id, indices));
    }
    Ok(out)
}

/// The data of a `grid` item: version, flags, rows and columns less one, then the
/// output size in 16 or 32 bits each.
fn parse_grid(d: &[u8]) -> Option<Grid> {
    let mut r = Rd::new(d);
    let _version = r.u8().ok()?;
    let flags = r.u8().ok()?;
    let rows = u16::from(r.u8().ok()?) + 1;
    let columns = u16::from(r.u8().ok()?) + 1;
    let (width, height) = if flags & 1 == 1 {
        (r.u32().ok()?, r.u32().ok()?)
    } else {
        (u32::from(r.u16().ok()?), u32::from(r.u16().ok()?))
    };
    Some(Grid {
        rows,
        columns,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = u32::try_from(payload.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    }

    fn full(kind: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![version, 0, 0, 0];
        p.extend_from_slice(payload);
        bx(kind, &p)
    }

    fn infe(id: u16, item_type: &[u8; 4], content_type: Option<&str>) -> Vec<u8> {
        let mut p = id.to_be_bytes().to_vec();
        p.extend_from_slice(&[0, 0]);
        p.extend_from_slice(item_type);
        p.push(0); // empty name
        if let Some(c) = content_type {
            p.extend_from_slice(c.as_bytes());
            p.push(0);
        }
        full(b"infe", 2, &p)
    }

    const XMP: &[u8] = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
        <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
        <rdf:Description xmlns:Iptc4xmpExt=\"http://iptc.org/std/Iptc4xmpExt/2008-02-29/\" \
        Iptc4xmpExt:DigitalSourceType=\"http://cv.iptc.org/newscodes/digitalsourcetype/trainedAlgorithmicMedia\"/>\
        </rdf:RDF></x:xmpmeta>";

    /// An iPhone-like HEIC: ftyp, meta (hdlr, pitm, iinf with a grid, an Exif and
    /// an XMP item, iloc), mdat with the XMP bytes in it. `in_idat` puts the XMP
    /// in `idat` instead (construction method 1, iloc version 1).
    fn heic(in_idat: bool, c2pa: bool) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1MiHEmiafheic");
        let hdlr = full(b"hdlr", 0, b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0");
        let pitm = full(b"pitm", 0, &1u16.to_be_bytes());
        let mut iinf_p = 3u16.to_be_bytes().to_vec();
        iinf_p.extend(infe(1, b"grid", None));
        iinf_p.extend(infe(2, b"Exif", None));
        iinf_p.extend(infe(3, b"mime", Some("application/rdf+xml")));
        let iinf = full(b"iinf", 0, &iinf_p);
        let idat = bx(b"idat", XMP);

        // iloc: offset 4, length 4, base 0; one item (3) with one extent. The XMP
        // offset is patched once the layout is known.
        let iloc_len_v0 = 4 + 8 + 2 + 2 + 2 + 2 + 2 + 4 + 4;
        let build = |xmp_at: u32| {
            let version = if in_idat { 1 } else { 0 };
            let mut p = vec![0x44, 0x00];
            p.extend_from_slice(&1u16.to_be_bytes());
            p.extend_from_slice(&3u16.to_be_bytes());
            if in_idat {
                p.extend_from_slice(&1u16.to_be_bytes()); // construction method 1
            }
            p.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index
            p.extend_from_slice(&1u16.to_be_bytes()); // extent_count
            p.extend_from_slice(&xmp_at.to_be_bytes());
            p.extend_from_slice(&u32::try_from(XMP.len()).unwrap().to_be_bytes());
            full(b"iloc", version, &p)
        };
        let iloc_len = iloc_len_v0 + if in_idat { 2 } else { 0 };
        let mut meta_kids = [hdlr, pitm, iinf].concat();
        if in_idat {
            meta_kids.extend_from_slice(&idat);
        }
        let meta_len = 8 + 4 + meta_kids.len() + iloc_len;
        let uuid = if c2pa {
            let mut p = C2PA_UUID.to_vec();
            p.extend_from_slice(b"\0\0\0\0manifest");
            bx(b"uuid", &p)
        } else {
            Vec::new()
        };
        let mdat_payload_at = ftyp.len() + meta_len + uuid.len() + 8;
        let iloc = build(if in_idat {
            0
        } else {
            u32::try_from(mdat_payload_at).unwrap()
        });
        assert_eq!(iloc.len(), iloc_len);
        meta_kids.extend(iloc);
        let meta = full(b"meta", 0, &meta_kids);
        assert_eq!(meta.len(), meta_len);
        let mdat = bx(b"mdat", if in_idat { b"hevc" } else { XMP });
        [ftyp, meta, uuid, mdat].concat()
    }

    #[test]
    fn reads_brands_items_and_the_xmp_item_from_mdat() {
        let f = heic(false, false);
        assert!(is_heif(&f));
        let m = metadata(&f).unwrap();
        assert_eq!(m.major_brand, "heic");
        assert_eq!(m.compatible_brands, ["mif1", "MiHE", "miaf", "heic"]);
        assert_eq!(m.handler.as_deref(), Some("pict"));
        assert_eq!(m.primary_item, Some(1));
        let types: Vec<_> = m.items.iter().map(|i| i.item_type.as_str()).collect();
        assert_eq!(types, ["grid", "Exif", "mime"]);
        assert_eq!(m.xmp_packets, [XMP.to_vec()]);
        assert!(m.xmp_unreadable.is_empty());
        assert!(!m.c2pa_uuid_box);
    }

    #[test]
    fn reads_the_xmp_item_from_idat_and_sees_a_c2pa_box() {
        let m = metadata(&heic(true, true)).unwrap();
        assert_eq!(m.xmp_packets, [XMP.to_vec()]);
        assert!(m.c2pa_uuid_box);
    }

    #[test]
    fn an_xmp_item_pointing_outside_the_file_is_unreadable_not_an_error() {
        let mut f = heic(false, false);
        let cut = f.len() - XMP.len() / 2;
        // Shrink mdat's declared size to match, so the box walk itself still works.
        let mdat_at = f.len() - XMP.len() - 8;
        let new_size = u32::try_from(cut - mdat_at).unwrap();
        f[mdat_at..mdat_at + 4].copy_from_slice(&new_size.to_be_bytes());
        f.truncate(cut);
        let m = metadata(&f).unwrap();
        assert!(m.xmp_packets.is_empty());
        assert!(
            m.xmp_unreadable[0].contains("outside its source"),
            "{:?}",
            m.xmp_unreadable
        );
    }

    #[test]
    fn non_heif_inputs() {
        assert!(!is_heif(b"\xFF\xD8\xFF\xE0"));
        assert!(!is_heif(&bx(b"ftyp", b"mp42\0\0\0\0isommp42")));
        assert!(metadata(b"\xFF\xD8\xFF\xE0\0\x10").is_err());
        let no_meta = metadata(&bx(b"ftyp", b"heic\0\0\0\0mif1")).unwrap();
        assert!(!no_meta.has_meta && no_meta.items.is_empty());
    }

    #[test]
    fn never_panics_on_any_prefix_or_single_byte_change() {
        let f = heic(false, true);
        for n in 0..f.len() {
            let _ = metadata(&f[..n]);
            let _ = structure(&f[..n]);
            let _ = is_heif(&f[..n]);
        }
        for i in 0..f.len() {
            for v in [0x00, 0x01, 0x7F, 0xFF] {
                let mut g = f.clone();
                g[i] = v;
                let _ = metadata(&g);
                let _ = structure(&g);
            }
        }
    }

    #[test]
    fn structure_reads_wide_ids_and_wide_property_indices() {
        // iref version 1 (32-bit item IDs) and ipma with flag 1 (15-bit indices).
        let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
        let pitm = full(b"pitm", 0, &1u16.to_be_bytes());
        let mut iinf = 2u16.to_be_bytes().to_vec();
        iinf.extend(infe(1, b"hvc1", None));
        iinf.extend(infe(2, b"hvc1", None));
        let mut thmb = 2u32.to_be_bytes().to_vec();
        thmb.extend_from_slice(&1u16.to_be_bytes());
        thmb.extend_from_slice(&1u32.to_be_bytes());
        let iref = full(b"iref", 1, &bx(b"thmb", &thmb));
        let mut size = 640u32.to_be_bytes().to_vec();
        size.extend_from_slice(&480u32.to_be_bytes());
        let ipco = bx(
            b"ipco",
            &[
                bx(b"free", b""),
                full(b"ispe", 0, &size),
                bx(b"colr", b"nclx\0\x01\0\x0d\0\x06\x80"),
                full(b"auxC", 0, b"urn:example:aux\0\0"),
            ]
            .concat(),
        );
        // One item, three associations, the top bit ("essential") set on the first.
        let mut ipma = vec![0, 0, 0, 1];
        ipma.extend_from_slice(&1u32.to_be_bytes());
        ipma.extend_from_slice(&1u16.to_be_bytes());
        ipma.push(3);
        for index in [0x8002u16, 3, 4] {
            ipma.extend_from_slice(&index.to_be_bytes());
        }
        let iprp = bx(b"iprp", &[ipco, bx(b"ipma", &ipma)].concat());
        let meta = full(
            b"meta",
            0,
            &[pitm, full(b"iinf", 0, &iinf), iref, iprp].concat(),
        );
        let s = structure(&[ftyp, meta].concat()).unwrap();
        assert_eq!(s.primary_item, Some(1));
        assert_eq!(
            s.references,
            [Reference {
                kind: "thmb".into(),
                from: 2,
                to: vec![1]
            }]
        );
        let first = &s.items[0];
        assert_eq!(first.size, Some((640, 480)));
        assert_eq!(first.colour, ["nclx"]);
        assert_eq!(first.aux_type.as_deref(), Some("urn:example:aux"));
        // No iloc at all: nothing is said about where the items are.
        assert_eq!((first.bytes, first.held), (None, None));
        assert_eq!(s.items[1].size, None);
    }

    #[test]
    fn grid_data_and_extents_are_read_in_both_widths() {
        assert_eq!(
            parse_grid(&[0, 0, 5, 7, 0x0F, 0xC0, 0x0B, 0xD0]),
            Some(Grid {
                rows: 6,
                columns: 8,
                width: 4032,
                height: 3024
            })
        );
        // Flag 1: the output size in 32 bits each.
        assert_eq!(
            parse_grid(&[0, 1, 0, 1, 0, 1, 0, 0, 0, 0, 0x80, 0]),
            Some(Grid {
                rows: 1,
                columns: 2,
                width: 65_536,
                height: 32_768
            })
        );
        assert_eq!(parse_grid(&[0, 0, 1]), None);

        let e = |method, offset, length| Extent {
            method,
            offset,
            length,
        };
        // Inside the file; a zero length runs to the end of the source.
        assert_eq!(extents_held(&[e(0, 10, 20)], 30, None), (20, Some(true)));
        assert_eq!(extents_held(&[e(0, 10, 0)], 30, None), (20, Some(true)));
        // One byte too long, and an offset past the end.
        assert_eq!(extents_held(&[e(0, 10, 21)], 30, None), (21, Some(false)));
        assert_eq!(extents_held(&[e(0, 31, 0)], 30, None), (0, Some(false)));
        // In idat when there is one; not held when there is none.
        assert_eq!(extents_held(&[e(1, 0, 8)], 30, Some(8)), (8, Some(true)));
        assert_eq!(extents_held(&[e(1, 0, 8)], 30, None), (8, Some(false)));
        // Item offsets (method 2) are not followed: not known either way.
        assert_eq!(extents_held(&[e(2, 0, 8)], 30, None), (8, None));
        assert_eq!(extents_held(&[], 30, None), (0, Some(false)));
    }
}
