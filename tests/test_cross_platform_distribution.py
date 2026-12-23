"""Portable contracts for Linux x86_64 and Windows x86_64 distribution packaging."""
from __future__ import annotations

import os
from pathlib import Path
import stat
import struct
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from scripts.distribution import common, linux, windows


def make_minimal_pe(
    *,
    machine: int = 0x8664,
    pe32_plus: bool = True,
    imports: list[str] | None = None,
    delay_imports: list[str] | None = None,
    delay_va_based: bool = False,
) -> bytes:
    """Build a minimal valid PE binary with optional import and delay-load tables."""
    imports = imports or []
    delay_imports = delay_imports or []
    image_base = 0x140000000 if pe32_plus else 0x400000
    section_rva = 0x1000
    section_raw_ptr = 0x200

    rdata = bytearray()
    string_rvas: dict[str, int] = {}
    for name in [*imports, *delay_imports]:
        if name not in string_rvas:
            string_rvas[name] = section_rva + len(rdata)
            rdata.extend(name.encode("ascii") + b"\x00")
    while len(rdata) % 4:
        rdata.append(0)

    import_rva = 0
    import_size = 0
    if imports:
        import_rva = section_rva + len(rdata)
        for name in imports:
            rdata.extend(struct.pack("<IIIII", 0, 0, 0, string_rvas[name], 0))
        rdata.extend(b"\x00" * 20)
        import_size = (len(imports) + 1) * 20

    delay_rva = 0
    delay_size = 0
    if delay_imports:
        delay_rva = section_rva + len(rdata)
        attrs = 0 if delay_va_based else 1
        for name in delay_imports:
            name_field = (image_base + string_rvas[name]) if delay_va_based else string_rvas[name]
            rdata.extend(struct.pack("<IIIIIIII", attrs, name_field, 0, 0, 0, 0, 0, 0))
        rdata.extend(b"\x00" * 32)
        delay_size = (len(delay_imports) + 1) * 32

    if not rdata:
        rdata.extend(b"\x00" * 16)

    pe_offset = 0x40
    dos_header = bytearray(pe_offset)
    dos_header[0:2] = b"MZ"
    struct.pack_into("<I", dos_header, 0x3C, pe_offset)

    num_dirs = 16
    if pe32_plus:
        opt_size = 112 + num_dirs * 8
        opt_header = bytearray(opt_size)
        struct.pack_into("<H", opt_header, 0, 0x20B)
        struct.pack_into("<Q", opt_header, 24, image_base)
        struct.pack_into("<I", opt_header, 108, num_dirs)
        dirs_off = 112
    else:
        opt_size = 96 + num_dirs * 8
        opt_header = bytearray(opt_size)
        struct.pack_into("<H", opt_header, 0, 0x10B)
        struct.pack_into("<I", opt_header, 28, image_base)
        struct.pack_into("<I", opt_header, 92, num_dirs)
        dirs_off = 96

    struct.pack_into("<II", opt_header, dirs_off + 1 * 8, import_rva, import_size)
    struct.pack_into("<II", opt_header, dirs_off + 13 * 8, delay_rva, delay_size)

    coff = struct.pack("<HHIIIHH", machine, 1, 0, 0, 0, opt_size, 0x22)
    section_header = struct.pack(
        "<8sIIIIIIHHI",
        b".rdata\x00\x00",
        len(rdata),
        section_rva,
        len(rdata),
        section_raw_ptr,
        0, 0, 0, 0,
        0x40000040,
    )

    headers = bytes(dos_header) + b"PE\x00\x00" + coff + bytes(opt_header) + section_header
    assert len(headers) <= section_raw_ptr
    padding = b"\x00" * (section_raw_ptr - len(headers))
    return headers + padding + bytes(rdata)


class LinuxDistributionTests(unittest.TestCase):
    @staticmethod
    def package_fixture(root: Path) -> Path:
        package = root / "package"
        for relative in (
            "bin/xdremux",
            "bin/xdremux-infer",
            "lib/libheif.so.1",
            "lib/libde265.so.0",
            "lib/libx265.so.215",
            "lib/libsharpyuv.so.0",
        ):
            path = package / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"portable fixture; ELF observations are injected")
            path.chmod(0o755)
        return package

    def test_parse_readelf_header_and_dynamic(self) -> None:
        header = """ELF Header:
  Magic:   7f 45 4c 46 02 01 01 00 00 00 00 00 00 00 00 00
  Class:                             ELF64
  Machine:                           Advanced Micro Devices X86-64
"""
        dynamic = """Dynamic section at offset 0x100 contains 5 entries:
  0x0000000000000001 (NEEDED)             Shared library: [libheif.so.1]
  0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
  0x000000000000000e (SONAME)             Library soname: [libheif.so.1]
  0x000000000000001d (RUNPATH)            Library runpath: [$ORIGIN/../lib]
  0x000000000000000f (RPATH)              Library rpath: [/opt/leaked/lib]
"""
        self.assertEqual(
            linux.parse_readelf_header(header),
            {"class": "ELF64", "machine": "Advanced Micro Devices X86-64"},
        )
        self.assertEqual(
            linux.parse_readelf_dynamic(dynamic),
            {
                "dependencies": ["libheif.so.1", "libc.so.6"],
                "soname": "libheif.so.1",
                "rpaths": ["/opt/leaked/lib"],
                "runpaths": ["$ORIGIN/../lib"],
            },
        )

    def test_linux_audit_validates_closure_and_rejects_violations(self) -> None:
        def good_facts(path: Path) -> dict:
            if path.name in ("xdremux", "xdremux-infer"):
                return {
                    "class": "ELF64",
                    "machine": "Advanced Micro Devices X86-64",
                    "dependencies": ["libheif.so.1", "libc.so.6", "libgcc_s.so.1"],
                    "soname": None,
                    "rpaths": [],
                    "runpaths": ["$ORIGIN/../lib"],
                }
            deps = ["libde265.so.0", "libx265.so.215", "libsharpyuv.so.0", "libstdc++.so.6", "libc.so.6"] if path.name == "libheif.so.1" else ["libc.so.6"]
            return {
                "class": "ELF64",
                "machine": "Advanced Micro Devices X86-64",
                "dependencies": deps,
                "soname": path.name,
                "rpaths": [],
                "runpaths": ["$ORIGIN"],
            }

        with tempfile.TemporaryDirectory() as temporary:
            package = self.package_fixture(Path(temporary))
            with patch.object(linux.platform, "system", return_value="Linux"), \
                 patch.object(linux.platform, "machine", return_value="x86_64"), \
                 patch.object(linux, "inspect_elf", side_effect=good_facts):
                report = linux.audit(package, "x86_64")
                self.assertEqual(len(report["files"]), 6)

            bad_cases = [
                ("arch", {"machine": "AArch64"}, "ELF architecture"),
                ("rpath", {"rpaths": ["/tmp/build/lib"]}, "DT_RPATH"),
                ("runpath", {"runpaths": ["/usr/local/lib"]}, "DT_RUNPATH"),
                ("soname", {"soname": "libwrong.so.1"}, "DT_SONAME"),
                ("dep", {"dependencies": ["libnuma.so.1"]}, "Unaccounted dynamic dependency"),
            ]
            for label, override, pattern in bad_cases:
                def bad_facts(path: Path, ov=override) -> dict:
                    facts = good_facts(path)
                    if path.name == "libheif.so.1":
                        facts = {**facts, **ov}
                    return facts

                with self.subTest(case=label), \
                     patch.object(linux.platform, "system", return_value="Linux"), \
                     patch.object(linux.platform, "machine", return_value="x86_64"), \
                     patch.object(linux, "inspect_elf", side_effect=bad_facts):
                    with self.assertRaisesRegex(ValueError, pattern):
                        linux.audit(package, "x86_64")

    @unittest.skipUnless(os.name == "posix", "requires POSIX path resolution for LD_DEBUG paths")
    def test_ld_debug_loaded_libraries_rejects_host_heif_and_non_bundled_libs(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            package = Path(temporary) / "relocated package"
            (package / "lib").mkdir(parents=True)
            good = (
                f"     12345:\tcalling init: /lib/x86_64-linux-gnu/libc.so.6\n"
                f"     12345:\tcalling init: {package}/lib/libheif.so.1\n"
                f"     12345:\tcalling init: {package}/lib/libx265.so.215\n"
            )
            loaded = linux.loaded_libraries(good, package)
            self.assertEqual(len(loaded), 3)
            with self.assertRaisesRegex(ValueError, "host copy"):
                linux.loaded_libraries(
                    "     12345:\tcalling init: /usr/lib/x86_64-linux-gnu/libheif.so.1\n",
                    package,
                )
            with self.assertRaisesRegex(ValueError, "non-bundled"):
                linux.loaded_libraries(
                    good + "     12345:\tcalling init: /usr/local/lib/libextra.so.1\n",
                    package,
                )
            with self.assertRaisesRegex(ValueError, "did not report"):
                linux.loaded_libraries("     12345:\tcalling init: /lib/x86_64-linux-gnu/libc.so.6\n", package)

    def test_linux_require_native_host_rejects_non_linux_or_arm64(self) -> None:
        for system, arch in [("Darwin", "x86_64"), ("Windows", "AMD64"), ("Linux", "aarch64")]:
            with self.subTest(system=system, arch=arch), \
                 patch.object(linux.platform, "system", return_value=system), \
                 patch.object(linux.platform, "machine", return_value=arch):
                with self.assertRaisesRegex(ValueError, "Linux x86_64"):
                    linux.require_native_host("x86_64")


class WindowsDistributionTests(unittest.TestCase):
    def test_parse_pe_reads_pe32_plus_imports_and_delay_imports(self) -> None:
        binary = make_minimal_pe(
            machine=0x8664,
            pe32_plus=True,
            imports=["KERNEL32.dll", "heif.dll"],
            delay_imports=["BCRYPT.dll"],
        )
        facts = windows.parse_pe(binary)
        self.assertEqual(facts["architecture"], "x86_64")
        self.assertEqual(facts["pe_format"], "PE32+")
        self.assertEqual(facts["imports"], ["KERNEL32.dll", "heif.dll"])
        self.assertEqual(facts["delay_imports"], ["BCRYPT.dll"])

        pe32_va = make_minimal_pe(
            machine=0x014C,
            pe32_plus=False,
            imports=["KERNEL32.dll"],
            delay_imports=["ADVAPI32.dll"],
            delay_va_based=True,
        )
        facts_32 = windows.parse_pe(pe32_va)
        self.assertEqual(facts_32["architecture"], "x86")
        self.assertEqual(facts_32["pe_format"], "PE32")
        self.assertEqual(facts_32["delay_imports"], ["ADVAPI32.dll"])

    def test_windows_audit_validates_pe_closure_and_rejects_vcruntime_or_wrong_arch(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            package = Path(temporary) / "package"
            bin_dir = package / "bin"
            bin_dir.mkdir(parents=True)
            (bin_dir / "xdremux.exe").write_bytes(make_minimal_pe(imports=["KERNEL32.dll", "heif.dll"]))
            (bin_dir / "xdremux-infer.exe").write_bytes(make_minimal_pe(imports=["KERNEL32.dll"]))
            (bin_dir / "heif.dll").write_bytes(
                make_minimal_pe(imports=["KERNEL32.dll", "libde265.dll", "libx265.dll", "libsharpyuv.dll"])
            )
            (bin_dir / "libde265.dll").write_bytes(make_minimal_pe(imports=["KERNEL32.dll"]))
            (bin_dir / "libx265.dll").write_bytes(make_minimal_pe(imports=["KERNEL32.dll", "ADVAPI32.dll"]))
            (bin_dir / "libsharpyuv.dll").write_bytes(make_minimal_pe(imports=["KERNEL32.dll"]))

            with patch.object(windows.platform, "system", return_value="Windows"), \
                 patch.object(windows.platform, "machine", return_value="AMD64"):
                report = windows.audit(package, "x86_64")
                self.assertEqual(len(report["files"]), 6)

                # Reject dynamic CRT dependency (enforces /MT + crt-static).
                (bin_dir / "heif.dll").write_bytes(
                    make_minimal_pe(imports=["KERNEL32.dll", "VCRUNTIME140.dll", "libde265.dll", "libx265.dll", "libsharpyuv.dll"])
                )
                with self.assertRaisesRegex(ValueError, "Unaccounted dynamic dependency.*VCRUNTIME140"):
                    windows.audit(package, "x86_64")

                # Reject delay-loaded non-system DLL.
                (bin_dir / "heif.dll").write_bytes(
                    make_minimal_pe(
                        imports=["KERNEL32.dll", "libde265.dll", "libx265.dll", "libsharpyuv.dll"],
                        delay_imports=["msvcp140.dll"],
                    )
                )
                with self.assertRaisesRegex(ValueError, "Unaccounted dynamic dependency.*msvcp140"):
                    windows.audit(package, "x86_64")

                # Reject 32-bit PE binary.
                (bin_dir / "heif.dll").write_bytes(make_minimal_pe(machine=0x014C, pe32_plus=False, imports=["KERNEL32.dll"]))
                with self.assertRaisesRegex(ValueError, "Unexpected PE architecture"):
                    windows.audit(package, "x86_64")

    def test_zip_archive_roundtrip_is_reproducible_and_rejects_unsafe_members(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            package = root / "XDRemux-v1.5-windows-x86_64"
            (package / "bin").mkdir(parents=True)
            binary = package / "bin/xdremux.exe"
            binary.write_bytes(b"representative pe bytes")
            first, second = root / "one.zip", root / "two.zip"
            common.archive_zip(package, first, 1700000000)
            os.utime(binary, (1734567890, 1734567890))
            os.utime(package, (1734567890, 1734567890))
            common.archive_zip(package, second, 1700000000)
            self.assertEqual(first.read_bytes(), second.read_bytes())
            self.assertEqual(
                common.verify_archive_checksum(first),
                common.sha256(first),
            )
            restored = common.extract_zip(first, root / "relocated")
            self.assertEqual((restored / "bin/xdremux.exe").read_bytes(), binary.read_bytes())

            unsafe_cases = [
                ("../escape", "file"),
                ("/absolute", "file"),
                ("C:drive/file", "file"),
                ("pkg\\backslash", "file"),
                ("pkg/link", "link"),
                ("pkg/item", "duplicate"),
                ("pkg/ITEM", "case"),
                ("other/item", "root"),
            ]
            for name, kind in unsafe_cases:
                with self.subTest(kind=kind):
                    candidate = root / f"bad-{kind}.zip"
                    with zipfile.ZipFile(candidate, "w") as zf:
                        zf.writestr("pkg/item", b"x")
                        info = zipfile.ZipInfo(name)
                        if kind == "link":
                            info.external_attr = (stat.S_IFLNK | 0o777) << 16
                            zf.writestr(info, b"../../escape")
                        else:
                            zf.writestr(info, b"y")
                    out_dir = root / f"out-{kind}"
                    with self.assertRaises(ValueError):
                        common.extract_zip(candidate, out_dir)
                    self.assertFalse(out_dir.exists())


class ReleaseValidationTests(unittest.TestCase):
    def test_tag_to_semver_accepts_two_and_three_part_tags_only(self) -> None:
        from scripts.distribution import release

        self.assertEqual(release.tag_to_semver("v1.5"), "1.5.0")
        self.assertEqual(release.tag_to_semver("v1.5.2"), "1.5.2")
        for bad in ("1.5", "v1", "v1.5-rc1", "v1.5.0.1", "main"):
            with self.subTest(tag=bad), self.assertRaises(ValueError):
                release.tag_to_semver(bad)

    def test_validate_release_metadata_enforces_workspace_python_and_notes(self) -> None:
        from scripts.distribution import release

        with tempfile.TemporaryDirectory() as temporary:
            repo = Path(temporary)
            (repo / "crates/xdremux-cli").mkdir(parents=True)
            (repo / "xdremux_py").mkdir()
            (repo / "docs/releases").mkdir(parents=True)
            (repo / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/xdremux-cli"]\n[workspace.package]\nversion = "1.5.0"\n',
                encoding="utf-8",
            )
            (repo / "crates/xdremux-cli/Cargo.toml").write_text(
                '[package]\nname = "xdremux-cli"\nversion.workspace = true\n',
                encoding="utf-8",
            )
            (repo / "xdremux_py/__init__.py").write_text('__version__ = "1.5.0"\n', encoding="utf-8")
            (repo / "docs/releases/v1.5.md").write_text("# XDRemux v1.5\n", encoding="utf-8")

            meta = release.validate_release_metadata(repo, "v1.5")
            self.assertEqual(meta, {"tag": "v1.5", "semver": "1.5.0", "notes": "docs/releases/v1.5.md"})

            with self.assertRaisesRegex(ValueError, "does not match tag"):
                release.validate_release_metadata(repo, "v1.6", "docs/releases/v1.5.md")
            with self.assertRaisesRegex(ValueError, "Missing or empty release notes"):
                release.validate_release_metadata(repo, "v1.5", "docs/releases/missing.md")
            with self.assertRaisesRegex(ValueError, "escapes repository"):
                release.validate_release_metadata(repo, "v1.5", "../outside.md")

    def test_verify_smoke_receipt_checks_pass_flag_and_cli_version(self) -> None:
        from scripts.distribution import release

        with tempfile.TemporaryDirectory() as temporary:
            smoke = Path(temporary) / "package-smoke.json"
            smoke.write_text('{"passed": true, "cli_version": "xdremux 1.5.0"}\n', encoding="utf-8")
            self.assertEqual(release.verify_smoke_receipt(smoke, "1.5.0")["cli_version"], "xdremux 1.5.0")

            smoke.write_text('{"passed": true, "cli_version": "xdremux 0.1.0"}\n', encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "CLI version mismatch"):
                release.verify_smoke_receipt(smoke, "1.5.0")

            smoke.write_text('{"passed": false, "cli_version": "xdremux 1.5.0"}\n', encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "did not pass"):
                release.verify_smoke_receipt(smoke, "1.5.0")


if __name__ == "__main__":
    unittest.main()
