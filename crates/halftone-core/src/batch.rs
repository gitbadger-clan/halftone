//! The batch envelope: one document for a set of inspected files, with a per-file
//! summary row derived from the evidence so downstream consumers (the CLI matrix,
//! the signed report, the differential runner) never dig into `details` themselves.
//!
//! A row carries every source's [`Status`] in execution order plus the named columns
//! the metadata-marking scan is about: the manifest layer's `validation_state`,
//! signer, claim generator and declared `digitalSourceType`, and the container
//! layer's XMP `DigitalSourceType`, packet count and whether a manifest container is
//! present. Nothing here aggregates across sources; the row is a projection, not a
//! score.
//!
//! Column derivation reads `details` by field name and tolerates absence: a source
//! that did not run, or an older tool version without a field, yields `None`, never
//! a fabricated value.
//!
//! [`render_matrix`] shows every source's status per file, with what the manifest and
//! the XMP say in a second table under it; [`render_table`] shows the named columns,
//! one line per file, aligned for reading or tab-separated.

use serde::{Deserialize, Serialize};

use crate::evidence::{empty_layers, empty_layers_note};
use crate::{Inspection, Layer, RunInfo, SCHEMA_VERSION, Status, ToolInfo};

/// Source name of the manifest layer, as registered by the CLI.
pub const SOURCE_C2PA: &str = "c2pa";
/// Source name of the XMP marking source.
pub const SOURCE_MARKING: &str = "marking_metadata";

/// One source's status in a summary row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    /// Source name (`c2pa`, `jpeg_quant`, …).
    pub source: String,
    /// Layer it belongs to.
    pub layer: Layer,
    /// Its verdict on this file.
    pub status: Status,
}

/// Named columns from the manifest layer (`c2pa`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestColumns {
    /// `Trusted`, `Valid` or `Invalid` as reported by the validator; `None` when no
    /// manifest was found or the layer did not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation_state: Option<String>,
    /// Certificate issuer of the signer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// Claim generator (v1 string or v2 `claim_generator_info` name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_generator: Option<String>,
    /// Distinct `digitalSourceType` term codes declared in the active manifest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub digital_source_type: Vec<String>,
    /// Any manifest on the active manifest's `parentOf` lineage declares a
    /// generative term; the active manifest alone may not (DIFFERENTIAL.md D-013).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declares_ai: Option<bool>,
    /// Steps back from the active manifest to the nearest manifest declaring a
    /// generative term; 0 is the active manifest itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generative_depth: Option<u64>,
    /// Distinct term codes declared behind the active manifest on its lineage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lineage_digital_source_type: Vec<String>,
    /// The file carries only a reference to a remote manifest at this URL; nothing
    /// was fetched, so no `validation_state` exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_manifest_url: Option<String>,
    /// The manifest was not in the file but fetched from this URL at inspection time
    /// (`--fetch-remote-manifests`); `validation_state` describes the fetched copy and
    /// can differ on a later check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_from: Option<String>,
    /// Serial of the certificate that signed the active manifest, uppercase hex as
    /// `openssl x509 -serial` prints it. Files signed with the same certificate share
    /// a validity window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_cert_serial: Option<String>,
    /// End of that certificate's validity window (RFC 3339). Without a trusted
    /// time-stamp, a check after this time reports the certificate expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_cert_not_after: Option<String>,
    /// Time-stamp status of the signature under the TSA list this run loaded:
    /// `trusted`, `untrusted`, `failed`, `validated_only` or `none`. Another TSA list
    /// can give another answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_stamp: Option<String>,
    /// Ingredients the active manifest lists; `Some(0)` is a manifest with none,
    /// `None` no manifest read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingredients: Option<u64>,
    /// Distinct actions in the active manifest that carry a `digitalSourceType`
    /// (`c2pa.created`, `c2pa.edited`, …), in the order they appear.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_type_actions: Vec<String>,
}

/// Named columns from the XMP marking source (`marking_metadata`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkingColumns {
    /// Distinct `DigitalSourceType` term codes found in XMP.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub digital_source_type: Vec<String>,
    /// XMP packets examined; `Some(0)` means the file has no XMP.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xmp_packets: Option<u64>,
    /// A C2PA container (JUMBF / `caBX` / `C2PA`) is present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_container_present: Option<bool>,
}

/// Per-file summary row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRow {
    /// Path as given, if the asset had one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// For survival runs: the original file this row was derived from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// For survival runs: the transform applied to `source` (`none` is the
    /// untouched original; `captured:<label>` a file a real application produced).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<String>,
    /// SHA-256 of the bytes.
    pub sha256: String,
    /// Sniffed MIME type.
    pub mime: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// Every source's status, in execution order.
    pub statuses: Vec<SourceStatus>,
    /// Names of sources that reported `Present`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub present: Vec<String>,
    /// Manifest-layer columns.
    pub manifest: ManifestColumns,
    /// XMP-marking columns.
    pub marking: MarkingColumns,
}

/// The run record all of `inspections` carry, when they carry the same one.
pub fn shared_run(inspections: &[Inspection]) -> Option<RunInfo> {
    let first = inspections.first()?.run.as_ref()?;
    inspections
        .iter()
        .all(|i| i.run.as_ref() == Some(first))
        .then(|| first.clone())
}

/// A set of inspections plus their summary rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Batch {
    /// Verdict schema version (shared with [`Inspection`]).
    pub schema_version: String,
    /// Tool that produced it.
    pub tool: ToolInfo,
    /// The conditions every inspection in the batch was made under (the same record
    /// each inspection carries). Absent when the inspections carry none, or do not
    /// agree: a batch put together from several runs has no single answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunInfo>,
    /// One row per inspection, same order.
    pub summary: Vec<FileRow>,
    /// The full inspections.
    pub inspections: Vec<Inspection>,
    /// RFC 3339 timestamp.
    pub created_at: String,
}

impl Batch {
    /// Build a batch from inspections, deriving the summary rows.
    pub fn new(tool: ToolInfo, inspections: Vec<Inspection>) -> Self {
        let summary = inspections.iter().map(summarize).collect();
        Self {
            schema_version: SCHEMA_VERSION.into(),
            tool,
            run: shared_run(&inspections),
            summary,
            inspections,
            created_at: crate::registry::now_rfc3339(),
        }
    }

    /// Source names in the order they first appear across rows.
    pub fn columns(&self) -> Vec<String> {
        let mut cols: Vec<String> = Vec::new();
        for row in &self.summary {
            for s in &row.statuses {
                if !cols.contains(&s.source) {
                    cols.push(s.source.clone());
                }
            }
        }
        cols
    }

    /// Number of rows with at least one `Present`.
    pub fn files_with_present(&self) -> usize {
        self.summary
            .iter()
            .filter(|r| !r.present.is_empty())
            .count()
    }

    /// Number of rows with a `Present` in the given layer.
    pub fn files_with_present_in(&self, layer: Layer) -> usize {
        self.summary
            .iter()
            .filter(|r| {
                r.statuses
                    .iter()
                    .any(|s| s.layer == layer && s.status == Status::Present)
            })
            .count()
    }
}

/// Source-type text for a manifest column: the active manifest's terms, plus
/// where a generative declaration sits when it is behind the active manifest.
pub fn manifest_terms(m: &ManifestColumns, sep: &str) -> String {
    let mut s = m.digital_source_type.join(sep);
    if let Some(n) = m.generative_depth.filter(|&n| n > 0) {
        let back = if n == 1 {
            "one step".to_string()
        } else {
            format!("{n} steps")
        };
        let terms = m.lineage_digital_source_type.join(sep);
        if s.is_empty() {
            s = format!("{terms} {back} back");
        } else {
            s.push_str(&format!(" (lineage: {terms} {back} back)"));
        }
    }
    s
}
/// Derive one summary row from an inspection.
pub fn summarize(insp: &Inspection) -> FileRow {
    let mut manifest = ManifestColumns::default();
    let mut marking = MarkingColumns::default();
    let mut statuses = Vec::with_capacity(insp.evidence.len());
    let mut present = Vec::new();
    for e in &insp.evidence {
        statuses.push(SourceStatus {
            source: e.source.name.clone(),
            layer: e.layer,
            status: e.status,
        });
        if e.status == Status::Present {
            present.push(e.source.name.clone());
        }
        let d = &e.details;
        match e.source.name.as_str() {
            SOURCE_C2PA => {
                manifest.validation_state = str_field(d, "validation_state");
                manifest.issuer = str_field(d, "issuer");
                manifest.claim_generator = str_field(d, "claim_generator");
                manifest.digital_source_type = str_list(d, "digital_source_type");
                manifest.declares_ai = d.get("declares_ai").and_then(|v| v.as_bool());
                manifest.generative_depth = d.get("generative_depth").and_then(|v| v.as_u64());
                manifest.lineage_digital_source_type = str_list(d, "lineage_digital_source_type");
                manifest.remote_manifest_url = str_field(d, "remote_manifest_url");
                manifest.fetched_from = str_field(d, "fetched_from");
                manifest.signing_cert_serial = nested_str(d, "signing_cert", "serial");
                manifest.signing_cert_not_after = nested_str(d, "signing_cert", "not_after");
                manifest.time_stamp = nested_str(d, "time_stamp", "status");
                manifest.ingredients = d.get("ingredients").and_then(|v| v.as_u64());
                for hit in d
                    .get("digital_source_type_hits")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    if let Some(a) = hit.get("action").and_then(|v| v.as_str()) {
                        if !manifest.source_type_actions.iter().any(|x| x == a) {
                            manifest.source_type_actions.push(a.to_string());
                        }
                    }
                }
            }
            SOURCE_MARKING => {
                marking.digital_source_type = str_list(d, "digital_source_type");
                marking.xmp_packets = d.get("xmp_packets").and_then(|v| v.as_u64());
                marking.manifest_container_present = d
                    .get("manifest_container_present")
                    .and_then(|v| v.as_bool());
            }
            _ => {}
        }
    }
    FileRow {
        path: insp
            .asset
            .path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        source: None,
        transform: None,
        sha256: insp.asset.sha256.clone(),
        mime: insp.asset.mime.clone(),
        size_bytes: insp.asset.size_bytes,
        statuses,
        present,
        manifest,
        marking,
    }
}

fn str_field(d: &serde_json::Value, key: &str) -> Option<String> {
    d.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn nested_str(d: &serde_json::Value, outer: &str, key: &str) -> Option<String> {
    d.get(outer)
        .and_then(|o| o.get(key))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn str_list(d: &serde_json::Value, key: &str) -> Vec<String> {
    d.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Longest file name the tables print whole; a longer one loses its middle
/// ([`shorten`]).
const NAME_MAX: usize = 56;

/// The characters a table's frame is drawn with.
struct Frame {
    h: &'static str,
    v: &'static str,
    /// Corners and junctions, by row (top, middle, bottom) and place (left, inner,
    /// right).
    top: [&'static str; 3],
    mid: [&'static str; 3],
    bottom: [&'static str; 3],
}

impl Frame {
    const UNICODE: Self = Self {
        h: "─",
        v: "│",
        top: ["┌", "┬", "┐"],
        mid: ["├", "┼", "┤"],
        bottom: ["└", "┴", "┘"],
    };
    const ASCII: Self = Self {
        h: "-",
        v: "|",
        top: ["+", "+", "+"],
        mid: ["+", "+", "+"],
        bottom: ["+", "+", "+"],
    };
}

/// One column of the grid: a source, its layer, and its name as the lines of a
/// heading (`data_mining_reservation` is three short lines, not one long one).
struct GridColumn {
    source: String,
    layer: Layer,
    heading: Vec<String>,
}

impl GridColumn {
    /// Width of the heading: its longest line.
    fn width(&self) -> usize {
        self.heading
            .iter()
            .map(|l| l.chars().count())
            .max()
            .unwrap_or(1)
            .max(1)
    }
}

/// `s` centred in `w` characters; the odd space goes to the right.
fn centred(s: &str, w: usize) -> String {
    let n = s.chars().count();
    let left = w.saturating_sub(n) / 2;
    let right = w.saturating_sub(n) - left;
    format!("{}{s}{}", " ".repeat(left), " ".repeat(right))
}

/// The columns of one block of the grid with the width each gets: its heading's, or
/// more for the last column of a layer whose name would not fit above its columns.
fn laid_out(block: &[GridColumn]) -> Vec<usize> {
    let mut widths: Vec<usize> = block.iter().map(GridColumn::width).collect();
    let mut start = 0;
    while start < block.len() {
        let end = (start..block.len())
            .find(|&i| block[i].layer != block[start].layer)
            .unwrap_or(block.len());
        // What the layer's name has to fit in: its columns and the rules between them.
        let span: usize =
            widths[start..end].iter().map(|w| w + 2).sum::<usize>() + (end - start - 1);
        let label = format!("{:?}", block[start].layer).chars().count() + 2;
        widths[end - 1] += label.saturating_sub(span);
        start = end;
    }
    widths
}

/// Width of a block on screen: the frame, the name column and the columns.
fn block_width(name_w: usize, widths: &[usize]) -> usize {
    1 + name_w + 2 + 1 + widths.iter().map(|w| w + 3).sum::<usize>()
}

/// One block of the grid as a framed table: the layers over their columns, each
/// source's name as the heading of its column, and one row per file.
fn grid_block(
    block: &[GridColumn],
    names: &[String],
    name_w: usize,
    f: &Frame,
    mark: &dyn Fn(usize, &str) -> &'static str,
) -> String {
    let widths = laid_out(block);
    // Where a layer ends: after the last column, or before one of another layer.
    let ends_layer = |i: usize| i + 1 == block.len() || block[i + 1].layer != block[i].layer;
    let starts_layer = |i: usize| i == 0 || block[i - 1].layer != block[i].layer;
    let rule = |w: usize| f.h.repeat(w + 2);
    let mut out = String::new();

    // Top edge: the layers are the cells of the first row.
    out.push_str(f.top[0]);
    out.push_str(&rule(name_w));
    for (i, w) in widths.iter().enumerate() {
        out.push_str(if starts_layer(i) { f.top[1] } else { f.h });
        out.push_str(&rule(*w));
    }
    out.push_str(f.top[2]);
    out.push('\n');
    // The layers.
    out.push_str(f.v);
    out.push_str(&" ".repeat(name_w + 2));
    let mut i = 0;
    while i < block.len() {
        let end = (i..block.len()).find(|&j| ends_layer(j)).unwrap_or(i) + 1;
        let span: usize = widths[i..end].iter().map(|w| w + 2).sum::<usize>() + (end - i - 1);
        let label = format!("{:?}", block[i].layer);
        out.push_str(f.v);
        out.push_str(&format!(" {label:<w$}", w = span - 1));
        i = end;
    }
    out.push_str(f.v);
    out.push('\n');
    // Between the layers and the headings; the name column runs through.
    out.push_str(f.v);
    out.push_str(&" ".repeat(name_w + 2));
    for (i, w) in widths.iter().enumerate() {
        out.push_str(match (i, starts_layer(i)) {
            (0, _) => f.mid[0],
            (_, true) => f.mid[1],
            (_, false) => f.top[1],
        });
        out.push_str(&rule(*w));
    }
    out.push_str(f.mid[2]);
    out.push('\n');
    // The headings, resting on the rule under them.
    let tall = block.iter().map(|c| c.heading.len()).max().unwrap_or(1);
    for line in 0..tall {
        let label = if line + 1 == tall { "file" } else { "" };
        out.push_str(&format!("{} {label:<name_w$} ", f.v));
        for (col, w) in block.iter().zip(&widths) {
            let skip = tall - col.heading.len();
            let text = if line >= skip {
                col.heading[line - skip].as_str()
            } else {
                ""
            };
            out.push_str(&format!("{} {} ", f.v, centred(text, *w)));
        }
        out.push_str(f.v);
        out.push('\n');
    }
    let across = |edge: &[&'static str; 3]| {
        let mut l = String::from(edge[0]);
        l.push_str(&rule(name_w));
        for w in &widths {
            l.push_str(edge[1]);
            l.push_str(&rule(*w));
        }
        l.push_str(edge[2]);
        l.push('\n');
        l
    };
    out.push_str(&across(&f.mid));
    for (r, name) in names.iter().enumerate() {
        out.push_str(&format!("{} {name:<name_w$} ", f.v));
        for (col, w) in block.iter().zip(&widths) {
            out.push_str(&format!("{} {} ", f.v, centred(mark(r, &col.source), *w)));
        }
        out.push_str(f.v);
        out.push('\n');
    }
    out.push_str(&across(&f.bottom));
    out
}

/// `text` as lines of at most `w` characters, broken only at its ` · ` separators; a
/// part longer than `w` stays whole on a line of its own.
fn wrapped(text: &str, w: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for part in text.split(" · ") {
        match lines.last_mut() {
            Some(last) if last.chars().count() + 3 + part.chars().count() <= w => {
                last.push_str(" · ");
                last.push_str(part);
            }
            Some(_) => lines.push(format!("· {part}")),
            None => lines.push(part.to_string()),
        }
    }
    lines
}

/// A framed table with one heading row. A cell is a list of lines; a row is as tall
/// as its tallest cell.
fn framed(headings: &[&str], rows: &[Vec<Vec<String>>], f: &Frame) -> String {
    let widths: Vec<usize> = headings
        .iter()
        .enumerate()
        .map(|(c, h)| {
            rows.iter()
                .flat_map(|r| r[c].iter())
                .map(|l| l.chars().count())
                .chain([h.chars().count()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let across = |edge: &[&'static str; 3]| {
        let cells: Vec<String> = widths.iter().map(|w| f.h.repeat(w + 2)).collect();
        format!("{}{}{}\n", edge[0], cells.join(edge[1]), edge[2])
    };
    let line = |cells: Vec<&str>| {
        let mut l = String::new();
        for (cell, w) in cells.iter().zip(&widths) {
            l.push_str(&format!("{} {cell:<w$} ", f.v));
        }
        l.push_str(f.v);
        l.push('\n');
        l
    };
    let mut out = across(&f.top);
    out.push_str(&line(headings.to_vec()));
    out.push_str(&across(&f.mid));
    for row in rows {
        let tall = row.iter().map(Vec::len).max().unwrap_or(1).max(1);
        for i in 0..tall {
            out.push_str(&line(
                row.iter()
                    .map(|cell| cell.get(i).map_or("", String::as_str))
                    .collect(),
            ));
        }
    }
    out.push_str(&across(&f.bottom));
    out
}

/// Render the file × source matrix for a terminal as two framed tables and the
/// counts: a grid with one row per file and one column per source, and under it
/// what the manifest and the XMP say about each file.
///
/// `glyph` maps a status to its one-character mark; the caller owns the character
/// set, and the frame follows it (ASCII marks get an ASCII frame). Every column is
/// headed by its source's name, broken at the underscores, under the name of its
/// layer. A source that applies to none of the files gets no column and is named
/// under the grid.
///
/// `width` is how many characters a line may take: a terminal's width, or `None`
/// for no limit. A grid wider than that is printed as several tables one under the
/// other, each with the file names and as many columns as fit, and a long manifest
/// cell is broken at its separators. Nothing is cut off to make it fit.
pub fn render_matrix(
    batch: &Batch,
    glyph: impl Fn(Status) -> &'static str,
    width: Option<usize>,
) -> String {
    let cols = batch.columns();
    let mut out = String::new();
    let has_row = |l: Layer| {
        batch
            .summary
            .iter()
            .any(|r| r.statuses.iter().any(|s| s.layer == l))
    };
    // What was asked for is known only when the batch states its run.
    let empty = batch
        .run
        .as_ref()
        .and_then(|run| empty_layers_note(&empty_layers(&run.options.layers, has_row)));
    if cols.is_empty() {
        out.push_str("(no evidence)\n");
        if let Some(note) = &empty {
            out.push_str(note);
            out.push('\n');
        }
        return out;
    }
    let status_of = |row: &FileRow, source: &str| {
        row.statuses
            .iter()
            .find(|s| s.source == source)
            .map(|s| s.status)
    };
    // A source that applies to no file here would be a column of dashes.
    let applies = |source: &str| {
        batch
            .summary
            .iter()
            .any(|r| status_of(r, source).is_some_and(|s| s != Status::NotApplicable))
    };
    let (mut shown, mut left_out): (Vec<String>, Vec<String>) =
        cols.iter().cloned().partition(|c| applies(c));
    if shown.is_empty() {
        std::mem::swap(&mut shown, &mut left_out);
    }
    let layer_of = |source: &str| {
        batch
            .summary
            .iter()
            .flat_map(|r| r.statuses.iter())
            .find(|s| s.source == source)
            .map(|s| s.layer)
            .unwrap_or(Layer::Container)
    };
    let grid: Vec<GridColumn> = shown
        .into_iter()
        .map(|source| GridColumn {
            layer: layer_of(&source),
            heading: source.split('_').map(str::to_string).collect(),
            source,
        })
        .collect();

    let frame = if glyph(Status::Present).is_ascii() {
        Frame::ASCII
    } else {
        Frame::UNICODE
    };
    let names: Vec<String> = batch
        .summary
        .iter()
        .map(|r| shorten(&display_name(r), NAME_MAX))
        .collect();
    let name_w = names
        .iter()
        .map(|n| n.chars().count())
        .max()
        .unwrap_or(4)
        .max(4);

    out.push_str(&format!(
        "{} present   {} absent   {} inconclusive   {} not applicable\n",
        glyph(Status::Present),
        glyph(Status::Absent),
        glyph(Status::Inconclusive),
        glyph(Status::NotApplicable),
    ));
    // As many columns to a table as the width allows, and never fewer than one.
    let mark = |r: usize, source: &str| status_of(&batch.summary[r], source).map_or(" ", &glyph);
    let mut rest = &grid[..];
    while !rest.is_empty() {
        let fits = |n: usize| width.is_none_or(|w| block_width(name_w, &laid_out(&rest[..n])) <= w);
        let take = (1..=rest.len()).rev().find(|&n| fits(n)).unwrap_or(1);
        out.push('\n');
        out.push_str(&grid_block(&rest[..take], &names, name_w, &frame, &mark));
        rest = &rest[take..];
    }
    if !left_out.is_empty() {
        out.push_str(&format!(
            "Not applicable to any of these files, so not shown: {}.\n",
            left_out.join(", ")
        ));
    }

    // What the manifest and the XMP say, as a table of its own: the long cell last.
    let said: Vec<(String, String)> = batch
        .summary
        .iter()
        .map(|r| (xmp_detail(r), manifest_detail(r)))
        .collect();
    let any_xmp = said.iter().any(|(x, _)| !x.is_empty());
    let any_manifest = said.iter().any(|(_, m)| !m.is_empty());
    if any_xmp || any_manifest {
        let dash = |s: &str| {
            if s.is_empty() {
                glyph(Status::NotApplicable).to_string()
            } else {
                s.to_string()
            }
        };
        let mut headings = vec!["file"];
        if any_xmp {
            headings.push("xmp");
        }
        if any_manifest {
            headings.push("manifest");
        }
        // What is left of the line for the manifest cell, once the other two are in.
        let xmp_w = said
            .iter()
            .map(|(x, _)| dash(x).chars().count())
            .max()
            .unwrap_or(3)
            .max(3);
        let taken = 1 + name_w + 3 + if any_xmp { xmp_w + 3 } else { 0 } + 3;
        let room = width.map(|w| w.saturating_sub(taken).max(24));
        let rows: Vec<Vec<Vec<String>>> = names
            .iter()
            .zip(&said)
            .map(|(name, (xmp, manifest))| {
                let mut row = vec![vec![name.clone()]];
                if any_xmp {
                    row.push(vec![dash(xmp)]);
                }
                if any_manifest {
                    row.push(match room {
                        Some(w) => wrapped(&dash(manifest), w),
                        None => vec![dash(manifest)],
                    });
                }
                row
            })
            .collect();
        out.push('\n');
        out.push_str(&framed(&headings, &rows, &frame));
    }

    // Per-layer counts: a fingerprint match in the container layer is a Present
    // too, and lumping it with a valid manifest misleads. Only layers in which a
    // source reported are counted: "mark present 0" where no watermark source exists
    // would read as "no watermark found".
    let counts: Vec<String> = [
        (Layer::Manifest, "manifest present"),
        (Layer::Mark, "mark present"),
        (Layer::Blind, "blind present"),
        (Layer::Container, "container"),
    ]
    .into_iter()
    .filter(|(layer, _)| has_row(*layer))
    .map(|(layer, label)| format!("{label} {}", batch.files_with_present_in(layer)))
    .collect();
    out.push_str(&format!(
        "\n{} file{}: {}\n",
        batch.summary.len(),
        if batch.summary.len() == 1 { "" } else { "s" },
        counts.join(", "),
    ));
    if let Some(note) = &empty {
        out.push_str(note);
        out.push('\n');
    }
    out
}

/// How [`render_table`] separates its columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableFormat {
    /// Columns padded to a common width, two spaces apart, for a terminal.
    Aligned,
    /// Tab-separated with a header line, for `cut`, `sort` and spreadsheets.
    Tsv,
}

/// Header of [`render_table`], in column order.
pub const TABLE_COLUMNS: [&str; 7] = [
    "file",
    "manifest",
    "signer",
    "declared",
    "ingredients",
    "actions",
    "xmp",
];

/// The manifest column as one word: the validation state, `remote` when the file
/// only references a manifest that was not fetched, `-` when there is none.
pub fn manifest_cell(row: &FileRow) -> String {
    let m = &row.manifest;
    m.validation_state
        .clone()
        .or_else(|| m.remote_manifest_url.as_ref().map(|_| "remote".to_string()))
        .unwrap_or_else(|| "-".to_string())
}

/// The XMP column: the `DigitalSourceType` terms; `present` for XMP without the
/// field; `none` for a file without XMP; `n/a` when the marking source did not run
/// or does not read this format, so "not looked at" never reads as "nothing there".
pub fn xmp_cell(row: &FileRow) -> String {
    let looked = row
        .statuses
        .iter()
        .any(|s| s.source == SOURCE_MARKING && s.status != Status::NotApplicable);
    let k = &row.marking;
    match k.xmp_packets {
        _ if !looked => "n/a".to_string(),
        Some(n) if n > 0 && k.digital_source_type.is_empty() => "present".to_string(),
        Some(n) if n > 0 => k.digital_source_type.join(","),
        _ => "none".to_string(),
    }
}

/// One line per file with the named columns ([`TABLE_COLUMNS`]): what the manifest
/// layer and the XMP marking say, without digging into `details`. `declared` is
/// [`manifest_terms`], so a generative declaration behind the active manifest shows
/// with its distance (D-013). Empty cells print `-`. A projection of the rows:
/// nothing is aggregated or scored.
pub fn render_table(batch: &Batch, format: TableFormat) -> String {
    let dash = |s: String| if s.is_empty() { "-".to_string() } else { s };
    // Tabs and line breaks inside a value would break the columns.
    let clean = |s: String| s.replace(['\t', '\n', '\r'], " ");
    let mut lines: Vec<Vec<String>> = vec![TABLE_COLUMNS.iter().map(|c| c.to_string()).collect()];
    for row in &batch.summary {
        let m = &row.manifest;
        lines.push(
            [
                display_name(row),
                manifest_cell(row),
                dash(m.issuer.clone().unwrap_or_default()),
                dash(manifest_terms(m, ",")),
                m.ingredients
                    .map_or_else(|| "-".to_string(), |n| n.to_string()),
                dash(m.source_type_actions.join(",")),
                xmp_cell(row),
            ]
            .map(clean)
            .to_vec(),
        );
    }
    let mut out = String::new();
    match format {
        TableFormat::Tsv => {
            for l in &lines {
                out.push_str(&l.join("\t"));
                out.push('\n');
            }
        }
        TableFormat::Aligned => {
            let widths: Vec<usize> = (0..TABLE_COLUMNS.len())
                .map(|c| {
                    lines
                        .iter()
                        .map(|l| l[c].chars().count())
                        .max()
                        .unwrap_or(0)
                })
                .collect();
            for l in &lines {
                let mut line = String::new();
                for (c, cell) in l.iter().enumerate() {
                    if c + 1 == l.len() {
                        line.push_str(cell);
                    } else {
                        let w = widths[c];
                        line.push_str(&format!("{cell:<w$}  "));
                    }
                }
                out.push_str(line.trim_end());
                out.push('\n');
            }
        }
    }
    out
}

fn display_name(row: &FileRow) -> String {
    match &row.path {
        Some(p) => std::path::Path::new(p)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.clone()),
        None => row.sha256.chars().take(12).collect(),
    }
}

/// `s` in at most `w` characters: a longer one keeps both ends and loses its middle
/// to `…`. Corpus file names say the device first and the scene last, and both are
/// what tells two rows apart.
fn shorten(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w || w < 3 {
        return s.to_string();
    }
    let head = (w - 1).div_ceil(2);
    let tail = w - 1 - head;
    let start: String = s.chars().take(head).collect();
    let end: String = s.chars().skip(n - tail).collect();
    format!("{start}…{end}")
}

/// Host part of a URL for display; the whole string when it has no scheme.
fn host_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
}

/// What the manifest layer said about a file, for the matrix's second table: a
/// reference that was not fetched, or the validation state with the generator, the
/// signer, the declared source types and where the manifest was fetched from.
/// Empty when it said none of these.
fn manifest_detail(row: &FileRow) -> String {
    let mut parts: Vec<String> = Vec::new();
    let m = &row.manifest;
    if let Some(url) = &m.remote_manifest_url {
        parts.push(format!("remote at {}, not fetched", host_of(url)));
    }
    if let Some(state) = &m.validation_state {
        let mut s = state.clone();
        if let Some(g) = &m.claim_generator {
            s.push_str(&format!(" · {g}"));
        }
        if let Some(i) = &m.issuer {
            s.push_str(&format!(" · signed by {i}"));
        }
        let terms = manifest_terms(m, ", ");
        if !terms.is_empty() {
            s.push_str(&format!(" · {terms}"));
        }
        if let Some(url) = &m.fetched_from {
            s.push_str(&format!(" · fetched from {}", host_of(url)));
        }
        parts.push(s);
    }
    parts.join(" | ")
}

/// What the marking source read from a file's XMP, for the matrix's second table.
/// Empty when it did not report on the file.
fn xmp_detail(row: &FileRow) -> String {
    let k = &row.marking;
    let Some(n) = k.xmp_packets else {
        return String::new();
    };
    let mut s = if n == 0 {
        "none".to_string()
    } else if k.digital_source_type.is_empty() {
        "present, no DigitalSourceType".to_string()
    } else {
        k.digital_source_type.join(", ")
    };
    if k.manifest_container_present == Some(true) && row.manifest.validation_state.is_none() {
        s.push_str(" · c2pa container present");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AssetInfo, Evidence, Modality, SourceId};
    use serde_json::json;

    fn tool() -> ToolInfo {
        ToolInfo {
            name: "halftone".into(),
            version: "0.1.0".into(),
            build: None,
        }
    }

    fn ev(layer: Layer, name: &str, status: Status, details: serde_json::Value) -> Evidence {
        Evidence {
            layer,
            source: SourceId {
                name: name.into(),
                version: "0.1.0".into(),
            },
            status,
            statistic: None,
            calibration: None,
            rationale: String::new(),
            details,
            duration_ms: 0,
        }
    }

    fn insp(path: &str, evidence: Vec<Evidence>) -> Inspection {
        Inspection {
            schema_version: SCHEMA_VERSION.into(),
            tool: tool(),
            asset: AssetInfo {
                path: Some(std::path::PathBuf::from(path)),
                modality: Modality::Image,
                mime: "image/png".into(),
                sha256: "ab".repeat(32),
                size_bytes: 1234,
            },
            evidence,
            run: None,
            created_at: "2026-09-08T00:00:00Z".into(),
        }
    }

    fn chatgpt_png() -> Inspection {
        insp(
            "/tmp/navy_suit.png",
            vec![
                ev(
                    Layer::Manifest,
                    "c2pa",
                    Status::Present,
                    json!({
                        "validation_state": "Trusted",
                        "issuer": "OpenAI OpCo, LLC",
                        "claim_generator": "OpenAI Media Service API",
                        "digital_source_type": ["trainedAlgorithmicMedia"],
                        "declares_ai": true
                    }),
                ),
                ev(
                    Layer::Container,
                    "png_writer",
                    Status::Inconclusive,
                    json!({}),
                ),
                ev(
                    Layer::Container,
                    "marking_metadata",
                    Status::Absent,
                    json!({
                        "digital_source_type": [],
                        "xmp_packets": 0,
                        "manifest_container_present": true
                    }),
                ),
                ev(
                    Layer::Blind,
                    "a_classifier",
                    Status::NotApplicable,
                    serde_json::Value::Null,
                ),
            ],
        )
    }

    #[test]
    fn row_projects_the_named_columns() {
        let row = summarize(&chatgpt_png());
        assert_eq!(row.path.as_deref(), Some("/tmp/navy_suit.png"));
        assert_eq!(row.present, ["c2pa"]);
        assert_eq!(row.manifest.validation_state.as_deref(), Some("Trusted"));
        assert_eq!(
            row.manifest.claim_generator.as_deref(),
            Some("OpenAI Media Service API")
        );
        assert_eq!(
            row.manifest.digital_source_type,
            ["trainedAlgorithmicMedia"]
        );
        assert_eq!(row.manifest.declares_ai, Some(true));
        assert!(row.marking.digital_source_type.is_empty());
        assert_eq!(row.marking.xmp_packets, Some(0));
        assert_eq!(row.marking.manifest_container_present, Some(true));
        assert_eq!(row.statuses.len(), 4);
        assert_eq!(row.statuses[2].layer, Layer::Container);
    }

    #[test]
    fn row_projects_the_signing_window() {
        let i = insp(
            "/tmp/canva.png",
            vec![ev(
                Layer::Manifest,
                "c2pa",
                Status::Inconclusive,
                json!({
                    "validation_state": "Valid",
                    "signing_cert": {
                        "serial": "1D529F6E94B0FF2F728E5A20F5E91098A3C0CEF5",
                        "serial_decimal": "167403281942339131879710527931510703633591226101",
                        "not_before": "2026-10-07T23:53:55Z",
                        "not_after": "2026-10-15T23:53:55Z"
                    },
                    "time_stamp": { "status": "none", "codes": [] }
                }),
            )],
        );
        let row = summarize(&i);
        assert_eq!(
            row.manifest.signing_cert_serial.as_deref(),
            Some("1D529F6E94B0FF2F728E5A20F5E91098A3C0CEF5")
        );
        assert_eq!(
            row.manifest.signing_cert_not_after.as_deref(),
            Some("2026-10-15T23:53:55Z")
        );
        assert_eq!(row.manifest.time_stamp.as_deref(), Some("none"));
    }

    #[test]
    fn row_projects_ingredients_and_source_type_actions() {
        let i = insp(
            "/tmp/edit.jpg",
            vec![ev(
                Layer::Manifest,
                "c2pa",
                Status::Present,
                json!({
                    "validation_state": "Valid",
                    "ingredients": 2,
                    "digital_source_type_hits": [
                        { "action": "c2pa.created", "code": "digitalCapture" },
                        { "action": "c2pa.edited", "code": "compositeWithTrainedAlgorithmicMedia" },
                        { "action": "c2pa.edited", "code": "trainedAlgorithmicMedia" },
                        { "assertion": "stds.iptc", "code": "trainedAlgorithmicMedia" }
                    ]
                }),
            )],
        );
        let row = summarize(&i);
        assert_eq!(row.manifest.ingredients, Some(2));
        assert_eq!(
            row.manifest.source_type_actions,
            ["c2pa.created", "c2pa.edited"],
            "distinct, in order; a hit outside an action adds nothing"
        );
        // Both are optional in JSON: absent when there is nothing to say.
        let plain = serde_json::to_value(summarize(&insp("/tmp/x.jpg", vec![]))).unwrap();
        assert!(plain["manifest"].get("ingredients").is_none());
        assert!(plain["manifest"].get("source_type_actions").is_none());
    }

    fn table_batch() -> Batch {
        let marked = |status, details| ev(Layer::Container, "marking_metadata", status, details);
        Batch::new(
            tool(),
            vec![
                chatgpt_png(),
                insp(
                    "/tmp/dir/edit.jpg",
                    vec![
                        ev(
                            Layer::Manifest,
                            "c2pa",
                            Status::Present,
                            json!({
                                "validation_state": "Valid",
                                "issuer": "Example\tCA",
                                "ingredients": 1,
                                "generative_depth": 1,
                                "lineage_digital_source_type": ["trainedAlgorithmicMedia"],
                                "digital_source_type_hits": [{ "action": "c2pa.edited" }]
                            }),
                        ),
                        marked(
                            Status::Present,
                            json!({ "xmp_packets": 1, "digital_source_type": ["trainedAlgorithmicMedia"] }),
                        ),
                    ],
                ),
                insp(
                    "/tmp/remote.jpg",
                    vec![
                        ev(
                            Layer::Manifest,
                            "c2pa",
                            Status::Inconclusive,
                            json!({ "remote_manifest_url": "https://cai-manifests.adobe.com/x" }),
                        ),
                        marked(Status::Absent, json!({ "xmp_packets": 2 })),
                    ],
                ),
                insp(
                    "/tmp/clip.mp4",
                    vec![marked(Status::NotApplicable, serde_json::Value::Null)],
                ),
                insp("/tmp/manifest-only.png", vec![]),
            ],
        )
    }

    #[test]
    fn table_tsv_has_one_line_per_file_and_seven_columns() {
        let t = render_table(&table_batch(), TableFormat::Tsv);
        let lines: Vec<Vec<&str>> = t.lines().map(|l| l.split('\t').collect()).collect();
        assert_eq!(lines.len(), 6);
        assert!(lines.iter().all(|l| l.len() == 7), "{t}");
        assert_eq!(lines[0], TABLE_COLUMNS);
        assert_eq!(lines[1][0], "navy_suit.png");
        assert_eq!(lines[1][1], "Trusted");
        assert_eq!(lines[1][6], "none", "XMP looked at, none there");
        assert_eq!(
            lines[2],
            [
                "edit.jpg",
                "Valid",
                "Example CA",
                "trainedAlgorithmicMedia one step back",
                "1",
                "c2pa.edited",
                "trainedAlgorithmicMedia"
            ],
            "a tab inside a value becomes a space; lineage terms show their distance"
        );
        assert_eq!(&lines[3][1..], ["remote", "-", "-", "-", "-", "present"]);
        assert_eq!(
            lines[4][6], "n/a",
            "the marking source does not read this format"
        );
        assert_eq!(
            &lines[5][1..],
            ["-", "-", "-", "-", "-", "n/a"],
            "source did not run"
        );
    }

    #[test]
    fn table_aligned_pads_columns_and_has_no_trailing_space() {
        let t = render_table(&table_batch(), TableFormat::Aligned);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 6);
        assert!(lines.iter().all(|l| !l.ends_with(' ') && !l.contains('\t')));
        // Every column starts at the same character position on every line.
        let starts = |l: &str, word: &str| l.find(word).unwrap();
        assert_eq!(starts(lines[0], "manifest"), starts(lines[1], "Trusted"));
        assert_eq!(starts(lines[0], "manifest"), starts(lines[2], "Valid"));
        assert_eq!(starts(lines[0], "xmp"), starts(lines[4], "n/a"));
        assert!(lines[0].starts_with("file "));
        let empty = render_table(&Batch::new(tool(), vec![]), TableFormat::Aligned);
        assert_eq!(empty.lines().count(), 1, "header only");
    }

    #[test]
    fn missing_details_yield_none_not_defaults() {
        let i = insp(
            "/tmp/x.jpg",
            vec![ev(
                Layer::Manifest,
                "c2pa",
                Status::Absent,
                serde_json::Value::Null,
            )],
        );
        let row = summarize(&i);
        assert_eq!(row.manifest, ManifestColumns::default());
        assert_eq!(row.marking, MarkingColumns::default());
        assert!(row.present.is_empty());
    }

    #[test]
    fn batch_carries_schema_columns_and_counts() {
        let b = Batch::new(
            tool(),
            vec![
                chatgpt_png(),
                insp(
                    "/tmp/plain.png",
                    vec![ev(
                        Layer::Container,
                        "png_writer",
                        Status::Absent,
                        json!({}),
                    )],
                ),
            ],
        );
        assert_eq!(b.schema_version, SCHEMA_VERSION);
        assert_eq!(
            b.columns(),
            ["c2pa", "png_writer", "marking_metadata", "a_classifier"]
        );
        assert_eq!(b.files_with_present(), 1);
        assert_eq!(b.created_at.len(), 20);
        let js = serde_json::to_value(&b).unwrap();
        assert_eq!(js["summary"][0]["manifest"]["validation_state"], "Trusted");
        assert!(
            js["summary"][1]["manifest"]
                .get("validation_state")
                .is_none()
        );
        let back: Batch = serde_json::from_value(js).unwrap();
        assert_eq!(back.summary, b.summary);
    }

    fn ascii(s: Status) -> &'static str {
        match s {
            Status::Present => "*",
            Status::Absent => "o",
            Status::Inconclusive => "?",
            Status::NotApplicable => "-",
        }
    }

    fn unicode(s: Status) -> &'static str {
        match s {
            Status::Present => "●",
            Status::Absent => "○",
            Status::Inconclusive => "◌",
            Status::NotApplicable => "–",
        }
    }

    #[test]
    fn matrix_is_a_key_two_framed_tables_and_the_counts() {
        let b = Batch::new(tool(), vec![chatgpt_png()]);
        // Every column is headed by its source's name under its layer; the classifier
        // applies to no file and is named under the grid; the XMP cell leaves out
        // "c2pa container present" beside a manifest that was read. No row in the
        // mark layer, so it is not counted; without a run record the batch cannot say
        // whether it was asked for, and says nothing.
        assert_eq!(
            render_matrix(&b, ascii, None),
            "\
* present   o absent   ? inconclusive   - not applicable

+---------------+----------+-------------------+
|               | Manifest | Container         |
|               +----------+--------+----------+
|               |          |  png   | marking  |
| file          |   c2pa   | writer | metadata |
+---------------+----------+--------+----------+
| navy_suit.png |    *     |   ?    |    o     |
+---------------+----------+--------+----------+
Not applicable to any of these files, so not shown: a_classifier.

+---------------+------+-------------------------------------------------------------------------------------------+
| file          | xmp  | manifest                                                                                  |
+---------------+------+-------------------------------------------------------------------------------------------+
| navy_suit.png | none | Trusted · OpenAI Media Service API · signed by OpenAI OpCo, LLC · trainedAlgorithmicMedia |
+---------------+------+-------------------------------------------------------------------------------------------+

1 file: manifest present 1, blind present 0, container 0
"
        );
    }

    /// A file with one source in the manifest layer and `sources` in the container
    /// layer, all absent.
    fn plain_file(name: &str, sources: &[&str]) -> Inspection {
        let mut evidence = vec![ev(Layer::Manifest, "c2pa", Status::Absent, json!({}))];
        evidence.extend(
            sources
                .iter()
                .map(|s| ev(Layer::Container, s, Status::Absent, json!({}))),
        );
        insp(&format!("/tmp/{name}"), evidence)
    }

    #[test]
    fn a_layer_spans_its_columns_and_a_long_source_name_is_a_heading_of_several_lines() {
        let sources = ["jpeg_quant", "data_mining_reservation"];
        let b = Batch::new(
            tool(),
            vec![
                plain_file("a.jpg", &sources),
                plain_file("bbbbbb.jpg", &sources),
            ],
        );
        assert_eq!(
            render_matrix(&b, unicode, None),
            "\
● present   ○ absent   ◌ inconclusive   – not applicable

┌────────────┬──────────┬─────────────────────┐
│            │ Manifest │ Container           │
│            ├──────────┼───────┬─────────────┤
│            │          │       │    data     │
│            │          │ jpeg  │   mining    │
│ file       │   c2pa   │ quant │ reservation │
├────────────┼──────────┼───────┼─────────────┤
│ a.jpg      │    ○     │   ○   │      ○      │
│ bbbbbb.jpg │    ○     │   ○   │      ○      │
└────────────┴──────────┴───────┴─────────────┘

2 files: manifest present 0, container 0
"
        );
        // ASCII marks, ASCII frame: nothing a plain terminal cannot show.
        let plain = render_matrix(&b, ascii, None);
        assert!(plain.is_ascii(), "{plain}");
    }

    #[test]
    fn a_grid_wider_than_the_line_is_several_tables_and_nothing_is_cut_off() {
        let sources = [
            "jpeg_quant",
            "exif_consistency",
            "data_mining_reservation",
            "embedded_identifiers",
            "composite_statement",
        ];
        let b = Batch::new(tool(), vec![plain_file("photo__s01__1.jpg", &sources)]);
        let whole = render_matrix(&b, ascii, None);
        assert_eq!(whole.matches("| file ").count(), 1, "{whole}");
        // The longest line of a table's frame; the key and the counts are sentences.
        let longest = |text: &str| {
            text.lines()
                .filter(|l| l.starts_with(['+', '|']))
                .map(|l| l.chars().count())
                .max()
                .unwrap()
        };
        let full = longest(&whole);
        for width in [full, full - 1, 70, 50, 20] {
            let text = render_matrix(&b, ascii, Some(width));
            let tables = text.matches("| file ").count();
            assert_eq!(tables == 1, width == full, "{width}: {text}");
            // Every table has the file's name, and every source is a heading once.
            assert_eq!(
                text.matches("| photo__s01__1.jpg ").count(),
                tables,
                "{text}"
            );
            for word in [
                "c2pa",
                "quant",
                "consistency",
                "reservation",
                "identifiers",
                "statement",
            ] {
                assert_eq!(text.matches(word).count(), 1, "{word} at {width}: {text}");
            }
            // It fits, unless the line is too short for the names and one column.
            if width >= 50 {
                assert!(longest(&text) <= width, "{width}: {text}");
            }
        }
        // Too narrow for anything: still one column to a table, six tables.
        let narrow = render_matrix(&b, ascii, Some(20));
        assert_eq!(narrow.matches("| file ").count(), 6, "{narrow}");
    }

    #[test]
    fn a_long_manifest_cell_is_broken_at_its_separators_when_the_line_is_short() {
        let b = Batch::new(tool(), vec![chatgpt_png()]);
        let text = render_matrix(&b, ascii, Some(70));
        for line in [
            "| navy_suit.png | none | Trusted · OpenAI Media Service API |",
            "|               |      | · signed by OpenAI OpCo, LLC       |",
            "|               |      | · trainedAlgorithmicMedia          |",
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
        assert_eq!(wrapped("a · bb · ccc", 6), ["a · bb", "· ccc"]);
        assert_eq!(wrapped("long-part · b", 4), ["long-part", "· b"]);
        assert_eq!(wrapped("-", 24), ["-"]);
    }

    #[test]
    fn a_source_is_left_out_only_when_it_applies_to_no_file() {
        let one = |name: &str, png: Status| {
            insp(
                name,
                vec![
                    ev(Layer::Container, "jpeg_quant", Status::Absent, json!({})),
                    ev(Layer::Container, "png_writer", png, json!({})),
                ],
            )
        };
        // It applies to one file of two: a column, with a dash on the other row.
        let mixed = Batch::new(
            tool(),
            vec![
                one("/tmp/a.jpg", Status::NotApplicable),
                one("/tmp/b.png", Status::Absent),
            ],
        );
        let text = render_matrix(&mixed, ascii, None);
        assert!(text.contains("| quant | writer |"), "{text}");
        assert!(text.contains("| a.jpg |   o   |   -    |"), "{text}");
        assert!(!text.contains("not shown"), "{text}");
        // Nothing applies to anything: the columns stay, or there would be no grid.
        let none = Batch::new(
            tool(),
            vec![insp(
                "/tmp/a.bin",
                vec![ev(
                    Layer::Container,
                    "png_writer",
                    Status::NotApplicable,
                    json!({}),
                )],
            )],
        );
        let text = render_matrix(&none, ascii, None);
        assert!(text.contains("| a.bin |     -     |"), "{text}");
        assert!(!text.contains("not shown"), "{text}");
    }

    #[test]
    fn matrix_names_the_layers_that_were_asked_for_and_had_no_source() {
        let glyph = |_: Status| "x";
        let asked = |layers: &[Layer]| RunInfo {
            options: crate::RunOptions {
                layers: layers.to_vec(),
                trust_list: "auto".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let with = |run: RunInfo, evidence: Vec<Evidence>| {
            let mut i = insp("/tmp/a.png", evidence);
            i.run = Some(run);
            Batch::new(tool(), vec![i])
        };
        let rows = || {
            vec![
                ev(Layer::Manifest, "c2pa", Status::Absent, json!({})),
                ev(Layer::Container, "png_writer", Status::Present, json!({})),
            ]
        };
        // Every layer asked for, sources in two of them.
        let text = render_matrix(&with(asked(&Layer::ALL), rows()), glyph, None);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[lines.len() - 2],
            "1 file: manifest present 0, container 1"
        );
        assert_eq!(
            lines[lines.len() - 1],
            "No source in this build: Mark, Blind. No watermark was looked for and no \
             classifier was run; a layer with no source says nothing about the file."
        );
        // Only layers that have sources were asked for: nothing to add.
        let text = render_matrix(
            &with(asked(&[Layer::Manifest, Layer::Container]), rows()),
            glyph,
            None,
        );
        assert!(text.ends_with("1 file: manifest present 0, container 1\n"));
        // Only an empty layer was asked for: no grid, and the reason.
        let text = render_matrix(&with(asked(&[Layer::Mark]), vec![]), glyph, None);
        assert_eq!(
            text,
            "(no evidence)\nNo source in this build: Mark. No watermark was looked for; a layer \
             with no source says nothing about the file.\n"
        );
    }

    #[test]
    fn remote_manifest_reference_is_shown() {
        let i = insp(
            "/tmp/ff.png",
            vec![ev(
                Layer::Manifest,
                "c2pa",
                Status::Inconclusive,
                json!({"remote_manifest_url": "https://cai-manifests.adobe.com/manifests/urn-x"}),
            )],
        );
        let row = summarize(&i);
        assert_eq!(
            row.manifest.remote_manifest_url.as_deref(),
            Some("https://cai-manifests.adobe.com/manifests/urn-x")
        );
        let b = Batch::new(tool(), vec![i]);
        let text = render_matrix(&b, |_| "x", None);
        assert!(
            text.contains("| ff.png | remote at cai-manifests.adobe.com, not fetched |"),
            "{text}"
        );
    }

    #[test]
    fn fetched_manifest_is_marked() {
        let i = insp(
            "/tmp/ff.png",
            vec![ev(
                Layer::Manifest,
                "c2pa",
                Status::Present,
                json!({
                    "validation_state": "Trusted",
                    "issuer": "Adobe Inc.",
                    "fetched_from": "https://cai-manifests.adobe.com/manifests/urn-x"
                }),
            )],
        );
        let row = summarize(&i);
        assert_eq!(
            row.manifest.fetched_from.as_deref(),
            Some("https://cai-manifests.adobe.com/manifests/urn-x")
        );
        assert_eq!(row.manifest.remote_manifest_url, None);
        let b = Batch::new(tool(), vec![i]);
        let text = render_matrix(&b, |_| "x", None);
        assert!(text.contains("| Trusted · signed by Adobe Inc. "), "{text}");
        assert!(
            text.contains("fetched from cai-manifests.adobe.com"),
            "{text}"
        );
        assert!(!text.contains("not fetched"), "{text}");
    }

    #[test]
    fn embedded_manifest_row_has_no_fetched_from() {
        let i = insp(
            "/tmp/g.png",
            vec![ev(
                Layer::Manifest,
                "c2pa",
                Status::Present,
                json!({"validation_state": "Trusted"}),
            )],
        );
        let row = summarize(&i);
        assert_eq!(row.manifest.fetched_from, None);
        let v = serde_json::to_value(&row).unwrap();
        assert!(v["manifest"].get("fetched_from").is_none());
    }

    #[test]
    fn matrix_points_to_container_when_manifest_layer_absent() {
        let i = insp(
            "/tmp/a.png",
            vec![ev(
                Layer::Container,
                "marking_metadata",
                Status::Absent,
                json!({"digital_source_type": [], "xmp_packets": 0, "manifest_container_present": true}),
            )],
        );
        let b = Batch::new(tool(), vec![i]);
        let text = render_matrix(&b, |_| "x", None);
        assert!(
            text.contains("| a.png | none · c2pa container present |"),
            "{text}"
        );
        // The manifest layer did not report, so the second table has no column for it.
        assert!(!text.contains("manifest"), "{text}");
    }

    #[test]
    fn a_batch_states_the_run_only_when_every_inspection_agrees() {
        let run = |reveal| RunInfo {
            options: crate::RunOptions {
                layers: vec![Layer::Container],
                trust_list: "auto".into(),
                reveal,
                ..Default::default()
            },
            ..Default::default()
        };
        let with = |r: Option<RunInfo>| {
            let mut i = insp("/tmp/a.png", vec![]);
            i.run = r;
            i
        };
        let same = Batch::new(tool(), vec![with(Some(run(false))), with(Some(run(false)))]);
        assert_eq!(same.run, Some(run(false)));
        assert_eq!(
            serde_json::to_value(&same).unwrap()["run"]["options"]["reveal"],
            false
        );
        // Two runs under different conditions, or one inspection without a record:
        // the batch has no single answer and gives none.
        let mixed = Batch::new(tool(), vec![with(Some(run(false))), with(Some(run(true)))]);
        assert_eq!(mixed.run, None);
        let partial = Batch::new(tool(), vec![with(Some(run(false))), with(None)]);
        assert_eq!(partial.run, None);
        assert_eq!(Batch::new(tool(), vec![]).run, None);
        assert!(serde_json::to_value(&mixed).unwrap().get("run").is_none());
    }

    #[test]
    fn a_long_name_keeps_both_ends() {
        assert_eq!(shorten("abcdefghij", 6), "abc…ij");
        assert_eq!(shorten("abcdefghij", 7), "abc…hij");
        assert_eq!(shorten("abcdefghij", 10), "abcdefghij");
        assert_eq!(shorten("abc", 6), "abc");
        // A name longer than the grid allows is shortened in the grid.
        let long = format!("/tmp/pixel9fold__{}__s05__1.jpg", "x".repeat(60));
        let b = Batch::new(
            tool(),
            vec![insp(
                &long,
                vec![ev(
                    Layer::Container,
                    "jpeg_quant",
                    Status::Absent,
                    json!({}),
                )],
            )],
        );
        let text = render_matrix(&b, |_| "x", None);
        let row = text
            .lines()
            .find(|l| l.starts_with("| pixel9fold__"))
            .unwrap();
        assert!(row.contains("…") && row.contains("__s05__1.jpg |"), "{row}");
        let name = row.split('|').nth(1).unwrap().trim();
        assert_eq!(name.chars().count(), NAME_MAX);
    }

    #[test]
    fn generative_lineage_shows_in_the_manifest_terms() {
        let e2 = ManifestColumns {
            digital_source_type: vec!["algorithmicallyEnhanced".into()],
            declares_ai: Some(true),
            generative_depth: Some(1),
            lineage_digital_source_type: vec!["trainedAlgorithmicMedia".into()],
            ..Default::default()
        };
        assert_eq!(
            manifest_terms(&e2, ", "),
            "algorithmicallyEnhanced (lineage: trainedAlgorithmicMedia one step back)"
        );
        let e1 = ManifestColumns {
            digital_source_type: vec!["trainedAlgorithmicMedia".into()],
            generative_depth: Some(0),
            ..Default::default()
        };
        assert_eq!(manifest_terms(&e1, ", "), "trainedAlgorithmicMedia");
    }
}
