#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.14"
# dependencies = [
#   # Only for --rubrics: the C2PA's signals evaluator runs on these.
#   "PyYAML>=6.0",
#   "json-formula @ git+https://github.com/adobe/json-formula-py.git@327a8d75669673c10db3051da816311ac2df8a32",
# ]
#
# [tool.uv]
# exclude-newer = "14 days"  # only releases at least two weeks old
# ///
"""Collect ground truth for the differential test from ExifTool and c2patool, and
optionally Credentio.

Walks a corpus directory and writes ``expectations.json`` next to it, recording for
every image file what the two reference tools report for the fields Halftone's
``marking_metadata`` and ``c2pa`` sources emit. The Rust test in
``crates/halftone-cli/tests/differential.rs`` runs ``ht inspect --batch --json`` on
the same files and asserts field-by-field agreement.

This script is a collector, not a dependency: Halftone never imports it, and the
expectations file is committed (or regenerated) so the Rust side needs neither tool.

Usage (uv resolves the interpreter from the inline metadata; no venv needed):
    uv run scripts/differential.py corpus/differential
    uv run scripts/differential.py corpus/differential \
        --trust-anchors crates/halftone-c2pa/trust/C2PA-TRUST-LIST.pem \
        --tsa-anchors crates/halftone-c2pa/trust/C2PA-TSA-TRUST-LIST.pem \
        --trust-config crates/halftone-c2pa/trust/C2PA-EKU-CONFIG.cfg
    uv run scripts/differential.py corpus/differential --out /tmp/expectations.json

Network: c2patool is run with ``verify.remote_manifest_fetch = false`` and
``verify.ocsp_fetch = false`` (a temporary settings file), matching Halftone, so the
expectations do not depend on the network or on the day they were collected. A file
that only references a remote manifest is recorded as ``remote_manifest: <url>``.

Trust: c2patool reports ``Trusted`` only when given the same anchors Halftone uses.
Pass ``--trust-anchors`` for an exact ``validation_state`` comparison; without it the
file records ``trust_anchors: null`` and the Rust test accepts ``Trusted`` where
c2patool said ``Valid``. Pass ``--tsa-anchors`` with the TSA list as well: Halftone
hands c2pa both lists, each tagged with its kind (manifest / tsa), and c2patool must
see the same two to judge time-stamps the same way (DIFFERENTIAL.md D-011). The
typed ``[[trust.anchors]]`` settings need c2patool 0.28 (c2pa 0.91) or later.

EKUs: pass ``--trust-config`` with the file Halftone vendors. c2pa 0.91 accepts a
signing certificate's extended key usage only if it is in ``trust.trust_config``
(its built-in list is cleared), so without it Microsoft-signed files read
``signingCredential.invalid`` in c2patool and not in Halftone (D-011). It applies
with or without trust anchors.

Signing certificate and time-stamp (D-010, D-012): for every signed file the
collector records the signer certificate's serial and validity window as
``openssl x509`` reads them from ``c2patool --certs`` (an X.509 parser independent
of Halftone's), cross-checked against the serial c2patool reports, and the
signature's time-stamp status derived from c2patool's ``timeStamp.*`` codes in
``validation_results`` (success and informational codes; the failures-only
``validation_status`` never holds them). Neither depends on the date of collection,
only on the file and the TSA list. The status uses the same names and precedence as
Halftone and ``scripts/cert-shelf-life.sh``, so for the status the check is of how
Halftone reads c2pa's codes, not of c2pa itself; the certificate fields are a true
second reading. Needs ``openssl`` (or LibreSSL) on PATH unless ``--no-c2pa``.

Credentio (DIFFERENTIAL.md D-014, D-015): with ``--credentio <c2pa_validate>``
(Google's C2PA validator, built from mediaprovenance.googlesource.com/credentio),
each file is also validated by Credentio with the same manifest and TSA anchors,
and the collector records its hard-binding results: the whole-file
``c2pa.hash.data``, the ``assertion.multiAssetHash.*`` outcome, and each part
hash's match or mismatch. Credentio applies the C2PA 2.4 §15.12.4 multi-asset
fallback that c2pa (and so c2patool) lacks, so it is the reference for
``details.multi_asset``. The binary's version is read from its file name
(``c2pa_validate-<commit>``, the pinned copy a symlink points to).

    uv run scripts/differential.py corpus/differential/08-multipart \\
        --trust-anchors crates/halftone-c2pa/trust/C2PA-TRUST-LIST.pem \\
        --tsa-anchors crates/halftone-c2pa/trust/C2PA-TSA-TRUST-LIST.pem \\
        --trust-config crates/halftone-c2pa/trust/C2PA-EKU-CONFIG.cfg \\
        --credentio ~/oss-bins/c2pa_validate

Integrity and conformance rubrics: the same crJSON is also run through the C2PA's
conformance evaluator with the integrity and conformance-0.2-spec-2.4 rubrics,
recorded under ``conformance`` as each check's outcome per rubric; the header's
``conformance_rubrics`` records their SHA-256s.

Signals rubric: with ``--rubrics <conformance-public checkout>`` (and
``--credentio``), each file's manifest store is also exported by Credentio as
crJSON and run through the C2PA's own signals evaluator (pinned json-formula-py),
recorded under ``signals`` as nodes named by manifest label, the shape Halftone
writes to ``details.signals.nodes``. Halftone exports its crJSON with c2pa-rs, so
the comparison covers both the evaluator and the two exporters. The header's
``signals_rubric`` records the rubric's commit, version and SHA-256; the Rust test
compares only when Halftone ran the same rubric.

    uv run scripts/differential.py corpus/differential/06-phones \\
        --trust-anchors crates/halftone-c2pa/trust/C2PA-TRUST-LIST.pem \\
        --tsa-anchors crates/halftone-c2pa/trust/C2PA-TSA-TRUST-LIST.pem \\
        --trust-config crates/halftone-c2pa/trust/C2PA-EKU-CONFIG.cfg \\
        --credentio ~/oss-bins/c2pa_validate --rubrics ../conformance-public
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import os
import atexit, shutil
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
import corpuskey  # noqa: E402  (the key that fingerprints values of private strata)
from progress import Progress  # noqa: E402  (display only: a live line on interactive terminals)

C2PATOOL_SETTINGS = "[verify]\nremote_manifest_fetch = false\nocsp_fetch = false\n"
# The two generative terms of halftone-core's dst.rs; update with VOCABULARY_VERSION.
GENERATIVE = {"trainedAlgorithmicMedia", "compositeWithTrainedAlgorithmicMedia"}


def lineage(store: dict) -> dict:
    """Mirror of halftone-c2pa lineage.rs (DIFFERENTIAL.md D-013): follow parentOf
    from the active manifest; return the codes declared behind it (depth >= 1) and
    the depth of the nearest generative manifest (None if none). inputTo and
    componentOf ingredients are not lineage and are ignored. Codes are read with
    walk_dst and code_of, the same rule as the active manifest's."""
    manifests = store.get("manifests") or {}
    label, depth, seen = store.get("active_manifest"), 0, set()
    parent_codes: list[str] = []
    generative_depth = None
    while label and label not in seen and label in manifests and depth < 16:
        seen.add(label)
        m = manifests[label]
        raw: list[str] = []
        walk_dst(m.get("assertions", []), raw)
        codes = list(dict.fromkeys(code_of(v) for v in raw))
        if generative_depth is None and GENERATIVE & set(codes):
            generative_depth = depth
        if depth >= 1:
            parent_codes += [c for c in codes if c not in parent_codes]
        label = next((i.get("active_manifest") for i in m.get("ingredients") or []
                      if i.get("relationship") == "parentOf" and i.get("active_manifest")), None)
        depth += 1
    return {"lineage_digital_source_type": parent_codes, "generative_depth": generative_depth}

def c2patool_settings(
    anchors: Path | None, tsa: Path | None = None, eku: Path | None = None
) -> str:
    """Settings TOML for c2patool. Trust anchors go in here as PEM text: c2patool
    ignores $C2PATOOL_TRUST_ANCHORS unless the `trust` sub-command is used, so the
    settings file passed with --settings is the one mechanism that works for a
    plain `c2patool <file>` (DIFFERENTIAL.md D-008).

    Anchors use the typed ``[[trust.anchors]]`` tables c2pa 0.91 reads, one per
    bundle with its kind, mirroring what Halftone passes (D-011). The legacy
    ``[trust] trust_anchors`` string still loads in c2pa 0.91, the version inside
    c2patool 0.28. The c2pa 0.92.2 source still reads it and merges it into the
    anchors, marked deprecated; that is read from the source, not run through a
    c2patool that carries it."""
    out = C2PATOOL_SETTINGS
    if anchors is not None:
        out = "[verify]\nremote_manifest_fetch = false\nocsp_fetch = false\nverify_trust = true\n"
    if eku is not None:
        # [trust] keys before any [[trust.anchors]] table.
        out += '\n[trust]\ntrust_config = """\n' + eku.read_text() + '"""\n'
    for kind, path in (("manifest", anchors), ("tsa", tsa)):
        if path is None:
            continue
        out += (
            f'\n[[trust.anchors]]\ntrust_kind = "{kind}"\n'
            f'trust_uri = "differential:{kind}:{path.name}"\n'
            'trust_anchors = """\n' + path.read_text() + '"""\n'
        )
    return out


def c2patool_supports_typed_anchors(version: str) -> bool:
    """``[[trust.anchors]]`` arrived with c2pa 0.91 / c2patool 0.28. An older
    c2patool drops the unknown table and validates with no anchors at all, which
    would record Valid for every trusted signer without an error."""
    m = re.search(r"(\d+)\.(\d+)\.(\d+)", version)
    return bool(m) and tuple(int(x) for x in m.groups()) >= (0, 28, 0)

def c2patool_env() -> dict[str, str]:
    """Environment for every c2patool call. c2patool also reads
    $XDG_CONFIG_HOME/c2pa/c2pa.toml and $C2PATOOL_SETTINGS without saying so; an
    operator with the trust list in either would get `Trusted` from a call that
    should say `Valid`, and the ground truth would depend on the machine
    (D-008, update 2026-09-24). The settings file we write is the whole story."""
    env = {k: v for k, v in os.environ.items()
           if k not in ("C2PATOOL_SETTINGS", "C2PATOOL_TRUST_ANCHORS")}
    xdg = tempfile.mkdtemp(prefix="c2patool-xdg-")
    atexit.register(shutil.rmtree, xdg, ignore_errors=True)
    env["XDG_CONFIG_HOME"] = xdg
    return env


C2PATOOL_ENV = c2patool_env()
# Extensions worth sniffing. The decision is made on ExifTool's MIME type, never on
# the extension: fixture corpora contain mislabeled files on purpose.
IMAGE_EXTS = {".jpg", ".jpeg", ".jpe", ".png", ".webp", ".heic", ".heif", ".avif"}
# What `ht` can load today; anything else is skipped, not recorded, because one
# unloadable file fails the whole `--batch` run.
HALFTONE_MIMES = {"image/jpeg", "image/png", "image/webp", "image/heic", "image/heif", "image/avif"}


def code_of(raw: str) -> str:
    raw = raw.strip().rstrip("/")
    return raw.rsplit("/", 1)[-1] if "/" in raw else raw


def sha256(p: Path) -> str:
    h = hashlib.sha256()
    with p.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def run(cmd: list[str], env: dict | None = None) -> tuple[int, str, str]:
    proc = subprocess.run(cmd, capture_output=True, text=True, env=env)
    return proc.returncode, proc.stdout, proc.stderr


def tool_version(cmd: list[str]) -> str | None:
    try:
        rc, out, _ = run(cmd)
    except FileNotFoundError:
        return None
    return out.strip().splitlines()[0] if rc == 0 and out.strip() else None


PLUS_VOCAB = "http://ns.useplus.org/ldf/vocab/"
VENDOR_CREDIT_PHRASES = ("made with google ai", "edited with google ai")  # vendor_ai.rs CREDIT_PHRASES
PLACEHOLDERS = {"", "n/a", "na", "none", "unknown", "null", "-", "--"}


def tidy(v) -> str:
    """A value in the form both sides compare: text, whitespace collapsed, at most 256
    characters (then cut, with an ellipsis). The same rule Halftone applies."""
    if isinstance(v, bool):
        v = "True" if v else "False"
    t = " ".join(str(v).split())
    return t[:256] + "…" if len(t) > 256 else t


def is_placeholder(v: str) -> bool:
    t = v.strip().lower()
    return t in PLACEHOLDERS or (t != "" and set(t) == {"0"})


def each(v) -> list:
    return [] if v is None else v if isinstance(v, list) else [v]


# Names of standard colour spaces: the list Halftone compiles in (icc.rs). A display-
# class profile under one of these names no screen; under any other name it is listed.
ICC_STANDARD_NAMES = Path(__file__).resolve().parent.parent / "crates/halftone-container/src/icc_standard_names.txt"


def icc_standard_names() -> set[str]:
    """The shared list, in the form names are compared in: whitespace collapsed, lower
    case. Lines starting with # and empty lines are not names."""
    lines = (line.strip() for line in ICC_STANDARD_NAMES.read_text().splitlines())
    return {" ".join(line.split()).lower() for line in lines if line and not line.startswith("#")}


def icc_description(d: dict) -> str | None:
    """ExifTool's reading of the profile description. The unsuffixed tag is a version 2
    profile's ASCII string or a version 4 profile's en-US record; when a version 4
    profile has no en-US record ExifTool reports only language-suffixed tags, and the
    first one in file order is taken. `ProfileDescriptionML` is another tag (Apple's
    localized copy) and is not this field."""
    plain = d.get("ICC_Profile:ProfileDescription")
    if plain is None:
        plain = next((v for k, v in d.items() if k.startswith("ICC_Profile:ProfileDescription-")), None)
    for v in each(plain)[-1:]:
        if isinstance(v, str) and not v.startswith("(Binary data"):  # a string it could not decode
            return v
    return None


def embedded_facts(d: dict) -> dict:
    """What ExifTool reads from the fields Halftone's vendor_ai_flag, rights_statements
    and embedded_identifiers sources list, under Halftone's field names. An independent
    reading: ExifTool's parsers, its structure handling, its character decoding. Shared
    with Halftone by design: which fields are listed, the tidy() form of a value, the
    FBMD marker being an identifier and not an instruction, placeholders not being
    identifiers, GPS as decimal degrees with five places, and the rule for a display's
    name: the description of a display-class ICC profile, unless it is the name of a
    standard colour space on the list both sides read. From Apple's MakerNote, four
    fields under ExifTool's names: the run time as the count the camera wrote (-n), and
    three identifiers. One of them, ImageCaptureRequestID, ExifTool keeps among its
    unknown tags, which is why exiftool_facts passes -u. Also EXIF CompositeImage as
    the number written (composite_image, null when the file has none), which
    composite_statement reads."""
    rights: list[tuple[str, str]] = []
    ids: list[tuple[str, str]] = []

    def put(dst: list, field: str, value) -> None:
        t = tidy(value)
        if t and (field, t) not in dst and not (dst is ids and is_placeholder(t)):
            dst.append((field, t))

    def text(key: str) -> list:
        """A simple, repeated or language-alternative value as a list of strings."""
        out = []
        for v in each(d.get(key)):
            if isinstance(v, dict):  # lang-alt with several languages
                v = v.get("x-default", next(iter(v.values()), ""))
            out.append(v)
        return out

    def joined(key: str) -> list:
        """A bag or sequence as Halftone reads it: one value, items space-separated."""
        items = [tidy(v) for v in text(key)]
        return [" ".join(i for i in items if i)] if items else []

    def structs(key: str, member: str) -> list:
        return [s[member] for s in each(d.get(key)) if isinstance(s, dict) and member in s]

    # --- rights statements ---------------------------------------------------------
    for field, values in (
        ("exif:Copyright", text("IFD0:Copyright")),
        ("iim:CopyrightNotice", text("IPTC:CopyrightNotice")),
        ("dc:rights", text("XMP-dc:Rights")),
        ("png:Copyright", text("PNG:Copyright")),
        ("xmpRights:Owner", joined("XMP-xmpRights:Owner")),
        ("plus:CopyrightOwnerName", structs("XMP-plus:CopyrightOwner", "CopyrightOwnerName")),
        ("plus:LicensorName", structs("XMP-plus:Licensor", "LicensorName")),
        ("plus:LicensorURL", structs("XMP-plus:Licensor", "LicensorURL")),
        ("plus:LicensorEmail", structs("XMP-plus:Licensor", "LicensorEmail")),
        ("plus:ImageSupplierName", structs("XMP-plus:ImageSupplier", "ImageSupplierName")),
        ("xmpRights:UsageTerms", text("XMP-xmpRights:UsageTerms")),
        ("xmpRights:Marked", text("XMP-xmpRights:Marked")),
        ("xmpRights:Certificate", text("XMP-xmpRights:Certificate")),
        ("plus:CreditLineRequired", text("XMP-plus:CreditLineRequired")),
        ("plus:Reuse", text("XMP-plus:Reuse")),
        ("png:Disclaimer", text("PNG:Disclaimer")),
        ("xmpRights:WebStatement", text("XMP-xmpRights:WebStatement")),
        ("cc:license", text("XMP-cc:License")),
        ("cc:morePermissions", text("XMP-cc:MorePermissions")),
        ("cc:attributionName", text("XMP-cc:AttributionName")),
        ("cc:attributionURL", text("XMP-cc:AttributionURL")),
        ("iim:Credit", text("IPTC:Credit")),
        ("photoshop:Credit", text("XMP-photoshop:Credit")),
        ("iim:Source", text("IPTC:Source")),
        ("photoshop:Source", text("XMP-photoshop:Source")),
        ("png:Source", text("PNG:Source")),
        ("plus:ModelReleaseStatus", text("XMP-plus:ModelReleaseStatus")),
        ("plus:PropertyReleaseStatus", text("XMP-plus:PropertyReleaseStatus")),
        ("plus:MinorModelAgeDisclosure", text("XMP-plus:MinorModelAgeDisclosure")),
        ("Iptc4xmpExt:LinkedRightsExpr", structs("XMP-iptcExt:LinkedEncRightsExpr", "LinkedRightsExpr")),
        ("Iptc4xmpExt:RightsExprEncType",
         structs("XMP-iptcExt:LinkedEncRightsExpr", "RightsExprEncType")
         + structs("XMP-iptcExt:EmbdEncRightsExpr", "RightsExprEncType")),
    ):
        for v in values:
            put(rights, field, v)

    # --- identifiers ---------------------------------------------------------------
    def display_name() -> list:
        desc = icc_description(d)
        if desc is None or d.get("ICC-header:ProfileClass") != "mntr":
            return []
        return [] if tidy(desc).lower() in icc_standard_names() else [desc]

    for field, values in (
        ("exif:Artist", text("IFD0:Artist")),
        ("iim:By-line", text("IPTC:By-line")),
        ("dc:creator", joined("XMP-dc:Creator")),
        ("pdf:Author", text("XMP-pdf:Author")),
        ("png:Author", text("PNG:Author")),
        *((f"Iptc4xmpCore:{m}", structs("XMP-iptcCore:CreatorContactInfo", m))
          for m in ("CiEmailWork", "CiTelWork", "CiUrlWork", "CiAdrExtadr", "CiAdrCity",
                    "CiAdrPcode", "CiAdrRegion", "CiAdrCtry")),
        *((f"Attrib:{m}", structs("XMP-Attrib:Ads", m))
          for m in ("ExtId", "FbId", "Data", "TouchType", "Created")),
        ("exif:BodySerialNumber", text("ExifIFD:SerialNumber")),
        ("exif:LensSerialNumber", text("ExifIFD:LensSerialNumber")),
        ("exif:CameraOwnerName", text("ExifIFD:OwnerName")),
        ("apple:RunTime", text("Apple:RunTimeValue")),
        ("aux:SerialNumber", text("XMP-aux:SerialNumber")),
        ("aux:OwnerName", text("XMP-aux:OwnerName")),
        ("exifEX:BodySerialNumber", text("XMP-exifEX:SerialNumber")),
        ("exifEX:LensSerialNumber", text("XMP-exifEX:LensSerialNumber")),
        ("exifEX:CameraOwnerName", text("XMP-exifEX:OwnerName")),
        ("icc:ProfileDescription", display_name()),
        ("exif:ImageUniqueID", text("ExifIFD:ImageUniqueID")),
        ("apple:PhotoIdentifier", text("Apple:PhotoIdentifier")),
        ("apple:ImageCaptureRequestID", text("Apple:ImageCaptureRequestID")),
        ("apple:ContentIdentifier", text("Apple:ContentIdentifier")),
        ("xmpMM:DocumentID", text("XMP-xmpMM:DocumentID")),
        ("xmpMM:OriginalDocumentID", text("XMP-xmpMM:OriginalDocumentID")),
        ("xmpMM:InstanceID", text("XMP-xmpMM:InstanceID")),
    ):
        for v in values:
            put(ids, field, v)

    # The instructions field: a platform marker is a tracking record, anything else
    # an instruction to editors.
    for field, key in (("iim:SpecialInstructions", "IPTC:SpecialInstructions"),
                       ("photoshop:Instructions", "XMP-photoshop:Instructions")):
        for v in text(key):
            put(ids if tidy(v).startswith("FBMD") else rights, field, v)

    lat, lon = d.get("GPS:GPSLatitude"), d.get("GPS:GPSLongitude")
    if isinstance(lat, (int, float)) and isinstance(lon, (int, float)) and (lat, lon) != (0, 0) \
            and lat == lat and lon == lon:
        def hemi(key: str) -> str:
            r = str(d.get(key) or "")[:1]
            return f" {r}" if r.isalpha() else ""
        put(ids, "exif:GPS", f"{abs(lat):.5f}{hemi('GPS:GPSLatitudeRef')}, "
                             f"{abs(lon):.5f}{hemi('GPS:GPSLongitudeRef')}")

    flags = [tidy(v) for k, vs in d.items() if k.split(":", 1)[-1] == "ContainsAiGeneratedContent"
             for v in each(vs)]
    credit = any(tidy(v).lower() in VENDOR_CREDIT_PHRASES
                 for v in text("XMP-photoshop:Credit") + text("IPTC:Credit"))
    # EXIF CompositeImage as its number (-n): 2 and 3 say the picture is a composite.
    composite = next((v for v in each(d.get("ExifIFD:CompositeImage")) if isinstance(v, int)), None)
    return {
        "vendor_ai": {"contains_ai_generated_content": flags, "credit_phrase": credit},
        "rights": [{"field": f, "value": v} for f, v in rights],
        "identifiers": [{"field": f, "value": v} for f, v in ids],
        "composite_image": composite,
    }


def fingerprinted(facts: dict, key: bytes, file: str) -> dict:
    """The same facts with every rights and identifier value replaced by its keyed
    fingerprint (lib/corpuskey.py). The vendor flag is not personal and stays."""
    def fp(items: list) -> list:
        return [{"field": i["field"], "hmac": corpuskey.fingerprint(key, file, i["field"], i["value"])}
                for i in items]
    return {**facts, "rights": fp(facts["rights"]), "identifiers": fp(facts["identifiers"])}


def exiftool_facts(p: Path) -> dict:
    """XMP presence, XMP DigitalSourceType and Data Mining values, IIM program fields,
    MIME, and the embedded fields the listing sources read (embedded_facts)."""
    rc, out, err = run([
        "exiftool", "-j", "-G1", "-a", "-struct", "-n", "-u",
        "-XMP:all", "-IPTC:all", "-IFD0:Artist", "-IFD0:Copyright",
        "-ExifIFD:SerialNumber", "-ExifIFD:LensSerialNumber", "-ExifIFD:OwnerName",
        "-ExifIFD:ImageUniqueID", "-ExifIFD:CompositeImage",
        "-Apple:RunTimeValue", "-Apple:PhotoIdentifier", "-Apple:ImageCaptureRequestID",
        "-Apple:ContentIdentifier",
        "-ICC_Profile:ProfileDescription*", "-ICC-header:ProfileClass",
        "-GPS:GPSLatitude", "-GPS:GPSLatitudeRef", "-GPS:GPSLongitude", "-GPS:GPSLongitudeRef",
        "-PNG:Copyright", "-PNG:Author", "-PNG:Source", "-PNG:Disclaimer",
        "-File:MIMEType", str(p),
    ])
    if rc != 0 or not out.strip():
        return {"error": err.strip() or f"exiftool exit {rc}"}
    d = json.loads(out)
    d = d[0] if isinstance(d, list) and d else {}
    xmp_keys = [k for k in d if k.startswith("XMP")]
    dst_raw: list[str] = []
    for k in xmp_keys:
        if k.split(":", 1)[-1] == "DigitalSourceType":
            v = d[k]
            dst_raw.extend(v if isinstance(v, list) else [v])
    codes: list[str] = []
    for v in dst_raw:
        c = code_of(str(v))
        if c not in codes:
            codes.append(c)
    # plus:DataMining, as ExifTool reads it with -n: the vocabulary URI prefix removed
    # once, nothing else interpreted (`DMI-PROHIBITED`; an unknown or doubled URI
    # stays as it is). Distinct values, in file order.
    data_mining: list[str] = []
    for k in xmp_keys:
        if k.split(":", 1)[-1] == "DataMining":
            for v in d[k] if isinstance(d[k], list) else [d[k]]:
                if str(v) not in data_mining:
                    data_mining.append(str(v))
    return {
        "mime": d.get("File:MIMEType"),
        "xmp_present": bool(xmp_keys),
        "xmp_tag_count": len(xmp_keys),
        "digital_source_type_raw": [str(v) for v in dst_raw],
        "digital_source_type": codes,
        "data_mining": data_mining,
        "embedded": embedded_facts(d),
        "iim_originating_program": d.get("IPTC:OriginatingProgram"),
        "iim_program_version": (
            str(d["IPTC:ProgramVersion"]) if "IPTC:ProgramVersion" in d else None
        ),
    }


def walk_dst(v, out: list[str]) -> None:
    if isinstance(v, dict):
        for k, child in v.items():
            if (k == "digitalSourceType" or k.endswith(":DigitalSourceType")) and isinstance(child, str):
                out.append(child)
            else:
                walk_dst(child, out)
    elif isinstance(v, list):
        for child in v:
            walk_dst(child, out)


def c2patool_facts(p: Path, settings: Path) -> dict:
    try:
        rc, out, err = run(["c2patool", "--settings", str(settings), str(p)], env=C2PATOOL_ENV)
    except FileNotFoundError:
        return {"error": "c2patool not found"}
    text = (out + "\n" + err).lower()
    if "no claim found" in text or "no manifest" in text or "jumbfnotfound" in text:
        return {"present": False}
    m = re.search(r"must fetch remote manifests from url (\S+)", out + "\n" + err)
    if m:
        return {"present": None, "remote_manifest": m.group(1)}
    if rc != 0 and not out.strip().startswith("{"):
        return {"present": None, "error": (err or out).strip()[:400]}
    try:
        js = json.loads(out)
    except json.JSONDecodeError:
        return {"present": None, "error": "unparseable c2patool output"}
    label = js.get("active_manifest")
    active = js.get("manifests", {}).get(label, {}) if label else {}
    gen = active.get("claim_generator")
    if not gen:
        info = active.get("claim_generator_info") or []
        if info and isinstance(info[0], dict) and info[0].get("name"):
            gen = info[0]["name"]
            if info[0].get("version"):
                gen = f"{gen} {info[0]['version']}"
    raw: list[str] = []
    walk_dst(active.get("assertions", []), raw)
    codes: list[str] = []
    for v in raw:
        c = code_of(v)
        if c not in codes:
            codes.append(c)
    sig = active.get("signature_info") or {}
    ts_codes = time_stamp_codes(js)
    return {
        "present": True,
        "validation_state": js.get("validation_state"),
        "validation_codes": [s.get("code") for s in js.get("validation_status") or []],
        "issuer": sig.get("issuer"),
        "claim_generator": gen,
        "claim_version": active.get("claim_version"),
        "assertions": [a.get("label") for a in active.get("assertions", [])],
        "digital_source_type_raw": raw,
        "digital_source_type": codes,
        **lineage(js),
        "time_stamp_codes": ts_codes,
        "time_stamp": time_stamp_status(ts_codes) if ts_codes is not None else None,
        "signing_cert": (
            signing_cert_facts(p, settings, sig.get("cert_serial_number")) if sig else None
        ),
    }


def time_stamp_codes(js: dict) -> list[str] | None:
    """Every ``timeStamp.*`` code c2patool reports for the active manifest, from all
    three buckets of ``validation_results``, sorted and deduplicated. ``None`` when
    the output has no ``validation_results`` (status unknown, nothing claimed)."""
    active = (js.get("validation_results") or {}).get("activeManifest")
    if not isinstance(active, dict):
        return None
    codes = {
        s.get("code")
        for bucket in ("success", "informational", "failure")
        for s in active.get(bucket) or []
        if isinstance(s, dict) and str(s.get("code", "")).startswith("timeStamp.")
    }
    return sorted(codes)


def time_stamp_status(codes: list[str]) -> str:
    """Same names and precedence as ``TimeStampStatus`` in halftone-c2pa and
    ``scripts/cert-shelf-life.sh``: trusted, untrusted, any code other than
    ``timeStamp.validated`` (failed), ``timeStamp.validated`` alone, none."""
    if "timeStamp.trusted" in codes:
        return "trusted"
    if "timeStamp.untrusted" in codes:
        return "untrusted"
    if any(c != "timeStamp.validated" for c in codes):
        return "failed"
    return "validated_only" if codes else "none"


def openssl_date(raw: str) -> str:
    """``Oct  7 23:53:55 2026 GMT`` (OpenSSL and LibreSSL alike) as RFC 3339 UTC."""
    from datetime import datetime

    d = datetime.strptime(" ".join(raw.split()), "%b %d %H:%M:%S %Y GMT")
    return d.strftime("%Y-%m-%dT%H:%M:%SZ")


def signing_cert_facts(p: Path, settings: Path, c2pa_serial: str | None) -> dict:
    """Serial and validity window of the certificate that signed the active manifest,
    read by ``openssl x509`` from the first certificate ``c2patool --certs`` prints.
    The serial must equal the decimal one c2patool reports for the signature, so a
    chain in another order cannot record another certificate's window."""
    try:
        rc, chain, err = run(["c2patool", "--settings", str(settings), str(p), "--certs"], env=C2PATOOL_ENV)
    except FileNotFoundError:
        return {"error": "c2patool not found"}
    if rc != 0 or "BEGIN CERTIFICATE" not in chain:
        return {"error": f"c2patool --certs: {(err or chain).strip()[:200] or f'exit {rc}'}"}
    proc = subprocess.run(
        ["openssl", "x509", "-noout", "-serial", "-startdate", "-enddate"],
        input=chain, capture_output=True, text=True,
    )
    if proc.returncode != 0:
        return {"error": f"openssl x509: {proc.stderr.strip()[:200]}"}
    fields = dict(
        line.split("=", 1) for line in proc.stdout.splitlines() if "=" in line
    )
    try:
        serial = fields["serial"].strip().upper()
        facts = {
            "serial": serial,
            "not_before": openssl_date(fields["notBefore"]),
            "not_after": openssl_date(fields["notAfter"]),
        }
    except (KeyError, ValueError) as e:
        return {"error": f"unreadable openssl output ({e}): {proc.stdout.strip()[:200]}"}
    if c2pa_serial is not None and str(int(serial, 16)) != str(c2pa_serial):
        return {"error": f"first certificate (serial {serial}) is not the signer c2patool reports ({c2pa_serial})"}
    return facts


def repo_relative(p: Path) -> str:
    """Path as recorded in the committed ground truth: relative to the git root when
    inside it, so the file is identical on every machine; otherwise as given."""
    p = p.resolve()
    try:
        rc, out, _ = run(["git", "rev-parse", "--show-toplevel"])
        root = Path(out.strip()).resolve() if rc == 0 and out.strip() else None
    except FileNotFoundError:
        root = None
    if root is not None:
        try:
            return p.relative_to(root).as_posix()
        except ValueError:
            pass
    return str(p)


def credentio_version(binary: Path) -> str:
    """``c2pa_validate-<commit>`` names the build; a symlink is resolved first."""
    name = binary.resolve().name
    return name.removeprefix("c2pa_validate-") if name.startswith("c2pa_validate-") else name


def credentio_statuses(txtpb: str) -> list[tuple[str, str, str]]:
    """``(kind, code, assertion label)`` for every failure and success in Credentio's
    text-proto output. Informational codes are not results and are dropped."""
    out: list[tuple[str, str, str]] = []
    kind = code = None
    for line in txtpb.splitlines():
        t = line.strip()
        m = re.match(r"(failures|successes|informationals)\s*\{$", t)
        if m:
            kind, code = m.group(1), None
            continue
        m = re.match(r'code:\s*"([^"]*)"', t)
        if m:
            code = m.group(1)
            continue
        m = re.match(r'url:\s*"([^"]*)"', t)
        if m and kind in ("failures", "successes") and code:
            out.append((kind, code, m.group(1).rsplit("/", 1)[-1]))
    return out


JSON_FORMULA_PIN = "327a8d75669673c10db3051da816311ac2df8a32"


def load_signals_evaluator(rubrics: Path):
    """The C2PA's own signals evaluator from a conformance-public checkout, imported
    in-process so its graph builder can name the nodes it evaluated. Returns the
    module, the rubric path, and what identifies the rubric (commit, version, SHA)."""
    root = rubrics / "asset-rubrics"
    rubric = root / "asset-rubric-signals-local.yml"
    if not (root / "c2pa_signals_rubric_evaluator.py").is_file() or not rubric.is_file():
        raise FileNotFoundError(f"no signals evaluator under {root}")
    sys.path.insert(0, str(root))
    import c2pa_signals_rubric_evaluator as ev  # noqa: PLC0415 (path set just above)

    _, commit, _ = run(["git", "-C", str(rubrics), "rev-parse", "--short", "HEAD"])
    meta = {
        "conformance_public": commit.strip() or None,
        "version": (root / "VERSION").read_text().strip() if (root / "VERSION").is_file() else None,
        "sha256": sha256(rubric),
    }
    return ev, rubric, meta


def credentio_crjson(p: Path, binary: Path, anchors: Path | None, tsa: Path | None) -> dict:
    """Credentio's crJSON export of one file's manifest store, run once and shared by
    every rubric: ``{"data": ...}``, ``{"present": False}`` for a store without
    manifests, or ``{"error": ...}``."""
    with tempfile.TemporaryDirectory(prefix="credentio-") as d:
        cj = Path(d) / "store.crjson"
        cmd = [str(binary), f"--asset={p}", "--output_format=crjson", f"--output_file={cj}"]
        if anchors:
            cmd.append(f"--claim_signer_trust={anchors}")
        if tsa:
            cmd.append(f"--tsa_trust={tsa}")
        try:
            rc, so, se = run(cmd)
        except FileNotFoundError:
            return {"error": "credentio not found"}
        if not cj.is_file() or cj.stat().st_size == 0:
            msg = (se or so).strip()
            if msg:
                print(f"  credentio crjson, {p.name}: " + " | ".join(msg.splitlines()[:3])[:300], file=sys.stderr)
            return {"error": f"no crJSON (exit {rc})"}
        data = json.loads(cj.read_text())
    if not data.get("manifests"):
        return {"present": False}
    return {"data": data}


def signals_facts(cj: dict, ev, rubric: Path) -> dict:
    """The signals rubric's result for one file, as the C2PA's evaluator computes it
    on Credentio's crJSON. Nodes are named by manifest label, taken from the
    evaluator's own graph (``build_provenance_dag``, sorted as ``evaluate_asset``
    sorts it), in the shape Halftone writes to ``details.signals.nodes``: the
    evaluator's output numbers nodes by crJSON position, which differs between
    exporters, so positions are not comparable and labels are."""
    if "data" not in cj:
        return cj
    data = cj["data"]
    import contextlib  # noqa: PLC0415
    import io  # noqa: PLC0415

    log = io.StringIO()
    # The evaluator prints its result to stdout and per-statement errors to stderr.
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(log):
        try:
            out = ev.evaluate_asset(str(rubric), data_dict=data)
            dag = ev.build_provenance_dag(data, ev.create_index_mapping(data))
        except Exception as exc:  # the evaluator gave up on this crJSON
            return {"error": f"evaluator failed: {type(exc).__name__}: {exc}"[:300]}
    order = sorted(dag, key=lambda x: (1 if dag[x].get("is_pseudo", False) else 0, int(x)))
    labels = [dag[k]["urn"] for k in order]
    entries = out.get("manifests", [])
    if len(entries) != len(labels):
        return {"error": f"evaluator returned {len(entries)} nodes for {len(labels)} graph nodes"}

    def label_at(i):
        return labels[i] if isinstance(i, int) and 0 <= i < len(labels) else None

    nodes = [
        {
            "label": label,
            "pseudo": bool(e.get("pseudo", False)),
            "inception": [s["trait"] for s in e.get("localInceptions", [])],
            "transformation": [s["trait"] for s in e.get("localTransformations", [])],
            "ingredients": [
                {"label": label_at(i.get("index")), "relationship": i.get("relationship")}
                for i in e.get("ingredients", [])
            ],
        }
        for label, e in zip(labels, entries)
    ]
    errors = [l for l in log.getvalue().splitlines() if l.startswith("Error evaluating")]
    return {
        "present": True,
        "crjson_generator": data.get("jsonGenerator"),
        "nodes": nodes,
        "statement_errors": len(errors),
    }


CONFORMANCE_RUBRICS = {
    # Halftone's rubric ids (details.conformance.rubrics[].id) -> published file.
    "integrity": "asset-rubric-integrity.yml",
    "conformance-0.2-spec-2.4": "asset-rubric-conformance0.2-spec2.4.yml",
}


def load_conformance_evaluator(rubrics: Path):
    """The C2PA's own conformance evaluator and the integrity and conformance rubrics
    from a conformance-public checkout. Returns the module, the rubric paths by
    Halftone's id, and their SHA-256s."""
    root = rubrics / "asset-rubrics"
    if not (root / "c2pa_conformance_rubric_evaluator.py").is_file():
        raise FileNotFoundError(f"no conformance evaluator under {root}")
    paths = {k: root / f for k, f in CONFORMANCE_RUBRICS.items()}
    missing = [str(p) for p in paths.values() if not p.is_file()]
    if missing:
        raise FileNotFoundError(f"missing rubrics: {', '.join(missing)}")
    sys.path.insert(0, str(root))
    import c2pa_conformance_rubric_evaluator as cev  # noqa: PLC0415 (path set just above)

    return cev, paths, {k: sha256(p) for k, p in paths.items()}


def conformance_facts(cj: dict, cev, paths: dict[str, Path]) -> dict:
    """Every check of the integrity and conformance rubrics for one file, as the
    C2PA's evaluator computes it on Credentio's crJSON (the same document the signals
    read): per rubric, each check's category, trait and outcome (met, not_met,
    warning, or error when the evaluator could not evaluate it)."""
    if "data" not in cj:
        return cj
    import contextlib  # noqa: PLC0415
    import io  # noqa: PLC0415

    out = {}
    for rid, path in paths.items():
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            try:
                # The evaluator takes $expected_spec_version from the rubric's path.
                res = cev.evaluate_asset_against_rubric(str(path), data_dict=cj["data"])
            except Exception as exc:  # the evaluator rejected this crJSON outright
                out[rid] = {"error": f"evaluator failed: {type(exc).__name__}: {exc}"[:300]}
                continue
        if res is None:
            out[rid] = {"error": "evaluator returned nothing"}
            continue
        checks = []
        for bucket, word in (("true", "met"), ("false", "not_met"), ("warning", "warning")):
            for cat, rows in (res.get(bucket) or {}).items():
                for r in rows:
                    errored = bucket == "false" and str(r.get("reportText", "")).startswith("Error:")
                    checks.append({"category": cat, "trait": r.get("trait"),
                                   "outcome": "error" if errored else word})
        checks.sort(key=lambda c: (c["category"], str(c["trait"]), c["outcome"]))
        out[rid] = {"checks": checks}
    return {"present": True, "rubrics": out}


def credentio_facts(p: Path, binary: Path, anchors: Path | None, tsa: Path | None) -> dict:
    """Credentio's hard-binding results for one file (D-014): whole-file data hash,
    multi-asset outcome words (``match``, ``mismatch``, ``missingPart``,
    ``malformed``), and per-part data-hash results keyed by assertion label."""
    with tempfile.TemporaryDirectory(prefix="credentio-") as d:
        out = Path(d) / "result.txtpb"
        cmd = [str(binary), f"--asset={p}", "--output_format=txtpb", f"--output_file={out}"]
        if anchors:
            cmd.append(f"--claim_signer_trust={anchors}")
        if tsa:
            cmd.append(f"--tsa_trust={tsa}")
        try:
            rc, so, se = run(cmd)
        except FileNotFoundError:
            return {"error": "credentio not found"}
        if not out.is_file():
            # Credentio's message carries its own source locations (file.cc:line) and
            # decoration that change with every build, so recording it would rewrite
            # expectations.json on each re-collection. The test skips error rows
            # either way: keep the exit status, show the text on the console.
            msg = (se or so).strip()
            if msg:
                print(f"  credentio, {p.name}: " + " | ".join(msg.splitlines()[:3])[:300], file=sys.stderr)
            return {"error": f"no result (exit {rc})"}
        text = out.read_text()
    statuses = credentio_statuses(text)
    if not statuses:
        return {"present": False}
    whole = None
    multi: set[str] = set()
    parts: dict[str, str] = {}
    for kind, code, label in statuses:
        if code.startswith("assertion.multiAssetHash."):
            multi.add(code.removeprefix("assertion.multiAssetHash."))
        elif code in ("assertion.dataHash.match", "assertion.dataHash.mismatch"):
            word = code.removeprefix("assertion.dataHash.")
            if label == "c2pa.hash.data":
                whole = "mismatch" if "mismatch" in (whole, word) else word
            elif label.startswith("c2pa.hash.data.part"):
                parts[label] = "mismatch" if "mismatch" in (parts.get(label), word) else word
    return {
        "present": True,
        "hard_binding": whole,
        "multi_asset": sorted(multi),
        "parts": dict(sorted(parts.items())),
        "failures": sorted({c for k, c, _ in statuses if k == "failures"}),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("corpus", type=Path)
    ap.add_argument("--out", type=Path, help="default: <corpus>/expectations.json")
    ap.add_argument("--trust-anchors", type=Path, help="PEM bundle handed to c2patool as manifest anchors")
    ap.add_argument("--tsa-anchors", type=Path, help="PEM bundle handed to c2patool as TSA anchors (needs --trust-anchors)")
    ap.add_argument("--trust-config", type=Path, help="accepted signing-certificate EKUs (trust.trust_config), one OID per line")
    ap.add_argument("--no-c2pa", action="store_true", help="skip c2patool entirely")
    ap.add_argument("--credentio", type=Path,
                help="Credentio's c2pa_validate: also record its hard-binding and multi-asset results (D-014)")
    ap.add_argument("--rubrics", type=Path,
                    help="a c2pa-org/conformance-public checkout: also record the C2PA signals, "
                         "integrity and conformance rubrics' results on Credentio's crJSON "
                         "(needs --credentio)")
    ap.add_argument("--no-trust", action="store_true",
                help="collect without trust anchors; the EKU policy (--trust-config) is always passed")
    ap.add_argument("--fingerprint-values", action="store_true",
                    help="for a stratum of private files: record keyed fingerprints of the rights and "
                         "identifier values ExifTool reads, never the values (needs the corpus key, "
                         "lib/corpuskey.py)")
    from complete import serve  # tab completion (lib/complete.py); returns unless asked

    serve(ap)
    a = ap.parse_args()

    if a.no_trust:
        a.trust_anchors = a.tsa_anchors = None

    corpus: Path = a.corpus
    if not corpus.is_dir():
        print(f"not a directory: {corpus}", file=sys.stderr)
        return 2

    value_key: bytes | None = None
    if a.fingerprint_values:
        value_key = corpuskey.load()
        if value_key is None:
            print(f"--fingerprint-values needs the corpus key: ${corpuskey.ENV} (64 hex digits) or "
                  f"{corpuskey.PATH}. Create one with: uv run scripts/collect.py --new-key",
                  file=sys.stderr)
            return 2
    out_path = a.out or corpus / "expectations.json"
    exif_ver = tool_version(["exiftool", "-ver"])
    if not exif_ver:
        print("exiftool not found on PATH", file=sys.stderr)
        return 2
    c2pa_ver = None if a.no_c2pa else tool_version(["c2patool", "--version"])
    if not a.no_c2pa and not c2pa_ver:
        print("c2patool not found on PATH (pass --no-c2pa to skip manifest ground truth)", file=sys.stderr)
        return 2
    # Second reading of the signing certificate (serial, validity window).
    openssl_ver = None if a.no_c2pa else tool_version(["openssl", "version"])
    if not a.no_c2pa and not openssl_ver:
        print("openssl not found on PATH (needed for the signing-certificate ground truth)", file=sys.stderr)
        return 2

    if a.tsa_anchors and not a.trust_anchors:
        print("--tsa-anchors needs --trust-anchors", file=sys.stderr)
        return 2
    if a.trust_anchors and c2pa_ver and not c2patool_supports_typed_anchors(c2pa_ver):
        print(
            f"{c2pa_ver}: trust anchors need c2patool >= 0.28 (typed [[trust.anchors]]); "
            "an older one would silently trust nothing",
            file=sys.stderr,
        )
        return 2

    credentio_ver = None
    if a.credentio:
        if not a.credentio.is_file():
            print(f"--credentio: no such file: {a.credentio}", file=sys.stderr)
            return 2
        credentio_ver = credentio_version(a.credentio)

    signals_ev = signals_rubric = signals_meta = None
    conf_ev = conf_paths = conf_meta = None
    if a.rubrics:
        if not a.credentio:
            print("--rubrics needs --credentio (the crJSON comes from Credentio)", file=sys.stderr)
            return 2
        try:
            signals_ev, signals_rubric, signals_meta = load_signals_evaluator(a.rubrics)
            conf_ev, conf_paths, conf_meta = load_conformance_evaluator(a.rubrics)
        except (FileNotFoundError, ImportError) as exc:
            print(f"--rubrics: {exc}", file=sys.stderr)
            return 2

    settings_file = Path(tempfile.mkstemp(suffix=".toml", prefix="c2patool-")[1])
    settings_file.write_text(c2patool_settings(a.trust_anchors, a.tsa_anchors, a.trust_config))

    files: dict[str, dict] = {}
    paths = sorted(p for p in corpus.rglob("*") if p.is_file() and p.suffix.lower() in IMAGE_EXTS)
    skipped: list[str] = []
    bar = Progress(len(paths), corpus.name)
    for p in bar.track(paths, lambda p: p.name):
        rel = p.relative_to(corpus).as_posix()
        ex = exiftool_facts(p)
        if ex.get("mime") not in HALFTONE_MIMES:
            skipped.append(f"{rel} ({ex.get('mime') or ex.get('error') or 'unknown'})")
            continue
        if value_key and "embedded" in ex:
            ex["embedded"] = fingerprinted(ex["embedded"], value_key, rel)
        entry = {
            "sha256": sha256(p),
            "size_bytes": p.stat().st_size,
            "exiftool": ex,
        }
        if not a.no_c2pa:
            entry["c2patool"] = c2patool_facts(p, settings_file)
        if a.credentio:
            entry["credentio"] = credentio_facts(p, a.credentio, a.trust_anchors, a.tsa_anchors)
        if signals_ev:
            cj = credentio_crjson(p, a.credentio, a.trust_anchors, a.tsa_anchors)
            entry["signals"] = signals_facts(cj, signals_ev, signals_rubric)
            entry["conformance"] = conformance_facts(cj, conf_ev, conf_paths)
        files[rel] = entry
        dst = ex.get("digital_source_type") or []
        ct = entry.get("c2patool") or {}
        state = ct.get("validation_state") or ("remote" if ct.get("remote_manifest") else "-")
        cr = entry.get("credentio") or {}
        multi = ",".join(cr.get("multi_asset") or []) or "-"
        sg = entry.get("signals") or {}
        nodes = "err" if sg.get("error") else str(len(sg.get("nodes") or []))
        cf = entry.get("conformance") or {}
        checks = "err" if cf.get("error") else str(sum(len(r.get("checks") or [])
                                                       for r in (cf.get("rubrics") or {}).values()))
        bar.write(f"{rel:60} xmp={'y' if ex.get('xmp_present') else 'n'} dst={','.join(dst) or '-':40} c2pa={state}"
              + (f" multi-asset={multi}" if a.credentio else "")
              + (f" signal-nodes={nodes}" if signals_ev else "")
              + (f" conf-checks={checks}" if conf_ev else ""))

    # Strata generated by us (03-synthetic) ship a cases.json with the intended
    # Halftone verdict per file; merge it so the test can assert semantics, not just
    # agreement with the reference tools.
    cases_path = corpus / "cases.json"
    match_by = "sha256"
    if cases_path.is_file():
        # A generated stratum is reproduced on other machines with other ExifTool /
        # Pillow versions; the packets embed the writer version, so bytes differ while
        # the facts do not. Such strata are matched by file name, not by hash.
        match_by = "name"
        cases = json.loads(cases_path.read_text())
        merged = 0
        for rel, want in cases.items():
            if rel in files:
                files[rel]["halftone"] = want
                merged += 1
        print(f"merged intended verdicts for {merged} of {len(cases)} cases from {cases_path}")

    from datetime import datetime, timezone

    parts = []
    if a.trust_anchors: parts.append('[[trust.anchors]] trust_kind = "manifest" <pem>')
    if a.tsa_anchors: parts.append('[[trust.anchors]] trust_kind = "tsa" <pem>')
    if a.trust_config: parts.append("[trust] trust_config = <eku oids>")

    doc = {
        "schema": "halftone-differential-expectations/1",
        # Validation states are date-dependent when a signer uses short-lived
        # certificates without a trusted time-stamp (DIFFERENTIAL.md D-010); a
        # reader of this file needs to know when the states were true.
        "collected_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "corpus": repo_relative(corpus),
        "tools": {"exiftool": exif_ver, "c2patool": c2pa_ver, "openssl": openssl_ver,
                  "credentio": credentio_ver,
                  "json-formula-py": JSON_FORMULA_PIN if signals_ev else None},
        # Which signals rubric produced the "signals" entries (--rubrics).
        "signals_rubric": signals_meta,
        # Which integrity and conformance rubrics produced the "conformance" entries,
        # by Halftone's rubric id -> SHA-256.
        "conformance_rubrics": conf_meta,
        "trust_anchors": repo_relative(a.trust_anchors) if a.trust_anchors else None,
        "tsa_anchors": repo_relative(a.tsa_anchors) if a.tsa_anchors else None,
        "trust_config": repo_relative(a.trust_config) if a.trust_config else None,
        "trust_config_sha256": sha256(a.trust_config) if a.trust_config else None,
        "c2patool_settings": C2PATOOL_SETTINGS + "; ".join(parts),
        "c2patool_env": "XDG_CONFIG_HOME=<empty>; C2PATOOL_SETTINGS and C2PATOOL_TRUST_ANCHORS unset",
        "match_by": match_by,
        "files": files,
    }
    if value_key:
        # Which key fingerprinted the values, without revealing it: a test holding
        # another key reports that, not a disagreement.
        doc["value_fingerprints"] = {"algorithm": corpuskey.ALGORITHM, "key_id": corpuskey.key_id(value_key)}
    settings_file.unlink(missing_ok=True)
    new_text = json.dumps(doc, indent=2, sort_keys=True) + "\n"
    if out_path.exists():
        old = json.loads(out_path.read_text())
        unstamped = lambda d: {k: v for k, v in d.items() if k != "collected_at"}
        if unstamped(old) == unstamped(doc):
            print(f"\nunchanged since {old.get('collected_at')}, {out_path} not rewritten")
            new_text = None
    if new_text is not None:
        out_path.write_text(new_text)
        print(f"\n{len(files)} files -> {out_path}")
    if skipped:
        print(f"{len(skipped)} skipped (not a format ht loads):")
        for s_ in skipped:
            print(f"  {s_}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
