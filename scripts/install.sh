#!/bin/sh
set -eu
snapwell_source_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
exec python3 - "$snapwell_source_root" "$@" <<'PY'
import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import zipfile

source_root = Path(sys.argv[1])
application_id = "org.snapwell.Snapwell"
extension_uuid = "snapwell@snapwell.local"
extension_prefix = Path("share/gnome-shell/extensions") / extension_uuid
manifest_relative = Path("share/snapwell/install-manifest.json")
schema_relative = Path("share/glib-2.0/schemas") / f"{application_id}.gschema.xml"
fixed_paths = {
    Path("bin/snapwell"),
    Path("share/applications") / f"{application_id}.desktop",
    Path("share/dbus-1/services") / f"{application_id}.service",
    Path("share/icons/hicolor/scalable/apps") / f"{application_id}.svg",
    Path("share/icons/hicolor/symbolic/apps") / f"{application_id}-symbolic.svg",
    Path("share/doc/snapwell/LICENSE"),
    manifest_relative,
    schema_relative,
}


def atomic_write(path, data, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".snapwell-", delete=False) as temporary:
        temporary_path = Path(temporary.name)
        try:
            temporary.write(data)
            temporary.flush()
            os.fsync(temporary.fileno())
            temporary.close()
            temporary_path.chmod(mode)
            temporary_path.replace(path)
        finally:
            temporary_path.unlink(missing_ok=True)


def desktop_exec(path):
    escaped = "".join("\\" + character if character in '\\`"$' else character for character in str(path))
    command = '"' + escaped.replace("\\", "\\\\").replace("%", "%%") + '"'
    # GLib checks the executable before expanding %% field codes.
    return "/usr/bin/env " + command if "%" in str(path) else command


def managed_path(value):
    relative = Path(value)
    if relative.is_absolute() or ".." in relative.parts:
        raise ValueError("Invalid path in Snapwell installation manifest")
    if relative not in fixed_paths and not relative.is_relative_to(extension_prefix):
        raise ValueError("Installation manifest contains an unrelated path")
    return relative


def destination(root, relative):
    result = root / managed_path(relative)
    for parent in result.parents:
        if parent == root:
            break
        if parent.is_symlink():
            raise ValueError(f"Managed destination has a symlink parent: {parent}")
    return result


def extension_sources():
    source = source_root / "extension"
    metadata = json.loads((source / "metadata.json").read_text())
    if metadata.get("uuid") != extension_uuid:
        raise ValueError("The extension metadata has an unexpected UUID")
    required = [source / "extension.js", source / "schemas" / f"{application_id}.gschema.xml"]
    if not all(path.is_file() for path in required):
        raise ValueError("The extension or settings schema is missing")
    return sorted(path for path in source.rglob("*") if path.is_file() and path.name != "gschemas.compiled" and "__pycache__" not in path.parts)


def compile_schemas(path):
    subprocess.run(["glib-compile-schemas", "--strict", str(path)], check=True)


def install(prefix, root):
    binary = source_root / "target/release/snapwell"
    if not binary.is_file():
        raise ValueError("Build Snapwell first: make build")
    extension_files = extension_sources()
    sources = [
        (source_root / "LICENSE", Path("share/doc/snapwell/LICENSE")),
        (source_root / "LICENSE", extension_prefix / "LICENSE"),
        (source_root / "data" / f"{application_id}.svg", Path("share/icons/hicolor/scalable/apps") / f"{application_id}.svg"),
        (source_root / "data" / f"{application_id}-symbolic.svg", Path("share/icons/hicolor/symbolic/apps") / f"{application_id}-symbolic.svg"),
        (source_root / "extension/schemas" / f"{application_id}.gschema.xml", schema_relative),
    ]
    sources += [(path, extension_prefix / path.relative_to(source_root / "extension")) for path in extension_files]
    contents = [(Path("bin/snapwell"), binary.read_bytes(), 0o755)]
    contents += [(relative, source.read_bytes(), 0o644) for source, relative in sources]
    executable = prefix / "bin/snapwell"
    for suffix, relative in (
        ("desktop", Path("share/applications") / f"{application_id}.desktop"),
        ("service", Path("share/dbus-1/services") / f"{application_id}.service"),
    ):
        template = (source_root / "data" / f"{application_id}.{suffix}").read_text()
        command = desktop_exec(executable) if suffix == "desktop" else shlex.quote(str(executable))
        content = template.replace("@EXEC@", command).replace("@BINARY@", str(executable).replace("\\", "\\\\"))
        contents.append((relative, content.encode(), 0o644))
    for relative, data, mode in contents:
        atomic_write(destination(root, relative), data, mode)
    compile_schemas(root / "share/glib-2.0/schemas")
    compile_schemas(root / extension_prefix / "schemas")
    files = [str(relative) for relative, _, _ in contents]
    files.append(str(extension_prefix / "schemas/gschemas.compiled"))
    files.append(str(manifest_relative))
    manifest = {"version": 1, "prefix": str(prefix), "files": sorted(set(files))}
    atomic_write(destination(root, manifest_relative), (json.dumps(manifest, indent=2) + "\n").encode())
    if shutil.which("update-desktop-database"):
        subprocess.run(["update-desktop-database", str(root / "share/applications")], check=True)
    print(f"Installed Snapwell in {root}")
    print(f"Enable the extension with: gnome-extensions enable {extension_uuid}")
    print("A first install or extension update can require signing out and back in; the installer does not end your session.")


def uninstall(prefix, root, staged):
    manifest_path = destination(root, manifest_relative)
    manifest = json.loads(manifest_path.read_text())
    if manifest.get("version") != 1 or manifest.get("prefix") != str(prefix):
        raise ValueError("Installation manifest does not match this prefix")
    paths = [destination(root, value) for value in manifest["files"]]
    if not staged and shutil.which("gnome-extensions") and os.environ.get("DBUS_SESSION_BUS_ADDRESS"):
        subprocess.run(["gnome-extensions", "disable", extension_uuid], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for path in paths:
        if path.is_file() or path.is_symlink():
            path.unlink()
    schema_directory = root / "share/glib-2.0/schemas"
    if schema_directory.exists():
        compile_schemas(schema_directory)
    parents = {parent for path in paths for parent in path.parents if parent != root and parent.is_relative_to(root)}
    for directory in sorted(parents, key=lambda path: len(path.parts), reverse=True):
        try:
            directory.rmdir()
        except OSError:
            pass  # Shared directories and untracked user files stay intact.
    print("Removed Snapwell program files; settings, history and unrelated files were kept.")


def pack():
    sources = extension_sources()
    output = source_root / "dist" / f"{extension_uuid}.shell-extension.zip"
    output.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="snapwell-extension-") as temporary:
        staging = Path(temporary)
        shutil.copyfile(source_root / "LICENSE", staging / "LICENSE")
        for source in sources:
            target = staging / source.relative_to(source_root / "extension")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, target)
        compile_schemas(staging / "schemas")
        with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for path in sorted(staging.rglob("*")):
                if path.is_file():
                    archive.write(path, path.relative_to(staging))
        with zipfile.ZipFile(output) as archive:
            if archive.testzip() is not None:
                raise ValueError("Extension archive failed its CRC check")
    print(output)


parser = argparse.ArgumentParser(description="Build-independent user-level Snapwell installation")
parser.add_argument("action", choices=("install", "uninstall", "pack"))
parser.add_argument("--prefix", type=Path, default=Path.home() / ".local")
parser.add_argument("--destdir", type=Path)
arguments = parser.parse_args(sys.argv[2:])
try:
    prefix = arguments.prefix.expanduser()
    if not prefix.is_absolute() or prefix == Path("/") or any(ord(character) < 32 for character in str(prefix)):
        raise ValueError("Use an absolute non-root prefix without control characters")
    if ".." in prefix.parts:
        raise ValueError("Prefix cannot contain '..'")
    staging_root = arguments.destdir.resolve() if arguments.destdir else Path("/")
    install_root = staging_root / prefix.relative_to("/")
    if arguments.action == "pack":
        pack()
    elif arguments.action == "install":
        install(prefix, install_root)
    else:
        uninstall(prefix, install_root, arguments.destdir is not None)
except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
    print(f"Snapwell installation failed: {error}", file=sys.stderr)
    sys.exit(1)
PY
