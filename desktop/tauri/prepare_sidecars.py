"""Stage verified Windows x64 executables for the Tauri installer."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from functools import partial
import hashlib
from pathlib import Path, PurePosixPath
import shutil
from tempfile import NamedTemporaryFile
import urllib.request
from zipfile import ZipFile
import zlib

TOOLS = {
    "ffmpeg-9.1-essentials_build.zip": (
        "https://github.com/GyanD/codexffmpeg/releases/download/9.1/",
        "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd",
    ),
    "yt-dlp_win.zip": (
        "https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.06/",
        "f5b1b60670e58b85079603c2c86e4a55ca71f50247061322ed7eec193dd65ea5",
    ),
    "deno-x86_64-pc-windows-msvc.zip": (
        "https://github.com/denoland/deno/releases/download/v2.9.8/",
        "cba84b26e0df5ae7f74fc66b86a95b866872a86292ebd84fa1e959927edd93bf",
    ),
}


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def download(cache, filename):
    base_url, expected = TOOLS[filename]
    destination = cache / filename
    if destination.is_file() and sha256(destination) == expected:
        return destination
    with NamedTemporaryFile(dir=cache, suffix=".download", delete=False) as output:
        temporary = Path(output.name)
    try:
        with urllib.request.urlopen(base_url + filename, timeout=60) as source:
            with temporary.open("wb") as output:
                shutil.copyfileobj(source, output)
        if sha256(temporary) != expected:
            raise SystemExit(f"Checksum mismatch: {filename}")
        temporary.replace(destination)
    finally:
        temporary.unlink(missing_ok=True)
    return destination


def copy_changed(source, target):
    if not target.is_file() or sha256(source) != sha256(target):
        shutil.copyfile(source, target)


def matches_member(target, member):
    if not target.is_file() or target.stat().st_size != member.file_size:
        return False
    checksum = 0
    with target.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            checksum = zlib.crc32(chunk, checksum)
    return checksum == member.CRC


def extract_changed(package, files):
    for member_name, target in files.items():
        member = package.getinfo(member_name)
        if matches_member(target, member):
            continue
        target.parent.mkdir(parents=True, exist_ok=True)
        with package.open(member) as source, target.open("wb") as output:
            shutil.copyfileobj(source, output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, required=True)
    parser.add_argument("--backend", type=Path, required=True, help="Compiled Windows opencreator.exe")
    parser.add_argument("--target", choices=["x86_64-pc-windows-msvc", "x86_64-pc-windows-gnullvm"], required=True)
    parser.add_argument("--webview-loader", type=Path, help="x64 WebView2Loader.dll from webview2-com-sys, required by GNU targets")
    args = parser.parse_args()
    if args.target.endswith("gnullvm") and args.webview_loader is None:
        parser.error("--webview-loader is required for the GNU Windows build")
    args.cache.mkdir(parents=True, exist_ok=True)
    output = Path(__file__).resolve().with_name("binaries")
    output.mkdir(exist_ok=True)
    with ThreadPoolExecutor(max_workers=len(TOOLS)) as pool:
        paths = dict(zip(TOOLS, pool.map(partial(download, args.cache), TOOLS), strict=True))

    def sidecar(name):
        return output / f"{name}-{args.target}.exe"

    copy_changed(args.backend, sidecar("opencreator"))
    if args.webview_loader is not None:
        copy_changed(args.webview_loader, output / "WebView2Loader.dll")
    downloader = output / "yt-dlp"
    with ZipFile(paths["yt-dlp_win.zip"]) as package:
        files = {}
        for member in package.infolist():
            if member.is_dir():
                continue
            path = PurePosixPath(member.filename)
            if path.is_absolute() or ".." in path.parts or any(
                ":" in part or "\\" in part for part in path.parts
            ):
                raise SystemExit(f"Unexpected yt-dlp archive path: {path}")
            files[member.filename] = downloader.joinpath(*path.parts)
        extract_changed(package, files)
    expected = set(files.values())
    for staged in downloader.rglob("*"):
        if staged.is_file() and staged not in expected:
            staged.unlink()
    for archive, files in [
        (paths["ffmpeg-9.1-essentials_build.zip"], {
            "ffmpeg-9.1-essentials_build/bin/ffmpeg.exe": sidecar("ffmpeg"),
            "ffmpeg-9.1-essentials_build/bin/ffprobe.exe": sidecar("ffprobe"),
            "ffmpeg-9.1-essentials_build/LICENSE": output / "FFmpeg-LICENSE.txt",
        }),
        (paths["deno-x86_64-pc-windows-msvc.zip"], {"deno.exe": sidecar("deno")}),
    ]:
        with ZipFile(archive) as package:
            extract_changed(package, files)


if __name__ == "__main__":
    main()
