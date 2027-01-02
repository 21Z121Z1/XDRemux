#!/usr/bin/env python3
"""Build pinned native dependencies, stage, audit, archive, and smoke-test the Windows x86_64 package."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import platform
import re
import shutil
import struct
import subprocess
import tempfile

if __package__:
    from .common import (
        MANIFEST,
        archive_zip,
        download_and_extract_sources,
        extract_zip,
        run_fixture_smoke_checks,
        run_logged,
        run_portable_smoke_checks,
        rust_metadata,
        sha256,
        stage_native_licenses_and_sources,
        stage_project_licenses,
        stage_rust_dependency_licenses,
        verify_archive_checksum,
        verify_bundled_sources,
        verify_heif_cmake_invariants,
        verify_license_payload,
    )
else:
    from common import (
        MANIFEST,
        archive_zip,
        download_and_extract_sources,
        extract_zip,
        run_fixture_smoke_checks,
        run_logged,
        run_portable_smoke_checks,
        rust_metadata,
        sha256,
        stage_native_licenses_and_sources,
        stage_project_licenses,
        stage_rust_dependency_licenses,
        verify_archive_checksum,
        verify_bundled_sources,
        verify_heif_cmake_invariants,
        verify_license_payload,
    )

PRODUCT_ARCH = "x86_64"
TARGET_TRIPLE = "x86_64-pc-windows-msvc"
LIBRARY_GROUPS = (
    ("heif",),
    ("libde265", "de265"),
    ("libx265", "x265"),
    ("libsharpyuv", "sharpyuv"),
)
MACHINE_NAMES = {
    0x014C: "x86",
    0x8664: "x86_64",
    0xAA64: "arm64",
}
SYSTEM_DLLS = frozenset({
    "kernel32.dll",
    "advapi32.dll",
    "ntdll.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "user32.dll",
    "ws2_32.dll",
    "userenv.dll",
    "shell32.dll",
    "ole32.dll",
    "oleaut32.dll",
    "rpcrt4.dll",
    "crypt32.dll",
    "secur32.dll",
    "shlwapi.dll",
    "ucrtbase.dll",
    "msvcrt.dll",
    "gdi32.dll",
    "psapi.dll",
    "iphlpapi.dll",
    "netapi32.dll",
    "powrprof.dll",
    "winmm.dll",
    "version.dll",
    "dbghelp.dll",
})
SYSTEM_DLL_PREFIXES = ("api-ms-win-", "ext-ms-win-")


def require_native_host(arch: str) -> None:
    if (
        arch != PRODUCT_ARCH
        or platform.system() != "Windows"
        or platform.machine().lower() not in ("amd64", "x86_64")
    ):
        raise ValueError("Windows packaging requires a native Windows x86_64 host")


def system_dll(name: str) -> bool:
    folded = name.casefold()
    return folded in SYSTEM_DLLS or folded.startswith(SYSTEM_DLL_PREFIXES)


def matches_library_group(filename: str, group: tuple[str, ...]) -> bool:
    folded = filename.casefold()
    if not folded.endswith(".dll"):
        return False
    stem = folded[:-4]
    return any(stem == prefix or stem.startswith(prefix + "-") or stem.startswith(prefix + ".") for prefix in group)


def is_expected_bundled_dll(filename: str) -> bool:
    return any(matches_library_group(filename, group) for group in LIBRARY_GROUPS)


def _read_c_string(data: bytes, offset: int) -> str:
    if offset < 0 or offset >= len(data):
        raise ValueError(f"PE string offset out of bounds: {offset}")
    end = data.find(b"\x00", offset)
    if end == -1:
        raise ValueError(f"Unterminated PE string at offset {offset}")
    return data[offset:end].decode("ascii")


def parse_pe(data: bytes) -> dict:
    """Parse COFF architecture and static/delay-load DLL imports from a PE binary."""
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise ValueError("Not a valid PE binary (missing MZ header)")
    pe_offset = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_offset + 24 > len(data) or data[pe_offset:pe_offset + 4] != b"PE\x00\x00":
        raise ValueError("Not a valid PE binary (missing PE signature)")
    machine, num_sections, _, _, _, opt_size, _ = struct.unpack_from("<HHIIIHH", data, pe_offset + 4)
    opt_offset = pe_offset + 24
    if opt_offset + opt_size > len(data) or opt_size < 2:
        raise ValueError("Truncated PE optional header")
    magic = struct.unpack_from("<H", data, opt_offset)[0]
    if magic == 0x20B:
        pe_format = "PE32+"
        if opt_size < 112:
            raise ValueError("Truncated PE32+ optional header")
        image_base = struct.unpack_from("<Q", data, opt_offset + 24)[0]
        num_rva_and_sizes = struct.unpack_from("<I", data, opt_offset + 108)[0]
        data_dirs_offset = opt_offset + 112
    elif magic == 0x10B:
        pe_format = "PE32"
        if opt_size < 96:
            raise ValueError("Truncated PE32 optional header")
        image_base = struct.unpack_from("<I", data, opt_offset + 28)[0]
        num_rva_and_sizes = struct.unpack_from("<I", data, opt_offset + 92)[0]
        data_dirs_offset = opt_offset + 96
    else:
        raise ValueError(f"Unsupported PE optional header magic: {hex(magic)}")

    section_table_offset = opt_offset + opt_size
    if section_table_offset + num_sections * 40 > len(data):
        raise ValueError("Truncated PE section table")
    sections = []
    for index in range(num_sections):
        entry = section_table_offset + index * 40
        virtual_size, virtual_addr, raw_size, raw_ptr = struct.unpack_from("<IIII", data, entry + 8)
        sections.append((virtual_addr, max(virtual_size, raw_size), raw_ptr, raw_size))

    def rva_to_offset(rva: int) -> int:
        for virtual_addr, span, raw_ptr, raw_size in sections:
            if virtual_addr <= rva < virtual_addr + span:
                delta = rva - virtual_addr
                if delta >= raw_size:
                    raise ValueError(f"PE RVA {hex(rva)} falls outside raw section data")
                offset = raw_ptr + delta
                if offset >= len(data):
                    raise ValueError(f"PE RVA {hex(rva)} maps past EOF")
                return offset
        raise ValueError(f"Unmapped PE RVA: {hex(rva)}")

    def data_directory(index: int) -> tuple[int, int]:
        if index >= num_rva_and_sizes:
            return (0, 0)
        entry = data_dirs_offset + index * 8
        if entry + 8 > opt_offset + opt_size:
            return (0, 0)
        return struct.unpack_from("<II", data, entry)

    imports: list[str] = []
    import_rva, _ = data_directory(1)
    if import_rva:
        cursor = rva_to_offset(import_rva)
        while True:
            if cursor + 20 > len(data):
                raise ValueError("Truncated PE import descriptor table")
            orig_first_thunk, timestamp, forwarder, name_rva, first_thunk = struct.unpack_from("<IIIII", data, cursor)
            if (orig_first_thunk, timestamp, forwarder, name_rva, first_thunk) == (0, 0, 0, 0, 0):
                break
            if name_rva:
                imports.append(_read_c_string(data, rva_to_offset(name_rva)))
            cursor += 20

    delay_imports: list[str] = []
    delay_rva, _ = data_directory(13)
    if delay_rva:
        cursor = rva_to_offset(delay_rva)
        while True:
            if cursor + 32 > len(data):
                raise ValueError("Truncated PE delay-load descriptor table")
            fields = struct.unpack_from("<IIIIIIII", data, cursor)
            if all(value == 0 for value in fields):
                break
            attrs, name_field = fields[0], fields[1]
            if name_field:
                resolved_rva = name_field if (attrs & 1) else (name_field - image_base)
                delay_imports.append(_read_c_string(data, rva_to_offset(resolved_rva)))
            cursor += 32

    return {
        "machine": machine,
        "architecture": MACHINE_NAMES.get(machine, hex(machine)),
        "pe_format": pe_format,
        "imports": imports,
        "delay_imports": delay_imports,
    }


def inspect_pe(path: Path) -> dict:
    return parse_pe(path.read_bytes())


def audit(package: Path, arch: str) -> dict:
    require_native_host(arch)
    package = package.resolve()
    cli = package / "bin/xdremux.exe"
    dlls = sorted((package / "bin").glob("*.dll"))
    if (
        len(dlls) != len(LIBRARY_GROUPS)
        or any(sum(matches_library_group(path.name, group) for path in dlls) != 1 for group in LIBRARY_GROUPS)
    ):
        raise ValueError(f"Expected exactly the pinned HEVC/SharpYUV DLL closure, got {dlls}")
    bundled_names = {path.name.casefold() for path in dlls}
    files = [cli, package / "bin/xdremux-infer.exe", *dlls]
    records = []
    for path in files:
        if not path.is_file():
            raise ValueError(f"Missing executable component: {path}")
        if path.is_symlink():
            raise ValueError(f"Distribution components must be real files: {path}")
        facts = inspect_pe(path)
        if facts.get("architecture") != arch or facts.get("pe_format") != "PE32+":
            raise ValueError(f"Unexpected PE architecture or format: {path}: {facts}")
        for dep in [*facts["imports"], *facts["delay_imports"]]:
            if system_dll(dep):
                continue
            if dep.casefold() not in bundled_names:
                raise ValueError(f"Unaccounted dynamic dependency in {path.name}: {dep}")
        records.append({"path": path.relative_to(package).as_posix(), "sha256": sha256(path), **facts})
    return {
        "schema_version": 1,
        "platform": "windows",
        "architecture": arch,
        "files": records,
    }


def _find_unique_import_lib(lib_dir: Path, stems: tuple[str, ...]) -> Path:
    matches = [
        path for path in sorted(lib_dir.glob("*.lib"))
        if any(path.stem.casefold() == stem for stem in stems)
    ]
    if len(matches) != 1:
        raise SystemExit(f"Expected unique import library for {stems} in {lib_dir}, found {matches}")
    return matches[0]


def build_native(args: argparse.Namespace) -> None:
    require_native_host(args.arch)
    work = args.work.resolve()
    download_and_extract_sources(work)
    prefix = work / "prefix"
    prefix_posix = prefix.as_posix()
    common = [
        "-G", "Ninja",
        "-DCMAKE_BUILD_TYPE=Release",
        f"-DCMAKE_INSTALL_PREFIX={prefix_posix}",
        "-DCMAKE_INSTALL_LIBDIR=lib",
        "-DCMAKE_INSTALL_BINDIR=bin",
        "-DCMAKE_POLICY_DEFAULT_CMP0091=NEW",
        "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded",
        "-DCMAKE_POLICY_VERSION_MINIMUM=3.5",
    ]
    jobs = str(os.cpu_count() or 2)

    def configure(source: Path, build: str, flags: list[str]) -> Path:
        directory = work / "build" / build
        run_logged("cmake", "-S", source, "-B", directory, *common, *flags)
        run_logged("cmake", "--build", directory, "--parallel", jobs)
        return directory

    de265 = configure(work / "src/libde265", "libde265", [
        "-DBUILD_SHARED_LIBS=ON", "-DENABLE_DECODER=OFF", "-DENABLE_ENCODER=OFF",
        "-DENABLE_SDL=OFF", "-DENABLE_INTERNAL_DEVELOPMENT_TOOLS=OFF",
    ])
    run_logged("cmake", "--install", de265)

    # Preserve 8/10/12-bit x265 support with static MSVC CRT.
    high = [
        "-DHIGH_BIT_DEPTH=ON", "-DEXPORT_C_API=OFF", "-DENABLE_SHARED=OFF",
        "-DENABLE_CLI=OFF", "-DSTATIC_LINK_CRT=ON",
    ]
    ten = configure(work / "src/x265/source", "x265-10", [*high, "-DENABLE_HDR10_PLUS=ON"])
    twelve = configure(work / "src/x265/source", "x265-12", [*high, "-DMAIN12=ON"])
    eight = work / "build/x265-8"
    eight.mkdir(parents=True)
    main10 = eight / "x265-static-main10.lib"
    main12 = eight / "x265-static-main12.lib"
    shutil.copy2(ten / "x265-static.lib", main10)
    shutil.copy2(twelve / "x265-static.lib", main12)
    configure(work / "src/x265/source", "x265-8", [
        "-DENABLE_SHARED=ON", "-DENABLE_CLI=OFF", "-DSTATIC_LINK_CRT=ON",
        "-DLINKED_10BIT=ON", "-DLINKED_12BIT=ON",
        f"-DEXTRA_LIB={main10.as_posix()};{main12.as_posix()}",
    ])
    run_logged("cmake", "--install", eight)

    webp = work / "src/libwebp"
    options = re.findall(r"^option\((WEBP_BUILD_\w+)", (webp / "CMakeLists.txt").read_text(encoding="utf-8"), re.M)
    webp_build = configure(
        webp, "libwebp",
        ["-DBUILD_SHARED_LIBS=ON", "-DWEBP_LINK_STATIC=OFF", *[f"-D{name}=OFF" for name in options]],
    )
    run_logged("cmake", "--install", webp_build)

    lib_dir = prefix / "lib"
    de265_lib = _find_unique_import_lib(lib_dir, ("libde265", "de265"))
    x265_lib = _find_unique_import_lib(lib_dir, ("libx265", "x265"))
    sharpyuv_lib = _find_unique_import_lib(lib_dir, ("libsharpyuv", "sharpyuv"))

    # libheif's Windows POST_BUILD copies heif.dll into ../examples even when WITH_EXAMPLES=OFF.
    (work / "build/libheif/examples").mkdir(parents=True, exist_ok=True)
    heif = work / "src/libheif"
    codecs = re.findall(r"^plugin_option\((\w+)", (heif / "CMakeLists.txt").read_text(encoding="utf-8"), re.M)
    flags = []
    for codec in codecs:
        flags += [f"-DWITH_{codec}={'ON' if codec in ('LIBDE265', 'X265') else 'OFF'}", f"-DWITH_{codec}_PLUGIN=OFF"]
    heif_build = configure(heif, "libheif", [
        *flags,
        f"-DCMAKE_PREFIX_PATH={prefix_posix}",
        f"-DLIBDE265_INCLUDE_DIR={(prefix / 'include').as_posix()}",
        f"-DLIBDE265_LIBRARY={de265_lib.as_posix()}",
        f"-DX265_INCLUDE_DIR={(prefix / 'include').as_posix()}",
        f"-DX265_LIBRARY={x265_lib.as_posix()}",
        f"-DLIBSHARPYUV_INCLUDE_DIR={(prefix / 'include/webp').as_posix()}",
        f"-DLIBSHARPYUV_LIBRARY={sharpyuv_lib.as_posix()}",
        "-DBUILD_SHARED_LIBS=ON",
        "-DENABLE_PLUGIN_LOADING=OFF", "-DPLUGIN_DIRECTORY=", "-DWITH_LIBSHARPYUV=ON",
        "-DWITH_UNCOMPRESSED_CODEC=OFF", "-DWITH_HEADER_COMPRESSION=OFF",
        "-DWITH_EXAMPLES=OFF", "-DWITH_GDK_PIXBUF=OFF", "-DBUILD_TESTING=OFF",
        "-DBUILD_DOCUMENTATION=OFF", "-DBUILD_DEVELOPMENT_TOOLS=OFF",
    ])
    run_logged("cmake", "--install", heif_build)
    verify_heif_cmake_invariants(heif_build / "CMakeCache.txt")
    shutil.copy2(MANIFEST, work / "native-dependencies.json")
    print(f"native-prefix={prefix}", flush=True)


def stage(args: argparse.Namespace) -> None:
    require_native_host(args.arch)
    package = args.output.resolve()
    if package.exists():
        raise ValueError(f"Refusing to overwrite staging directory: {package}")
    for subdir in ("bin", "share/licenses", "share/sources"):
        (package / subdir).mkdir(parents=True, exist_ok=True)
    prefix = (args.native / "prefix").resolve()
    prefix_bin = prefix / "bin"
    available_dlls = {path.name.casefold(): path for path in prefix_bin.glob("*.dll")}
    cli_dest = package / "bin/xdremux.exe"
    queue = [(args.cli.resolve(), cli_dest), (args.infer.resolve(), package / "bin/xdremux-infer.exe")]
    records: dict[Path, tuple[Path, dict]] = {}
    while queue:
        source, destination = queue.pop(0)
        if destination in records:
            if sha256(source) != sha256(records[destination][0]):
                raise ValueError(f"DLL basename collision: {source}, {destination}")
            continue
        facts = inspect_pe(source)
        shutil.copy2(source, destination)
        records[destination] = (source, facts)
        for dep in [*facts["imports"], *facts["delay_imports"]]:
            if system_dll(dep):
                continue
            if not is_expected_bundled_dll(dep):
                raise ValueError(f"Unexpected native dependency in {source.name}: {dep}")
            candidate = available_dlls.get(dep.casefold())
            if candidate is None:
                raise ValueError(f"Missing pinned native DLL in {prefix_bin}: {dep}")
            resolved = candidate.resolve()
            if not resolved.is_relative_to(prefix) or not resolved.is_file():
                raise ValueError(f"Dependency escaped pinned native prefix: {source}: {dep}")
            queue.append((resolved, package / "bin" / candidate.name))

    manifest = stage_native_licenses_and_sources(package, args.native)
    checkout = Path(__file__).resolve().parents[2]
    stage_project_licenses(package, args.head, checkout)
    rust_dependencies = stage_rust_dependency_licenses(package, rust_metadata(checkout, TARGET_TRIPLE))
    shutil.copy2(Path(__file__).with_name("package-readme-portable.md"), package / "README.md")
    manifest.update({
        "head": args.head,
        "platform": "windows",
        "architecture": args.arch,
        "build_os": platform.platform(),
        "crt": "static",
        "rust_dependencies": len(rust_dependencies),
        "plugin_loading": False,
        "apple_features": False,
        "signature": "unsigned",
    })
    (package / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    report = audit(package, args.arch)
    report["head"] = args.head
    (package.parent / f"{package.name}-linkage.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


def smoke(args: argparse.Namespace) -> None:
    require_native_host(args.arch)
    evidence = args.output.resolve()
    evidence.mkdir(parents=True, exist_ok=True)
    report: dict[str, object] = {
        "head": args.expected_head,
        "platform": "windows",
        "architecture": args.arch,
        "host_os": platform.platform(),
        "passed": False,
        "commands": [],
        "fixtures": [],
    }
    work = None
    try:
        report["archive_sha256"] = verify_archive_checksum(args.archive)
        with tempfile.TemporaryDirectory(prefix="xdremux-relocated-") as temporary:
            work = Path(temporary).resolve()
            checkout = Path(__file__).resolve().parents[2]
            if work.is_relative_to(checkout):
                raise ValueError("Package smoke scratch directory must be outside the checkout")
            if evidence.is_relative_to(work):
                raise ValueError("Evidence directory must survive scratch cleanup")
            report["scratch"] = str(work)
            report["checkout"] = str(checkout)
            package = extract_zip(args.archive, work / "outside checkout")
            facts = audit(package, args.arch)
            (evidence / "relocated-linkage.json").write_text(json.dumps(facts, indent=2) + "\n", encoding="utf-8")
            manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8"))
            if (
                manifest["head"] != args.expected_head
                or manifest.get("platform") != "windows"
                or manifest["architecture"] != args.arch
            ):
                raise ValueError("Package identity differs from requested source/platform/architecture")
            report["licenses"] = verify_license_payload(package, manifest, args.expected_head)
            report["sources"] = verify_bundled_sources(package, manifest)

            system_root = Path(os.environ.get("SystemRoot", r"C:\Windows"))
            system32 = system_root / "System32"
            for dll in sorted((package / "bin").glob("*.dll")):
                if (system32 / dll.name).exists():
                    raise ValueError(f"Host System32 contains a conflicting DLL: {system32 / dll.name}")

            cli = package / "bin/xdremux.exe"
            home = work / "home"
            home.mkdir()
            scratch = work / "tmp"
            scratch.mkdir()
            clean_env = {
                "PATH": f"{system32};{system_root}",
                "SYSTEMROOT": str(system_root),
                "WINDIR": str(system_root),
                "TEMP": str(scratch),
                "TMP": str(scratch),
                "USERPROFILE": str(home),
                "LANG": "C",
            }

            def run_cmd(name: str, arguments: list, success: bool = True, stdin: bytes | None = None) -> bytes:
                command = [str(arg) for arg in arguments]
                try:
                    result = subprocess.run(
                        command, cwd=work, input=stdin, capture_output=True,
                        timeout=600, env=clean_env,
                    )
                except subprocess.TimeoutExpired as error:
                    (evidence / f"{name}.stdout").write_bytes(error.stdout or b"")
                    (evidence / f"{name}.stderr").write_bytes(error.stderr or b"")
                    report["commands"].append({"name": name, "command": command, "timed_out": True})
                    raise
                (evidence / f"{name}.stdout").write_bytes(result.stdout)
                (evidence / f"{name}.stderr").write_bytes(result.stderr)
                record = {"name": name, "command": command, "exit_code": result.returncode}
                report["commands"].append(record)
                if (result.returncode == 0) != success:
                    raise RuntimeError(f"{name} exit {result.returncode}; see {evidence}")
                return result.stdout

            def run_dev(name: str, arguments: list, success: bool = True) -> bytes:
                command = [str(arg) for arg in arguments]
                dev_env = {**clean_env, "PATH": f"{package / 'bin'};{clean_env['PATH']}"}
                result = subprocess.run(command, cwd=work, capture_output=True, timeout=600, env=dev_env)
                (evidence / f"{name}.stdout").write_bytes(result.stdout)
                (evidence / f"{name}.stderr").write_bytes(result.stderr)
                report["commands"].append({"name": name, "command": command, "exit_code": result.returncode})
                if (result.returncode == 0) != success:
                    raise RuntimeError(f"{name} exit {result.returncode}; see {evidence}")
                return result.stdout

            run_cmd("help-en", [cli, "--lang", "en", "--help"])
            chinese = run_cmd("help-zh", [cli, "--lang", "zh-CN", "--help"])
            if "用法：" not in chinese.decode("utf-8"):
                raise ValueError("Packaged Chinese help was not selected")
            version_out = run_cmd("version", [cli, "--version"]).decode("utf-8").strip()
            report["cli_version"] = version_out
            dev_cli = args.dev_cli.resolve() if args.dev_cli else None
            run_fixture_smoke_checks(cli, args.fixtures, work, run_cmd, report, dev_cli=dev_cli, run_dev_fn=run_dev)
            run_portable_smoke_checks(
                cli, work, evidence, report, fixtures=args.fixtures,
                ort_library=args.ort_library, validator=dev_cli or cli, validate_fn=run_dev,
            )
            report["passed"] = True
    finally:
        report["scratch_removed"] = work is not None and not work.exists()
        (evidence / "package-smoke.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)

    native = commands.add_parser("build-native")
    native.add_argument("--work", required=True, type=Path)
    native.add_argument("--arch", required=True, choices=(PRODUCT_ARCH,))

    build = commands.add_parser("stage")
    for name in ("cli", "infer", "native", "output"):
        build.add_argument(f"--{name}", required=True, type=Path)
    build.add_argument("--head", required=True)
    build.add_argument("--arch", required=True, choices=(PRODUCT_ARCH,))

    check = commands.add_parser("audit")
    check.add_argument("--package", required=True, type=Path)
    check.add_argument("--arch", required=True, choices=(PRODUCT_ARCH,))

    pack = commands.add_parser("archive")
    pack.add_argument("--package", required=True, type=Path)
    pack.add_argument("--output", required=True, type=Path)
    pack.add_argument("--epoch", required=True, type=int)

    verify = commands.add_parser("smoke")
    verify.add_argument("--archive", required=True, type=Path)
    verify.add_argument("--dev-cli", type=Path)
    verify.add_argument("--fixtures", required=True, type=Path)
    verify.add_argument("--ort-library", required=True, type=Path)
    verify.add_argument("--arch", required=True, choices=(PRODUCT_ARCH,))
    verify.add_argument("--expected-head", required=True)
    verify.add_argument("--output", required=True, type=Path)

    args = parser.parse_args()
    if args.command == "build-native":
        build_native(args)
    elif args.command == "stage":
        stage(args)
    elif args.command == "audit":
        print(json.dumps(audit(args.package, args.arch), indent=2))
    elif args.command == "archive":
        audit(args.package, PRODUCT_ARCH)
        archive_zip(args.package, args.output, args.epoch)
    else:
        smoke(args)


if __name__ == "__main__":
    main()
