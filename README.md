# Halftone

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="brand/halftone-lockup-dark.svg">
  <img alt="Halftone" src="brand/halftone-lockup-light.svg" width="360">
</picture>

Layered provenance and forensics for images. Local-first.

The evidence model has four independent layers. Each source in a layer gives its own
verdict, and nothing merges them into a score. This version has sources in two of the
four:

| Layer | In this version | Question |
|---|---|---|
| Manifest | `halftone-c2pa` | Is there a valid signed C2PA manifest, and what source type does it declare? |
| Container | `halftone-container`, `halftone-pixel` | Does the file structure match its claimed origin, and what does its unsigned metadata say? |
| Mark | no source yet | Does it carry a watermark we hold a key or decoder for? |
| Blind | no source yet | Does a calibrated classifier flag it, and at what false-positive rate? |

No watermark is looked for and no classifier is run. A run that asks for all four
layers (the default) says so wherever its result is read: one sentence after the
rows in the terminal, under the evidence table of a report, and under the counts of
the batch matrix. In JSON, `run.options.layers` lists what was asked for and
`evidence` has no row in those two layers.

What is read from which file:

| File | Manifest layer | Container layer |
|---|---|---|
| JPEG, PNG, WebP | yes | yes |
| HEIF, HEIC, AVIF | yes | the metadata sources (see the table below) |
| MP4 / MOV, WAV, FLAC, MP3 | yes | no |
| WebM | no: the C2PA library does not read the format, and the `c2pa` row is `inconclusive` | no |
| Text, PDF, anything else | not accepted | not accepted |

## Install

Halftone is not on crates.io yet. From a checkout:

    cargo install --path crates/halftone-cli --locked

Installs the `ht` binary. It needs Rust 1.96 or newer, which is what the C2PA
library asks for. C2PA validation is built in by default; `--features pdf` adds PDF
reports, and `--no-default-features` gives a build with no manifest validation, whose
`c2pa` row says so. The `halftone` crate on crates.io is an unrelated project.

```
ht inspect photo.jpg
ht inspect --json --only manifest,container *.jpg
ht inspect --batch shots/*.jpg                  # file × source matrix
ht inspect --batch --json shots/*.jpg > run.json # one document, per-file summary rows
ht inspect --report photo.jpg                   # HTML report next to the file
ht inspect --pdf photo.jpg                      # PDF report (a build with the `pdf` feature)
ht inspect --pdf --pdf-theme dark photo.jpg    # the same report for reading on a screen
ht inspect --fingerprints my-writers.json --trust-anchors anchors.pem photo.jpg
ht fingerprint --writer "Canon EOS R5 fw 1.8.1" --class camera --into my-writers.json shots/*.jpg
ht fingerprint --writer "macOS 15 screenshot" --class screenshot --into my-writers.json ~/Desktop/Screenshot*.png
ht sources                                      # every source this build runs, by layer
ht bench corpus.json
ht packs update --upstream                      # the C2PA trust lists, from the C2PA conformance repository
```

`ht packs update` without `--upstream` installs from a signed index. This version
has no publisher key built in, so it stops before any request and says what works;
`--publisher-key` is for an index of your own. No model pack is published.

## Container layer

| Source | Format | What it reports | `Present` means |
|---|---|---|---|
| `jpeg_quant` | JPEG | Annex-K quality (luma + chroma), chroma subsampling, Huffman class (default/optimised), marker inventory, writer fingerprint → DB lookup | libjpeg-family or Adobe re-encode, or a DB match. Encoder path, not authorship. The built-in DB names encoding libraries at known settings; a database of your own (`--fingerprints`) can add cameras, editors and services, and then the rationale and `details.writer_class` say which kind matched. A match covers the tables and segment order, not the metadata. |
| `jpeg_double` | JPEG (baseline) | Double-quantization comb in luma DCT histograms (own baseline Huffman decoder) | Re-encoded after an earlier JPEG encoding. Blind spots stated in the rationale. |
| `png_writer` | PNG | Chunk inventory → built-in writer rules (`png_rules.rs`, each marked verified/documented) + exact-hash DB, iCCP name (printed only when it is a standard colour-space or writer name), the EXIF `Software` tag of an `eXIf` chunk (quoted; one rule pairs it with a layout to name Android's screenshot tool), pHYs, `caBX`, generation-parameters text (text chunks compressed or not) | Embedded metadata names a generator or carries pipeline parameters. Writer matches are `Inconclusive` unless the writer is a generator. |
| `webp_writer` | WebP | Chunk inventory, lossy/lossless, EXIF/XMP | XMP names a generator. |
| `exif_consistency` | JPEG/PNG/WebP/HEIF | Self-identification, camera-metadata contradictions, EXIF-vs-frame dimensions | Metadata explicitly names a generator. Contradictions are `Inconclusive`. |
| `marking_metadata` | JPEG/PNG/WebP/HEIF | IPTC `DigitalSourceType` in XMP (JPEG APP1 + ExtendedXMP, PNG text chunk, WebP, HEIF item), value and syntactic form as written; IPTC IIM block from APP13 or a PNG's raw IPTC profile (originating program, version); whether a C2PA container is present | XMP self-declares a generative source type (`trainedAlgorithmicMedia` / `compositeWithTrainedAlgorithmicMedia`). Unsigned; verifies nothing. Non-generative terms are `Absent` with the value in `details`; unknown or conflicting terms are `Inconclusive`. |
| `data_mining_reservation` | JPEG/PNG/WebP/HEIF | IPTC / PLUS `Data Mining` property in XMP (`plus:DataMining`), value as written and judged against the PLUS vocabulary; the `plus:OtherConstraints` text | XMP states a prohibition (`DMI-PROHIBITED…`): the file's metadata reserves rights against data mining or AI training. Unsigned; verifies nothing and decides no legal question. `Allowed` / `Unspecified` are `Absent` with the value in `details`; unknown or conflicting terms are `Inconclusive`. Absence is not permission. |
| `vendor_ai_flag` | JPEG/PNG/WebP/HEIF | A vendor's own statement, outside the IPTC vocabulary, that the content is AI-generated or was edited with AI: the yes/no field `ContainsAiGeneratedContent` (namespace `https://canva.com/export`) and the credit lines `Made with Google AI` and `Edited with Google AI`, with prefix, namespace and value | The writing application says yes, and the rationale says which statement: generated, or edited with AI. Not the IPTC vocabulary, so `marking_metadata` does not report it. Unsigned. `No` is `Absent` with the value in `details`; any other value of the field is `Inconclusive`. Only statements measured on real files are looked for; any other credit line is just a credit line. |
| `rights_statements` | JPEG/PNG/WebP/HEIF | Copyright notice (EXIF, IIM, `dc:rights`, PNG text), rights holder and licensor, usage terms and instructions, web statement, Creative Commons licence, credit line and source, PLUS releases, rights expressions: each value quoted with its field | At least one rights or credit statement is there. Quoted, never interpreted: nothing about who owns anything or whether a notice is valid. Copies of the notice or the credit line that disagree are `Inconclusive` (a copy cut at IIM's field limit is not a disagreement). Absence is not a waiver. |
| `container_directory` | JPEG | The Motion Photo / Ultra HDR container directory: the items it declares (primary image, gain map, motion clip), checked against the bytes of the file | The directory is there and the file holds every declared item where the directory places it, and nothing after. A disagreement is `Inconclusive` and says what does not fit. Unsigned; agreement says nothing about edits inside an item. |
| `mpf_index` | JPEG | The Multi-Picture Format index (APP2): the images it declares, checked against the bytes of the file | The index is there and the file holds what it declares. A disagreement is `Inconclusive`. Unsigned; agreement says nothing about edits inside an image. |
| `restart_index` | JPEG | The table in which an Apple camera lists where each restart marker of the picture data is (APP10 `AROT`; ExifTool shows it as `HDRGainCurve`), every entry checked against the bytes | The table is there and each entry is the offset of a restart marker. A table that disagrees with the picture data is `Inconclusive`: that is what a rewrite of the picture data leaves when it carries the camera's segments along. Unsigned; agreement does not show the picture is as the camera left it. |
| `heif_items` | HEIF/AVIF | The item directory in the `meta` box: the pictures the file declares besides its primary image (thumbnails, auxiliary images such as a gain map or a depth map, further images), with every item's place checked against the file. Nothing is decoded. | The directory declares a further picture and the file holds every item listed. An auxiliary image is named by the type it gives itself, quoted as written. A directory the file does not bear out (an item placed outside the file, a reference to an unlisted item, a grid with the wrong number of tiles) is `Inconclusive`. `Absent` is "the primary image and nothing besides in the directory", not "no other picture in the file". Unsigned. |
| `embedded_identifiers` | JPEG/PNG/WebP/HEIF | The privacy listing: person names (`Artist`, By-line, `dc:creator`, `pdf:Author`), creator contact details, account and tracking records (`Attrib:Ads`, the `FBMD` marker), device serial numbers and owner name, the time since power-on that an Apple camera writes (`RunTime` in Apple's MakerNote), the name of a display (the description of a display-class ICC profile that is not a standard colour space's, as macOS embeds in screenshots; JPEG/PNG/WebP), document identifiers (EXIF `ImageUniqueID`, the `xmpMM` IDs, and the three UUIDs in Apple's MakerNote: `PhotoIdentifier`, `ImageCaptureRequestID`, `ContentIdentifier`), GPS position | The file discloses at least one of these to anyone who receives it. Quoted as written; says nothing about accuracy. `Absent` is not "identifies nobody": MakerNotes other than those four fields of Apple's, manifests, thumbnails, a colour profile's other tags and pixels are not read. |
| `live_photo` | JPEG/HEIF | The identifier a Live Photo still shares with its video clip (`ContentIdentifier` in Apple's MakerNote) | The still says it was saved with a clip. The clip is a separate file and is not looked for, so this is the still's claim and no more. Unsigned; gone with the EXIF block. `Absent` is not "there never was a clip". |
| `composite_statement` | JPEG/PNG/WebP/HEIF | EXIF `CompositeImage` (Exif 2.32): the file's own statement on whether the picture was made from more than one image, with the source-image count when the file gives one | The field says 2 (general composite) or 3 (composite captured while shooting). A statement about how many images went into the picture, not about generative AI: a phone that merges frames for every photo sets it on every photo. 1 (not a composite) and a missing field are `Absent`, and `Absent` is not "a single exposure", since the field is optional. 0 and undefined values are `Inconclusive`. Unsigned. |

None of these carries a calibration yet; the `details` object exposes every raw
discriminant so `ht bench` can measure per-signal false-positive rates against a
labelled corpus. The `jpeg_double` threshold is provisional and says so.

From Apple's MakerNote, the block an iPhone or iPad camera writes into EXIF, four
fields are read and no others: the time since the device was switched on and three
UUIDs. Measured on six camera files of one iPad on iPadOS 18.7.3, three HEIC and
three JPEG. The run time is listed as a device identifier because, taken from the
capture time, it gives the moment of power-on: the same value for every photo until
the device restarts, so two files that agree on it came from one device in one
stretch of use. Other makers' MakerNotes are not read.

The HEIF item directory was measured on the three iPad HEICs: brand `heic`, a
primary image of 4032×3024 assembled from a grid of 6×8 `hvc1` tiles, one
thumbnail of 320×240, one Exif item, 51 items in all, and no auxiliary image, so
no gain map. Four AVIF files written for the purpose with Pillow 12.3.0 (libavif
1.4.2) were read as well: a plain one is a single `av01` item, and one with
transparency adds an auxiliary image of type
`urn:mpeg:mpegB:cicp:systems:auxiliary:alpha`. No file with a gain map or a depth
map was measured. A HEIF or AVIF file is recognised by the brands it names, major
or compatible (`heic`, `heix`, `mif1`, `mif2`, `avif`, `MiHE`), so an animated AVIF
(major brand `avis`) is read as well. A file that names none of them is not
recognised as an image; ExifTool's `Mini.avif` (brand `mif3`) is one.

The restart index was measured on the three iPad JPEGs: 188 restart markers, 188
entries, each the offset of its marker, counted from the start of the picture data.
On copies of one file, metadata edits with ExifTool leave the agreement intact;
jpegtran's lossless copy, optimisation, rotation and crop keep the segment and
drop the restart markers, so nothing agrees; and jpegtran told to restart every
row reproduces the camera's picture data byte for byte, and the table agrees again.
None of the Pixel 5 or Pixel 9 Pro Fold camera files in 06-phones has an APP10
segment at all.

The composite statement, as measured on the whole corpus: the iPad writes 2
(general composite) on all six camera files; a Pixel 5 writes 3 (composite captured
while shooting) on all six of its camera files, and so does ExifTool's public
sample from a Pixel 8 Pro. The seven Pixel 5 files from which ExifTool removed the
GPS fields still say 3, so the field outlives a change to the file. No file of the
Pixel 9 Pro Fold carries it: that phone states its computational capture in the
signed manifest and not in EXIF. No generator output, screenshot or messaging copy
in the corpus carries it either. Which other cameras write the field, which camera
settings change it, and what an editor that re-encodes the picture does with it
was not measured.

In a PNG, text chunks are read compressed or not (`tEXt`, `zTXt`, `iTXt`; at most
4 MiB inflated per chunk), and IPTC IIM is read from a raw IPTC profile in a text
chunk, the layout ExifTool writes and reads. A chunk that cannot be inflated is not
passed over: the source that needed it says what it could not read, and answers
`inconclusive` where it would otherwise have said that nothing is there. In other
containers IIM is read from a JPEG's APP13 segment only.

## What a run records

A verdict depends on more than the file: on the build, on the certificate lists that
were loaded, and on how `ht` was called. Every inspection states those conditions
(schema `1.5.0`), so a report can be read, and the check repeated, without knowing
the command line:

| Field | What it states |
|---|---|
| `tool.build` | The git commit the binary was built from, whether the source differed from it (`modified`), and the compile-time features (`c2pa`). No commit when the build could not tell. |
| `run.options` | The layers asked for, where the internal trust list was to come from, whether remote manifests could be fetched, whether masked values were revealed, and an extra fingerprint database by name and SHA-256. |
| `run.trust` | Each certificate list and the key-usage policy the manifest layer judges signers against: what it is for, where this copy came from, its version, SHA-256 and certificate count. Empty when none was loaded. |
| `run.packs` | The model packs installed when the run started. Installed is not used: which source ran with which pack is in that source's own entry. |
| `run.gaps` | Whatever of the above could not be established, in plain words. Absent when the record is complete. |

This is the tool's own statement about itself and its inputs; nothing signs or
verifies it. Files are named without their directory, so the record carries no path
from the machine it ran on. It is taken once, before the first file. `modified`
follows the same rule as the scripts' stale-binary check: a changed or new file
under `crates/` (tests, benches, examples and Markdown aside) or a changed workspace
manifest.

The HTML report (`--report`) shows the record at three levels. At the top, the file
by name, type, size and SHA-256. Under it and before the evidence, a note for each
thing that differs from a default run and changes how the evidence reads: values
shown in full, remote manifests fetched, a build from modified source, a layer that
did not run, a trust list the operator changed, anything not established. A default
run has no notes. Under the evidence table, one sentence names each layer that was
asked for and has no source in the build, and what was therefore not looked for.
Below the evidence, the whole record as a collapsed section with a one-line summary.

The page is one self-contained file: its stylesheet, the mark and the verdict glyphs
are inlined, it carries no script, and its Content-Security-Policy forbids loading
anything. Printed from a browser it is an A4 document with the collapsed sections
opened and the file's name and the start of its hash at the foot of every page.

Between the evidence and the conformance measurements, the report lists what the file
says about itself: the digital source type, the data-mining reservation, a vendor's AI
field, the rights statements and the identifiers, each as a table of the fields the
source found. Free-text values are masked unless `--reveal` was given. The section
opens by saying what these fields are: unsigned, and not findings about the file.

`--pdf` writes the same report as a PDF, typeset by `ht` itself: no browser, no
network, no system font. What the page and the PDF say is built once and drawn twice,
so they cannot differ in content. The same inspection and theme give the same bytes
on any machine; the PDF's date is the time of the check. It is written as PDF/A-2b
(the compiler checks that as it writes; that is not an independent validation), with
every section open and the file's name and the start of its hash at the foot of each
page. `--pdf-theme dark` gives the same report in the brand's dark colours for reading
on a screen; printed, it is a dark page, so file and print the light one.

PDF support is a build feature, off by default: `cargo install --path
crates/halftone-cli --features pdf --locked`. It brings in the Typst compiler (about
180 more packages). The PDFs are set in Libertinus Serif and DejaVu Sans
Mono; the three font files and their licences are in `crates/halftone-report/fonts/`,
and text in a script they do not cover (Chinese, Japanese, Korean, Arabic, among
others) is typeset as missing glyphs. A build without the feature says so when `--pdf`
is asked.

On the terminal, `ht inspect` says in one line on stderr when the build is from
modified source and when `--reveal` is on. With `--json` it adds no line, because the
document carries both facts. After the rows it names the layers that were asked for
and have no source, once per run.

## Batch output

`--batch` wraps a run in one document (`schemas/batch.schema.json`, schema `1.5.0`):
the run record once at the top, the full inspections, and a `summary` row per file
with every source's status and the
named columns a marking scan is about — manifest `validation_state`, issuer, claim
generator, declared `digitalSourceType`, ingredient count and the actions that carry
a source type; XMP `DigitalSourceType`, packet count and whether a C2PA container is
present. Rows are projections of the evidence, never a score; the report and the
differential runner read rows, not `details`. Without `--json` the same run prints a
file × source matrix as two framed tables: a grid with one row per file and one
column per source, headed by the source's name under its layer, and a second table
with what the manifest and the XMP say. A source that applies to none of the files
is named under the grid, not given a column. A grid wider than the terminal is
printed as several tables one under the other; written to a file or a pipe it is
one table, unless `COLUMNS` gives a width.

`--metadata` adds a listing under each file of the fields those last four sources
found (rights statements, identifiers, vendor AI flags, the data-mining value), each
with its field name and value as written; with `--json` the same values are in the
sources' `details`.

Values that can name a person or an account are masked by default, in every output
including JSON: identifier values, the free text of rights statements (notices,
credits, owners, terms, links), and the `plus:OtherConstraints` text of a data-mining
reservation. A masked entry keeps its field name, its kind and the value's length, so
a report shows what a file discloses without disclosing it again. `--reveal` includes
the values. Fixed terms (`Marked`, release status, a Creative Commons licence URL),
the vendor AI flag and the data-mining term are never masked.

`--table` prints those named columns, one line per file, aligned for reading;
`--tsv` prints the same with tabs and a header line:

```
ht inspect --table --only manifest,container corpus/differential/04-generators/*
ht inspect --tsv a.jpg b.png | cut -f1,2,7
```

Given several paths, one that is a directory or not a supported file type (the
`SOURCE.md` and `expectations.json` in that listing) is left out and named on stderr.
A single such path is an error, and so is a listing with nothing to inspect.

Columns: file · manifest (`Trusted` / `Valid` / `Invalid` / `remote` / `-`) · signer ·
declared source type (with its distance when it sits behind the active manifest) ·
ingredients · actions · xmp (the terms, `present`, `none`, or `n/a` when the marking
source did not look at the file).

## Survival table

`ht survive` answers one question per file and transform: does the marking still
read after this happens to the file?

```
ht survive corpus/differential/04-generators/google-flow__*.jpeg
ht survive --captured corpus/messaging --keep /tmp/derived --long a.jpg b.png
ht survive --suite none,jpeg_q80,webp --json a.jpg > survive.json
```

The default suite is identity, JPEG q95/q80/q70, 50% resize, 10% centre crop, PNG
and lossless-WebP round-trips, computed in memory with the `image` crate: fast and
deterministic, but not libjpeg, so a q80 here is not byte-identical to Photoshop's
q80 (for metadata survival that does not matter — `image` writes no metadata, so a
synthetic transform is always a clean re-encode, which is what most pipelines do).
Real routes cannot be simulated, so files an application actually produced join the
table via `--captured <dir>`, named `<input stem>__<label>.<ext>`; they appear as
`captured:<label>` columns. Every derivative runs through the same registry as
`ht inspect`, and the output is a batch document with `source` and `transform` on
each row. The aggregate view groups by `<generator>__<variant>` and marks each cell
`M` (manifest) / `X` (XMP field): ✓ kept, ✗ stripped, ! broken (still present, no
longer validates), + gained, · nothing to lose. No quality metric is computed:
metadata survival does not depend on PSNR; the watermark robustness ladder will.

A phone photo is often several files in one: the still image, a gain map, and in a
Motion Photo an MP4 clip. `--suite none,multipart` adds five byte-level edits of such
files, which re-encode nothing and leave every byte they do not touch as it was:

| transform | edit |
|---|---|
| `keep_still` | cut right after the still image (gain map and clip go) |
| `drop_clip` | cut where the motion clip starts |
| `cut_clip` | cut in the middle of the motion clip |
| `flip_clip` | flip one bit in the middle of the motion clip |
| `flip_still` | flip one bit in the still's compressed data |

```
ht survive --suite none,multipart --keep /tmp/derived corpus/differential/06-phones/*.jpg
```

The parts are located from the file itself (the first complete JPEG; the container
directory's `MotionPhoto` item). An edit is left out for an input without the part it
needs, named on stderr, and shown as `-` in the table.

## Manifest layer

Layer 1 (`c2pa`) is the `c2pa` feature of `halftone-cli`, on by default. A build with
`--no-default-features` validates no manifest: its `c2pa` row is `not_applicable` and
says that the build has no manifest validation.
`Present` means the manifest validates and the signer chains to a configured trust
anchor (`details.validation_state = Trusted`); a valid signature from an untrusted signer,
or a broken hard binding, is `Inconclusive` with the reason in `details.validation_status`.
The source also reports every `digitalSourceType` the active manifest declares
(`details.digital_source_type`, with assertion, action and JSON path per occurrence),
judged against the same IPTC vocabulary as `marking_metadata` (`halftone_core::dst`,
`details.vocabulary_version`). The two readings are deliberately separate: the manifest
copy is signed, the XMP copy is not, and a report shows both.
Inspection is offline by default: a remote manifest reference is not fetched
(reported as `Inconclusive` with the URL) and OCSP is never consulted.
`ht inspect --fetch-remote-manifests` opts in to fetching remote-only manifests
(e.g. Adobe Firefly downloads): the file is read offline first, the reference must be
`https://` to a host name (no IP literals, no `localhost`), and each fetch has a 20 s
limit. A fetched manifest is validated like an embedded one, with `details.fetched_from`
and `details.fetched_at` and a rationale saying the result depends on that server and
time; the batch row carries `manifest.fetched_from`. Files with an embedded manifest
never touch the network. `survive`, `bench` and the differential harness never fetch.
Do not enable fetching in a service that inspects untrusted uploads: the URL comes from
the file, and a public name can still resolve to a private address.

## Pixel layer (measured, no verdict yet)

`halftone-pixel` is the first crate that decodes pixels (via `image`); still model-free.
`pixel_lattice` measures the period-8 residual energy rhythm left by latent-diffusion
decoders — and equally by earlier JPEG compression re-saved losslessly and by
nearest-neighbour 8× upscales, which the rationale names. PNG and lossless WebP only.
It ships without a threshold: `threshold: None`, verdict always `Inconclusive`,
statistic reported. Its rationale says "measured, not judged"; that is a state of
the source, not a property of the picture.
Promote it by constructing it with the threshold from its calibration file once
`ht bench` has produced one on ≥300 stratified real negatives with zero hits.

## Calibration workflow

```
corpus/
├── real-phone/          # straight off the device
├── real-screenshot/     # your OS screenshots
├── real-messaging/      # same photos after WhatsApp/Telegram
├── gen-sdxl/            # generated locally, native resolution
└── gen-flux/
ht corpus corpus/ --out corpus.json
ht bench corpus.json --fpr 0.01 --stats-out stats.jsonl --calib-dir calib/
```

`bench` runs every statistical source (`jpeg_double`, `pixel_lattice`, later the mark
and blind layers), prints per-class FPR and per-generator TPR at the threshold, and
writes `calib/<source>.calibration.json` in the pack `Calibration` shape — including
`fpr_by_real_source`, which is the number that decides whether a source may leave dark
mode.

## Layout

```
halftone/
├── Cargo.toml                  workspace
├── crates/
│   ├── halftone-core/          Asset, Evidence, Status, EvidenceSource trait, Registry
│   ├── halftone-formats/       file-format reading shared by the layers (JPEG segments, container directory)
│   ├── halftone-c2pa/          layer 1: manifest validation, lineage, trust lists
│   ├── halftone-rubric/        the C2PA asset rubrics, evaluated natively
│   ├── halftone-container/     layer 4: JPEG tables and double compression, PNG, WebP, EXIF, embedded metadata
│   ├── halftone-pixel/         pixel-domain model-free statistics (dark until calibrated)
│   ├── halftone-bench/         eval harness → calibration.json; the survival runner
│   ├── halftone-packs/         trust-list and pack store: signed index, download, verify
│   ├── halftone-report/        per-file HTML and PDF report
│   ├── halftone-cli/           binary `ht`
│   ├── halftone-mark/          layer 2, a stub: no decoder, not built into `ht`, not released
│   └── halftone-blind/         layer 3, a stub: no model, not built into `ht`, not released
├── schemas/                    JSON schemas for an inspection and a batch (semver'd)
├── corpus/differential/        ground truth of the differential test (the files are not committed)
├── scripts/                    Python and fish tooling: corpus, references, preflight
├── docker/                     the reference-tool image and an offline build
├── python/export/              notes for the ONNX export; no script yet
├── packs/                      pack licence texts; no pack yet
├── brand/                      the mark, the lockups, the verdict glyphs
├── testdata/                   small assets for unit tests
└── .github/workflows/          ci (fmt, clippy, tests on Linux, macOS, Windows), the differential
                                test on the public strata, and a manually started run over every stratum
```

## Rules

- Every source records its name and version, and its calibration once it has one.
  Old verdicts stay readable.
- No network unless asked for: `ht packs update`, and `ht inspect
  --fetch-remote-manifests` for a manifest a file only refers to. No telemetry.
- Not for education or hiring decisions. See `halftone-report::NOTICE`.

For the layers that have no source yet, the rules they will be built to:

- `Absent` from a blind source means "not flagged at FPR x", never "human".
- Text: keyed tests first; blind text is feature-gated, reports `Inconclusive` below a
  minimum length, and never emits per-sentence output.

## License

The code in this repository is dual-licensed under either the
[Apache License 2.0](LICENSE-APACHE) or the [MIT License](LICENSE-MIT),
at your option.

Model packs, calibration sets and fingerprint DB updates are separate
works. None is published yet. Eval packs will be under the
[PolyForm Noncommercial License 1.0.0](packs/LICENSE-EVAL.md) and pro
packs under commercial terms. See [COMMERCIAL.md](COMMERCIAL.md)
for what is open and what is planned as paid.

### Name

Forks are welcome under the licenses above. Please don't call a modified
version "Halftone": a report names the tool and the version that made it,
and a fork with different sources, thresholds or models shouldn't be
mistaken for it. "Forked from Halftone" is fine.
