"""Offline tests for pinned ONNX Runtime archive verification and extraction."""
from __future__ import annotations

import hashlib
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from scripts.distribution import fetch_onnxruntime as ort_fetch


def _make_tgz(members: dict[str, bytes], symlink_name: str | None = None) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tf:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tf.addfile(info, io.BytesIO(data))
        if symlink_name is not None:
            link = tarfile.TarInfo(symlink_name)
            link.type = tarfile.SYMTYPE
            link.linkname = "../../../../etc/passwd"
            tf.addfile(link)
    return buffer.getvalue()


class FetchOnnxRuntimeTests(unittest.TestCase):
    def test_pinned_release_targets_have_full_lowercase_sha256(self) -> None:
        self.assertEqual(ort_fetch.ORT_VERSION, "1.23.2")
        self.assertEqual(
            set(ort_fetch.TARGETS),
            {"macos-arm64", "macos-universal2", "linux-x64", "windows-x64"},
        )
        for spec in ort_fetch.TARGETS.values():
            self.assertRegex(spec["sha256"], r"^[0-9a-f]{64}$")
            self.assertIn("1.23.2", spec["asset"])

    def test_extracts_verified_runtime_and_license_and_checks_digest(self) -> None:
        spec = ort_fetch.TARGETS["linux-x64"]
        root = spec["archive_root"]
        lib_bytes = b"\x7fELF fake onnxruntime shared library"
        lic_bytes = b"MIT License\nCopyright (c) Microsoft Corporation\n"
        blob = _make_tgz({
        f"./{root}/{spec['library_member']}": lib_bytes,
        f"./{root}/LICENSE": lic_bytes,
    })
        digest = hashlib.sha256(blob).hexdigest()
        with tempfile.TemporaryDirectory() as tmp, patch.dict(
            ort_fetch.TARGETS,
            {"linux-x64": {**spec, "sha256": digest}},
            clear=True,
        ):
            work = Path(tmp)
            archive = work / spec["asset"]
            archive.write_bytes(blob)
            out = work / "out"
            receipt = ort_fetch.extract_verified_archive(archive, "linux-x64", out)
            self.assertEqual(receipt["license"], "MIT")
            self.assertEqual((out / "libonnxruntime.so").read_bytes(), lib_bytes)
            self.assertEqual((out / "LICENSE").read_bytes(), lic_bytes)
            self.assertEqual(receipt["archive_sha256"], digest)

            bad = work / "bad.tgz"
            bad.write_bytes(blob + b"tamper")
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                ort_fetch.extract_verified_archive(bad, "linux-x64", work / "rejected")

    def test_rejects_missing_license_and_path_traversal(self) -> None:
        spec = ort_fetch.TARGETS["windows-x64"]
        root = spec["archive_root"]
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            no_license = work / "no-license.zip"
            with zipfile.ZipFile(no_license, "w") as zf:
                zf.writestr(f"{root}/{spec['library_member']}", b"MZ dll")
            traversal = work / "traversal.zip"
            with zipfile.ZipFile(traversal, "w") as zf:
                zf.writestr("../escape.dll", b"MZ")
                zf.writestr(f"{root}/{spec['library_member']}", b"MZ dll")
                zf.writestr(f"{root}/LICENSE", b"MIT License text")
            for path in (no_license, traversal):
                digest = hashlib.sha256(path.read_bytes()).hexdigest()
                with self.subTest(name=path.name), patch.dict(
                    ort_fetch.TARGETS,
                    {"windows-x64": {**spec, "sha256": digest}},
                    clear=True,
                ):
                    with self.assertRaisesRegex(ValueError, "LICENSE|Unsafe member"):
                        ort_fetch.extract_verified_archive(path, "windows-x64", work / "out")

    def test_symlink_entries_are_never_extracted(self) -> None:
        spec = ort_fetch.TARGETS["macos-arm64"]
        root = spec["archive_root"]
        lib_bytes = b"Mach-O fake onnxruntime"
        lic_bytes = b"MIT License text"
        blob = _make_tgz(
            {
                f"{root}/{spec['library_member']}": lib_bytes,
                f"{root}/LICENSE": lic_bytes,
            },
            symlink_name=f"{root}/evil-link",
        )
        digest = hashlib.sha256(blob).hexdigest()
        with tempfile.TemporaryDirectory() as tmp, patch.dict(
            ort_fetch.TARGETS,
            {"macos-arm64": {**spec, "sha256": digest}},
            clear=True,
        ):
            work = Path(tmp)
            archive = work / spec["asset"]
            archive.write_bytes(blob)
            out = work / "out"
            ort_fetch.extract_verified_archive(archive, "macos-arm64", out)
            self.assertFalse((out / "evil-link").exists())
            self.assertFalse((out / "libonnxruntime.dylib").is_symlink())


if __name__ == "__main__":
    unittest.main()
