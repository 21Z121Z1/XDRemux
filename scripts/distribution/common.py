#!/usr/bin/env python3
"""Shared helpers for checksum-pinned builds, licensing, archiving, and package smoke tests."""
from __future__ import annotations

import datetime
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tarfile
from urllib.parse import urlsplit
import zipfile

MANIFEST = Path(__file__).with_name("native-dependencies.json")
REQUIRED_HEIF_CMAKE_INVARIANTS = (
    "ENABLE_PLUGIN_LOADING:BOOL=OFF",
    "WITH_LIBDE265:BOOL=ON",
    "WITH_X265:BOOL=ON",
    "WITH_LIBSHARPYUV:BOOL=ON",
    "WITH_LIBDE265_PLUGIN:BOOL=OFF",
    "WITH_X265_PLUGIN:BOOL=OFF",
)
SMOKE_FIXTURES = (
    "motion-photo/samsung/heif-ultrahdr-01.heic",
    "proxdr/oppo/find-x6-pro/lhdr-v1-01.heic",
)


def output(*args: object) -> str:
    return subprocess.check_output([str(arg) for arg in args], text=True)


def call(*args: object, **kwargs: object) -> None:
    subprocess.run([str(arg) for arg in args], check=True, **kwargs)


def run_logged(*args: object, **kwargs: object) -> None:
    print("+", " ".join(str(arg) for arg in args), flush=True)
    subprocess.run([str(arg) for arg in args], check=True, **kwargs)


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def download_and_extract_sources(work: Path) -> dict:
    """Download, verify, and safely extract pinned native source archives."""
    if work.exists():
        raise SystemExit(f"Refusing to reuse a possibly contaminated native build: {work}")
    work.mkdir(parents=True)
    sources = work / "sources"
    sources.mkdir()
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    curl = shutil.which("curl.exe") or shutil.which("curl") or "curl"
    for name, package in manifest["packages"].items():
        archive_path = sources / Path(urlsplit(package["url"]).path).name
        run_logged(
            curl, "--fail", "--location", "--retry", "3",
            "--proto", "=https", "--tlsv1.2",
            package["url"], "--output", archive_path,
        )
        if sha256(archive_path) != package["sha256"]:
            raise SystemExit(f"Source checksum mismatch: {name}")
        extracted = work / "src" / name
        extracted.mkdir(parents=True)
        # Verify even pinned archives before stripping their release directory.
        with tarfile.open(archive_path) as tar:
            for member in tar.getmembers():
                path = Path(member.name)
                if path.is_absolute() or ".." in path.parts or member.issym() or member.islnk():
                    raise SystemExit(f"Unsafe source archive member: {member.name}")
                if len(path.parts) < 2:
                    continue
                destination = extracted.joinpath(*path.parts[1:])
                if member.isdir():
                    destination.mkdir(parents=True, exist_ok=True)
                elif member.isfile():
                    destination.parent.mkdir(parents=True, exist_ok=True)
                    stream = tar.extractfile(member)
                    assert stream is not None
                    with stream, destination.open("wb") as out:
                        shutil.copyfileobj(stream, out)
                    if os.name == "posix":
                        destination.chmod(member.mode & 0o777)
                else:
                    raise SystemExit(f"Unsupported source archive member: {member.name}")
    return manifest


def verify_heif_cmake_invariants(cmake_cache: Path) -> None:
    cache = cmake_cache.read_text(encoding="utf-8")
    for required in REQUIRED_HEIF_CMAKE_INVARIANTS:
        if required not in cache:
            raise SystemExit(f"Missing codec build invariant: {required}")


def stage_project_licenses(package: Path, head: str, checkout: Path) -> None:
    """Include the project's license and immutable source location in an exported package."""
    if re.fullmatch(r"[0-9a-f]{40}", head) is None:
        raise ValueError("Product source revision must be an exact 40-character Git SHA")
    destination = package / "share/licenses/xdremux"
    destination.mkdir(parents=True, exist_ok=True)
    for name in ("LICENSE", "LICENSING.md", "LICENSING.zh-CN.md"):
        shutil.copy2(checkout / name, destination / name)
    (package / "CORRESPONDING_SOURCE.md").write_text(
        "# Corresponding source for XDRemux\n\n"
        f"Product source revision: `{head}`\n\n"
        f"Repository source snapshot: https://github.com/21Z121Z1/XDRemux/tree/{head}\n\n"
        "Build scripts, Rust workspace, Swift adapter source, Cargo.lock, and dependency "
        "declarations live in that snapshot. See `docs/development.en.md` and "
        "`scripts/distribution/` in that exact revision.\n\n"
        "The matching native dependency source archives are in `share/sources/`, "
        "with license notices under `share/licenses/`. Cargo dependency versions "
        "and source identities are recorded in `share/licenses/rust-dependencies.json`. "
        "The source archive is not a claim of patent or Apple SDK rights.\n",
        encoding="utf-8",
    )


def rust_metadata(checkout: Path, target_triple: str) -> dict:
    return json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1",
         "--filter-platform", target_triple],
        cwd=checkout, text=True,
    ))


def stage_rust_dependency_licenses(package: Path, metadata: dict) -> list[dict]:
    """Preserve resolved Rust dependencies' original license texts and identities."""
    resolved = {node["id"] for node in metadata["resolve"]["nodes"]}
    destination = package / "share/licenses/rust"
    destination.mkdir(parents=True, exist_ok=True)
    records = []
    packages = sorted(
        (entry for entry in metadata["packages"]
         if entry["id"] in resolved and entry.get("source") is not None),
        key=lambda entry: (entry["name"], entry["version"], entry["id"]),
    )
    for entry in packages:
        origin = Path(entry["manifest_path"]).parent
        candidates = {
            file for file in origin.iterdir()
            if file.is_file() and file.name.upper().startswith(
                ("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "PATENTS")
            )
        }
        if entry.get("license_file"):
            specified = origin / entry["license_file"]
            if specified.is_file():
                candidates.add(specified)
        # Git workspace crates (e.g. LibLivePhoto) can inherit a repository-root
        # license without storing a second copy beside the individual crate.
        if not candidates and entry["source"].startswith("git+"):
            for ancestor in origin.parents:
                if ancestor.name == "checkouts":
                    break
                if (ancestor / "Cargo.toml").is_file() and (ancestor / "crates").is_dir():
                    candidates.update(
                        file for file in ancestor.iterdir()
                        if file.is_file() and file.name.upper().startswith(
                            ("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "PATENTS")
                        )
                    )
                    if candidates:
                        break
        if not candidates:
            raise ValueError(f"No Rust dependency license text: {entry['name']} {entry['version']}")
        target = destination / f"{entry['name']}-{entry['version']}"
        target.mkdir()
        notices = []
        for file in sorted(candidates):
            filename = file.name
            if (target / filename).exists():
                raise ValueError(f"Duplicate Rust license filename: {entry['name']} {filename}")
            shutil.copy2(file, target / filename)
            notices.append({"file": filename, "sha256": sha256(target / filename)})
        records.append({
            "name": entry["name"], "version": entry["version"],
            "license": entry.get("license"), "source": entry["source"],
            "notices": notices,
        })
    (package / "share/licenses/rust-dependencies.json").write_text(
        json.dumps({"schema_version": 1, "packages": records}, indent=2) + "\n",
        encoding="utf-8",
    )
    return records


def stage_native_licenses_and_sources(package: Path, native: Path) -> dict:
    """Copy pinned native upstream license notices and source archives into the package."""
    manifest = json.loads((native / "native-dependencies.json").read_text(encoding="utf-8"))
    for name in manifest["packages"]:
        destination = package / "share/licenses" / name
        destination.mkdir(parents=True, exist_ok=True)
        licenses = [
            path for path in (native / "src" / name).iterdir()
            if path.is_file() and (
                path.name.startswith(("COPYING", "LICENSE")) or path.name in ("PATENTS", "AUTHORS")
            )
        ]
        if not licenses:
            raise ValueError(f"No upstream license text found: {name}")
        for path in sorted(licenses):
            shutil.copy2(path, destination / path.name)
    sources_dir = package / "share/sources"
    sources_dir.mkdir(parents=True, exist_ok=True)
    for path in sorted((native / "sources").iterdir()):
        shutil.copy2(path, sources_dir / path.name)
    return manifest


def write_checksum_file(destination: Path) -> None:
    destination.with_suffix(destination.suffix + ".sha256").write_text(
        f"{sha256(destination)}  {destination.name}\n",
        encoding="utf-8",
    )


def archive_tar_gz(package: Path, destination: Path, epoch: int) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    with destination.open("wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=epoch) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as tar:
            for path in [package, *sorted(package.rglob("*"))]:
                info = tar.gettarinfo(str(path), arcname=path.relative_to(package.parent).as_posix())
                if not (info.isfile() or info.isdir()):
                    raise ValueError(f"Only ordinary files/directories belong in the package: {path}")
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                info.mtime = epoch
                info.pax_headers = {}
                if info.isfile():
                    with path.open("rb") as stream:
                        tar.addfile(info, stream)
                else:
                    tar.addfile(info)
    write_checksum_file(destination)


def extract_tar_gz(source: Path, destination: Path) -> Path:
    """Extract a single ordinary package tree into a new directory."""
    if destination.exists():
        raise ValueError(f"Refusing to reuse extraction directory: {destination}")
    with tarfile.open(source) as package:
        members = package.getmembers()
        names = set()
        roots = set()
        for member in members:
            path = Path(member.name)
            if path.is_absolute() or ".." in path.parts or not path.parts:
                raise ValueError(f"Unsafe archive path: {member.name}")
            identity = path.as_posix().casefold()
            if not (member.isfile() or member.isdir()) or identity in names:
                raise ValueError(f"Unsupported or duplicate archive member: {member.name}")
            names.add(identity)
            roots.add(path.parts[0])
        if len(roots) != 1:
            raise ValueError("Archive must contain one package tree")
        destination.mkdir(parents=True)
        package.extractall(destination, members=members, filter="data")
    return destination / roots.pop()


def _zip_date_time(epoch: int) -> tuple[int, int, int, int, int, int]:
    dt = datetime.datetime.fromtimestamp(max(epoch, 315532800), tz=datetime.timezone.utc)
    # DOS timestamps have 2-second resolution.
    return (dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second - (dt.second % 2))


def archive_zip(package: Path, destination: Path, epoch: int) -> None:
    """Create a deterministic ZIP archive with normalized timestamps and permissions."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    date_time = _zip_date_time(epoch)
    with zipfile.ZipFile(destination, mode="w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for path in [package, *sorted(package.rglob("*"))]:
            if path.is_symlink():
                raise ValueError(f"Only ordinary files/directories belong in the package: {path}")
            rel = path.relative_to(package.parent).as_posix()
            if path.is_dir():
                info = zipfile.ZipInfo(rel.rstrip("/") + "/", date_time=date_time)
                info.compress_type = zipfile.ZIP_STORED
                info.create_system = 3
                info.external_attr = (stat.S_IFDIR | 0o755) << 16 | 0x10
                zf.writestr(info, b"")
            elif path.is_file():
                info = zipfile.ZipInfo(rel, date_time=date_time)
                info.compress_type = zipfile.ZIP_DEFLATED
                info.create_system = 3
                mode = 0o755 if path.suffix.lower() in (".exe", ".dll") or os.access(path, os.X_OK) else 0o644
                info.external_attr = (stat.S_IFREG | mode) << 16
                zf.writestr(info, path.read_bytes())
            else:
                raise ValueError(f"Only ordinary files/directories belong in the package: {path}")
    write_checksum_file(destination)


def extract_zip(source: Path, destination: Path) -> Path:
    """Extract a single ordinary ZIP package tree into a new directory."""
    if destination.exists():
        raise ValueError(f"Refusing to reuse extraction directory: {destination}")
    with zipfile.ZipFile(source, mode="r") as zf:
        members = zf.infolist()
        names: set[str] = set()
        roots: set[str] = set()
        validated: list[tuple[zipfile.ZipInfo, Path, bool]] = []
        for info in members:
            raw_name = info.filename
            if "\\" in raw_name or raw_name.startswith("/") or re.match(r"^[A-Za-z]:", raw_name):
                raise ValueError(f"Unsafe archive path: {raw_name}")
            is_dir = raw_name.endswith("/")
            stripped = raw_name.rstrip("/")
            if not stripped:
                raise ValueError(f"Unsafe archive path: {raw_name}")
            parts = stripped.split("/")
            if any(part in ("", ".", "..") for part in parts):
                raise ValueError(f"Unsafe archive path: {raw_name}")
            unix_mode = info.external_attr >> 16
            if stat.S_ISLNK(unix_mode):
                raise ValueError(f"Unsupported or duplicate archive member: {raw_name}")
            if unix_mode and not (stat.S_ISREG(unix_mode) or stat.S_ISDIR(unix_mode)):
                raise ValueError(f"Unsupported or duplicate archive member: {raw_name}")
            identity = "/".join(parts).casefold()
            if identity in names:
                raise ValueError(f"Unsupported or duplicate archive member: {raw_name}")
            names.add(identity)
            roots.add(parts[0])
            validated.append((info, Path(*parts), is_dir))
        if len(roots) != 1:
            raise ValueError("Archive must contain one package tree")
        destination.mkdir(parents=True)
        resolved_dest = destination.resolve()
        for info, rel_path, is_dir in validated:
            target = (resolved_dest / rel_path).resolve()
            if not target.is_relative_to(resolved_dest):
                raise ValueError(f"Unsafe archive path: {info.filename}")
            if is_dir:
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with zf.open(info, "r") as src, target.open("wb") as dst:
                    shutil.copyfileobj(src, dst)
                unix_mode = info.external_attr >> 16
                if os.name == "posix" and unix_mode:
                    target.chmod(unix_mode & 0o777)
    return destination / roots.pop()


def verify_license_payload(package: Path, manifest: dict, expected_head: str) -> dict:
    notices = package / "share/licenses/xdremux"
    for name in ("LICENSE", "LICENSING.md", "LICENSING.zh-CN.md"):
        item = notices / name
        if not item.is_file() or not item.stat().st_size:
            raise ValueError(f"Missing XDRemux license notice: {name}")
    if "GNU GENERAL PUBLIC LICENSE" not in (notices / "LICENSE").read_text(encoding="utf-8"):
        raise ValueError("Missing GPLv3 legal text")
    source_notice = (package / "CORRESPONDING_SOURCE.md").read_text(encoding="utf-8")
    if f"https://github.com/21Z121Z1/XDRemux/tree/{expected_head}" not in source_notice:
        raise ValueError("Missing exact corresponding-source URL")
    inventory = json.loads((package / "share/licenses/rust-dependencies.json").read_text(encoding="utf-8"))
    dependencies = inventory["packages"]
    if not dependencies or len(dependencies) != manifest["rust_dependencies"]:
        raise ValueError("Incomplete resolved Rust dependency license inventory")
    for dependency in dependencies:
        names = dependency["notices"]
        if not names:
            raise ValueError(f"Missing Rust dependency license: {dependency['name']}")
        for notice in names:
            item = package / "share/licenses/rust" / f"{dependency['name']}-{dependency['version']}" / notice["file"]
            if not item.is_file() or sha256(item) != notice["sha256"]:
                raise ValueError(f"Rust dependency license mismatch: {item}")
    return {
        "project_license": "GPL-3.0-only",
        "rust_dependencies": len(dependencies),
        "rust_packages": [entry["name"] for entry in dependencies],
    }


def verify_bundled_sources(package: Path, manifest: dict) -> list[dict]:
    records = []
    for name, dependency in manifest["packages"].items():
        source = package / "share/sources" / Path(urlsplit(dependency["url"]).path).name
        if not source.is_file() or sha256(source) != dependency["sha256"]:
            raise ValueError(f"Bundled source archive checksum mismatch: {name}")
        notices = sorted((package / "share/licenses" / name).iterdir())
        if not notices or any(not notice.is_file() or not notice.stat().st_size for notice in notices):
            raise ValueError(f"Missing bundled upstream license notices: {name}")
        records.append({
            "name": name,
            "archive": source.name,
            "sha256": dependency["sha256"],
            "notices": {item.name: sha256(item) for item in notices},
        })
    return records


def verify_archive_checksum(archive_path: Path) -> str:
    expected = archive_path.with_suffix(archive_path.suffix + ".sha256").read_text(encoding="utf-8").split()[0]
    actual = sha256(archive_path)
    if actual != expected:
        raise ValueError("Archive checksum mismatch")
    return actual


def run_fixture_smoke_checks(
    cli: Path,
    fixtures: Path,
    work: Path,
    run_fn,
    report: dict,
    *,
    dev_cli: Path | None = None,
    run_dev_fn=None,
) -> None:
    fixtures = fixtures.resolve()
    validator = dev_cli
    if validator is None:
        sibling = cli.with_name(f"xdremux-dev{cli.suffix}")
        if sibling.is_file():
            validator = sibling
        else:
            raise ValueError("pass --dev-cli pointing to xdremux-dev to validate smoke outputs")
    validate_fn = run_dev_fn or run_fn
    identities = {
        line.split(maxsplit=1)[1].strip(): line.split()[0]
        for line in (fixtures / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
        if line.strip()
    }
    for index, relative in enumerate(SMOKE_FIXTURES):
        source = fixtures / relative
        original_hash = sha256(source)
        if identities[relative] != original_hash:
            raise ValueError(f"Fixture identity mismatch: {relative}")
        input_path = work / f"input-{index}.heic"
        shutil.copy2(source, input_path)
        output_path = work / f"converted-{index}.heic"
        run_fn(f"convert-{index}", [cli, "convert", input_path, "-o", output_path])
        outputs = [output_path, output_path.with_suffix(".mov")] if index == 0 else [output_path]
        records = []
        for item in outputs:
            validation = json.loads(
                validate_fn(f"validate-{index}-{item.suffix[1:]}", [validator, "validate", item, "--json"])
            )
            expected_kind = "live-photo" if index == 0 else "iso-hdr-heif"
            if validation.get("valid") is not True or validation.get("kind") != expected_kind:
                raise ValueError(f"Unexpected validation: {validation}")
            records.append({"name": item.name, "bytes": item.stat().st_size, "sha256": sha256(item)})
        if sha256(source) != original_hash or sha256(input_path) != original_hash:
            raise ValueError("Conversion changed the original input")
        if index == 0:
            run_fn("reject-existing-pair", [cli, "convert", input_path, "-o", output_path], success=False)
            if any(sha256(item) != record["sha256"] for item, record in zip(outputs, records)):
                raise ValueError("Rejected conversion changed the existing pair")
        report["fixtures"].append({"source": relative, "sha256": original_hash, "outputs": records})


def _onnx_varint(value: int) -> bytes:
    result = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            result.append(byte | 0x80)
        else:
            result.append(byte)
            return bytes(result)


def _onnx_bytes(field: int, payload: bytes) -> bytes:
    return _onnx_varint((field << 3) | 2) + _onnx_varint(len(payload)) + payload


def _onnx_varint_field(field: int, value: int) -> bytes:
    return _onnx_varint(field << 3) + _onnx_varint(value)


def _onnx_value_info(name: str, dims: tuple[int, ...]) -> bytes:
    shape = b"".join(_onnx_bytes(1, _onnx_varint_field(1, d)) for d in dims)
    tensor_type = _onnx_varint_field(1, 1) + _onnx_bytes(2, shape)
    return _onnx_bytes(1, name.encode("utf-8")) + _onnx_bytes(2, _onnx_bytes(1, tensor_type))


def synthetic_styles_onnx() -> bytes:
    """Minimal self-contained opset-17 ONNX Constant graph (ir_version 8) for smoke checks."""
    import struct
    raw = b"".join(struct.pack("<f", 1.0) for _ in range(256))
    dims = b"".join(_onnx_varint(d) for d in (1, 1, 16, 16))
    tensor = _onnx_bytes(1, dims) + _onnx_varint_field(2, 1) + _onnx_bytes(9, raw)
    attr = _onnx_bytes(1, b"value") + _onnx_bytes(5, tensor) + _onnx_varint_field(20, 4)
    node = _onnx_bytes(2, b"output") + _onnx_bytes(4, b"Constant") + _onnx_bytes(5, attr)
    graph = (
        _onnx_bytes(1, node)
        + _onnx_bytes(2, b"xdremux-portable-smoke")
        + _onnx_bytes(11, _onnx_value_info("input", (1, 3, 16, 16)))
        + _onnx_bytes(12, _onnx_value_info("output", (1, 1, 16, 16)))
    )
    return _onnx_varint_field(1, 8) + _onnx_bytes(7, graph) + _onnx_bytes(8, _onnx_varint_field(2, 17))


def stage_smoke_models(models_dir: Path) -> Path:
    import hashlib
    models_dir.mkdir(parents=True, exist_ok=True)
    model_bytes = synthetic_styles_onnx()
    (models_dir / "smoke-const.onnx").write_bytes(model_bytes)
    digest = hashlib.sha256(model_bytes).hexdigest()
    role = lambda kind: {
        "kind": kind, "path": "smoke-const.onnx", "sha256": digest,
        "license": "CC0-1.0", "input_width": 16, "input_height": 16,
    }
    manifest = {
        "schema_version": 1,
        "profiles": {"standard": {"person": role("modnet"), "sky": role("u2net_sky")}},
    }
    (models_dir / "models.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return models_dir


def _parse_json_stdout(raw: bytes) -> dict:
    text = raw.decode("utf-8", errors="replace")
    start = text.find("{")
    if start < 0:
        raise ValueError(f"Expected JSON object on stdout, got: {text[:300]!r}")
    return json.loads(text[start:])


def run_portable_smoke_checks(
    cli: Path,
    work: Path,
    evidence: Path,
    report: dict,
    *,
    fixtures: Path,
    ort_library: Path,
    validator: Path,
    validate_fn,
) -> None:
    """Exercise packaged xdremux-infer + ORT both with and without the runtime present.

    ``ort_library`` must point to a verified ORT 1.23.2 shared library from
    ``fetch_onnxruntime.py``. It is placed next to ``xdremux-infer`` inside the unpacked
    smoke copy (never inside the staged archive closure) so the runtime's default sibling
    discovery path is exercised without ``ORT_DYLIB_PATH``.
    """
    import sys
    infer_name = "xdremux-infer.exe" if os.name == "nt" else "xdremux-infer"
    infer = cli.with_name(infer_name)
    if not infer.is_file():
        raise ValueError(f"Packaged portable inference helper missing: {infer}")
    ort_library = ort_library.resolve()
    if not ort_library.is_file():
        raise ValueError(f"--ort-library does not exist: {ort_library}")

    if sys.platform == "darwin":
        sibling_ort = infer.parent / "libonnxruntime.dylib"
    elif os.name == "nt":
        sibling_ort = infer.parent / "onnxruntime.dll"
    else:
        sibling_ort = infer.parent / "libonnxruntime.so"

    home = work / "portable-home"
    scratch = work / "portable-tmp"
    home.mkdir(exist_ok=True)
    scratch.mkdir(exist_ok=True)
    clean_env = {"PATH": os.environ.get("SystemRoot", "") + "\\System32" if os.name == "nt" else "/usr/bin:/bin", "LANG": "C"}
    if os.name == "nt":
        clean_env.update({
            "USERPROFILE": str(home), "TEMP": str(scratch), "TMP": str(scratch),
            "SystemRoot": os.environ.get("SystemRoot", "C:\\Windows"),
        })
    else:
        clean_env.update({"HOME": str(home), "TMPDIR": str(scratch)})

    def invoke(name: str, args: list, success: bool = True) -> subprocess.CompletedProcess:
        command = [str(arg) for arg in args]
        result = subprocess.run(
            command, cwd=work, capture_output=True, timeout=600, env=clean_env,
        )
        (evidence / f"{name}.stdout").write_bytes(result.stdout)
        (evidence / f"{name}.stderr").write_bytes(result.stderr)
        report["commands"].append({
            "name": name, "command": command, "exit_code": result.returncode,
            "scope": "portable-inference",
        })
        if (result.returncode == 0) != success:
            raise RuntimeError(f"{name} exit {result.returncode}; see {evidence}")
        return result

    models_dir = stage_smoke_models(work / "portable-smoke-models")
    summary: dict = {
        "helper": infer.relative_to(cli.parent.parent).as_posix(),
        "ort_library_sha256": sha256(ort_library),
        "synthetic_models_sha256": sha256(models_dir / "smoke-const.onnx"),
    }

    missing_cli = invoke(
        "portable-models-verify-missing-ort",
        [cli, "models", "verify", "--models-dir", models_dir, "--json"],
        success=False,
    )
    missing_json = _parse_json_stdout(missing_cli.stdout)
    if missing_json.get("valid") is not False or missing_json.get("onnxruntime_available") is not False:
        raise ValueError(f"models verify accepted an environment without ONNX Runtime: {missing_json}")

    missing_helper = invoke(
        "portable-infer-verify-missing-ort",
        [infer, "verify-models", "--models-dir", models_dir],
        success=False,
    )
    missing_helper_json = _parse_json_stdout(missing_helper.stdout)
    if missing_helper_json.get("verified") is not False or missing_helper_json.get("onnxruntime_available") is not False:
        raise ValueError(f"xdremux-infer verify-models accepted missing ONNX Runtime: {missing_helper_json}")
    summary["missing_ort_rejected"] = True

    if sibling_ort.exists() and sha256(sibling_ort) != sha256(ort_library):
        raise ValueError(f"Unexpected pre-existing ONNX Runtime beside helper: {sibling_ort}")
    shutil.copy2(ort_library, sibling_ort)
    sibling_ort.chmod(0o755)
    try:
        ready = invoke(
            "portable-models-verify-ready",
            [cli, "models", "verify", "--models-dir", models_dir, "--json"],
            success=True,
        )
        ready_json = _parse_json_stdout(ready.stdout)
        if ready_json.get("valid") is not True or ready_json.get("onnxruntime_available") is not True:
            raise ValueError(f"models verify failed with ONNX Runtime available: {ready_json}")
        summary["models_verify"] = {
            "valid": ready_json.get("valid"),
            "onnxruntime_available": ready_json.get("onnxruntime_available"),
            "execution_provider": ready_json.get("execution_provider"),
        }

        source = fixtures / SMOKE_FIXTURES[1]
        source_hash = sha256(source)
        input_path = work / "portable-input.heic"
        output_path = work / "portable-styles.heic"
        shutil.copy2(source, input_path)
        invoke(
            "portable-convert-styles",
            [
                cli, "convert", input_path, "-o", output_path,
                "--apple", "styles", "--inference-backend", "portable",
                "--models-dir", models_dir,
            ],
            success=True,
        )
        if not output_path.is_file() or output_path.stat().st_size == 0:
            raise ValueError("Portable Styles smoke produced no output file")
        if sha256(source) != source_hash or sha256(input_path) != source_hash:
            raise ValueError("Portable Styles smoke modified the source fixture")
        validation = json.loads(
            validate_fn("validate-portable-styles", [validator, "validate", output_path, "--json"])
        )
        if validation.get("valid") is not True:
            raise ValueError(f"Portable Styles output failed validation: {validation}")
        summary["portable_styles"] = {
            "bytes": output_path.stat().st_size,
            "sha256": sha256(output_path),
            "validated": True,
        }
    finally:
        sibling_ort.unlink(missing_ok=True)
    summary["passed"] = True
    report["portable_inference"] = summary
