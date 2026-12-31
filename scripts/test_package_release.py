#!/usr/bin/env python3
"""Unit tests for the deterministic release archiver (scripts/package_release.py)."""

import io
import os
import sys
import tarfile
import tempfile
import unittest
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import package_release  # noqa: E402


class PackageReleaseTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.binary = os.path.join(self.tmp.name, "semalume-rs")
        self.readme = os.path.join(self.tmp.name, "README.md")
        with open(self.binary, "wb") as handle:
            handle.write(b"\x7fELF fake release binary\n" * 64)
        with open(self.readme, "wb") as handle:
            handle.write(b"# semalume-rs\n")

    def run_cli(self, archive, out):
        status = package_release.main(
            [
                "--name",
                "semalume-1.2.3-x86_64-unknown-linux-gnu",
                "--binary",
                self.binary,
                "--readme",
                self.readme,
                "--archive",
                archive,
                "--out",
                out,
                "--source-date-epoch",
                "0",
            ]
        )
        self.assertEqual(0, status)
        with open(out, "rb") as handle:
            return handle.read()

    def test_tar_gz_is_byte_identical_across_runs(self):
        first = self.run_cli("tar.gz", os.path.join(self.tmp.name, "a.tar.gz"))
        second = self.run_cli("tar.gz", os.path.join(self.tmp.name, "b.tar.gz"))
        self.assertEqual(first, second)
        with tarfile.open(fileobj=io.BytesIO(first), mode="r:gz") as tar:
            names = tar.getnames()
            self.assertEqual(
                [
                    "semalume-1.2.3-x86_64-unknown-linux-gnu",
                    "semalume-1.2.3-x86_64-unknown-linux-gnu/README.md",
                    "semalume-1.2.3-x86_64-unknown-linux-gnu/semalume-rs",
                ],
                names,
            )
            for member in tar.getmembers():
                self.assertEqual(0, member.mtime)
                self.assertEqual(0, member.uid)
                self.assertEqual(0, member.gid)
                self.assertEqual("", member.uname)
                self.assertEqual("", member.gname)
            binary = tar.extractfile("semalume-1.2.3-x86_64-unknown-linux-gnu/semalume-rs").read()
            with open(self.binary, "rb") as handle:
                self.assertEqual(handle.read(), binary)
        # gzip header: no file name and mtime 0
        self.assertEqual(0, int.from_bytes(first[4:8], "little"))
        self.assertEqual(0, first[3] & 0x08)

    def test_zip_is_byte_identical_across_runs(self):
        first = self.run_cli("zip", os.path.join(self.tmp.name, "a.zip"))
        second = self.run_cli("zip", os.path.join(self.tmp.name, "b.zip"))
        self.assertEqual(first, second)
        with zipfile.ZipFile(io.BytesIO(first)) as archive:
            self.assertEqual(
                [
                    "semalume-1.2.3-x86_64-unknown-linux-gnu/",
                    "semalume-1.2.3-x86_64-unknown-linux-gnu/README.md",
                    "semalume-1.2.3-x86_64-unknown-linux-gnu/semalume-rs",
                ],
                archive.namelist(),
            )
            for info in archive.infolist():
                self.assertEqual((1980, 1, 1, 0, 0, 0), info.date_time)
                self.assertEqual(3, info.create_system)

    def test_content_change_changes_archive(self):
        first = self.run_cli("tar.gz", os.path.join(self.tmp.name, "a.tar.gz"))
        with open(self.binary, "ab") as handle:
            handle.write(b"changed\n")
        second = self.run_cli("tar.gz", os.path.join(self.tmp.name, "c.tar.gz"))
        self.assertNotEqual(first, second)


if __name__ == "__main__":
    unittest.main()
