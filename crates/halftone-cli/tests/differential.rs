//! Differential test: Halftone's `marking_metadata` and `c2pa` sources against
//! ExifTool and c2patool ground truth collected by `scripts/differential.py`
//! (run through `scripts/collect.py`, which supplies each stratum's recorded inputs,
//! in the reference image: `scripts/references.py collect`).
//!
//! Corpus location: `$HALFTONE_DIFFERENTIAL_CORPUS`, else `<repo>/corpus/differential`.
//! A relative `$HALFTONE_DIFFERENTIAL_CORPUS` is resolved against the repo root, not
//! the working directory: cargo runs integration tests from the package directory
//! (`crates/halftone-cli`). A corpus named that way must have `expectations.json`,
//! or the test fails: an explicit request that compares nothing is not a pass.
//! Without the variable, a missing corpus prints a notice and passes, so CI
//! without the corpus stays green. Set
//! `HALFTONE_DIFFERENTIAL_BATCH=<file>` to compare a previously produced
//! `ht inspect --batch --json` document instead of running the binary.
//!
//! Files are matched by SHA-256, not path. Every disagreement is printed as one row
//! of a table before the assertion fails, so a run is also the differential log.
//!
//! The ground truth decides which files are compared, so a file it does not list
//! would never be looked at. That is a row too: an image in a stratum folder with no
//! entry in that stratum's `expectations.json` fails the run, with the command that
//! collects it. "N of N files compared" then means every image in the folder, not
//! every image somebody remembered to collect.
//!
//! One change is not a disagreement: a manifest that was `Valid` or `Trusted` when
//! the expectations were collected and now reads `Invalid` because its signing
//! certificate expired, with nothing else new and nothing broken (D-010). The
//! ground truth aged, the file did not. Such rows are printed as
//! `aged since <collected_at>: re-collect` and do not fail the run. A mismatched
//! hash, a failed claim signature, or any other new code still fails.
//!
//! Signing certificate and time-stamp (D-010, D-012): the signer certificate's
//! serial and validity window are compared with what `openssl x509` read in the
//! collector, and the time-stamp status with the one derived from c2patool's
//! `timeStamp.*` codes. Neither ages with the date, so they are compared even on an
//! aged row. Expectations collected before the collector recorded them have no such
//! keys and are not compared.
//!
//! Multi-asset hashes (D-014, D-015): when the collector ran with `--credentio`,
//! Halftone's `details.multi_asset` (C2PA 2.4 §15.12.4) is compared with Credentio's
//! hard-binding results: the multi-asset outcome codes, and each part hash Credentio
//! reports. A part cut short is `mismatch` per §15.12.4 and Credentio reports it as
//! `missingPart` (+ `malformed`); that one recorded disagreement is printed as
//! `known: D-015` and does not fail the run. Anything else different does.
//!
//! Signals rubric: when the collector ran with `--rubrics`, Halftone's
//! `details.signals` (c2pa-rs crJSON, `halftone-rubric`) is compared with the
//! C2PA's own evaluator on Credentio's crJSON, provided both ran the same rubric
//! file. Nodes are matched by manifest label, never by position; a pseudo node's
//! trailing number (an exporter-order artifact) is ignored. Each node's traits and
//! ingredients must agree as sets.
//!
//! Integrity and conformance rubrics: the same collector run also records the
//! C2PA's conformance evaluator on Credentio's crJSON; Halftone's
//! `details.conformance` must agree check by check, per rubric, where both ran the
//! same rubric file. On a file where Halftone's §15.12.4 fallback ran, differences
//! confined to `valid_success` and `well_formed_success` are D-014 (the exports'
//! validation codes differ by design) and are printed as known. Likewise D-011: where
//! the only difference is `well_formed_success` and Halftone's sole structural
//! failure is `claim.malformed` (c2pa-rs decodes Bing's soft-binding assertion and
//! rejects its region unit; Credentio does not decode it).
//! Signals and conformance are not compared for a file where one side had nothing
//! to evaluate: Credentio declined the claim (D-017) or c2pa-rs could not read the
//! store (D-018); such files are printed as known.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

#[derive(Debug)]
struct Disagreement {
    file: String,
    field: &'static str,
    expected: String,
    got: String,
}

/// A validation state that was true at collection time and has since changed on
/// its own because the signing certificate expired (D-010).
#[derive(Debug)]
struct Aged {
    file: String,
    /// The state recorded at collection time (`Valid` or `Trusted`).
    expected: String,
}

/// The containers Halftone reads IPTC IIM from, as the reference tool names them. In
/// any other, IIM fields the reference tool finds are D-021: named, not counted.
const IIM_READ_IN: [&str; 2] = ["image/jpeg", "image/png"];

/// A disagreement with a reference tool that DIFFERENTIAL.md already records and
/// explains. Printed on every run, never counted as a failure.
#[derive(Debug)]
struct Known {
    file: String,
    entry: &'static str,
    detail: String,
}

/// The one code allowed to be new in an aged row.
const EXPIRED: &str = "signingCredential.expired";

/// A code that says the content or the signature is broken. Same rule as the
/// Layer 1 rationale in `halftone-c2pa`: a hash or binding mismatch, or any
/// `claimSignature.*` code other than `.validated`.
fn is_broken(code: &str) -> bool {
    code.ends_with(".mismatch")
        || (code.starts_with("claimSignature.") && !code.ends_with(".validated"))
}

/// Whether a changed validation state is certificate expiry and nothing else: the
/// expectation was `Valid` or `Trusted`, Halftone now says `Invalid`, the only code
/// Halftone reports that the expectation lacks is `signingCredential.expired`, and
/// no code Halftone reports is a broken one. Codes the expectation had and Halftone
/// no longer reports are ignored; trust-list differences are handled elsewhere.
fn is_aged(
    exp_state: Option<&str>,
    exp_codes: &[String],
    got_state: Option<&str>,
    got_codes: &[String],
) -> bool {
    if !matches!(exp_state, Some("Valid" | "Trusted")) || got_state != Some("Invalid") {
        return false;
    }
    if got_codes.iter().any(|c| is_broken(c)) {
        return false;
    }
    let new: Vec<&String> = got_codes
        .iter()
        .filter(|c| !exp_codes.contains(c))
        .collect();
    matches!(new.as_slice(), [only] if only.as_str() == EXPIRED)
}

/// The `code` of every entry in a c2pa `validation_status` array, sorted and deduped.
fn codes_of(status: &Value) -> Vec<String> {
    let mut s: Vec<String> = status
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("code").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    s.sort();
    s.dedup();
    s
}

/// Trust inputs Halftone validates with, repo-relative as the collector records them.
const EKU_CONFIG: &str = "crates/halftone-c2pa/trust/C2PA-EKU-CONFIG.cfg";
const TSA_ANCHORS: &str = "crates/halftone-c2pa/trust/C2PA-TSA-TRUST-LIST.pem";

/// Ground truth collected under other trust inputs than Halftone uses is not
/// comparable: without the vendored EKU list c2pa 0.91 rejects every vendor EKU
/// (D-011). Reported as rows, like any other disagreement.
fn header_disagreements(label: &str, exp: &Value) -> Vec<Disagreement> {
    let mut out = Vec::new();
    if exp["tools"]["c2patool"].is_null() {
        return out; // collected with --no-c2pa: no manifest ground truth to judge
    }
    let mut check = |field: &'static str, want: &str, got: &Value| {
        let got = got.as_str().unwrap_or("null");
        if got != want {
            out.push(Disagreement {
                file: format!("{label}/expectations.json"),
                field,
                expected: want.to_string(),
                got: format!("{got} (re-collect: uv run scripts/references.py collect {label})"),
            });
        }
    };
    check("header.trust_config", EKU_CONFIG, &exp["trust_config"]);
    if !exp["trust_anchors"].is_null() {
        check("header.tsa_anchors", TSA_ANCHORS, &exp["tsa_anchors"]);
    }
    out
}

/// The workspace root, two levels above this package.
/// The extensions the collector looks at (`IMAGE_EXTS` in `scripts/differential.py`),
/// lower case and without the dot. A test below keeps the two lists equal.
const COLLECTED_EXTS: [&str; 8] = ["jpg", "jpeg", "jpe", "png", "webp", "heic", "heif", "avif"];

/// Files under `dir` that the collector would look at and `listed` has no entry for:
/// paths relative to `dir`, with forward slashes as the ground truth writes them,
/// sorted. The walk goes through every level, as the collector's does, with one
/// difference: a subfolder with an `expectations.json` of its own is another corpus
/// and is left to its own run.
///
/// The extension decides, in either case. The collector goes on to ask ExifTool what
/// the file is and records nothing for a file `ht` cannot load, so a mislabelled or
/// stray file with an image extension is reported here as well. It does not belong
/// in the folder: the collector says so once and then never again.
fn unlisted(dir: &Path, listed: &serde_json::Map<String, Value>) -> Vec<String> {
    fn walk(at: &Path, rel: &str, listed: &serde_json::Map<String, Value>, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(at) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if path.is_dir() {
                if !path.join("expectations.json").is_file() {
                    walk(&path, &rel, listed, out);
                }
            } else if path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| COLLECTED_EXTS.contains(&e.to_ascii_lowercase().as_str()))
                && !listed.contains_key(&rel)
            {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", listed, &mut out);
    out.sort();
    out
}

/// One row per unlisted file, naming the command that collects the stratum.
fn unlisted_rows(label: &str, extra: &[String]) -> Vec<Disagreement> {
    extra
        .iter()
        .map(|rel| Disagreement {
            file: format!("{label}/{rel}"),
            field: "file",
            expected: "an entry in the ground truth".into(),
            got: format!(
                "on disk with none, so never compared: collect it \
                 (uv run scripts/references.py collect {label}), or take the file out \
                 of the folder if it does not belong here"
            ),
        })
        .collect()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// Corpora to compare. `$HALFTONE_DIFFERENTIAL_CORPUS` names one directory;
/// otherwise every immediate subdirectory of `<repo>/corpus/differential` (one per
/// stratum) that has an `expectations.json`, plus the root itself if it has one.
fn corpora() -> Vec<PathBuf> {
    if let Some(d) = std::env::var_os("HALFTONE_DIFFERENTIAL_CORPUS") {
        let d = PathBuf::from(d);
        let d = if d.is_relative() {
            repo_root().join(d)
        } else {
            d
        };
        assert!(
            d.join("expectations.json").is_file(),
            "HALFTONE_DIFFERENTIAL_CORPUS names {}, which has no expectations.json",
            d.display()
        );
        return vec![d];
    }
    let root = repo_root().join("corpus").join("differential");
    let mut out = Vec::new();
    if root.join("expectations.json").is_file() {
        out.push(root.clone());
    }
    if let Ok(rd) = std::fs::read_dir(&root) {
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("expectations.json").is_file())
            .collect();
        subs.sort();
        out.extend(subs);
    }
    out
}

/// Run `ht inspect --batch --json` over the files in chunks and return every
/// (summary row, inspection) pair. Reports each chunk on stderr, since the
/// largest stratum takes about a minute.
fn run_ht(label: &str, files: &[PathBuf]) -> Vec<(Value, Value)> {
    if let Some(p) = std::env::var_os("HALFTONE_DIFFERENTIAL_BATCH") {
        let text = std::fs::read_to_string(p).expect("read HALFTONE_DIFFERENTIAL_BATCH");
        return pairs(serde_json::from_str(&text).expect("batch JSON"));
    }
    let started = std::time::Instant::now();
    let mut out = Vec::new();
    let mut done = 0;
    for chunk in files.chunks(40) {
        let res = Command::new(env!("CARGO_BIN_EXE_ht"))
            .arg("inspect")
            .arg("--batch")
            .arg("--json")
            // The rights and identifier values are compared with ExifTool's, in the
            // clear or as keyed fingerprints; they never leave this process.
            .arg("--reveal")
            .args(["--only", "manifest,container"])
            .args(chunk)
            .output()
            .expect("run ht");
        assert!(
            matches!(res.status.code(), Some(0 | 2)),
            "ht exited with {:?}\n{}",
            res.status.code(),
            String::from_utf8_lossy(&res.stderr)
        );
        let text = String::from_utf8(res.stdout).unwrap();
        let batch: Value = serde_json::from_str(text.trim()).expect("batch JSON");
        out.extend(pairs(batch));
        done += chunk.len();
        eprintln!(
            "differential[{label}]: inspected {done} of {} files ({:.0} s)",
            files.len(),
            started.elapsed().as_secs_f64()
        );
    }
    out
}

fn pairs(batch: Value) -> Vec<(Value, Value)> {
    let summary = batch["summary"].as_array().cloned().unwrap_or_default();
    let insps = batch["inspections"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        summary.len(),
        insps.len(),
        "summary/inspections length mismatch"
    );
    summary.into_iter().zip(insps).collect()
}

fn str_set(v: &Value) -> Vec<String> {
    let mut s: Vec<String> = v
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    s.sort();
    s.dedup();
    s
}

fn opt_str(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn show<T: std::fmt::Debug>(t: T) -> String {
    format!("{t:?}")
}

fn evidence<'a>(insp: &'a Value, source: &str) -> Option<&'a Value> {
    insp["evidence"]
        .as_array()?
        .iter()
        .find(|e| e["source"]["name"] == source)
}

/// How a stratum's ground truth records the rights and identifier values ExifTool
/// read, and whether this run can check them.
enum Values {
    /// In the clear: public and synthetic strata, whose values are nobody's secret.
    Clear,
    /// As keyed fingerprints (scripts/lib/corpuskey.py), and the key is on this machine.
    Keyed(Vec<u8>),
    /// As keyed fingerprints this run cannot check; the field names still are.
    Unchecked(String),
}

/// HMAC-SHA256 (RFC 2104), spelled out so the test needs no further dependency.
fn hmac_sha256(key: &[u8], msg: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |x: u8| block.iter().map(|b| b ^ x).collect::<Vec<u8>>();
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(msg)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The corpus key from `$HALFTONE_CORPUS_KEY` (hex) or `~/.config/halftone/corpus.key`.
fn corpus_key() -> Option<Vec<u8>> {
    let text = std::env::var("HALFTONE_CORPUS_KEY").ok().or_else(|| {
        let home = std::env::var_os("HOME")?;
        std::fs::read_to_string(Path::new(&home).join(".config/halftone/corpus.key")).ok()
    })?;
    let text = text.trim();
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    (0..32)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// The fingerprint the collector records for one value: see lib/corpuskey.py.
fn fingerprint(key: &[u8], file: &str, field: &str, value: &str) -> String {
    let msg = [file.as_bytes(), field.as_bytes(), value.as_bytes()].join(&0u8);
    hex(&hmac_sha256(key, &msg)[..16])
}

fn values_mode(header: &Value) -> Values {
    let Some(fp) = header.get("value_fingerprints") else {
        return Values::Clear;
    };
    let Some(key) = corpus_key() else {
        return Values::Unchecked(
            "no corpus key on this machine ($HALFTONE_CORPUS_KEY or ~/.config/halftone/corpus.key)"
                .into(),
        );
    };
    let id = hex(&hmac_sha256(&key, b"halftone corpus key id")[..4]);
    match fp["key_id"].as_str() {
        Some(want) if want == id => Values::Keyed(key),
        want => Values::Unchecked(format!(
            "fingerprinted with key {}, this machine has key {id}: re-collect the stratum",
            want.unwrap_or("?")
        )),
    }
}

/// PLUS fields whose value is a vocabulary term: ExifTool reports the code, the file
/// holds the concept URI.
const PLUS_TERMS: [&str; 5] = [
    "plus:CreditLineRequired",
    "plus:Reuse",
    "plus:ModelReleaseStatus",
    "plus:PropertyReleaseStatus",
    "plus:MinorModelAgeDisclosure",
];

/// One side's list for a source, as comparable strings: `field=value` in the clear,
/// `field#fingerprint` when keyed, `field` alone when the values cannot be checked.
fn listed(items: &Value, file: &str, values: &Values, halftone: bool) -> Vec<String> {
    let mut out: Vec<String> = items
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            let field = i["field"].as_str().unwrap_or("?");
            let value = || {
                let v = i["value"]
                    .as_str()
                    .unwrap_or("<no value: was ht run with --reveal?>");
                match v.strip_prefix("http://ns.useplus.org/ldf/vocab/") {
                    Some(code) if halftone && PLUS_TERMS.contains(&field) => code.to_string(),
                    _ => v.to_string(),
                }
            };
            match values {
                Values::Clear => format!("{field}={}", value()),
                Values::Keyed(key) if halftone => {
                    format!("{field}#{}", fingerprint(key, file, field, &value()))
                }
                Values::Keyed(_) => format!("{field}#{}", i["hmac"].as_str().unwrap_or("?")),
                Values::Unchecked(_) => field.to_string(),
            }
        })
        .collect();
    out.sort();
    out
}

/// vendor_ai_flag, rights_statements, embedded_identifiers, live_photo and
/// composite_statement against ExifTool's reading of the same fields
/// (`exiftool.embedded`, collected under Halftone's field names), and against the
/// intended statuses of the synthetic cases. Ground truth collected before the
/// collector recorded these fields has no such key and is not compared.
fn compare_embedded(
    name: &str,
    file: &str,
    exp: &Value,
    insp: &Value,
    values: &Values,
    out: &mut Vec<Disagreement>,
    known: &mut Vec<Known>,
) {
    let mut push = |field: &'static str, expected: String, got: String| {
        if expected != got {
            out.push(Disagreement {
                file: name.to_string(),
                field,
                expected,
                got,
            });
        }
    };
    let status = |source: &str| {
        evidence(insp, source)
            .map(|e| e["status"].as_str().unwrap_or("").to_string())
            .unwrap_or_else(|| "missing".into())
    };
    let ex = &exp["exiftool"]["embedded"];
    if ex.is_object() {
        let flags = evidence(insp, "vendor_ai_flag").map(|e| &e["details"]["flags"]);
        let of = |field: &str| -> Vec<String> {
            let mut v: Vec<String> = flags
                .and_then(|f| f.as_array())
                .into_iter()
                .flatten()
                .filter(|f| f["field"] == field)
                .filter_map(|f| f["value"].as_str().map(str::to_string))
                .collect();
            v.sort();
            v
        };
        push(
            "vendor_ai.flag",
            show(str_set(&ex["vendor_ai"]["contains_ai_generated_content"])),
            show({
                let mut v = of("ContainsAiGeneratedContent");
                v.dedup();
                v
            }),
        );
        push(
            "vendor_ai.credit_phrase",
            show(ex["vendor_ai"]["credit_phrase"].as_bool().unwrap_or(false)),
            show(!of("Credit").is_empty()),
        );
        for (field, list, source, key) in [
            (
                "rights.statements",
                "rights",
                "rights_statements",
                "statements",
            ),
            (
                "identifiers",
                "identifiers",
                "embedded_identifiers",
                "identifiers",
            ),
        ] {
            let got = evidence(insp, source)
                .map(|e| listed(&e["details"][key], file, values, true))
                .unwrap_or_default();
            let mut want = listed(&ex[list], file, values, false);
            // D-021: Halftone reads IPTC IIM from a JPEG's image-resource block and
            // from a PNG's raw-profile text chunk. ExifTool also finds it in other
            // containers (a TIFF tag, a PSD resource); there those fields are a known
            // blind spot, named and not counted.
            let iim_is_read = IIM_READ_IN
                .iter()
                .any(|mime| exp["exiftool"]["mime"] == *mime);
            if !iim_is_read {
                let missed: Vec<String> = want
                    .iter()
                    .filter(|w| w.starts_with("iim:") && !got.contains(w))
                    .map(|w| w.split(['=', '#']).next().unwrap_or(w).to_string())
                    .collect();
                if !missed.is_empty() {
                    want.retain(|w| !w.starts_with("iim:") || got.contains(w));
                    known.push(Known {
                        file: name.to_string(),
                        entry: "D-021",
                        detail: format!(
                            "IPTC IIM is read from a JPEG and a PNG only: {}",
                            missed.join(", ")
                        ),
                    });
                }
            }
            push(field, show(want), show(got));
        }
        // A Live Photo still is one that carries the identifier it shares with its
        // clip: `live_photo` must be Present exactly when ExifTool reads that field.
        let wants_live = ex["identifiers"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|i| i["field"] == "apple:ContentIdentifier");
        let got_live = evidence(insp, "live_photo").is_some_and(|e| e["status"] == "present");
        push("live_photo.present", show(wants_live), show(got_live));
    }
    // The composite statement: the number ExifTool reads from EXIF CompositeImage, and
    // Present exactly when it is 2 or 3. Ground truth collected before 2026-11-27 has
    // no such key and is not compared; the run says for how many files (see
    // `lacks_composite`).
    if let Some(want) = ex.get("composite_image") {
        let source = evidence(insp, "composite_statement");
        let got = source.map_or(Value::Null, |e| e["details"]["value"].clone());
        push(
            "composite_statement.value",
            want.to_string(),
            got.to_string(),
        );
        let wants_present = matches!(want.as_u64(), Some(2 | 3));
        let got_present = source.is_some_and(|e| e["status"] == "present");
        push(
            "composite_statement.present",
            show(wants_present),
            show(got_present),
        );
    }
    // The synthetic cases also state what each source must say.
    for (field, key, source) in [
        ("intended.vendor_ai.status", "vendor_ai", "vendor_ai_flag"),
        ("intended.rights.status", "rights", "rights_statements"),
        (
            "intended.identifiers.status",
            "identifiers",
            "embedded_identifiers",
        ),
    ] {
        if let Some(want) = exp["halftone"][key]["status"].as_str() {
            push(field, want.to_string(), status(source));
        }
    }
}

/// True when a file's ground truth records embedded fields but was collected before
/// the composite statement was one of them, so that field is not compared for it.
fn lacks_composite(exp: &Value) -> bool {
    exp["exiftool"]["embedded"]
        .as_object()
        .is_some_and(|e| !e.contains_key("composite_image"))
}

/// Compare one file. `trust_exact` is whether c2patool ran with the same anchors as ht.
/// Disagreements go to `out`; validation states that aged by certificate expiry go
/// to `aged` instead.
fn compare_file(
    name: &str,
    exp: &Value,
    row: &Value,
    insp: &Value,
    trust_exact: bool,
    out: &mut Vec<Disagreement>,
    aged: &mut Vec<Aged>,
) {
    let mut push = |field: &'static str, expected: String, got: String| {
        if expected != got {
            out.push(Disagreement {
                file: name.to_string(),
                field,
                expected,
                got,
            });
        }
    };

    // ---- container: marking_metadata vs exiftool -------------------------------
    let ex = &exp["exiftool"];
    if ex.get("error").is_none() {
        let mime = ex["mime"].as_str().unwrap_or("");
        let marking_ev = evidence(insp, "marking_metadata");
        // ExifTool's MIME for the HEIF family: image/heic (HEVC), image/heif
        // (generic mif1), image/avif. Halftone reads XMP items from all three.
        let applicable = matches!(
            mime,
            "image/jpeg" | "image/png" | "image/webp" | "image/heic" | "image/heif" | "image/avif"
        );
        let status = marking_ev
            .map(|e| e["status"].as_str().unwrap_or("").to_string())
            .unwrap_or_else(|| "missing".into());
        if !applicable {
            push("marking.applicable", "not_applicable".into(), status);
        } else {
            push(
                "marking.ran",
                "ran".into(),
                if status == "not_applicable" || status == "missing" {
                    status
                } else {
                    "ran".into()
                },
            );
            let xmp_packets = row["marking"]["xmp_packets"].as_u64();
            push(
                "xmp_present",
                show(ex["xmp_present"].as_bool().unwrap_or(false)),
                show(xmp_packets.map(|n| n > 0).unwrap_or(false)),
            );
            push(
                "xmp.digital_source_type",
                show(str_set(&ex["digital_source_type"])),
                show(str_set(&row["marking"]["digital_source_type"])),
            );
            let iim = marking_ev.map(|e| &e["details"]["iim"]);
            push(
                "iim.originating_program",
                show(opt_str(&ex["iim_originating_program"])),
                show(iim.and_then(|i| opt_str(&i["originating_program"]))),
            );
            push(
                "iim.program_version",
                show(opt_str(&ex["iim_program_version"])),
                show(iim.and_then(|i| opt_str(&i["program_version"]))),
            );
            // data_mining_reservation vs ExifTool's reading of plus:DataMining.
            // Ground truth collected before the collector recorded the field has no
            // such key and is not compared; a re-collection adds it.
            if ex.get("data_mining").is_some() {
                let dm = evidence(insp, "data_mining_reservation");
                push(
                    "xmp.data_mining",
                    show(str_set(&ex["data_mining"])),
                    show(
                        dm.map(|e| str_set(&e["details"]["data_mining"]))
                            .unwrap_or_default(),
                    ),
                );
            }
        }
    }

    // ---- intended verdicts (synthetic strata) -----------------------------------
    // cases.json, merged by the collector, states what marking_metadata must say.
    let want = &exp["halftone"];
    if want.is_object() {
        let status = evidence(insp, "marking_metadata")
            .map(|e| e["status"].as_str().unwrap_or("").to_string())
            .unwrap_or_else(|| "missing".into());
        push(
            "intended.marking.status",
            want["status"].as_str().unwrap_or("").to_string(),
            status,
        );
        push(
            "intended.marking.digital_source_type",
            show(str_set(&want["digital_source_type"])),
            show(str_set(&row["marking"]["digital_source_type"])),
        );
        // The `dm_*` cases also state what data_mining_reservation must say.
        let want_dm = &want["data_mining"];
        if want_dm.is_object() {
            let dm = evidence(insp, "data_mining_reservation");
            push(
                "intended.data_mining.status",
                want_dm["status"].as_str().unwrap_or("").to_string(),
                dm.map(|e| e["status"].as_str().unwrap_or("").to_string())
                    .unwrap_or_else(|| "missing".into()),
            );
            push(
                "intended.data_mining.codes",
                show(str_set(&want_dm["codes"])),
                show(
                    dm.map(|e| str_set(&e["details"]["data_mining"]))
                        .unwrap_or_default(),
                ),
            );
        }
    }

    // ---- manifest: c2pa vs c2patool ---------------------------------------------
    let ct = &exp["c2patool"];
    let c2pa_ev = evidence(insp, "c2pa");
    let layer_enabled = c2pa_ev
        .map(|e| {
            !e["rationale"]
                .as_str()
                .unwrap_or("")
                .contains("built without")
        })
        .unwrap_or(false);
    if ct.is_object() && ct.get("remote_manifest").is_some() && layer_enabled {
        // Only a reference to a remote manifest: neither tool fetches it. Halftone
        // must say Inconclusive (a container is there, unverifiable here), never
        // Present or Absent.
        let status = c2pa_ev
            .map(|e| e["status"].as_str().unwrap_or("").to_string())
            .unwrap_or_default();
        push("c2pa.remote_manifest", "inconclusive".into(), status);
    }
    if ct.is_object() && ct.get("error").is_some() && layer_enabled {
        // c2patool refused the file (remote manifest, unknown algorithm, prerelease
        // claim…). Halftone may say whatever it likes except Present.
        let status = c2pa_ev
            .map(|e| e["status"].as_str().unwrap_or("").to_string())
            .unwrap_or_default();
        push(
            "c2pa.reader_error_not_present",
            "not present".into(),
            if status == "present" {
                status
            } else {
                "not present".into()
            },
        );
    }
    if ct.is_object() && ct.get("error").is_none() && layer_enabled {
        let exp_present = ct["present"].as_bool();
        let state = opt_str(&row["manifest"]["validation_state"]);
        push(
            "c2pa.present",
            show(exp_present.unwrap_or(false)),
            show(state.is_some()),
        );
        if exp_present == Some(true) && state.is_some() {
            let exp_state = opt_str(&ct["validation_state"]);
            let accept = match (exp_state.as_deref(), state.as_deref()) {
                (Some("Valid"), Some("Trusted")) if !trust_exact => true,
                (a, b) => a == b,
            };
            if !accept {
                let exp_codes = str_set(&ct["validation_codes"]);
                let got_codes = c2pa_ev
                    .map(|e| codes_of(&e["details"]["validation_status"]))
                    .unwrap_or_default();
                if is_aged(
                    exp_state.as_deref(),
                    &exp_codes,
                    state.as_deref(),
                    &got_codes,
                ) {
                    aged.push(Aged {
                        file: name.to_string(),
                        expected: exp_state.unwrap_or_default(),
                    });
                } else {
                    push("c2pa.validation_state", show(exp_state), show(state));
                }
            }
            push(
                "c2pa.issuer",
                show(opt_str(&ct["issuer"])),
                show(opt_str(&row["manifest"]["issuer"])),
            );
            push(
                "c2pa.claim_generator",
                show(opt_str(&ct["claim_generator"])),
                show(opt_str(&row["manifest"]["claim_generator"])),
            );
            push(
                "c2pa.digital_source_type",
                show(str_set(&ct["digital_source_type"])),
                show(str_set(&row["manifest"]["digital_source_type"])),
            );

            // ---- provenance lineage (D-013) ---------------------------------------
            // Expectations collected before the lineage fields existed lack the key;
            // compare only when the collector recorded it (null counts as recorded).
            if ct.get("generative_depth").is_some() {
                push(
                    "c2pa.generative_depth",
                    show(ct["generative_depth"].as_u64()),
                    show(row["manifest"]["generative_depth"].as_u64()),
                );
                push(
                    "c2pa.lineage_digital_source_type",
                    show(str_set(&ct["lineage_digital_source_type"])),
                    show(str_set(&row["manifest"]["lineage_digital_source_type"])),
                );
            }

            // ---- signing certificate and time-stamp (D-010, D-012) ------------------
            if ct.get("signing_cert").is_some() {
                let cert = &ct["signing_cert"];
                let got_serial = opt_str(&row["manifest"]["signing_cert_serial"]);
                match cert.get("error").and_then(Value::as_str) {
                    // The collector could not read the certificate. Only a row when
                    // Halftone did read one: then the two readings differ.
                    Some(e) => {
                        if got_serial.is_some() {
                            push(
                                "c2pa.signing_cert.serial",
                                format!("unread by the collector: {e}"),
                                show(got_serial),
                            );
                        }
                    }
                    None => {
                        let got_cert = c2pa_ev.map(|e| &e["details"]["signing_cert"]);
                        push(
                            "c2pa.signing_cert.serial",
                            show(opt_str(&cert["serial"])),
                            show(got_serial),
                        );
                        push(
                            "c2pa.signing_cert.not_before",
                            show(opt_str(&cert["not_before"])),
                            show(got_cert.and_then(|c| opt_str(&c["not_before"]))),
                        );
                        push(
                            "c2pa.signing_cert.not_after",
                            show(opt_str(&cert["not_after"])),
                            show(opt_str(&row["manifest"]["signing_cert_not_after"])),
                        );
                    }
                }
            }
            if ct.get("time_stamp").is_some() {
                push(
                    "c2pa.time_stamp",
                    show(opt_str(&ct["time_stamp"])),
                    show(opt_str(&row["manifest"]["time_stamp"])),
                );
            }
        }
    }
}

/// Halftone's multi-asset outcome in Credentio's words (`match`, `mismatch`,
/// `missingPart`, `malformed`); empty when Halftone did not evaluate it.
fn halftone_multi_asset(ma: &Value) -> Vec<String> {
    ma["code"]
        .as_str()
        .and_then(|c| c.strip_prefix("assertion.multiAssetHash."))
        .map(|w| vec![w.to_string()])
        .unwrap_or_default()
}

/// A part's hash result in Credentio's words. A part cut short is a mismatch
/// (§15.12.4); `absent`, `missing` and unchecked parts have no hash result.
fn part_word(result: &Value) -> Option<&'static str> {
    match result.as_str() {
        Some("match") => Some("match"),
        Some("mismatch" | "truncated") => Some("mismatch"),
        _ => None,
    }
}

/// Whether a multi-asset disagreement is D-015: Halftone says `mismatch` because an
/// optional part is cut short, and Credentio says `missingPart` for it instead.
fn is_d015(want: &[String], got: &[String], ma: &Value) -> bool {
    let truncated_optional = ma["parts"].as_array().is_some_and(|ps| {
        ps.iter()
            .any(|p| p["result"] == "truncated" && p["optional"] == true)
    });
    got == ["mismatch"] && truncated_optional && want.iter().any(|w| w == "missingPart")
}

/// Files whose signals and conformance cannot be compared because one side had
/// nothing to evaluate. Checked before those two comparisons; the hard-binding
/// comparison (`compare_credentio`) still runs.
///
/// - D-017: Credentio declined the claim (`com.google.unsupportedSpecVersion`, seen on
///   version-1 claims). Its crJSON carries no validation results, so the rubrics
///   report every check as met without anything having been evaluated.
/// - D-018: c2pa-rs could not read the store (c2patool recorded an error and no
///   validation state) and Halftone wrote no `details.signals`, so there is no
///   Halftone crJSON to evaluate.
fn rubric_exemption(exp: &Value, insp: &Value) -> Option<(&'static str, String)> {
    let declined = exp["credentio"]["failures"]
        .as_array()
        .is_some_and(|f| f.iter().any(|c| c == "com.google.unsupportedSpecVersion"));
    if declined {
        return Some((
            "D-017",
            "credentio declined the claim (com.google.unsupportedSpecVersion); \
             signals and conformance not compared"
                .into(),
        ));
    }
    let ct = &exp["c2patool"];
    let unreadable = ct["validation_state"].is_null() && ct["error"].is_string();
    let no_signals = evidence(insp, "c2pa").is_none_or(|ev| !ev["details"]["signals"].is_object());
    if unreadable && no_signals {
        return Some((
            "D-018",
            format!(
                "c2pa-rs could not read the store ({}); signals and conformance not compared",
                ct["error"].as_str().unwrap_or("")
            ),
        ));
    }
    None
}

/// Compare Halftone's §15.12.4 result with Credentio's (D-014). Only when the
/// collector ran with `--credentio` and the c2pa layer is built in.
fn compare_credentio(
    name: &str,
    exp: &Value,
    insp: &Value,
    out: &mut Vec<Disagreement>,
    known: &mut Vec<Known>,
) {
    let cr = &exp["credentio"];
    if !cr.is_object() || cr.get("error").is_some() || cr["present"] != true {
        return;
    }
    let Some(ev) = evidence(insp, "c2pa") else {
        return;
    };
    if ev["rationale"]
        .as_str()
        .unwrap_or("")
        .contains("built without")
    {
        return;
    }
    let ma = &ev["details"]["multi_asset"];
    let want = str_set(&cr["multi_asset"]);
    let got = halftone_multi_asset(ma);
    if want != got {
        if is_d015(&want, &got, ma) {
            known.push(Known {
                file: name.to_string(),
                entry: "D-015",
                detail: format!("credentio {} vs halftone {}", show(&want), show(&got)),
            });
        } else {
            out.push(Disagreement {
                file: name.to_string(),
                field: "credentio.multi_asset",
                expected: show(&want),
                got: if got.is_empty() && !ma.is_null() {
                    format!(
                        "not evaluated: {}",
                        ma["reason"].as_str().unwrap_or("no reason recorded")
                    )
                } else {
                    show(&got)
                },
            });
        }
    }
    // Every part hash Credentio reports must have the same result in Halftone.
    if let Some(parts) = cr["parts"].as_object() {
        for (label, res) in parts {
            let ours = ma["parts"]
                .as_array()
                .and_then(|ps| ps.iter().find(|p| p["hash_assertion"] == label.as_str()))
                .and_then(|p| part_word(&p["result"]));
            let theirs = res.as_str();
            if ours != theirs {
                out.push(Disagreement {
                    file: format!("{name} [{label}]"),
                    field: "credentio.part",
                    expected: show(theirs),
                    got: show(ours),
                });
            }
        }
    }
}

/// A pseudo node's label ends in `_<n>`, a graph-node number that depends on the
/// exporter's manifest order; everything before it (the parent's label and the
/// ingredient title) does not. Real manifest labels are compared as they are.
fn signal_label(label: &str) -> String {
    match label.rsplit_once('_') {
        Some((head, n))
            if label.starts_with("urn:c2pa:pseudo:")
                && !n.is_empty()
                && n.chars().all(|c| c.is_ascii_digit()) =>
        {
            head.to_string()
        }
        _ => label.to_string(),
    }
}

/// A node's ingredients as sorted `label relationship` strings: exporters may list
/// a manifest's assertions in different orders, and with them its ingredients.
fn signal_ingredients(node: &Value) -> Vec<String> {
    let mut v: Vec<String> = node["ingredients"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|i| {
                    let l = i["label"].as_str().map_or("?".to_string(), signal_label);
                    format!("{l} {}", i["relationship"].as_str().unwrap_or("-"))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Nodes by normalised label.
fn signal_nodes(v: &Value) -> std::collections::BTreeMap<String, &Value> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|n| Some((signal_label(n["label"].as_str()?), n)))
                .collect()
        })
        .unwrap_or_default()
}

/// Compare Halftone's `details.signals` (c2pa-rs crJSON, native evaluator) with the
/// C2PA's evaluator on Credentio's crJSON. Only when the collector ran with
/// `--rubrics` and both sides ran the same rubric file (by SHA-256): nodes are
/// matched by label, never by position, and each node's inception and
/// transformation traits and its ingredients must agree as sets. Returns how many
/// reference nodes were compared, so a run can say what "no disagreements" covers.
fn compare_signals(
    name: &str,
    exp: &Value,
    rubric_sha256: Option<&str>,
    insp: &Value,
    out: &mut Vec<Disagreement>,
) -> usize {
    let sg = &exp["signals"];
    if !sg.is_object() || sg.get("error").is_some() || sg["present"] != true {
        return 0;
    }
    let Some(ev) = evidence(insp, "c2pa") else {
        return 0;
    };
    if ev["rationale"]
        .as_str()
        .unwrap_or("")
        .contains("built without")
    {
        return 0;
    }
    let mut push = |file: String, field: &'static str, expected: String, got: String| {
        out.push(Disagreement {
            file,
            field,
            expected,
            got,
        });
    };
    let hs = &ev["details"]["signals"];
    if !hs.is_object() || hs.get("error").is_some() {
        let got = hs
            .get("error")
            .map_or("no details.signals".to_string(), |e| format!("error: {e}"));
        push(name.to_string(), "signals", "nodes".into(), got);
        return 0;
    }
    if let Some(want) = rubric_sha256 {
        let got = hs["rubric"]["sha256"].as_str();
        if got != Some(want) {
            // Different rubric files: nothing below is comparable.
            push(name.to_string(), "signals.rubric", want.into(), show(got));
            return 0;
        }
    }
    let ref_errors = sg["statement_errors"].as_u64().unwrap_or(0);
    let our_errors = hs["errors"].as_array().map_or(0, Vec::len) as u64;
    if ref_errors != our_errors {
        push(
            name.to_string(),
            "signals.statement_errors",
            ref_errors.to_string(),
            our_errors.to_string(),
        );
    }
    let (want, got) = (signal_nodes(&sg["nodes"]), signal_nodes(&hs["nodes"]));
    for (label, w) in &want {
        let file = format!("{name} [{}]", label.trim_start_matches("urn:c2pa:"));
        let Some(g) = got.get(label) else {
            push(file, "signals.node", "present".into(), "absent".into());
            continue;
        };
        for field in ["inception", "transformation"] {
            let (a, b) = (str_set(&w[field]), str_set(&g[field]));
            if a != b {
                let f = if field == "inception" {
                    "signals.inception"
                } else {
                    "signals.transformation"
                };
                push(file.clone(), f, show(&a), show(&b));
            }
        }
        let (a, b) = (signal_ingredients(w), signal_ingredients(g));
        if a != b {
            push(file.clone(), "signals.ingredients", show(&a), show(&b));
        }
    }
    for label in got.keys().filter(|l| !want.contains_key(*l)) {
        let file = format!("{name} [{}]", label.trim_start_matches("urn:c2pa:"));
        push(file, "signals.node", "absent".into(), "present".into());
    }
    want.len()
}

/// The integrity checks that read the validation codes for well-formedness and
/// validity: where Credentio applies C2PA 2.4 §15.12.4 and c2pa-rs does not (D-014),
/// their crJSON exports carry different codes, and these two checks read them.
const D014_CHECKS: [&str; 2] = ["valid_success", "well_formed_success"];

/// The integrity rubric's text for a not-met `well_formed_success` lists the failure
/// codes after its last ": ". D-011 check (2): since c2pa 0.91, c2pa-rs decodes
/// soft-binding assertions and reports Bing's (`com.microsoft.invismark.1`, region
/// unit "percentage", which the 2.4 CDDL does not allow) as `claim.malformed`;
/// Credentio does not decode them. True when that is the only structural failure.
fn only_claim_malformed(results: &Value) -> bool {
    results
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["trait"] == "well_formed_success")
        .and_then(|r| r["text"].as_str())
        .and_then(|t| t.rsplit_once(": "))
        .is_some_and(|(_, codes)| codes.trim() == "claim.malformed")
}

/// A rubric's checks as `category trait` -> outcomes (sorted, normally one).
fn conformance_checks(
    v: &Value,
    list: &str,
) -> std::collections::BTreeMap<(String, String), Vec<String>> {
    let mut m: std::collections::BTreeMap<(String, String), Vec<String>> =
        std::collections::BTreeMap::new();
    for c in v[list].as_array().into_iter().flatten() {
        let key = (
            c["category"].as_str().unwrap_or("?").to_string(),
            c["trait"].as_str().unwrap_or("?").to_string(),
        );
        m.entry(key)
            .or_default()
            .push(c["outcome"].as_str().unwrap_or("?").to_string());
    }
    m.values_mut().for_each(|v| v.sort());
    m
}

/// Compare Halftone's `details.conformance` (c2pa-rs crJSON, `halftone-rubric`) with
/// the C2PA's conformance evaluator on Credentio's crJSON, rubric by rubric, check
/// by check, where both ran the same rubric file (by SHA-256). On a file where
/// Halftone's §15.12.4 fallback ran, disagreements confined to the validity and
/// well-formedness checks are D-014: the two exports carry different validation
/// codes, by design. Returns how many reference checks were compared.
fn compare_conformance(
    name: &str,
    exp: &Value,
    shas: &Value,
    insp: &Value,
    out: &mut Vec<Disagreement>,
    known: &mut Vec<Known>,
) -> usize {
    let cf = &exp["conformance"];
    if !cf.is_object() || cf.get("error").is_some() || cf["present"] != true {
        return 0;
    }
    let Some(ev) = evidence(insp, "c2pa") else {
        return 0;
    };
    if ev["rationale"]
        .as_str()
        .unwrap_or("")
        .contains("built without")
    {
        return 0;
    }
    let hs = &ev["details"]["conformance"];
    if !hs["rubrics"].is_array() {
        let got = hs
            .get("error")
            .map_or("no details.conformance".to_string(), |e| {
                format!("error: {e}")
            });
        out.push(Disagreement {
            file: name.to_string(),
            field: "conformance",
            expected: "rubrics".into(),
            got,
        });
        return 0;
    }
    let fallback_ran = ev["details"]["multi_asset"].is_object();
    let mut compared = 0;
    for (id, theirs) in cf["rubrics"].as_object().into_iter().flatten() {
        let file = format!("{name} [{id}]");
        let Some(ours) = hs["rubrics"]
            .as_array()
            .and_then(|rs| rs.iter().find(|r| r["id"] == id.as_str()))
        else {
            out.push(Disagreement {
                file,
                field: "conformance.rubric",
                expected: "evaluated".into(),
                got: "absent".into(),
            });
            continue;
        };
        if let Some(want) = shas[id.as_str()].as_str()
            && ours["sha256"].as_str() != Some(want)
        {
            // Different rubric files: nothing below is comparable.
            out.push(Disagreement {
                file,
                field: "conformance.rubric",
                expected: want.into(),
                got: show(ours["sha256"].as_str()),
            });
            continue;
        }
        match (theirs.get("error").is_some(), ours.get("error").is_some()) {
            (true, true) => continue,
            (false, false) => {}
            (t, _) => {
                out.push(Disagreement {
                    file,
                    field: "conformance.evaluated",
                    expected: if t {
                        "rejected".into()
                    } else {
                        "evaluated".into()
                    },
                    got: if t {
                        "evaluated".into()
                    } else {
                        "rejected".into()
                    },
                });
                continue;
            }
        }
        let (want, got) = (
            conformance_checks(theirs, "checks"),
            conformance_checks(ours, "results"),
        );
        compared += want.values().map(Vec::len).sum::<usize>();
        let keys: std::collections::BTreeSet<_> = want.keys().chain(got.keys()).collect();
        let differing: Vec<_> = keys
            .into_iter()
            .filter(|k| want.get(*k) != got.get(*k))
            .collect();
        if differing.is_empty() {
            continue;
        }
        let describe = |m: &std::collections::BTreeMap<(String, String), Vec<String>>,
                        k: &(String, String)| {
            m.get(k).map_or("absent".to_string(), |v| v.join(","))
        };
        let d011 = differing.iter().all(|(_, t)| t == "well_formed_success")
            && differing.iter().all(|k| {
                want.get(*k).is_some_and(|v| v == &["met"])
                    && got.get(*k).is_some_and(|v| v == &["not_met"])
            })
            && only_claim_malformed(&ours["results"]);
        if d011 {
            known.push(Known {
                file,
                entry: "D-011",
                detail: "well_formed_success: credentio met vs halftone not_met (claim.malformed, \
                         soft-binding region unit)"
                    .into(),
            });
            continue;
        }
        if fallback_ran
            && differing
                .iter()
                .all(|(_, t)| D014_CHECKS.contains(&t.as_str()))
        {
            let detail = differing
                .iter()
                .map(|k| {
                    format!(
                        "{}: credentio {} vs halftone {}",
                        k.1,
                        describe(&want, k),
                        describe(&got, k)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            known.push(Known {
                file,
                entry: "D-014",
                detail,
            });
            continue;
        }
        for k in differing {
            out.push(Disagreement {
                file: format!("{name} [{id}: {}]", k.1),
                field: "conformance.check",
                expected: describe(&want, k),
                got: describe(&got, k),
            });
        }
    }
    compared
}

fn render(rows: &[Disagreement]) -> String {
    let mut s = String::from("| file | field | expected | halftone |\n|---|---|---|---|\n");
    for d in rows {
        s.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            d.file, d.field, d.expected, d.got
        ));
    }
    s
}

#[test]
#[ignore = "needs corpus/differential on disk; run by the differential workflow or the nightly runner"]
fn halftone_agrees_with_exiftool_and_c2patool() {
    let dirs = corpora();
    if dirs.is_empty() {
        eprintln!("differential: no corpus with expectations.json; skipped");
        return;
    }
    let mut all: Vec<Disagreement> = Vec::new();
    let mut total_aged = 0;
    let mut total_files = 0;
    let mut total_compared = 0;
    for dir in &dirs {
        let exp: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("expectations.json")).unwrap())
                .expect("expectations.json");
        let trust_exact = !exp["trust_anchors"].is_null();
        // Generated strata (03-synthetic) are re-made on each machine and embed the
        // writer version in their bytes; they are matched by file name.
        let by_name = exp["match_by"].as_str() == Some("name");
        let files_obj = exp["files"].as_object().expect("files object");
        let label = dir
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let collected_at = exp["collected_at"].as_str().unwrap_or("undated");
        let values = values_mode(&exp);
        // Only hand ht files that exist: one missing file would abort the whole
        // batch. Missing ones are reported as rows instead.
        let mut dis = Vec::new();
        dis.extend(header_disagreements(&label, &exp));
        let mut files: Vec<PathBuf> = Vec::new();
        for k in files_obj.keys() {
            let p = dir.join(k);
            if p.is_file() {
                files.push(p);
            } else {
                dis.push(Disagreement {
                    file: format!("{label}/{k}"),
                    field: "file",
                    expected: "present on disk".into(),
                    got: "missing (fetch the stratum: scripts/refresh-public-strata.py)".into(),
                });
            }
        }
        // Images in the folder that the ground truth does not list. Nothing below
        // would ever look at them.
        let extra = unlisted(dir, files_obj);
        if !extra.is_empty() {
            println!(
                "differential[{label}]: {} file(s) on disk have no ground truth",
                extra.len()
            );
        }
        if files.is_empty() {
            // None of this stratum's files are on this machine: it is a private
            // stratum (generators, phones, messaging) or an unfetched public one.
            // Skip with a notice rather than 80 "missing" rows; the CI workflow
            // separately asserts that the public strata fetched. Files that are
            // here without ground truth are still rows.
            println!(
                "differential[{label}]: skipped, none of its {} files are on disk",
                files_obj.len()
            );
            all.extend(unlisted_rows(&label, &extra));
            continue;
        }
        dis.extend(unlisted_rows(&label, &extra));

        let results = run_ht(&label, &files);
        let keyed: HashMap<String, (Value, Value)> = results
            .into_iter()
            .filter_map(|(row, insp)| {
                let key = if by_name {
                    Path::new(row["path"].as_str()?)
                        .file_name()?
                        .to_string_lossy()
                        .into_owned()
                } else {
                    row["sha256"].as_str()?.to_string()
                };
                Some((key, (row, insp)))
            })
            .collect();

        let mut compared = 0;
        let mut aged: Vec<Aged> = Vec::new();
        let mut known: Vec<Known> = Vec::new();
        let (mut signal_files, mut signal_nodes) = (0usize, 0usize);
        let (mut conformance_files, mut conformance_checks) = (0usize, 0usize);
        let mut without_composite = 0usize;
        for (name, e) in files_obj {
            if !dir.join(name).is_file() {
                continue; // already reported as missing
            }
            without_composite += usize::from(lacks_composite(e));
            let sha = e["sha256"].as_str().unwrap_or("");
            let key = if by_name {
                Path::new(name)
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                sha.to_string()
            };
            let name = format!("{label}/{name}");
            match keyed.get(&key) {
                Some((row, insp)) => {
                    compared += 1;
                    compare_file(&name, e, row, insp, trust_exact, &mut dis, &mut aged);
                    let file = name.strip_prefix(&format!("{label}/")).unwrap_or(&name);
                    compare_embedded(&name, file, e, insp, &values, &mut dis, &mut known);
                    compare_credentio(&name, e, insp, &mut dis, &mut known);
                    if let Some((entry, detail)) = rubric_exemption(e, insp) {
                        known.push(Known {
                            file: name.clone(),
                            entry,
                            detail,
                        });
                    } else {
                        let n = compare_signals(
                            &name,
                            e,
                            exp["signals_rubric"]["sha256"].as_str(),
                            insp,
                            &mut dis,
                        );
                        if n > 0 {
                            signal_files += 1;
                            signal_nodes += n;
                        }
                        let c = compare_conformance(
                            &name,
                            e,
                            &exp["conformance_rubrics"],
                            insp,
                            &mut dis,
                            &mut known,
                        );
                        if c > 0 {
                            conformance_files += 1;
                            conformance_checks += c;
                        }
                    }
                }
                None => dis.push(Disagreement {
                    file: name,
                    field: "file",
                    expected: if by_name {
                        "matched by name".into()
                    } else {
                        format!("sha256 {sha}")
                    },
                    got: "not in ht output (missing, unreadable, or bytes changed)".into(),
                }),
            }
        }
        println!(
            "differential[{label}]: {compared} of {} files compared, {} disagreements (ground truth collected {collected_at})",
            files_obj.len(),
            dis.len(),
        );
        if without_composite > 0 {
            println!(
                "differential[{label}]: composite statement not compared on {without_composite} file(s): this ground truth predates it; collect the stratum again to include it"
            );
        }
        match &values {
            Values::Clear => {}
            Values::Keyed(_) => println!(
                "differential[{label}]: rights and identifier values compared by keyed fingerprint"
            ),
            Values::Unchecked(why) => println!(
                "differential[{label}]: rights and identifier values not compared, field names only: {why}"
            ),
        }
        if signal_files > 0 {
            println!(
                "differential[{label}]: signals rubric compared on {signal_nodes} nodes in {signal_files} files"
            );
        }
        if conformance_files > 0 {
            println!(
                "differential[{label}]: integrity and conformance rubrics compared on {conformance_checks} checks in {conformance_files} files"
            );
        }
        for a in &aged {
            println!(
                "differential[{label}]: {}: {} -> Invalid ({EXPIRED}), aged since {collected_at}: re-collect",
                a.file, a.expected
            );
        }
        for k in &known {
            println!(
                "differential[{label}]: {}: known: {} ({}), not counted",
                k.file, k.entry, k.detail
            );
        }
        total_aged += aged.len();
        total_files += files_obj.len();
        total_compared += compared;
        all.extend(dis);
    }
    println!(
        "differential: {total_compared} of {total_files} files across {} corpora, {} disagreements",
        dirs.len(),
        all.len(),
    );
    if total_aged > 0 {
        println!(
            "differential: {total_aged} validation state(s) aged by certificate expiry, not counted as disagreements; re-collect those strata with scripts/references.py collect"
        );
    }
    assert!(
        all.is_empty(),
        "{} disagreement(s):\n{}",
        all.len(),
        render(&all)
    );
}

// ---- files without ground truth: a scratch folder, no corpus needed --------------

#[cfg(test)]
mod unlisted_rule {
    use super::*;

    /// A scratch stratum folder holding `files` (empty files; only names matter).
    fn stratum(name: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ht-unlisted-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"").unwrap();
        }
        dir
    }

    fn listed(names: &[&str]) -> serde_json::Map<String, Value> {
        names
            .iter()
            .map(|n| (n.to_string(), serde_json::json!({})))
            .collect()
    }

    #[test]
    fn a_fully_collected_folder_has_nothing_unlisted() {
        let dir = stratum(
            "clean",
            &[
                "a.jpg",
                "b.PNG",
                "sub/c.heic",
                "expectations.json",
                "SOURCE.md",
            ],
        );
        assert!(unlisted(&dir, &listed(&["a.jpg", "b.PNG", "sub/c.heic"])).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_image_added_after_the_collection_is_found_at_any_level_and_in_either_case() {
        // This is what happened on 2026-11-24: nine new files, a run of "401 of 401".
        let dir = stratum(
            "added",
            &[
                "old__1.jpg",
                "ipad__home__screenshot__s01__1.PNG",
                "airdrop__file__x__p1__1.JPG",
                "sub/new.HEIC",
                "sub/old.webp",
                "expectations.json",
            ],
        );
        let got = unlisted(&dir, &listed(&["old__1.jpg", "sub/old.webp"]));
        assert_eq!(
            got,
            [
                "airdrop__file__x__p1__1.JPG",
                "ipad__home__screenshot__s01__1.PNG",
                "sub/new.HEIC"
            ]
        );
        let rows = unlisted_rows("10-messaging", &got);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].file, "10-messaging/airdrop__file__x__p1__1.JPG");
        assert_eq!(rows[0].field, "file");
        assert!(
            rows[0]
                .got
                .contains("uv run scripts/references.py collect 10-messaging"),
            "{}",
            rows[0].got
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_the_collector_does_not_look_at_is_not_reported() {
        // Notes, the ground truth itself, a Live Photo's clip, a raw file, and a name
        // that only ends like an image's.
        let dir = stratum(
            "others",
            &[
                "SOURCE.md",
                "expectations.json",
                "cases.json",
                "IMG_0001.MOV",
                "capture.dng",
                "notes.jpg.txt",
                "png",
            ],
        );
        assert!(unlisted(&dir, &listed(&[])).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_folder_with_its_own_ground_truth_is_another_corpus() {
        // The root may hold an `expectations.json` beside the strata; each stratum's
        // files are then that stratum's to account for.
        let dir = stratum(
            "nested",
            &[
                "root.jpg",
                "04-generators/expectations.json",
                "04-generators/gen.jpg",
                "plain/also.png",
            ],
        );
        assert_eq!(unlisted(&dir, &listed(&[])), ["plain/also.png", "root.jpg"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_key_is_matched_as_written() {
        // A re-grab under another extension case is a new name: the old entry would
        // be reported as missing, the new file here.
        let dir = stratum("case", &["a.JPG"]);
        let got = unlisted(&dir, &listed(&["a.jpg"]));
        // On a case-insensitive volume the name on disk is still the one written.
        assert_eq!(got, ["a.JPG"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_extension_list_is_the_collectors() {
        let script = repo_root().join("scripts").join("differential.py");
        let text = std::fs::read_to_string(&script)
            .unwrap_or_else(|e| panic!("{}: {e}", script.display()));
        let line = text
            .lines()
            .find(|l| l.starts_with("IMAGE_EXTS = {"))
            .expect("scripts/differential.py defines IMAGE_EXTS on one line");
        let mut theirs: Vec<String> = line
            .split('"')
            .skip(1)
            .step_by(2)
            .map(|e| e.trim_start_matches('.').to_string())
            .collect();
        theirs.sort();
        let mut ours: Vec<String> = COLLECTED_EXTS.iter().map(|e| e.to_string()).collect();
        ours.sort();
        assert_eq!(ours, theirs, "COLLECTED_EXTS and IMAGE_EXTS differ");
    }
}

// ---- ageing rule: fabricated expectation / result pairs, no corpus needed -------

#[cfg(test)]
mod aged_rule {
    use super::*;

    fn v(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn canva_after_expiry_is_aged() {
        // D-010 as observed: Valid with untrusted on the 10th, Invalid with
        // expired + untrusted on the 20th, hash unchanged.
        assert!(is_aged(
            Some("Valid"),
            &v(&["signingCredential.untrusted"]),
            Some("Invalid"),
            &v(&["signingCredential.expired", "signingCredential.untrusted"]),
        ));
    }

    #[test]
    fn trusted_after_expiry_is_aged() {
        assert!(is_aged(
            Some("Trusted"),
            &[],
            Some("Invalid"),
            &v(&["signingCredential.expired"]),
        ));
    }

    #[test]
    fn codes_the_expectation_had_may_disappear() {
        assert!(is_aged(
            Some("Valid"),
            &v(&["signingCredential.untrusted"]),
            Some("Invalid"),
            &v(&["signingCredential.expired"]),
        ));
    }

    #[test]
    fn hash_mismatch_is_not_aged() {
        assert!(!is_aged(
            Some("Valid"),
            &v(&["signingCredential.untrusted"]),
            Some("Invalid"),
            &v(&[
                "assertion.dataHash.mismatch",
                "signingCredential.expired",
                "signingCredential.untrusted",
            ]),
        ));
    }

    #[test]
    fn failed_claim_signature_is_not_aged() {
        assert!(!is_aged(
            Some("Valid"),
            &[],
            Some("Invalid"),
            &v(&["claimSignature.missing", "signingCredential.expired"]),
        ));
    }

    #[test]
    fn broken_code_already_in_expectation_still_fails() {
        // Not new, but broken: never aged.
        assert!(!is_aged(
            Some("Valid"),
            &v(&["assertion.dataHash.mismatch"]),
            Some("Invalid"),
            &v(&["assertion.dataHash.mismatch", "signingCredential.expired"]),
        ));
    }

    #[test]
    fn another_new_code_is_not_aged() {
        assert!(!is_aged(
            Some("Valid"),
            &[],
            Some("Invalid"),
            &v(&["signingCredential.expired", "signingCredential.revoked"]),
        ));
    }

    #[test]
    fn invalid_without_expiry_is_not_aged() {
        assert!(!is_aged(
            Some("Valid"),
            &v(&["signingCredential.untrusted"]),
            Some("Invalid"),
            &v(&["signingCredential.untrusted"]),
        ));
    }

    #[test]
    fn only_valid_or_trusted_to_invalid_counts() {
        let exp = v(&["signingCredential.expired"]);
        assert!(!is_aged(Some("Invalid"), &[], Some("Invalid"), &exp));
        assert!(!is_aged(Some("Valid"), &[], Some("Trusted"), &exp));
        assert!(!is_aged(None, &[], Some("Invalid"), &exp));
        assert!(!is_aged(Some("Valid"), &[], None, &exp));
    }

    #[test]
    fn codes_of_reads_the_c2pa_shape() {
        let status = serde_json::json!([
            {"code": "signingCredential.untrusted", "explanation": "x"},
            {"code": "signingCredential.expired"},
            {"code": "signingCredential.expired"},
            {"explanation": "no code"}
        ]);
        assert_eq!(
            codes_of(&status),
            v(&["signingCredential.expired", "signingCredential.untrusted"])
        );
        assert!(codes_of(&Value::Null).is_empty());
    }
}

#[cfg(test)]
mod header_rule {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_eku_config_is_a_row() {
        let exp = json!({"tools": {"c2patool": "c2patool 0.28.0"},
                         "trust_anchors": "x.pem", "tsa_anchors": TSA_ANCHORS,
                         "trust_config": null});
        let rows = header_disagreements("04-generators", &exp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].field, "header.trust_config");
    }

    #[test]
    fn complete_header_is_clean() {
        let exp = json!({"tools": {"c2patool": "c2patool 0.28.0"},
                         "trust_anchors": "x.pem", "tsa_anchors": TSA_ANCHORS,
                         "trust_config": EKU_CONFIG});
        assert!(header_disagreements("01-c2pa-rs", &exp).is_empty());
    }

    #[test]
    fn no_c2patool_needs_nothing() {
        let exp = json!({"tools": {"c2patool": null}, "trust_config": null});
        assert!(header_disagreements("02-exiftool", &exp).is_empty());
    }
}

// ---- signing certificate and time-stamp: fabricated rows, no corpus needed -----

#[cfg(test)]
mod shelf_life_rule {
    use super::*;
    use serde_json::json;

    const CANVA: &str = "1D529F6E94B0FF2F728E5A20F5E91098A3C0CEF5";
    const NOT_BEFORE: &str = "2026-10-07T23:53:55Z";
    const NOT_AFTER: &str = "2026-10-15T23:53:55Z";

    fn canva_cert() -> Value {
        json!({"serial": CANVA, "not_before": NOT_BEFORE, "not_after": NOT_AFTER})
    }

    /// Expectation for an October Canva file, with the given certificate and status.
    fn expectation(cert: Value, ts: Value) -> Value {
        json!({
            "exiftool": {"error": "not under test"},
            "c2patool": {
                "present": true,
                "validation_state": "Valid",
                "validation_codes": ["signingCredential.untrusted"],
                "issuer": "Canva",
                "claim_generator": "c2pa-rs 0.89.3",
                "digital_source_type": [],
                "signing_cert": cert,
                "time_stamp": ts
            }
        })
    }

    /// Halftone's summary row and inspection for the same file.
    fn halftone(serial: Option<&str>, not_after: &str, ts: &str) -> (Value, Value) {
        let row = json!({"manifest": {
            "validation_state": "Valid",
            "issuer": "Canva",
            "claim_generator": "c2pa-rs 0.89.3",
            "digital_source_type": [],
            "signing_cert_serial": serial,
            "signing_cert_not_after": not_after,
            "time_stamp": ts
        }});
        let insp = json!({"evidence": [{
            "source": {"name": "c2pa"},
            "status": "inconclusive",
            "rationale": "fabricated",
            "details": {
                "validation_status": [],
                "signing_cert": {"serial": serial, "not_before": NOT_BEFORE, "not_after": not_after}
            }
        }]});
        (row, insp)
    }

    fn fields(exp: &Value, ht: &(Value, Value)) -> Vec<&'static str> {
        let mut out = Vec::new();
        let mut aged = Vec::new();
        compare_file(
            "04-generators/x.png",
            exp,
            &ht.0,
            &ht.1,
            true,
            &mut out,
            &mut aged,
        );
        out.iter().map(|d| d.field).collect()
    }

    #[test]
    fn agreement_is_clean() {
        let exp = expectation(canva_cert(), json!("none"));
        assert!(fields(&exp, &halftone(Some(CANVA), NOT_AFTER, "none")).is_empty());
    }

    #[test]
    fn a_different_certificate_is_a_row() {
        let exp = expectation(canva_cert(), json!("none"));
        let got = fields(
            &exp,
            &halftone(
                Some("693A9EF0575A9E62DEED4BBAA0B200D133C71ABB"),
                "2026-10-15T23:52:11Z",
                "none",
            ),
        );
        assert_eq!(
            got,
            ["c2pa.signing_cert.serial", "c2pa.signing_cert.not_after"]
        );
    }

    #[test]
    fn a_different_status_is_a_row() {
        // D-012: Bing's time-stamp is untrusted, not absent.
        let exp = expectation(canva_cert(), json!("untrusted"));
        assert_eq!(
            fields(&exp, &halftone(Some(CANVA), NOT_AFTER, "none")),
            ["c2pa.time_stamp"]
        );
    }

    #[test]
    fn expectations_without_the_fields_are_not_compared() {
        let mut exp = expectation(canva_cert(), json!("none"));
        let ct = exp["c2patool"].as_object_mut().unwrap();
        ct.remove("signing_cert");
        ct.remove("time_stamp");
        assert!(fields(&exp, &halftone(Some(CANVA), NOT_AFTER, "untrusted")).is_empty());
    }

    #[test]
    fn collector_error_is_a_row_only_when_halftone_read_a_certificate() {
        let exp = expectation(json!({"error": "c2patool --certs: exit 1"}), json!("none"));
        assert_eq!(
            fields(&exp, &halftone(Some(CANVA), NOT_AFTER, "none")),
            ["c2pa.signing_cert.serial"]
        );
        assert!(fields(&exp, &halftone(None, NOT_AFTER, "none")).is_empty());
    }
}

// ---- Credentio comparison: fabricated results, no corpus needed (D-014, D-015) ----

#[cfg(test)]
mod credentio_rule {
    use super::*;
    use serde_json::json;

    fn exp(multi: &[&str], parts: Value) -> Value {
        json!({"credentio": {"present": true, "multi_asset": multi, "parts": parts}})
    }

    fn insp(multi_asset: Value) -> Value {
        json!({"evidence": [{"source": {"name": "c2pa"}, "rationale": "",
                             "details": {"multi_asset": multi_asset}}]})
    }

    fn ma(code: Option<&str>, parts: Value) -> Value {
        json!({"code": code, "parts": parts})
    }

    fn run(e: &Value, i: &Value) -> (Vec<Disagreement>, Vec<Known>) {
        let (mut out, mut known) = (Vec::new(), Vec::new());
        compare_credentio("f", e, i, &mut out, &mut known);
        (out, known)
    }

    #[test]
    fn agreement_on_a_removed_clip() {
        let e = exp(&["match"], json!({"c2pa.hash.data.part": "match"}));
        let i = insp(ma(
            Some("assertion.multiAssetHash.match"),
            json!([{"hash_assertion": "c2pa.hash.data.part", "optional": false, "result": "match"},
                   {"hash_assertion": "c2pa.hash.data.part__2", "optional": true, "result": "absent"}]),
        ));
        let (out, known) = run(&e, &i);
        assert!(out.is_empty(), "{out:?}");
        assert!(known.is_empty());
    }

    #[test]
    fn a_truncated_optional_part_is_the_known_d015() {
        let e = exp(
            &["malformed", "missingPart"],
            json!({"c2pa.hash.data.part": "match"}),
        );
        let i = insp(ma(
            Some("assertion.multiAssetHash.mismatch"),
            json!([{"hash_assertion": "c2pa.hash.data.part", "optional": false, "result": "match"},
                   {"hash_assertion": "c2pa.hash.data.part__2", "optional": true, "result": "truncated"}]),
        ));
        let (out, known) = run(&e, &i);
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].entry, "D-015");
    }

    #[test]
    fn a_different_part_result_is_a_disagreement() {
        let e = exp(&["mismatch"], json!({"c2pa.hash.data.part__2": "mismatch"}));
        let i = insp(ma(
            Some("assertion.multiAssetHash.mismatch"),
            json!([{"hash_assertion": "c2pa.hash.data.part__2", "optional": true, "result": "match"}]),
        ));
        let (out, _) = run(&e, &i);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].field, "credentio.part");
    }

    #[test]
    fn not_evaluating_what_credentio_evaluated_is_a_disagreement() {
        let e = exp(&["match"], json!({}));
        let i = insp(
            json!({"code": null, "reason": "c2pa.hash.data.part__1 is not confirmed as part of the signed claim", "parts": []}),
        );
        let (out, _) = run(&e, &i);
        assert_eq!(out.len(), 1);
        assert!(out[0].got.starts_with("not evaluated"), "{}", out[0].got);
    }

    #[test]
    fn nothing_to_compare_without_credentio() {
        let (out, known) = run(&json!({}), &insp(Value::Null));
        assert!(out.is_empty() && known.is_empty());
    }
}

// ---- Signals rubric comparison: fabricated results, no corpus needed ----

#[cfg(test)]
mod signals_rule {
    use super::*;
    use serde_json::json;

    const SHA: &str = "0502e989";

    fn node(label: &str, inc: &[&str], tr: &[&str], ing: Value) -> Value {
        json!({"label": label, "inception": inc, "transformation": tr, "ingredients": ing})
    }

    fn exp(nodes: Value) -> Value {
        json!({"signals": {"present": true, "nodes": nodes, "statement_errors": 0}})
    }

    fn insp(nodes: Value, sha: &str) -> Value {
        json!({"evidence": [{"source": {"name": "c2pa"}, "rationale": "",
            "details": {"signals": {"rubric": {"sha256": sha}, "nodes": nodes, "errors": []}}}]})
    }

    fn run(e: &Value, i: &Value) -> Vec<Disagreement> {
        let mut out = Vec::new();
        compare_signals("f", e, Some(SHA), i, &mut out);
        out
    }

    #[test]
    fn the_count_is_the_reference_nodes_compared() {
        let mut out = Vec::new();
        assert_eq!(
            compare_signals("f", &exp(fold()), Some(SHA), &insp(fold(), SHA), &mut out),
            1
        );
        assert_eq!(
            compare_signals("f", &json!({}), Some(SHA), &insp(fold(), SHA), &mut out),
            0
        );
        assert!(out.is_empty());
    }

    fn fold() -> Value {
        json!([node(
            "urn:c2pa:416184a8",
            &["inception:signal_capturedMedia"],
            &["transformation:signal_ambiguousActions"],
            json!([])
        )])
    }

    #[test]
    fn agreement_whatever_the_node_order() {
        let chain = json!([
            node(
                "urn:c2pa:edit",
                &[],
                &["transformation:signal_perceptibleGenAI"],
                json!([{"label": "urn:c2pa:cam", "relationship": "parentOf"}])
            ),
            node(
                "urn:c2pa:cam",
                &["inception:signal_capturedMedia"],
                &[],
                json!([])
            ),
        ]);
        let mut reversed = chain.clone();
        reversed.as_array_mut().unwrap().reverse();
        assert!(run(&exp(chain), &insp(reversed, SHA)).is_empty());
        assert!(run(&exp(fold()), &insp(fold(), SHA)).is_empty());
    }

    #[test]
    fn pseudo_node_numbers_are_not_compared() {
        let mk = |n: u32| {
            json!([
                node(
                    "urn:c2pa:top",
                    &["inception:signal_mediaUnknownProvenance"],
                    &[],
                    json!([{"label": format!("urn:c2pa:pseudo:urn:c2pa:top:photo.jpg_{n}"), "relationship": "parentOf"}])
                ),
                node(
                    &format!("urn:c2pa:pseudo:urn:c2pa:top:photo.jpg_{n}"),
                    &["inception:signal_capturedMedia"],
                    &[],
                    json!([])
                ),
            ])
        };
        assert!(run(&exp(mk(1)), &insp(mk(3), SHA)).is_empty());
    }

    #[test]
    fn a_differing_trait_is_one_row_naming_the_node() {
        let ours = json!([node(
            "urn:c2pa:416184a8",
            &["inception:signal_capturedMedia"],
            &[],
            json!([])
        )]);
        let out = run(&exp(fold()), &insp(ours, SHA));
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].field, "signals.transformation");
        assert_eq!(out[0].file, "f [416184a8]");
        assert!(out[0].expected.contains("ambiguousActions"));
    }

    #[test]
    fn missing_and_extra_nodes_are_rows() {
        let ours = json!([node("urn:c2pa:other", &[], &[], json!([]))]);
        let out = run(&exp(fold()), &insp(ours, SHA));
        let fields: Vec<(&str, &str)> = out.iter().map(|d| (d.field, d.got.as_str())).collect();
        assert_eq!(
            fields,
            vec![("signals.node", "absent"), ("signals.node", "present")]
        );
    }

    #[test]
    fn another_rubric_is_one_row_and_nothing_else() {
        let out = run(&exp(fold()), &insp(json!([]), "ffff"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].field, "signals.rubric");
    }

    #[test]
    fn nothing_to_compare_without_reference_signals_or_a_c2pa_build() {
        assert!(run(&json!({}), &insp(fold(), SHA)).is_empty());
        assert!(
            run(
                &json!({"signals": {"error": "no crJSON (exit 1)"}}),
                &insp(fold(), SHA)
            )
            .is_empty()
        );
        let built_without = json!({"evidence": [{"source": {"name": "c2pa"},
            "rationale": "Halftone was built without the c2pa feature", "details": null}]});
        assert!(run(&exp(fold()), &built_without).is_empty());
        let no_details =
            json!({"evidence": [{"source": {"name": "c2pa"}, "rationale": "", "details": {}}]});
        assert_eq!(run(&exp(fold()), &no_details)[0].field, "signals");
    }
}

// ---- Conformance comparison: fabricated results, no corpus needed ----

#[cfg(test)]
mod conformance_rule {
    use super::*;
    use serde_json::json;

    const SHA: &str = "f87ece6f";

    fn check(trait_name: &str, outcome: &str) -> Value {
        json!({"category": "validation", "trait": trait_name, "outcome": outcome})
    }

    fn exp(checks: Value) -> Value {
        json!({"conformance": {"present": true, "rubrics": {"integrity": {"checks": checks}}}})
    }

    fn insp(results: Value, multi_asset: bool) -> Value {
        let mut details = json!({"conformance": {"rubrics": [{"id": "integrity", "sha256": SHA, "results": results}]}});
        if multi_asset {
            details["multi_asset"] = json!({"outcome": "match"});
        }
        json!({"evidence": [{"source": {"name": "c2pa"}, "rationale": "", "details": details}]})
    }

    fn run(e: &Value, i: &Value) -> (usize, Vec<Disagreement>, Vec<Known>) {
        let (mut out, mut known) = (Vec::new(), Vec::new());
        let n = compare_conformance("f", e, &json!({"integrity": SHA}), i, &mut out, &mut known);
        (n, out, known)
    }

    fn six(valid: &str) -> Value {
        json!([
            check("well_formed_data_present", "met"),
            check("well_formed_success", "met"),
            check("valid_data_present", "met"),
            check("valid_success", valid),
            check("trusted_data_present", "met"),
            check("trusted_success", "met"),
        ])
    }

    #[test]
    fn agreement_counts_every_reference_check() {
        let (n, out, known) = run(&exp(six("met")), &insp(six("met"), false));
        assert_eq!((n, out.len(), known.len()), (6, 0, 0));
    }

    #[test]
    fn a_differing_check_is_one_row_naming_rubric_and_check() {
        let (_, out, known) = run(&exp(six("met")), &insp(six("not_met"), false));
        assert!(known.is_empty());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].file, "f [integrity: valid_success]");
        assert_eq!(
            (out[0].expected.as_str(), out[0].got.as_str()),
            ("met", "not_met")
        );
    }

    #[test]
    fn validity_differences_after_the_fallback_are_d014() {
        let (n, out, known) = run(&exp(six("met")), &insp(six("not_met"), true));
        assert_eq!((n, out.len()), (6, 0));
        assert_eq!(known[0].entry, "D-014");
        assert!(
            known[0]
                .detail
                .contains("valid_success: credentio met vs halftone not_met")
        );
    }

    #[test]
    fn other_differences_after_the_fallback_are_not_excused() {
        let mut ours = six("not_met");
        ours[5] = check("trusted_success", "not_met");
        let (_, out, known) = run(&exp(six("met")), &insp(ours, true));
        assert!(known.is_empty());
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn a_check_on_one_side_only_is_a_row() {
        let mut ours = six("met");
        ours.as_array_mut().unwrap().pop();
        let (_, out, _) = run(&exp(six("met")), &insp(ours, false));
        assert_eq!(
            (out[0].expected.as_str(), out[0].got.as_str()),
            ("met", "absent")
        );
    }

    #[test]
    fn another_rubric_file_is_one_row_and_nothing_else() {
        let (mut out, mut known) = (Vec::new(), Vec::new());
        let n = compare_conformance(
            "f",
            &exp(six("met")),
            &json!({"integrity": "ffff"}),
            &insp(six("not_met"), false),
            &mut out,
            &mut known,
        );
        assert_eq!((n, out.len()), (0, 1));
        assert_eq!(out[0].field, "conformance.rubric");
    }

    #[test]
    fn rejection_must_agree() {
        let theirs = json!({"conformance": {"present": true, "rubrics": {"integrity": {"error": "evaluator failed"}}}});
        let rejected = json!({"evidence": [{"source": {"name": "c2pa"}, "rationale": "", "details": {"conformance": {"rubrics": [{"id": "integrity", "sha256": SHA, "error": "x"}]}}}]});
        assert_eq!(run(&theirs, &rejected).1.len(), 0);
        let out = run(&theirs, &insp(six("met"), false)).1;
        assert_eq!(out[0].field, "conformance.evaluated");
    }

    fn with_text(mut checks: Value, trait_name: &str, text: &str) -> Value {
        for c in checks.as_array_mut().unwrap() {
            if c["trait"] == trait_name {
                c["text"] = json!(text);
            }
        }
        checks
    }

    fn six_wf(wf: &str) -> Value {
        let mut v = six("met");
        v[1] = check("well_formed_success", wf);
        v
    }

    #[test]
    fn bings_claim_malformed_alone_is_d011() {
        let ours = with_text(
            six_wf("not_met"),
            "well_formed_success",
            "Found structural failures: claim.malformed",
        );
        let (n, out, known) = run(&exp(six("met")), &insp(ours, false));
        assert_eq!((n, out.len()), (6, 0), "{out:?}");
        assert_eq!(known[0].entry, "D-011");
    }

    #[test]
    fn claim_malformed_with_another_code_is_not_excused() {
        let ours = with_text(
            six_wf("not_met"),
            "well_formed_success",
            "Found structural failures: claim.malformed, assertion.cbor.invalid",
        );
        let (_, out, known) = run(&exp(six("met")), &insp(ours, false));
        assert!(known.is_empty());
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn claim_malformed_plus_another_differing_check_is_not_excused() {
        let mut ours = with_text(
            six_wf("not_met"),
            "well_formed_success",
            "Found structural failures: claim.malformed",
        );
        ours[5] = check("trusted_success", "not_met");
        let (_, out, known) = run(&exp(six("met")), &insp(ours, false));
        assert!(known.is_empty());
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn the_other_direction_is_not_d011() {
        // Credentio not met, Halftone met: not the D-011 shape.
        let ours = six("met");
        let theirs = with_text(
            six_wf("not_met"),
            "well_formed_success",
            "Found structural failures: claim.malformed",
        );
        let (_, out, known) = run(&exp(theirs), &insp(ours, false));
        assert!(known.is_empty());
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn nothing_to_compare_without_reference_results_or_a_c2pa_build() {
        assert_eq!(run(&json!({}), &insp(six("met"), false)).0, 0);
        assert_eq!(
            run(
                &json!({"conformance": {"error": "no crJSON (exit 1)"}}),
                &insp(six("met"), false)
            )
            .0,
            0
        );
        let built_without = json!({"evidence": [{"source": {"name": "c2pa"}, "rationale": "built without the c2pa feature", "details": null}]});
        assert!(run(&exp(six("met")), &built_without).1.is_empty());
        let missing =
            json!({"evidence": [{"source": {"name": "c2pa"}, "rationale": "", "details": {}}]});
        assert_eq!(run(&exp(six("met")), &missing).1[0].field, "conformance");
    }
}

#[cfg(test)]
mod rubric_exemption_rule {
    use super::*;
    use serde_json::json;

    fn insp(details: Value) -> Value {
        json!({"evidence": [{"source": {"name": "c2pa"}, "details": details}]})
    }

    #[test]
    fn declined_claim_is_d017() {
        let e = json!({"credentio": {"failures": ["com.google.unsupportedSpecVersion"]},
                       "c2patool": {"validation_state": "Valid"}});
        let got = rubric_exemption(&e, &insp(json!({"signals": {"nodes": []}})));
        assert_eq!(got.map(|(k, _)| k), Some("D-017"));
    }

    #[test]
    fn unreadable_store_without_halftone_signals_is_d018() {
        let e = json!({"credentio": {"failures": ["signingCredential.invalid"]},
                       "c2patool": {"present": null, "validation_state": null, "error": "Error: unknown algorithm"}});
        let (k, d) = rubric_exemption(&e, &insp(json!({}))).unwrap();
        assert_eq!(k, "D-018");
        assert!(d.contains("unknown algorithm"));
    }

    #[test]
    fn unreadable_store_with_halftone_signals_is_compared() {
        let e = json!({"c2patool": {"validation_state": null, "error": "Error: x"}});
        assert!(rubric_exemption(&e, &insp(json!({"signals": {"nodes": []}}))).is_none());
    }

    #[test]
    fn ordinary_files_are_compared() {
        let e = json!({"credentio": {"failures": []}, "c2patool": {"validation_state": "Trusted"}});
        assert!(rubric_exemption(&e, &insp(json!({"signals": {"nodes": []}}))).is_none());
        let invalid = json!({"credentio": {"failures": ["assertion.dataHash.mismatch"]},
                             "c2patool": {"validation_state": "Invalid"}});
        assert!(rubric_exemption(&invalid, &insp(json!({}))).is_none());
    }
}

#[cfg(test)]
mod composite_rule {
    use super::*;
    use serde_json::json;

    /// What Halftone reported, as the one source this rule reads.
    fn inspection(status: &str, value: Value) -> Value {
        json!({ "evidence": [
            { "source": { "name": "composite_statement" }, "status": status,
              "details": { "value": value } },
        ]})
    }

    /// Ground truth with the three older embedded fields empty and this one as given.
    fn truth(composite: Option<Value>) -> Value {
        let mut embedded = json!({
            "vendor_ai": { "contains_ai_generated_content": [], "credit_phrase": false },
            "rights": [], "identifiers": [],
        });
        if let Some(c) = composite {
            embedded["composite_image"] = c;
        }
        json!({ "exiftool": { "mime": "image/jpeg", "embedded": embedded } })
    }

    fn rows(exp: &Value, insp: &Value) -> Vec<(String, String, String)> {
        let (mut out, mut known) = (Vec::new(), Vec::new());
        compare_embedded(
            "s/a.jpg",
            "a.jpg",
            exp,
            insp,
            &Values::Clear,
            &mut out,
            &mut known,
        );
        assert!(known.is_empty());
        out.into_iter()
            .map(|d| (d.field.to_string(), d.expected, d.got))
            .collect()
    }

    #[test]
    fn the_number_and_the_status_agree_for_every_defined_value_and_for_none() {
        for (value, status) in [
            (json!(2), "present"),
            (json!(3), "present"),
            (json!(1), "absent"),
            (json!(0), "inconclusive"),
            (Value::Null, "absent"),
        ] {
            let got = rows(
                &truth(Some(value.clone())),
                &inspection(status, value.clone()),
            );
            assert!(got.is_empty(), "{value}: {got:?}");
        }
    }

    #[test]
    fn another_number_is_a_row_and_so_is_a_status_that_does_not_follow_from_it() {
        // ExifTool reads 3, Halftone 2: both composites, so the number is the one row.
        let got = rows(&truth(Some(json!(3))), &inspection("present", json!(2)));
        assert_eq!(
            got,
            [("composite_statement.value".into(), "3".into(), "2".into())]
        );
        // ExifTool reads the field, Halftone does not: both rows.
        let got = rows(&truth(Some(json!(2))), &inspection("absent", Value::Null));
        let fields: Vec<&str> = got.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(
            fields,
            ["composite_statement.value", "composite_statement.present"]
        );
        // The same number and the wrong status for it.
        let got = rows(&truth(Some(json!(1))), &inspection("present", json!(1)));
        assert_eq!(
            got,
            [(
                "composite_statement.present".into(),
                "false".into(),
                "true".into()
            )]
        );
        // The source did not run at all.
        let got = rows(&truth(Some(json!(2))), &json!({ "evidence": [] }));
        assert_eq!(got.len(), 2, "{got:?}");
    }

    #[test]
    fn ground_truth_from_before_the_field_is_not_compared_and_is_counted() {
        let old = truth(None);
        assert!(rows(&old, &inspection("present", json!(2))).is_empty());
        assert!(lacks_composite(&old));
        // Collected with the field, whatever it holds: compared, so not counted.
        assert!(!lacks_composite(&truth(Some(Value::Null))));
        assert!(!lacks_composite(&truth(Some(json!(2)))));
        // No embedded fields recorded at all: nothing this notice is about.
        assert!(!lacks_composite(&json!({ "exiftool": {} })));
        assert!(!lacks_composite(&json!({})));
    }
}

#[cfg(test)]
mod embedded_values {
    use super::*;
    use serde_json::json;

    #[test]
    fn hmac_matches_rfc_4231_and_the_collector() {
        // RFC 4231, test case 2.
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // The same key, file, field and value through scripts/lib/corpuskey.py.
        let key: Vec<u8> = (0u8..32).collect();
        assert_eq!(
            fingerprint(&key, "a.jpg", "exif:Artist", "Ada Example"),
            "7f4df0ef231ec0d6e81df843981d45fa"
        );
        assert_eq!(
            hex(&hmac_sha256(&key, b"halftone corpus key id")[..4]),
            "f21ba467"
        );
    }

    fn inspection(statements: Value, identifiers: Value, flags: Value) -> Value {
        json!({ "evidence": [
            { "source": { "name": "rights_statements" }, "status": "present",
              "details": { "statements": statements } },
            { "source": { "name": "embedded_identifiers" }, "status": "present",
              "details": { "identifiers": identifiers } },
            { "source": { "name": "vendor_ai_flag" }, "status": "present",
              "details": { "flags": flags } },
        ]})
    }

    #[test]
    fn clear_and_keyed_values_agree_or_disagree_alike() {
        let key: Vec<u8> = (0u8..32).collect();
        let insp = inspection(
            json!([{ "field": "plus:ModelReleaseStatus", "value": "http://ns.useplus.org/ldf/vocab/MR-NON" }]),
            json!([{ "field": "exif:Artist", "value": "Ada Example" }]),
            json!([{ "field": "ContainsAiGeneratedContent", "value": "Yes" }]),
        );
        let embedded = |artist: Value| {
            json!({ "exiftool": { "mime": "image/jpeg", "embedded": {
                "vendor_ai": { "contains_ai_generated_content": ["Yes"], "credit_phrase": false },
                "rights": [{ "field": "plus:ModelReleaseStatus", "value": "MR-NON",
                             "hmac": fingerprint(&key, "a.jpg", "plus:ModelReleaseStatus", "MR-NON") }],
                "identifiers": [artist],
            }}})
        };
        let run = |exp: &Value, values: &Values| {
            let (mut out, mut known) = (Vec::new(), Vec::new());
            compare_embedded("s/a.jpg", "a.jpg", exp, &insp, values, &mut out, &mut known);
            assert!(known.is_empty());
            out.into_iter().map(|d| d.field).collect::<Vec<_>>()
        };
        // In the clear.
        assert!(
            run(
                &embedded(json!({ "field": "exif:Artist", "value": "Ada Example" })),
                &Values::Clear
            )
            .is_empty()
        );
        assert_eq!(
            run(
                &embedded(json!({ "field": "exif:Artist", "value": "Someone Else" })),
                &Values::Clear
            ),
            ["identifiers"]
        );
        // Keyed: the same verdicts from fingerprints alone.
        let fp = |v: &str| json!({ "field": "exif:Artist", "hmac": fingerprint(&key, "a.jpg", "exif:Artist", v) });
        assert!(run(&embedded(fp("Ada Example")), &Values::Keyed(key.clone())).is_empty());
        assert_eq!(
            run(&embedded(fp("Someone Else")), &Values::Keyed(key.clone())),
            ["identifiers"]
        );
        // Without the key the field names are still compared, the values are not.
        let unchecked = Values::Unchecked("no key".into());
        assert!(run(&embedded(fp("Someone Else")), &unchecked).is_empty());
        assert_eq!(
            run(
                &embedded(json!({ "field": "iim:By-line", "hmac": "00" })),
                &unchecked
            ),
            ["identifiers"]
        );
        // Ground truth from before these fields: nothing to compare.
        assert!(run(&json!({ "exiftool": {} }), &Values::Clear).is_empty());
    }

    #[test]
    fn iim_in_a_container_it_is_not_read_from_is_a_known_blind_spot() {
        let insp = inspection(
            json!([{ "field": "photoshop:Credit", "value": "Agency" }]),
            json!([]),
            json!([]),
        );
        let exp = |mime: &str| {
            json!({ "exiftool": { "mime": mime, "embedded": {
                "vendor_ai": { "contains_ai_generated_content": [], "credit_phrase": false },
                "rights": [{ "field": "iim:Credit", "value": "Agency" },
                           { "field": "photoshop:Credit", "value": "Agency" }],
                "identifiers": [],
            }}})
        };
        let run = |mime: &str| {
            let (mut out, mut known) = (Vec::new(), Vec::new());
            compare_embedded(
                "s/a",
                "a",
                &exp(mime),
                &insp,
                &Values::Clear,
                &mut out,
                &mut known,
            );
            let known: Vec<(&str, String)> =
                known.iter().map(|k| (k.entry, k.detail.clone())).collect();
            (out.len(), known)
        };
        assert_eq!(
            run("image/tiff"),
            (
                0,
                vec![(
                    "D-021",
                    "IPTC IIM is read from a JPEG and a PNG only: iim:Credit".to_string()
                )]
            )
        );
        // In a JPEG or a PNG the same miss is a real disagreement.
        assert_eq!(run("image/jpeg"), (1, vec![]));
        assert_eq!(run("image/png"), (1, vec![]));
    }
}
