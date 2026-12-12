#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

TMPDIR_ROOT="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
WORKDIR="$(mktemp -d "$TMPDIR_ROOT/xdremux-rust-cli.XXXXXX")"
trap 'rm -rf "$WORKDIR"' EXIT

FIXTURE="$WORKDIR/motion.jpg"
REPORT="$WORKDIR/report.json"
CATEGORIZE_INPUT="$WORKDIR/portrait.heic"
CATEGORIZE_OUTPUT="$WORKDIR/categorized"
CATEGORIZE_REPORT="$WORKDIR/categorize.json"
OPPO_SOURCE="fixtures/proxdr/oppo/find-x6-pro/lhdr-v1-01.heic"
OPPO_OUTPUT="$WORKDIR/oppo-compatible.heic"

python3 - "$FIXTURE" <<'PY'
from pathlib import Path
import struct
import sys

out = Path(sys.argv[1])

def box(kind: bytes, payload: bytes) -> bytes:
    return struct.pack(">I4s", len(payload) + 8, kind) + payload

# This header vector exercises container probing; it does not test decoding.
mvhd = bytes(12) + struct.pack(">II", 1000, 2000) + bytes(80)
tkhd = bytes(12) + struct.pack(">I", 1) + bytes(68)
mdhd = bytes(12) + struct.pack(">II", 1000, 2000) + bytes(4)
hdlr = bytes(8) + b"vide" + bytes(12)
mdia = box(b"mdia", box(b"mdhd", mdhd) + box(b"hdlr", hdlr))
trak = box(b"trak", box(b"tkhd", tkhd) + mdia)
video = (
    box(b"ftyp", b"isom\x00\x00\x02\x00")
    + box(b"moov", box(b"mvhd", mvhd) + trak)
    + box(b"mdat", b"")
)
xmp = f'''<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:Camera="http://ns.google.com/photos/1.0/camera/" xmlns:Container="http://ns.google.com/photos/1.0/container/" xmlns:Item="http://ns.google.com/photos/1.0/container/item/" Camera:MotionPhoto="1" Camera:MotionPhotoVersion="1" Camera:MotionPhotoPresentationTimestampUs="1417000"><Container:Directory><rdf:Seq><rdf:li rdf:parseType="Resource"><Container:Item Item:Mime="image/jpeg" Item:Semantic="Primary" Item:Length="0" Item:Padding="0"/></rdf:li><rdf:li rdf:parseType="Resource"><Container:Item Item:Mime="video/mp4" Item:Semantic="MotionPhoto" Item:Length="{len(video)}" Item:Padding="0"/></rdf:li></rdf:Seq></Container:Directory></rdf:Description></rdf:RDF></x:xmpmeta>'''.encode()
packet = b"http://ns.adobe.com/xap/1.0/\x00" + xmp
app1 = b"\xff\xe1" + struct.pack(">H", len(packet) + 2) + packet
out.write_bytes(b"\xff\xd8" + app1 + b"\xff\xd9" + video)
PY

cargo run --locked --quiet -p xdremux-cli --bin xdremux-dev -- inspect "$FIXTURE" --json > "$REPORT"

python3 - "$REPORT" <<'PY'
import json
from pathlib import Path
import sys

report = json.loads(Path(sys.argv[1]).read_text())
assert report["schema_version"] == 1, report
assert report["kind"] == "motion-photo", report
assert report["source_kind"] == "androidMotionPhotoV1", report
assert report["presentation_timestamp_us"] == 1417000, report
assert report["video"]["length"] > 0, report
assert report["stream_count"] == 1, report
PY

printf 'synthetic metadata Oplus_16 payload' > "$CATEGORIZE_INPUT"
cargo run --locked --quiet -p xdremux-cli --bin xdremux -- categorize \
  "$CATEGORIZE_INPUT" \
  -o "$CATEGORIZE_OUTPUT" \
  --dry-run \
  --json > "$CATEGORIZE_REPORT"

python3 - "$CATEGORIZE_REPORT" "$CATEGORIZE_OUTPUT" <<'PY'
import json
from pathlib import Path
import sys

report = json.loads(Path(sys.argv[1]).read_text())
output = Path(sys.argv[2])
assert report["schema_version"] == 1, report
assert report["command"] == "categorize", report
assert report["processed"] == 1, report
assert report["dry_run"] == 1, report
assert report["failed"] == 0, report
assert report["items"][0]["classification"]["primary_capture_mode"] == "portrait", report
assert not output.exists(), output
PY

root_help="$(cargo run --locked --quiet -p xdremux-cli --bin xdremux -- --help)"
grep -F "convert" <<<"$root_help" >/dev/null
grep -F "hdr-look" <<<"$root_help" >/dev/null
grep -F "categorize" <<<"$root_help" >/dev/null
grep -F "models" <<<"$root_help" >/dev/null
for removed in batch inspect validate reconstruct-styles dng-styles; do
    if grep -F -- "$removed" <<<"$root_help" >/dev/null; then
        echo "removed subcommand $removed leaked into public xdremux help" >&2
        exit 1
    fi
done

cargo run --locked --quiet -p xdremux-cli --bin xdremux-dev -- inspect --help | grep -F "Inspect one input" >/dev/null
cargo run --locked --quiet -p xdremux-cli --bin xdremux-dev -- validate --help | grep -F "Validate one canonical output" >/dev/null
cargo run --locked --quiet -p xdremux-cli --bin xdremux-dev -- validate --help | grep -F -- "--json" >/dev/null
cargo run --locked --quiet -p xdremux-cli --bin xdremux-dev -- reconstruct-styles --help | grep -F -- "--display-headroom" >/dev/null

convert_help="$(cargo run --locked --quiet -p xdremux-cli --bin xdremux -- convert --help)"
for required in "<INPUT>..." "--output <PATH>" "--in-place" "--recursive" "--target <TARGET>" "--motion-format <FORMAT>" "--apple <FEATURES>" "--jobs <N>" "--resume" "--categorize" "--yes" "--json"; do
    grep -F -- "$required" <<<"$convert_help" >/dev/null
done
for forbidden in --family --oppo-camera-tail --input-processing --tmap-format --oppo-compatible --live-photo-output --motion-target --skip-existing --checkpoint --hdr-profile --jpeg-registered-metadata; do
    if grep -F -- "$forbidden" <<<"$convert_help" >/dev/null; then
        echo "internal or removed option $forbidden leaked into convert help" >&2
        exit 1
    fi
done

cargo run --locked --quiet -p xdremux-cli --bin xdremux -- categorize --help | grep -F "Classify photo assets" >/dev/null
cargo run --locked --quiet -p xdremux-cli --bin xdremux -- categorize --help | grep -F -- "--output <DIR>" >/dev/null
cargo run --locked --quiet -p xdremux-cli --bin xdremux -- categorize --help | grep -F -- "--recursive" >/dev/null
cargo run --locked --quiet -p xdremux-cli --bin xdremux -- categorize --help | grep -F -- "--dry-run" >/dev/null

hdr_look_help="$(cargo run --locked --quiet -p xdremux-cli --bin xdremux -- hdr-look --help)"
for required in "--de-ltm" "--no-de-ltm" "--hdr-upconvert" "--no-hdr-upconvert" "--output <DIR>" "--recursive" "--motion-format <pair|pvt>" "--dry-run" "--json"; do
    grep -F -- "$required" <<<"$hdr_look_help" >/dev/null
done
for forbidden in --max-edge --headroom --output-dir --live-photo-output; do
    if grep -F -- "$forbidden" <<<"$hdr_look_help" >/dev/null; then
        echo "removed $forbidden leaked into hdr-look help" >&2
        exit 1
    fi
done

# Exercise the public OPPO Gallery intent through --target oppo.
test -s "$OPPO_SOURCE"
cargo run --locked --quiet -p xdremux-cli --bin xdremux -- convert \
    "$OPPO_SOURCE" \
    -o "$OPPO_OUTPUT" \
    --target oppo

test -s "$OPPO_OUTPUT"
cargo run --locked --quiet -p xdremux-cli --bin xdremux-dev -- validate "$OPPO_OUTPUT" >/dev/null
