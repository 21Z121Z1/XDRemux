#!/usr/bin/env python3
"""Fetch and verify pinned official ONNX Runtime binaries for XDRemux portable inference.

XDRemux release archives ship ``bin/xdremux-infer`` without bundling ONNX Runtime or model
weights. This helper downloads Microsoft's official ONNX Runtime release archive for the
selected target, verifies its pinned SHA-256 digest, and extracts only the runtime library
and its MIT LICENSE notice into ``--output`` (never into a package's audited closure).
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import shutil
import tarfile
from urllib.request import urlopen
import zipfile

ORT_VERSION = "1.23.2"
RELEASE_BASE_URL = f"https://github.com/microsoft/onnxruntime/releases/download/v{ORT_VERSION}"

# Digests verified against GitHub Releases asset ``digest`` metadata for tag v1.23.2.
TARGETS = {
    "macos-arm64": {
        "asset": f"onnxruntime-osx-arm64-{ORT_VERSION}.tgz",
        "sha256": "b4d513ab2b26f088c66891dbbc1408166708773d7cc4163de7bdca0e9bbb7856",
        "archive_root": f"onnxruntime-osx-arm64-{ORT_VERSION}",
        "library_member": "lib/libonnxruntime.1.23.2.dylib",
        "output_library": "libonnxruntime.dylib",
    },
    "macos-universal2": {
        "asset": f"onnxruntime-osx-universal2-{ORT_VERSION}.tgz",
        "sha256": "49ae8e3a66ccb18d98ad3fe7f5906b6d7887df8a5edd40f49eb2b14e20885809",
        "archive_root": f"onnxruntime-osx-universal2-{ORT_VERSION}",
        "library_member": "lib/libonnxruntime.1.23.2.dylib",
        "output_library": "libonnxruntime.dylib",
    },
    "linux-x64": {
        "asset": f"onnxruntime-linux-x64-{ORT_VERSION}.tgz",
        "sha256": "1fa4dcaef22f6f7d5cd81b28c2800414350c10116f5fdd46a2160082551c5f9b",
        "archive_root": f"onnxruntime-linux-x64-{ORT_VERSION}",
        "library_member": "lib/libonnxruntime.so.1.23.2",
        "output_library": "libonnxruntime.so",
    },
    "windows-x64": {
        "asset": f"onnxruntime-win-x64-{ORT_VERSION}.zip",
        "sha256": "0b38df9af21834e41e73d602d90db5cb06dbd1ca618948b8f1d66d607ac9f3cd",
        "archive_root": f"onnxruntime-win-x64-{ORT_VERSION}",
        "library_member": "lib/onnxruntime.dll",
        "output_library": "onnxruntime.dll",
    },
}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _safe_member_name(name: str) -> PurePosixPath:
    pure = PurePosixPath(name)
    if pure.is_absolute() or ".." in pure.parts or not pure.parts:
        raise ValueError(f"Unsafe member path in ONNX Runtime archive: {name!r}")
    return pure


def extract_verified_archive(archive: Path, target_key: str, output_dir: Path) -> dict:
    if target_key not in TARGETS:
        raise ValueError(f"Unsupported ONNX Runtime target: {target_key}")
    spec = TARGETS[target_key]
    digest = sha256_bytes(archive.read_bytes())
    if digest != spec["sha256"]:
        raise ValueError(
            f"ONNX Runtime archive SHA-256 mismatch: expected {spec['sha256']}, got {digest}"
        )

    root = spec["archive_root"]
    lib_suffix = "/" + spec["library_member"]
    lib_name = root + lib_suffix
    license_name = root + "/LICENSE"
    library_data: bytes | None = None
    license_data: bytes | None = None

    if spec["asset"].endswith(".tgz"):
        with tarfile.open(archive, "r:gz") as tf:
            for member in tf.getmembers():
                member_name = _safe_member_name(member.name).as_posix()
                if not member.isfile():
                    if member_name in (lib_name, license_name):
                        raise ValueError(f"Expected regular file in ONNX Runtime archive: {member.name}")
                    continue
                if member_name == lib_name:
                    stream = tf.extractfile(member)
                    library_data = stream.read() if stream is not None else None
                elif member_name == license_name:
                    stream = tf.extractfile(member)
                    license_data = stream.read() if stream is not None else None
    elif spec["asset"].endswith(".zip"):
        with zipfile.ZipFile(archive) as zf:
            for info in zf.infolist():
                _safe_member_name(info.filename)
                if info.is_dir():
                    continue
                if info.filename == lib_name:
                    library_data = zf.read(info)
                elif info.filename == license_name:
                    license_data = zf.read(info)
    else:
        raise ValueError(f"Unsupported ONNX Runtime archive format: {spec['asset']}")

    if library_data is None or not library_data:
        raise ValueError(f"Missing runtime library {lib_name} in ONNX Runtime archive")
    if license_data is None or not license_data.strip():
        raise ValueError(f"Missing LICENSE notice in ONNX Runtime archive")

    output_dir = output_dir.resolve()
    output_dir.mkdir(parents=True, exist_ok=True)
    lib_dest = output_dir / spec["output_library"]
    lic_dest = output_dir / "LICENSE"
    for destination, payload in ((lib_dest, library_data), (lic_dest, license_data)):
        if destination.exists() and sha256_bytes(destination.read_bytes()) != sha256_bytes(payload):
            raise ValueError(f"Refusing to overwrite differing ONNX Runtime file: {destination}")
        temp = destination.with_suffix(destination.suffix + ".tmp")
        temp.write_bytes(payload)
        temp.replace(destination)
    lib_dest.chmod(0o755)

    receipt = {
        "schema_version": 1,
        "ort_version": ORT_VERSION,
        "target": target_key,
        "asset": spec["asset"],
        "url": f"{RELEASE_BASE_URL}/{spec['asset']}",
        "archive_sha256": digest,
        "library": spec["output_library"],
        "library_sha256": sha256_bytes(library_data),
        "license_sha256": sha256_bytes(license_data),
        "license": "MIT",
    }
    (output_dir / "onnxruntime-fetch.json").write_text(
        json.dumps(receipt, indent=2) + "\n", encoding="utf-8"
    )
    return receipt


def fetch_onnxruntime(target_key: str, output_dir: Path, archive: Path | None = None) -> dict:
    spec = TARGETS[target_key]
    if archive is None:
        output_dir.mkdir(parents=True, exist_ok=True)
        archive = output_dir / spec["asset"]
        url = f"{RELEASE_BASE_URL}/{spec['asset']}"
        if not archive.is_file() or sha256_bytes(archive.read_bytes()) != spec["sha256"]:
            temp = archive.with_suffix(archive.suffix + ".download")
            with urlopen(url, timeout=300) as response, temp.open("wb") as stream:
                shutil.copyfileobj(response, stream)
            temp.replace(archive)
    return extract_verified_archive(archive.resolve(), target_key, output_dir)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=sorted(TARGETS), required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--archive", type=Path, help="Use an already-downloaded archive (still SHA-256 checked)")
    args = parser.parse_args()
    receipt = fetch_onnxruntime(args.target, args.output, args.archive)
    print(json.dumps(receipt, indent=2))


if __name__ == "__main__":
    main()
