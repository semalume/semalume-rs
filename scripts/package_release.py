#!/usr/bin/env python3
"""Create deterministic Semalume release archives.

The archive bytes depend only on the input files and the source date epoch:

- entries are sorted by archive path;
- tar.gz files use USTAR headers with uid/gid 0, empty user/group names,
  mode 0755 for directories and the binary, 0644 for README, and a fixed
  mtime (SOURCE_DATE_EPOCH, default 0); the gzip header carries no file name
  and the same mtime;
- zip files use Unix attributes on every platform (create_system 3), a fixed
  UTC dos timestamp derived from SOURCE_DATE_EPOCH (clamped to 1980-01-01,
  the minimum representable zip date), and deterministic deflate output.

Run twice over the same inputs and the output is byte-identical on any
platform with the same Python/zlib version.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import os
import stat
import sys
import tarfile
import time
import zipfile

ZIP_MIN_EPOCH = 315532800  # 1980-01-01T00:00:00Z, minimum dos timestamp


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def entry_specs(name, binary, readme):
    binary_name = os.path.basename(binary)
    if not binary_name:
        raise ValueError("binary path must have a file name")
    return [
        (f"{name}/", "dir", None, 0o755),
        (f"{name}/README.md", "file", readme, 0o644),
        (f"{name}/{binary_name}", "file", binary, 0o755),
    ]


def read_entry_bytes(path):
    with open(path, "rb") as handle:
        return handle.read()


def write_tar_gz(dest, entries, epoch):
    with open(dest, "wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=epoch, compresslevel=9) as gz:
            with tarfile.open(fileobj=gz, mode="w", format=tarfile.USTAR_FORMAT) as tar:
                for arcname, kind, source, mode in entries:
                    info = tarfile.TarInfo(arcname)
                    info.mtime = epoch
                    info.uid = 0
                    info.gid = 0
                    info.uname = ""
                    info.gname = ""
                    info.mode = mode
                    if kind == "dir":
                        info.type = tarfile.DIRTYPE
                        info.size = 0
                        tar.addfile(info)
                    else:
                        data = read_entry_bytes(source)
                        info.type = tarfile.REGTYPE
                        info.size = len(data)
                        tar.addfile(info, io.BytesIO(data))


def zip_date_time(epoch):
    tm = time.gmtime(max(epoch, ZIP_MIN_EPOCH))
    return (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)


def write_zip(dest, entries, epoch):
    date_time = zip_date_time(epoch)
    with zipfile.ZipFile(dest, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for arcname, kind, source, mode in entries:
            info = zipfile.ZipInfo(arcname, date_time=date_time)
            info.create_system = 3  # Unix, on every platform
            if kind == "dir":
                info.external_attr = ((stat.S_IFDIR | mode) << 16) | 0x10
                archive.writestr(info, b"", compress_type=zipfile.ZIP_STORED, compresslevel=0)
            else:
                info.external_attr = (stat.S_IFREG | mode) << 16
                data = read_entry_bytes(source)
                archive.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)


def package(name, binary, readme, archive, out, source_date_epoch):
    if not name or "/" in name or "\\" in name:
        raise ValueError(f"invalid archive name: {name!r}")
    for path in (binary, readme):
        if not os.path.isfile(path):
            raise FileNotFoundError(path)
    entries = entry_specs(name, binary, readme)
    out_dir = os.path.dirname(os.path.abspath(out))
    os.makedirs(out_dir, exist_ok=True)
    if archive == "tar.gz":
        write_tar_gz(out, entries, source_date_epoch)
    elif archive == "zip":
        write_zip(out, entries, source_date_epoch)
    else:
        raise ValueError(f"unsupported archive type: {archive!r}")
    return out


def main(argv):
    parser = argparse.ArgumentParser(description="Create a deterministic Semalume release archive")
    parser.add_argument("--name", required=True, help="archive root directory name")
    parser.add_argument("--binary", required=True, help="path to the release binary")
    parser.add_argument("--readme", required=True, help="path to README.md")
    parser.add_argument("--archive", required=True, choices=["tar.gz", "zip"])
    parser.add_argument("--out", required=True, help="output archive path")
    parser.add_argument(
        "--source-date-epoch",
        type=int,
        default=int(os.environ.get("SOURCE_DATE_EPOCH", "0")),
        help="reproducible timestamp (default: SOURCE_DATE_EPOCH or 0)",
    )
    args = parser.parse_args(argv)
    out = package(args.name, args.binary, args.readme, args.archive, args.out, args.source_date_epoch)
    print(f"wrote {out} (sha256:{sha256_file(out)})")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
