#!/usr/bin/env python3
"""Build pinned native dependencies, stage, audit, archive, and smoke-test the Linux x86_64 package."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import platform
import posixpath
import re
import shutil
import subprocess
import tempfile

if __package__:
    from .common import (
        MANIFEST,
        archive_tar_gz,
        call,
        download_and_extract_sources,
        extract_tar_gz,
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
        archive_tar_gz,
        call,
        download_and_extract_sources,
        extract_tar_gz,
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
TARGET_TRIPLE = "x86_64-unknown-linux-gnu"
LIBRARIES = ("libheif.", "libde265.", "libx265.", "libsharpyuv.")
SYSTEM_LIBRARIES = frozenset({
    "libc.so.6",
    "libm.so.6",
    "libmvec.so.1",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    "libgcc_s.so.1",
    "libstdc++.so.6",
    "ld-linux-x86-64.so.2",
    "libresolv.so.2",
})
SYSTEM_PREFIXES = ("/lib/", "/lib64/", "/usr/lib/", "/usr/lib64/")


def require_native_host(arch: str) -> None:
    if arch != PRODUCT_ARCH or platform.system() != "Linux" or platform.machine() not in ("x86_64", "AMD64"):
        raise ValueError("Linux packaging requires a native Linux x86_64 host")


def system_path(value: str) -> bool:
    normalized = posixpath.normpath(value)
    return normalized.startswith(SYSTEM_PREFIXES) and not normalized.startswith("/usr/local/")


def parse_readelf_header(text: str) -> dict:
    elf_class = None
    machine = None
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("Class:"):
            elf_class = line.split(":", 1)[1].strip()
        elif line.startswith("Machine:"):
            machine = line.split(":", 1)[1].strip()
    return {"class": elf_class, "machine": machine}


def parse_readelf_dynamic(text: str) -> dict:
    result: dict[str, object] = {
        "dependencies": [],
        "soname": None,
        "rpaths": [],
        "runpaths": [],
    }
    for raw in text.splitlines():
        line = raw.strip()
        match = re.search(r"\((NEEDED|SONAME|RPATH|RUNPATH)\)\s+[^:]+:\s+\[([^\]]*)\]", line)
        if match is None:
            continue
        kind, value = match.group(1), match.group(2)
        if kind == "NEEDED":
            result["dependencies"].append(value)
        elif kind == "SONAME":
            result["soname"] = value
        elif kind == "RPATH":
            result["rpaths"].extend(entry for entry in value.split(":") if entry)
        elif kind == "RUNPATH":
            result["runpaths"].extend(entry for entry in value.split(":") if entry)
    return result


def inspect_elf(path: Path) -> dict:
    env = dict(os.environ, LC_ALL="C")
    header = subprocess.check_output(["readelf", "-h", "-W", str(path)], text=True, env=env)
    dynamic = subprocess.check_output(["readelf", "-d", "-W", str(path)], text=True, env=env)
    facts = parse_readelf_header(header)
    facts.update(parse_readelf_dynamic(dynamic))
    return facts


def loaded_libraries(stderr: str, package: Path, *, require_heif: bool = True) -> list[str]:
    """Audit glibc LD_DEBUG=libs output for a relocated package run."""
    package_root = package.resolve()
    package_lib = (package_root / "lib").resolve()
    libraries: list[str] = []
    for raw in stderr.splitlines():
        match = re.search(r"calling init:\s+(/[^\n]+)$", raw)
        if match is None:
            continue
        value = match.group(1).strip()
        resolved = Path(value).resolve()
        name = Path(value).name
        if name.startswith(LIBRARIES):
            if not resolved.is_relative_to(package_lib):
                raise ValueError(f"Runtime loaded a host copy of a bundled library: {value}")
        elif not system_path(value) and not resolved.is_relative_to(package_root):
            raise ValueError(f"Runtime loaded a non-bundled library: {value}")
        libraries.append(value)
    if require_heif and not any(
        Path(value).name.startswith("libheif.") and Path(value).resolve().is_relative_to(package_lib)
        for value in libraries
    ):
        raise ValueError("ld.so did not report loading the bundled libheif")
    return libraries


def audit(package: Path, arch: str) -> dict:
    require_native_host(arch)
    package = package.resolve()
    cli = package / "bin/xdremux"
    infer = package / "bin/xdremux-infer"
    libraries = sorted((package / "lib").glob("*.so*"))
    if (
        len(libraries) != len(LIBRARIES)
        or any(sum(path.name.startswith(prefix) for path in libraries) != 1 for prefix in LIBRARIES)
    ):
        raise ValueError(f"Expected exactly the pinned HEVC/SharpYUV closure, got {libraries}")
    bundled_names = {path.name for path in libraries}
    files = [cli, infer, *libraries]
    records = []
    for path in files:
        if not path.is_file() or not os.access(path, os.X_OK):
            raise ValueError(f"Missing executable component: {path}")
        if path.is_symlink():
            raise ValueError(f"Distribution components must be real files: {path}")
        facts = inspect_elf(path)
        if facts.get("class") != "ELF64" or facts.get("machine") != "Advanced Micro Devices X86-64":
            raise ValueError(f"Unexpected ELF architecture: {path}: {facts}")
        expected_runpath = ["$ORIGIN/../lib"] if path in (cli, infer) else ["$ORIGIN"]
        if facts["rpaths"]:
            raise ValueError(f"Unexpected legacy DT_RPATH survived relocation: {path}: {facts['rpaths']}")
        if facts["runpaths"] != expected_runpath:
            raise ValueError(
                f"Unexpected DT_RUNPATH (require {expected_runpath}): {path}: {facts['runpaths']}"
            )
        if path not in (cli, infer) and facts["soname"] != path.name:
            raise ValueError(f"Bundled library filename does not match DT_SONAME: {path.name} != {facts['soname']}")
        for dep in facts["dependencies"]:
            if dep in SYSTEM_LIBRARIES:
                continue
            if dep not in bundled_names:
                raise ValueError(f"Unaccounted dynamic dependency in {path.name}: {dep}")
        records.append({"path": path.relative_to(package).as_posix(), "sha256": sha256(path), **facts})
    return {
        "schema_version": 1,
        "platform": "linux",
        "architecture": arch,
        "files": records,
    }


def build_native(args: argparse.Namespace) -> None:
    require_native_host(args.arch)
    work = args.work.resolve()
    download_and_extract_sources(work)
    prefix = work / "prefix"
    common = [
        "-G", "Ninja",
        "-DCMAKE_BUILD_TYPE=Release",
        f"-DCMAKE_INSTALL_PREFIX={prefix}",
        "-DCMAKE_INSTALL_LIBDIR=lib",
        "-DCMAKE_INSTALL_RPATH=$ORIGIN",
        "-DCMAKE_INSTALL_RPATH_USE_LINK_PATH=OFF",
        "-DCMAKE_POLICY_VERSION_MINIMUM=3.5",
    ]
    jobs = str(os.cpu_count() or 2)

    def configure(source: Path, build: str, flags: list[str], *, env: dict[str, str] | None = None) -> Path:
        directory = work / "build" / build
        run_logged("cmake", "-S", source, "-B", directory, *common, *flags, env=env)
        run_logged("cmake", "--build", directory, "--parallel", jobs, env=env)
        return directory

    de265 = configure(work / "src/libde265", "libde265", [
        "-DBUILD_SHARED_LIBS=ON", "-DENABLE_DECODER=OFF", "-DENABLE_ENCODER=OFF",
        "-DENABLE_SDL=OFF", "-DENABLE_INTERNAL_DEVELOPMENT_TOOLS=OFF",
    ])
    run_logged("cmake", "--install", de265)

    # Preserve 8/10/12-bit x265 support without host libnuma linkage.
    # GCC 15 no longer transitively includes <cstdint> in x265's dynamicHDR10 json11.cpp
    # (compiled only with ENABLE_HDR10_PLUS=ON under -std=gnu++11; 12-bit/8-bit use -std=gnu++98).
    high = [
        "-DHIGH_BIT_DEPTH=ON", "-DEXPORT_C_API=OFF", "-DENABLE_SHARED=OFF",
        "-DENABLE_CLI=OFF", "-DENABLE_LIBNUMA=OFF",
    ]
    ten = configure(
        work / "src/x265/source",
        "x265-10",
        [*high, "-DENABLE_HDR10_PLUS=ON", "-DCMAKE_CXX_FLAGS=-include cstdint"],
    )
    twelve = configure(work / "src/x265/source", "x265-12", [*high, "-DMAIN12=ON"])
    eight = work / "build/x265-8"
    eight.mkdir(parents=True)
    shutil.copy2(ten / "libx265.a", eight / "libx265_main10.a")
    shutil.copy2(twelve / "libx265.a", eight / "libx265_main12.a")
    configure(work / "src/x265/source", "x265-8", [
        "-DENABLE_SHARED=ON", "-DENABLE_CLI=OFF", "-DENABLE_LIBNUMA=OFF",
        "-DLINKED_10BIT=ON", "-DLINKED_12BIT=ON",
        "-DEXTRA_LINK_FLAGS=-L.", "-DEXTRA_LIB=x265_main10.a;x265_main12.a",
    ])
    run_logged("cmake", "--install", eight)

    webp = work / "src/libwebp"
    options = re.findall(r"^option\((WEBP_BUILD_\w+)", (webp / "CMakeLists.txt").read_text(encoding="utf-8"), re.M)
    webp_build = configure(
        webp, "libwebp",
        ["-DBUILD_SHARED_LIBS=ON", "-DWEBP_LINK_STATIC=OFF", *[f"-D{name}=OFF" for name in options]],
    )
    run_logged("cmake", "--install", webp_build)

    heif = work / "src/libheif"
    codecs = re.findall(r"^plugin_option\((\w+)", (heif / "CMakeLists.txt").read_text(encoding="utf-8"), re.M)
    flags = []
    for codec in codecs:
        flags += [f"-DWITH_{codec}={'ON' if codec in ('LIBDE265', 'X265') else 'OFF'}", f"-DWITH_{codec}_PLUGIN=OFF"]
    pkgconfig_dir = str(prefix / "lib/pkgconfig")
    heif_env = dict(os.environ, PKG_CONFIG_PATH=pkgconfig_dir, PKG_CONFIG_LIBDIR=pkgconfig_dir)
    heif_build = configure(heif, "libheif", [
        *flags, f"-DCMAKE_PREFIX_PATH={prefix}", "-DBUILD_SHARED_LIBS=ON",
        "-DENABLE_PLUGIN_LOADING=OFF", "-DPLUGIN_DIRECTORY=", "-DWITH_LIBSHARPYUV=ON",
        "-DWITH_UNCOMPRESSED_CODEC=OFF", "-DWITH_HEADER_COMPRESSION=OFF",
        "-DWITH_EXAMPLES=OFF", "-DWITH_GDK_PIXBUF=OFF", "-DBUILD_TESTING=OFF",
        "-DBUILD_DOCUMENTATION=OFF", "-DBUILD_DEVELOPMENT_TOOLS=OFF",
    ], env=heif_env)
    run_logged("cmake", "--install", heif_build)
    verify_heif_cmake_invariants(heif_build / "CMakeCache.txt")
    shutil.copy2(MANIFEST, work / "native-dependencies.json")
    print(f"native-prefix={prefix}", flush=True)


def _glibc_version() -> str:
    try:
        return subprocess.check_output(["getconf", "GNU_LIBC_VERSION"], text=True).strip()
    except (OSError, subprocess.CalledProcessError):
        return " ".join(platform.libc_ver()).strip()


def stage(args: argparse.Namespace) -> None:
    require_native_host(args.arch)
    package = args.output.resolve()
    if package.exists():
        raise ValueError(f"Refusing to overwrite staging directory: {package}")
    for subdir in ("bin", "lib", "share/licenses", "share/sources"):
        (package / subdir).mkdir(parents=True, exist_ok=True)
    prefix = (args.native / "prefix").resolve()
    cli_dest = package / "bin/xdremux"
    infer_dest = package / "bin/xdremux-infer"
    queue = [(args.cli.resolve(), cli_dest), (args.infer.resolve(), infer_dest)]
    records: dict[Path, tuple[Path, dict]] = {}
    while queue:
        source, destination = queue.pop(0)
        if destination in records:
            if sha256(source) != sha256(records[destination][0]):
                raise ValueError(f"Shared library basename collision: {source}, {destination}")
            continue
        facts = inspect_elf(source)
        shutil.copy2(source, destination)
        destination.chmod(0o755)
        records[destination] = (source, facts)
        for dep in facts["dependencies"]:
            if dep in SYSTEM_LIBRARIES:
                continue
            if not dep.startswith(LIBRARIES) or ".so" not in dep:
                raise ValueError(f"Unexpected native dependency in {source.name}: {dep}")
            candidate = prefix / "lib" / dep
            if not candidate.exists():
                raise ValueError(f"Missing pinned native dependency: {candidate}")
            resolved = candidate.resolve()
            if not resolved.is_relative_to(prefix) or not resolved.is_file():
                raise ValueError(f"Dependency escaped pinned native prefix: {source}: {dep}")
            queue.append((resolved, package / "lib" / dep))

    for destination in records:
        target_rpath = "$ORIGIN/../lib" if destination in (cli_dest, infer_dest) else "$ORIGIN"
        call("patchelf", "--set-rpath", target_rpath, destination)

    manifest = stage_native_licenses_and_sources(package, args.native)
    checkout = Path(__file__).resolve().parents[2]
    stage_project_licenses(package, args.head, checkout)
    rust_dependencies = stage_rust_dependency_licenses(package, rust_metadata(checkout, TARGET_TRIPLE))
    shutil.copy2(Path(__file__).with_name("package-readme-portable.md"), package / "README.md")
    manifest.update({
        "head": args.head,
        "platform": "linux",
        "architecture": args.arch,
        "build_os": platform.platform(),
        "glibc_version": _glibc_version(),
        "rust_dependencies": len(rust_dependencies),
        "plugin_loading": False,
        "apple_features": False,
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
        "platform": "linux",
        "architecture": args.arch,
        "host_os": platform.platform(),
        "glibc_version": _glibc_version(),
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
            package = extract_tar_gz(args.archive, work / "outside checkout")
            facts = audit(package, args.arch)
            (evidence / "relocated-linkage.json").write_text(json.dumps(facts, indent=2) + "\n", encoding="utf-8")
            manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8"))
            if (
                manifest["head"] != args.expected_head
                or manifest.get("platform") != "linux"
                or manifest["architecture"] != args.arch
            ):
                raise ValueError("Package identity differs from requested source/platform/architecture")
            report["licenses"] = verify_license_payload(package, manifest, args.expected_head)
            report["sources"] = verify_bundled_sources(package, manifest)
            cli = package / "bin/xdremux"
            home = work / "home"
            home.mkdir()
            scratch = work / "tmp"
            scratch.mkdir()
            clean = [
                "/usr/bin/env", "-i", "PATH=/usr/bin:/bin",
                f"HOME={home}", f"TMPDIR={scratch}", "LANG=C", "LD_DEBUG=libs",
            ]

            def run_cmd(name: str, arguments: list, success: bool = True, stdin: bytes | None = None) -> bytes:
                command = [*clean, *[str(arg) for arg in arguments]]
                try:
                    result = subprocess.run(
                        command, cwd=work, input=stdin, capture_output=True,
                        timeout=600, env={"PATH": "/usr/bin:/bin"},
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
                record["loaded_libraries"] = loaded_libraries(
                    result.stderr.decode(errors="replace"),
                    package,
                    require_heif=True,
                )
                return result.stdout

            def run_dev(name: str, arguments: list, success: bool = True) -> bytes:
                command = [str(arg) for arg in arguments]
                env = {
                    "PATH": "/usr/bin:/bin",
                    "HOME": str(home),
                    "TMPDIR": str(scratch),
                    "LANG": "C",
                    "LD_LIBRARY_PATH": str(package / "lib"),
                }
                result = subprocess.run(command, cwd=work, capture_output=True, timeout=600, env=env)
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
        archive_tar_gz(args.package, args.output, args.epoch)
    else:
        smoke(args)


if __name__ == "__main__":
    main()
