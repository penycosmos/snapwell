#!/usr/bin/env python3
"""Inventory the supplied Snipaste artifact without executing it."""
import argparse
import collections
import configparser
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shlex
import struct
import subprocess
import tempfile
import unittest
import zlib


def digest(data):
    return hashlib.sha256(data).hexdigest()


def desktop_target(path):
    entry = configparser.ConfigParser(interpolation=None)
    entry.read(path, encoding="utf-8")
    words = shlex.split(entry["Desktop Entry"]["Exec"])
    if not words or not Path(words[0]).is_absolute():
        raise ValueError("Desktop Exec must select an absolute executable")
    return Path(words[0]), dict(entry["Desktop Entry"])


def elf_file_offset(data, address):
    if data[:6] != b"\x7fELF\x02\x01":
        raise ValueError("Only ELF64 little-endian images are supported")
    header_offset = struct.unpack_from("<Q", data, 32)[0]
    entry_size, count = struct.unpack_from("<HH", data, 54)
    for index in range(count):
        offset = header_offset + index * entry_size
        kind, _, file_offset, virtual, _, size = struct.unpack_from("<IIQQQQ", data, offset)
        if kind == 1 and virtual <= address < virtual + size:
            return file_offset + address - virtual
    raise ValueError(f"Address {address:x} is outside file-backed load segments")


def resource_tables(path):
    command = ["objdump", "-d", "-C", str(path)]
    previous = collections.deque(maxlen=16)
    tables = []
    with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as process:
        for line in process.stdout:
            if "call" in line and "qRegisterResourceData(" in line:
                values = {}
                for instruction in previous:
                    found = re.search(r"lea\s+.*,%(rsi|rdx|rcx)\s+#\s*([0-9a-f]+)", instruction)
                    if found:
                        values[found[1]] = int(found[2], 16)
                    version = re.search(r"mov\s+\$0x([0-9a-f]+),%edi", instruction)
                    if version:
                        values["version"] = int(version[1], 16)
                if all(key in values for key in ("rsi", "rdx", "rcx", "version")):
                    tables.append(values)
            previous.append(line)
        if process.wait() != 0:
            raise ValueError("objdump failed")
    if not tables:
        raise ValueError("No supported qRegisterResourceData initialization was found")
    return tables


def read_resources(data, tree, names, blob, version):
    if version not in (1, 2, 3):
        raise ValueError(f"Unsupported Qt resource version {version}")
    node_size = 14 if version == 1 else 22
    seen = set()

    def checked_slice(start, length):
        if start < 0 or length < 0 or start + length > len(data):
            raise ValueError("Qt resource points outside the artifact")
        return data[start:start + length]

    def visit(index, parent):
        if index in seen or len(seen) >= 8192:
            raise ValueError("Cyclic or oversized Qt resource tree")
        seen.add(index)
        node = checked_slice(tree + index * node_size, node_size)
        name_offset, flags = struct.unpack_from(">IH", node)
        length = struct.unpack(">H", checked_slice(names + name_offset, 2))[0]
        name = checked_slice(names + name_offset + 6, length * 2).decode("utf-16be")
        if index == 0:
            name = ""  # The root's name offset is unused by Qt.
        if "/" in name or name in (".", ".."):
            raise ValueError("Invalid Qt resource path component")
        path = parent / name
        if flags & 2:
            count, first = struct.unpack_from(">II", node, 6)
            if count > 8192:
                raise ValueError("Oversized Qt resource directory")
            for child in range(first, first + count):
                yield from visit(child, path)
        else:
            offset = blob + struct.unpack_from(">I", node, 10)[0]
            size = struct.unpack(">I", checked_slice(offset, 4))[0]
            raw = checked_slice(offset + 4, size)
            if flags & 4:
                raise ValueError("Zstandard-compressed Qt resources are not supported")
            if flags & 1:
                if len(raw) < 4:
                    raise ValueError("Truncated compressed resource")
                expected = struct.unpack_from(">I", raw)[0]
                if expected > 16 * 1024 * 1024:
                    raise ValueError("Resource exceeds the analysis size limit")
                decoder = zlib.decompressobj()
                raw = decoder.decompress(raw[4:], expected + 1)
                if len(raw) != expected or not decoder.eof:
                    raise ValueError("Compressed resource length does not match")
            yield str(path), raw, flags, offset

    yield from visit(0, PurePosixPath("/"))


def squashfs_offset(data):
    candidates = []
    start = 0
    while (start := data.find(b"hsqs", start)) >= 0:
        if start + 96 <= len(data):
            block = struct.unpack_from("<I", data, start + 12)[0]
            major = struct.unpack_from("<H", data, start + 28)[0]
            used = struct.unpack_from("<Q", data, start + 40)[0]
            if major == 4 and block >= 4096 and block & (block - 1) == 0 and 96 <= used <= len(data) - start:
                candidates.append(start)
        start += 4
    if len(candidates) != 1:
        raise ValueError(f"Expected one SquashFS filesystem, found {len(candidates)}")
    return candidates[0]


def inspect(desktop, elf, output):
    artifact, entry = desktop_target(desktop)
    artifact_bytes = artifact.read_bytes()
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="snapwell-elf-") as temporary:
        if elf is None:
            if artifact_bytes.startswith(b"\x7fELF") and artifact_bytes[8:10] == b"AI":
                offset = squashfs_offset(artifact_bytes)
                raw = subprocess.check_output(["unsquashfs", "-cat", "-o", str(offset), str(artifact), "usr/bin/Snipaste"])
                elf = Path(temporary) / "Snipaste"
                elf.write_bytes(raw)
            else:
                elf = artifact
        data = elf.read_bytes()
        dependencies = re.findall(r"Shared library: \[(.*?)\]", subprocess.check_output(["readelf", "-d", str(elf)], text=True))
        tables = resource_tables(elf)
        resources = []
        wanted = {"基础操作.md", "命令行选项.md", "更新日志.md", "高级设置.md"}
        for table in tables:
            offsets = [elf_file_offset(data, table[key]) for key in ("rsi", "rdx", "rcx")]
            for path, raw, flags, offset in read_resources(data, *offsets, table["version"]):
                record = {"path": path, "size": len(raw), "sha256": digest(raw), "flags": flags, "length_field_file_offset": offset}
                if PurePosixPath(path).suffix == ".md":
                    record["headings"] = [line for line in raw.decode("utf-8").splitlines() if line.startswith("#")]
                resources.append(record)
                if PurePosixPath(path).name in wanted:
                    private_copy = output / "resources" / PurePosixPath(path).name
                    private_copy.parent.mkdir(exist_ok=True)
                    private_copy.write_bytes(raw)
        manifest = {
            "schema_version": 1,
            "analysis_kind": "static-package-resources",
            "runtime_observed": False,
            "desktop": str(desktop.resolve()),
            "desktop_sha256": digest(desktop.read_bytes()),
            "application": entry.get("name"),
            "artifact": str(artifact),
            "artifact_sha256": digest(artifact_bytes),
            "elf_sha256": digest(data),
            "needed_libraries": dependencies,
            "qt_resource_tables": tables,
            "resources": resources,
            "limitations": [
                "Resource declarations and documentation do not prove runtime availability or free-edition access.",
                "The x86-64 resource initializer pattern is supported; unsupported initializers fail explicitly.",
                "No application code is executed; private documentation copies stay in the selected analysis directory.",
            ],
        }
        target = output / "manifest.json"
        target.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(json.dumps({"manifest": str(target), "resources": len(resources), "elf_sha256": manifest["elf_sha256"]}, ensure_ascii=False))


class ResourceTests(unittest.TestCase):
    def test_resource_root_name_is_not_a_path_component(self):
        names = struct.pack(">HI", 2, 0) + "qt".encode("utf-16be")
        child_name = len(names)
        names += struct.pack(">HI", 1, 0) + "x".encode("utf-16be")
        root = struct.pack(">IHIIQ", 0, 2, 1, 1, 0)
        leaf = struct.pack(">IHHHIQ", child_name, 0, 0, 0, 0, 0)
        raw = root + leaf + names + struct.pack(">I", 2) + b"ok"
        resources = list(read_resources(raw, 0, 44, 44 + len(names), 3))
        self.assertEqual(resources[0][:2], ("/x", b"ok"))

    def test_rejects_out_of_bounds_resource(self):
        with self.assertRaises(ValueError):
            list(read_resources(bytes(22), 0, 100, 200, 3))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("desktop", type=Path, nargs="?")
    parser.add_argument("--elf", type=Path, help="Optional explicit matching ELF; otherwise read AppImage with unsquashfs")
    parser.add_argument("--output", type=Path, default=Path(".cache/reverse"))
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        unittest.main(argv=[__file__])
    elif args.desktop is None:
        parser.error("desktop is required")
    else:
        inspect(args.desktop, args.elf, args.output)


if __name__ == "__main__":
    main()
