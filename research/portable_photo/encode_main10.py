"""Evaluate a software Main 10 encoder for still Styles Apple Log RGB16 codes."""

import argparse
import json
import subprocess
import tempfile
from pathlib import Path

from .probe import sha256


def hexdump(text: str) -> bytes:
    output = bytearray()
    for line in text.strip().splitlines():
        index, fields = line.split(": ", 1)
        if int(index, 16) != len(output):
            raise ValueError("noncontiguous ffprobe hex dump")
        output.extend(bytes.fromhex(fields.split("  ", 1)[0]))
    return bytes(output)


def encode(source: Path, width: int, height: int, output: Path) -> dict:
    if not (2 <= width <= 1024 and 2 <= height <= 1024 and width % 2 == height % 2 == 0):
        raise ValueError("provide the even-rounded Styles thumbnail geometry")
    if output.exists():
        raise FileExistsError(output)
    if source.stat().st_size != width * height * 6:
        raise ValueError("RGB16LE input byte count differs from the declared geometry")
    with tempfile.TemporaryDirectory(prefix=".main10-", dir=output.parent) as staging:
        root = Path(staging)
        rgb = root / "apple-log.rgb16le"
        pixels = source.read_bytes()
        if len(pixels) != width * height * 6:
            raise ValueError("RGB16LE input byte count differs from the declared geometry")
        rgb.write_bytes(pixels)
        size = f"{width}x{height}"
        expected = root / "yuv-in.yuv"
        decoded = root / "yuv-out.yuv"
        movie = root / "sample.mp4"

        def ffmpeg(*args: str | Path) -> None:
            subprocess.run(["ffmpeg", "-nostdin", "-v", "error", *args], check=True, timeout=120)

        ffmpeg("-f", "rawvideo", "-pix_fmt", "rgb48le", "-s", size, "-i", rgb,
               "-frames:v", "1", "-vf", "scale=in_range=full:out_range=tv:out_color_matrix=bt601,format=yuv420p10le",
               "-f", "rawvideo", expected)
        ffmpeg("-f", "rawvideo", "-pix_fmt", "yuv420p10le", "-s", size, "-i", expected,
               "-frames:v", "1", "-an", "-c:v", "libx265", "-profile:v", "main10", "-tag:v", "hvc1",
               "-x265-params", "lossless=1:colorprim=bt709:transfer=bt709:colormatrix=smpte170m:range=limited:"
               "pools=none:frame-threads=1:log-level=error:repeat-headers=0:info=0", movie)
        ffmpeg("-i", movie, "-frames:v", "1", "-pix_fmt", "yuv420p10le", "-f", "rawvideo", decoded)
        if decoded.read_bytes() != expected.read_bytes():
            raise ValueError("decoded Main 10 samples differ from the software YCbCr conversion")

        inspection = json.loads(subprocess.run([
            "ffprobe", "-v", "error", "-show_streams", "-show_packets", "-show_data", "-of", "json", movie,
        ], stdout=subprocess.PIPE, check=True, timeout=120).stdout)
        stream, = inspection["streams"]
        packet, = inspection["packets"]
        fields = {
            "profile": "Main 10", "pix_fmt": "yuv420p10le", "codec_tag_string": "hvc1",
            "color_range": "tv", "color_space": "smpte170m", "color_transfer": "bt709",
            "color_primaries": "bt709", "width": width, "height": height,
        }
        if any(stream.get(key) != value for key, value in fields.items()):
            raise ValueError("software encode has different geometry, profile, or color tags")
        config = hexdump(stream["extradata"])
        sample = hexdump(packet["data"])
        if (len(config) != stream["extradata_size"] or len(config) < 23 or config[0] != 1
                or config[21] & 3 != 3 or len(sample) != int(packet["size"]) or len(sample) < 6
                or int.from_bytes(sample[:4], "big") != len(sample) - 4
                or ((sample[4] >> 1) & 63) not in (19, 20)):
            raise ValueError("Main 10 resource must contain hvcC and a single length-prefixed IDR")
        result = root / "result"
        result.mkdir()
        (result / "thumbnail.hvcc").write_bytes(config)
        (result / "thumbnail.hvc1").write_bytes(sample)
        report = {**fields, "input_sha256": sha256(rgb), "decoded_yuv_sha256": sha256(decoded)}
        (result / "encoding.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        result.rename(output)
        return report


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path, help="packed little-endian RGB16 Apple Log codes")
    parser.add_argument("--width", type=int, required=True)
    parser.add_argument("--height", type=int, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    encode(args.input, args.width, args.height, args.output)


if __name__ == "__main__":
    main()
