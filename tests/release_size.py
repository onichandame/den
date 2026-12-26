"""Measure den release archives offline and compare with the same v0.3.2 target."""

import argparse
import hashlib
import json
import re
import tarfile
import zipfile
import zlib
from pathlib import Path, PurePosixPath

BASELINE = Path(__file__).with_name("fixtures") / "release_size_v0.3.2.json"
CHUNK = 256 * 1024


def gzip_spans(path, spans):
    """Attribute compressed byte counts to ordered, non-overlapping raw spans."""
    with path.open("rb") as stream:
        decoder = zlib.decompressobj(16 + zlib.MAX_WBITS)
        offset = 0

        def advance(end):
            nonlocal offset
            while offset < end:
                data = decoder.unconsumed_tail or stream.read(CHUNK)
                if not data or decoder.eof:
                    raise ValueError("truncated tar stream")
                offset += len(decoder.decompress(data, min(CHUNK, end - offset)))
            return stream.tell() - len(decoder.unconsumed_tail)

        for name, position, size in spans:
            if position < offset or size < 0:
                raise ValueError(f"invalid or overlapping span: {name}")
            start = advance(position)
            end = advance(position + size)
            yield name, size, end - start
        # Consume the trailer so zlib checks CRC and length even on the last file.
        while not decoder.eof:
            data = decoder.unconsumed_tail or stream.read(CHUNK)
            if not data:
                raise ValueError("truncated gzip stream")
            decoder.decompress(data, CHUNK)
        if decoder.unused_data or stream.read(1):
            raise ValueError("expected one gzip stream")


def entries(path):
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            damaged = archive.testzip()
            if damaged is not None:
                raise ValueError(f"bad ZIP entry: {damaged}")
            for member in archive.infolist():
                if not member.is_dir():
                    yield member.filename, member.file_size, member.compress_size
    else:
        # Tar stores offsets in the uncompressed stream, without individual
        # compressed lengths. Replay gzip at those boundaries.
        spans = []
        with tarfile.open(path, "r:gz") as archive:
            for member in archive:
                if member.isdir():
                    continue
                if not member.isfile() or member.issparse():
                    raise ValueError(f"expected a regular file: {member.name}")
                spans.append((member.name, member.offset_data, member.size))
        yield from gzip_spans(path, spans)


def component(name):
    if name in ("den", "den.exe"):
        return "cli"
    if name == "model.onnx":
        return "model"
    if name == "tokenizer.json":
        return "tokenizer"
    if name.startswith("libonnxruntime.") or name == "onnxruntime.dll":
        return "runtime"
    if name.endswith("-LICENSE.txt") or name == "ThirdPartyNotices.txt":
        return "notices"
    return "other"


def measure(path):
    match = re.fullmatch(
        r"den-.+-((?:linux|macos|windows)-(?:aarch64|x86_64))\.(tar\.gz|zip)", path.name
    )
    if not match:
        raise ValueError(f"expected den-VERSION-PLATFORM-ARCH.tar.gz or .zip: {path.name}")
    target = match[1]
    if (match[2] == "zip") != target.startswith("windows-"):
        raise ValueError("expected ZIP on Windows and tar.gz on Linux or macOS")
    download = path.stat().st_size
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    unpacked, packed = {}, {}
    seen = set()
    for filename, size, compressed in entries(path):
        name = PurePosixPath(filename.replace("\\", "/"))
        if name in seen:
            raise ValueError(f"duplicate file: {name}")
        seen.add(name)
        key = component(name.name)
        unpacked[key] = unpacked.get(key, 0) + size
        packed[key] = packed.get(key, 0) + compressed
    exe = "den.exe" if target.startswith("windows-") else "den"
    single = seen == {PurePosixPath(exe)}
    required = ("cli",) if single else ("cli", "model", "tokenizer", "runtime", "notices")
    for key in required:
        if not unpacked.get(key):
            raise ValueError(f"{path.name}: missing or empty {key}")
    packed["container"] = download - sum(packed.values())
    return target, dict(
        archive=path.name, sha256=digest, download_bytes=download,
        unpacked_bytes=sum(unpacked.values()), packed=packed, unpacked=unpacked,
    )


def compare(row, base):
    print(f"{row['archive']}  vs  {base['archive']}  (decimal MB)")
    print(f"{'component':12} {'download':>10} {'delta':>10} {'unpacked':>10} {'delta':>10}")
    for key in sorted(row["packed"].keys() | base["packed"].keys()):
        values = []
        for field in ("packed", "unpacked"):
            size = row[field].get(key, 0)
            delta = size - base[field].get(key, 0)
            values.append(f"{size / 1e6:10.3f} {delta / 1e6:+10.3f}")
        print(f"{key:12}", *values)
    size = row["download_bytes"]
    delta = size - base["download_bytes"]
    print(f"{'total':12} {size / 1e6:10.3f} {delta / 1e6:+10.3f} "
          f"{row['unpacked_bytes'] / 1e6:10.3f} "
          f"{(row['unpacked_bytes'] - base['unpacked_bytes']) / 1e6:+10.3f}")
    print(f"Download change: {delta:+,} bytes ({delta / base['download_bytes']:+.2%})\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archives", nargs="+", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--json", action="store_true", help="write raw byte counts and SHA-256")
    mode.add_argument("--verify", action="store_true", help="check original v0.3.2 artifact digests")
    args = parser.parse_args()
    results = {}
    for path in args.archives:
        try:
            target, row = measure(path)
        except (OSError, ValueError, tarfile.TarError, zipfile.BadZipFile, zlib.error) as error:
            parser.error(f"{path}: {error}")
        if target in results:
            parser.error(f"only one candidate per target: {target}")
        results[target] = row
    if args.json:
        print(json.dumps(results, indent=2, sort_keys=True))
        return
    baseline = json.loads(BASELINE.read_text(encoding="utf-8"))
    for target, row in sorted(results.items()):
        original = baseline[target]
        if args.verify and row["sha256"] != original["sha256"]:
            parser.error(f"{row['archive']}: SHA-256 differs from the published archive")
        compare(row, original)


if __name__ == "__main__":
    main()
