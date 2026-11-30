#!/usr/bin/env fish
# Frame for the Google Photos post (05-fold, collected 2026-11-13): five edits made
# with Google Photos on a Pixel 9 Pro Fold, and what the signed manifest of each
# saved copy declares: its digitalSourceType terms, its actions, who signed it,
# whether the camera's record is still in the chain, and whether anything outside
# the manifest marks the edit.
#
#   fish scripts/pub/photos-edits.fish          # print the frame
#   fish scripts/pub/photos-edits.fish --png    # render scripts/pub/out/photos-edits.png
#
# Every cell is computed at run time from one `ht inspect --batch --json` over the
# five save-copy files; nothing is typed in except the tool names, the order of the
# rows and the one-line glosses of the three terms. The app version and the device
# are quoted from 05-fold/SOURCE.md. The revert row and the Pixel Studio row are not in this frame,
# and no conformance result is printed.
#
# Override the binary with an exported HT (set -x, so freeze's re-run sees it).
# Requires: ht (built with c2pa), jq; freeze for --png
#   brew install charmbracelet/tap/freeze

set -l self (realpath (status filename)) # before `cd $repo`, so relative invocations still resolve
set -l repo (git rev-parse --show-toplevel 2>/dev/null); or begin
    echo "run inside the halftone repo" >&2
    exit 2
end
cd $repo

argparse png -- $argv
or begin
    echo "usage: photos-edits.fish [--png]" >&2
    exit 2
end
test (count $argv) -eq 0; or begin
    echo "unexpected argument $argv[1] (use --png)" >&2
    exit 2
end

set -q HT; or set -g HT ./target/release/ht
# Not with a binary older than the source: the frame would show the old code's
# output (scripts/lib/htbin.py). `HT_STALE_OK=1 <this script>` runs anyway. Checked
# here, before the render mode, so --png stops too and does not draw the error.
uv run scripts/ht-check.py -q --ht $HT; or exit 2

set -l out scripts/pub/out/photos-edits.png

# --- render mode: re-run this script under freeze and stop ------------------
if set -q _flag_png
    type -q freeze; or begin
        echo "freeze not found: brew install charmbracelet/tap/freeze" >&2
        exit 2
    end
    mkdir -p (dirname $out)
    freeze --execute "fish $self" \
        --execute.timeout 2m \
        --output $out \
        --background '#1c1e26' \
        --font.size 15 \
        --line-height 1.35 \
        --wrap 112 \
        --padding 24,32 \
        --margin 0 \
        --border.radius 8 \
        --window
    or exit $status
    echo "wrote $out"
    exit 0
end

# --- setup --------------------------------------------------------------------
set -l s corpus/differential/05-fold

function die
    echo "error: $argv" >&2
    exit 1
end

type -q jq; or die "jq not found on PATH"
test -x $HT; or die "ht not executable at $HT (cargo build --release -p halftone-cli --features c2pa, or set -x HT)"

# token in the file name | name in the app. Rows print in this order: the edit a
# person makes, the colour-only one, then the three that use a trained model.
set -l tools \
    "crop|Crop" \
    "enhance|Enhance" \
    "magic-eraser|Magic Eraser" \
    "zoom-enhance|Zoom Enhance" \
    "ai-enhance|AI Enhance"

set -l files
for f in $s/google-photos__*__save-copy__*.jpg
    set -a files $f
end
test (count $files) -gt 0; or die "no Google Photos save-copy files in $s (the files are not committed: collect them first)"
for f in $files
    set -l token (string split __ -- (path basename $f))[2]
    string match -q -- "$token|*" $tools; or die "no row for the tool '$token' ("(path basename $f)"): add it to the list in this script"
end
test (count $files) -eq (count $tools); or die (count $files)" save-copy files for "(count $tools)" tools: one file per tool is expected"

set -l app (grep -o 'Google Photos [0-9][0-9.]*[0-9]' $s/SOURCE.md | head -n 1)
test -n "$app"; or die "$s/SOURCE.md no longer names the Google Photos version"
set -l device "Pixel 9 Pro Fold"
grep -q "^- $device" $s/SOURCE.md; or die "$s/SOURCE.md no longer names the $device as the device"

set -l tmp (mktemp -d)
function cleanup --on-event fish_exit --inherit-variable tmp
    rm -rf $tmp
end

# `ht inspect` exits 2 when any source reports Present (its CI convention), so 2 is
# a normal result here; anything else is a failure.
$HT inspect --batch --json --trust-list vendored $files >$tmp/ht.json 2>$tmp/ht.err
set -l rc $status
set -l err (head -n 3 $tmp/ht.err | string join ' | ')
contains -- $rc 0 2; or die "ht inspect exited $rc: $err"
jq -e '.inspections | type == "array"' $tmp/ht.json >/dev/null 2>&1; or die "ht inspect did not print a batch document"
test (jq '.inspections | length' $tmp/ht.json) -eq (count $files); or die "ht did not report on every file"

# One object per file, from the c2pa source's lineage: depth 0 is the manifest
# Google Photos signed, the deeper steps are its parents.
jq --arg order (string join , -- (string replace -r '\|.*' '' -- $tools)) '
    ($order | split(",")) as $ord
    | [ .inspections[]
        | (.asset.path | split("/") | last) as $name
        | (.evidence | map({key: .source.name, value: .}) | from_entries) as $e
        | ($e.c2pa.details // {}) as $d
        | ($d.lineage.steps // []) as $steps
        | ($steps | map(select(.depth == 0)) | first) as $top
        | { name: $name,
            token: ($name | split("__")[1]),
            subject: ($name | split("__")[3]),
            status: ($e.c2pa.status // "missing"),
            state: ($d.validation_state // null),
            issuer: ($top.issuer // $d.issuer // null),
            generator: ($top.generator_name // $top.generator // $d.claim_generator // null),
            terms: ($top.source_type.codes // []),
            actions: ([$top.actions[]? | sub("^c2pa[.]"; "")]),
            records: ($steps | length),
            capture: any($steps[]; .depth > 0 and any(.source_type.codes[]?; test("Capture$"))),
            # A parent that is neither the oldest record nor this file.
            between: [ $steps[] | select(.depth > 0 and .depth < (($steps | length) - 1)) | .actions ],
            xmp: (($e.marking_metadata.status // "absent") == "present"
                  or ($e.vendor_ai_flag.status // "absent") == "present") } ]
    | sort_by(.token as $t | $ord | index($t))
' $tmp/ht.json >$tmp/rows.json; or die "could not read ht's lineage"

set -l bad (jq -r '.[] | select(.status != "present" or (.terms | length) == 0 or (.actions | length) == 0) | .name' $tmp/rows.json)
test -z "$bad"; or die "no manifest, declaration or action list read from: $bad"

# --- frame ------------------------------------------------------------------------
set -l H (set_color --bold brcyan)
set -l D (set_color brblack)
set -l Y (set_color yellow)
set -l R (set_color normal)

set -l n (count $files)
echo "$D# $n edits in $app on a $device, checked "(date -u '+%Y-%m-%d %H:%M')" UTC$R"
echo "$D# "($HT --version 2>&1 | string join ' ')"  ·  trust list: vendored  ·  "(jq -r '[.[].subject] | group_by(.) | map(length) | sort | reverse | "\(length) input photos (\(map(tostring) | join(" + ")) edits)"' $tmp/rows.json)"$R"

echo
echo "$H== declared in the signed manifest$R"
printf '%s%-14s%-38s%-31s%s%s\n' $D tool digitalSourceType "actions (c2pa.*)" "records in chain" $R
jq -r '.[] | [.token, (.terms | join(",")), (.actions | join(", ")), (.records | tostring)] | @tsv' $tmp/rows.json \
    | while read -l -d \t token terms actions records
    set -l label (string replace -r '^[^|]*\|' '' -- (string match -- "$token|*" $tools))
    set -l first 1
    for term in (string split , -- $terms)
        # Pad, then colour: the generative term stands out, the widths stay right.
        set -l cell (printf '%-38s' $term)
        string match -q -i '*trainedAlgorithmic*' -- $term; and set cell "$Y$cell$R"
        if test $first = 1
            printf '%-14s%s%-31s%s\n' $label $cell $actions $records
            set first 0
        else
            # A further term of the same row, with no padding left trailing.
            set -l more $term
            string match -q -i '*trainedAlgorithmic*' -- $term; and set more "$Y$term$R"
            printf '%-14s%s\n' '' $more
        end
    end
end
echo "$D# compositeWithTrainedAlgorithmicMedia: a composite that includes generative AI  ·  algorithmicallyEnhanced:$R"
echo "$D# altered by an algorithm, not a generative one  ·  humanEdits: edited by a person with non-generative tools$R"

echo
echo "$H== the same $n files, around the declaration$R"
jq -r --argjson n $n '
    def n(f): map(select(f)) | length;
    def uniq(f): [.[] | f | select(. != null)] | unique | join(", ");
    "signed by            \(uniq(.issuer)), through \(uniq(.generator))",
    "validation           \(group_by(.state) | map("\(length) of \($n) \(.[0].state // "unknown")") | join(", "))",
    "camera record        \(n(.capture)) of \($n) keep the capture as an ancestor in the chain",
    "outside the manifest \(n(.xmp)) of \($n) carry an AI marking in XMP (IPTC DigitalSourceType or a vendor field)",
    ( [.[] | select((.between | length) > 0)] as $extra
      | if ($extra | length) > 0 then
          "# \($extra | length) of \($n) have a record between the capture and the edit; its actions: "
          + ([$extra[].between[] | join(", ")] | unique | join(" / "))
        else empty end )
' $tmp/rows.json | while read -l line
    switch $line
        case '#*'
            echo "$D$line$R"
        case '*'
            echo $line
    end
end
echo "$D# what the signer states, not a check of the pixels: ht reads the manifest, it does not judge the edit$R"
