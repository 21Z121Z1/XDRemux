#!/usr/bin/env python3
"""Verify the archived package outside the checkout with a clean process environment."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import platform
import re
import subprocess
import tempfile

if __package__:
    from .common import (
        run_fixture_smoke_checks,
        run_portable_smoke_checks,
        verify_archive_checksum,
        verify_bundled_sources,
        verify_license_payload,
    )
    from .macos import MINIMUM_MACOS, PRODUCT_ARCH, audit, extract_archive, require_native_host, sha256, system_reference
else:
    from common import (
        run_fixture_smoke_checks,
        run_portable_smoke_checks,
        verify_archive_checksum,
        verify_bundled_sources,
        verify_license_payload,
    )
    from macos import MINIMUM_MACOS, PRODUCT_ARCH, audit, extract_archive, require_native_host, sha256, system_reference


def loaded_libraries(stderr: str, package: Path, *, require_heif: bool = True) -> list[str]:
    libraries = []
    for line in stderr.splitlines():
        if not line.startswith(("dyld[", "dyld: loaded:")):
            continue
        match = re.search(r"(/[^\n]+)$", line)
        if match is None:
            continue
        value = match.group(1)
        resolved = Path(value).resolve()
        system = system_reference(value) or any(
            value.startswith(prefix) for prefix in (
                "/System/Volumes/Preboot/Cryptexes/OS/usr/lib/",
                "/System/Volumes/Preboot/Cryptexes/OS/System/Library/",
            )
        )
        if not system and not resolved.is_relative_to(package.resolve()):
            raise ValueError(f"Runtime loaded a non-bundled library: {value}")
        libraries.append(value)
    if require_heif and not any(Path(value).name.startswith("libheif.") for value in libraries):
        raise ValueError("dyld did not report the bundled libheif load")
    return libraries


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--dev-cli", type=Path)
    parser.add_argument("--fixtures", required=True, type=Path)
    parser.add_argument("--ort-library", required=True, type=Path)
    parser.add_argument("--arch", required=True, choices=(PRODUCT_ARCH,))
    parser.add_argument("--expected-head", required=True)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    try:
        require_native_host(args.arch)
    except ValueError as error:
        parser.error(str(error))
    evidence = args.output.resolve()
    evidence.mkdir(parents=True, exist_ok=True)
    report = {"head": args.expected_head, "architecture": args.arch,
              "host_os": platform.mac_ver()[0], "passed": False,
              "native_feature_acceptance": False, "commands": [], "fixtures": []}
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
            package = extract_archive(args.archive, work / "outside checkout")
            facts = audit(package, args.arch)
            (evidence / "relocated-linkage.json").write_text(json.dumps(facts, indent=2) + "\n")
            manifest = json.loads((package / "manifest.json").read_text())
            if (manifest["head"] != args.expected_head or manifest["architecture"] != args.arch
                    or manifest.get("minimum_macos") != MINIMUM_MACOS):
                raise ValueError("Package identity differs from requested source/architecture/minimum OS")
            report["licenses"] = verify_license_payload(package, manifest, args.expected_head)
            report["sources"] = verify_bundled_sources(package, manifest)
            cli = package / "bin/xdremux"
            home = work / "home"
            home.mkdir()
            scratch = work / "tmp"
            scratch.mkdir()
            clean = ["/usr/bin/env", "-i", "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
                     f"HOME={home}", f"TMPDIR={scratch}", "LANG=C", "DYLD_PRINT_LIBRARIES=1"]

            def run(name: str, arguments: list, success: bool = True, stdin: bytes | None = None) -> bytes:
                command = [*clean, *[str(arg) for arg in arguments]]
                try:
                    result = subprocess.run(command, cwd=work, input=stdin, capture_output=True,
                                            timeout=600, env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin"})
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
                    result.stderr.decode(errors="replace"), package, require_heif=Path(arguments[0]) == cli)
                return result.stdout

            def run_dev(name: str, arguments: list, success: bool = True) -> bytes:
                command = [str(arg) for arg in arguments]
                env = {
                    "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
                    "HOME": str(home),
                    "TMPDIR": str(scratch),
                    "LANG": "C",
                    "DYLD_LIBRARY_PATH": str(package / "lib"),
                }
                result = subprocess.run(command, cwd=work, capture_output=True, timeout=600, env=env)
                (evidence / f"{name}.stdout").write_bytes(result.stdout)
                (evidence / f"{name}.stderr").write_bytes(result.stderr)
                report["commands"].append({"name": name, "command": command, "exit_code": result.returncode})
                if (result.returncode == 0) != success:
                    raise RuntimeError(f"{name} exit {result.returncode}; see {evidence}")
                return result.stdout

            run("help-en", [cli, "--lang", "en", "--help"])
            chinese = run("help-zh", [cli, "--lang", "zh-CN", "--help"])
            if "用法：" not in chinese.decode():
                raise ValueError("Packaged Chinese help was not selected")
            report["cli_version"] = run("version", [cli, "--version"]).decode().strip()
            adapter = package / "libexec/xdremux-apple-adapter"
            capabilities = json.loads(run("adapter-handshake", [adapter], stdin=b'{"schema_version":2,"operation":"capabilities"}\n'))
            if capabilities.get("schema_version") != 2:
                raise ValueError("Packaged adapter protocol handshake failed")
            dev_cli = args.dev_cli.resolve() if args.dev_cli else None
            run_fixture_smoke_checks(cli, args.fixtures, work, run, report, dev_cli=dev_cli, run_dev_fn=run_dev)
            run_portable_smoke_checks(
                cli, work, evidence, report, fixtures=args.fixtures,
                ort_library=args.ort_library, validator=dev_cli or cli, validate_fn=run_dev,
            )
            report["passed"] = True
    finally:
        report["scratch_removed"] = work is not None and not work.exists()
        (evidence / "package-smoke.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
