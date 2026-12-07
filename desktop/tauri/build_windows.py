"""Build, optionally verify, and publish the Tauri Windows x64 installer."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

from prepare_sidecars import sha256

DESKTOP = Path(__file__).resolve().parent
REPO = DESKTOP.parents[1]
MSVC = "x86_64-pc-windows-msvc"
GNU = "x86_64-pc-windows-gnullvm"
SIDECARS = ("opencreator", "ffmpeg", "ffprobe", "deno")
INSTALLER = "OpenCreator-Studio-Tauri-Windows-x64-Setup.exe"


def run(args, cwd=DESKTOP, *, capture=False, env=None):
    result = subprocess.run(args, cwd=cwd, env=env, check=True, text=True, capture_output=capture)
    return result.stdout if capture else None


def metadata(directory, *options, env=None):
    return json.loads(run(
        ["cargo", "metadata", "--format-version", "1", "--locked", *options],
        cwd=directory, env=env, capture=True,
    ))


def build_key(target, tauri_version):
    stage = DESKTOP / "binaries"
    inputs = [
        DESKTOP / "Cargo.toml",
        DESKTOP / "build.rs",
        DESKTOP / "tauri.conf.json",
        DESKTOP / "installer.nsh",
        DESKTOP / "Cargo.lock",
        DESKTOP / "THIRD-PARTY.txt",
        REPO / "LICENSE",
        stage / "FFmpeg-LICENSE.txt",
        *(stage / f"{name}-{target}.exe" for name in SIDECARS),
        *sorted(path for path in (stage / "yt-dlp").rglob("*") if path.is_file()),
    ]
    if target == GNU:
        inputs += [DESKTOP / "tauri.cross.json", stage / "WebView2Loader.dll"]
    for directory in ("src", "frontend", "icons", "capabilities", "permissions"):
        inputs.extend(sorted(path for path in (DESKTOP / directory).rglob("*") if path.is_file()))
    config_dirs = [directory / ".cargo" for directory in (DESKTOP, *DESKTOP.parents)]
    if cargo_home := os.environ.get("CARGO_HOME"):
        config_dirs.append(Path(cargo_home))
    else:
        config_dirs.append(Path.home() / ".cargo")
    inputs.extend(
        path for directory in config_dirs for name in ("config", "config.toml")
        if (path := directory / name).is_file()
    )
    compiler = run([os.environ.get("RUSTC", "rustc"), "-vV"], capture=True)
    flags = {
        name: value for name, value in os.environ.items()
        if name.startswith(("CARGO_", "RUST", "TAURI_", "CC", "AR_", "CFLAGS", "LDFLAGS", "NSIS"))
    }
    digest = hashlib.sha256(json.dumps([target, tauri_version, compiler, flags], sort_keys=True).encode())
    with ThreadPoolExecutor(max_workers=4) as pool:
        for path, checksum in zip(inputs, pool.map(sha256, inputs), strict=True):
            digest.update(f"{path}\0{checksum}\n".encode())
    return digest.hexdigest()


def launcher_checksum(executable):
    # Tauri writes the NSIS package marker into the bundled executable.
    normalized = executable.replace(b"__TAURI_BUNDLE_TYPE_VAR_NSS", b"__TAURI_BUNDLE_TYPE_VAR_UNK", 1)
    return hashlib.sha256(normalized).hexdigest()


def verify(extractor, installer, target, expected_launcher):
    stage = DESKTOP / "binaries"
    with TemporaryDirectory(prefix="verify-nsis-", dir=installer.parent) as directory:
        payload = Path(directory)
        run([extractor, "x", "-y", "-bso0", "-bsp0", f"-o{payload}", installer])
        expected = {
            "FFmpeg-LICENSE.txt": stage / "FFmpeg-LICENSE.txt",
            "THIRD-PARTY.txt": DESKTOP / "THIRD-PARTY.txt",
            **{f"{name}.exe": stage / f"{name}-{target}.exe" for name in SIDECARS},
        }
        if target == GNU:
            expected["WebView2Loader.dll"] = stage / "WebView2Loader.dll"
        for source in (stage / "yt-dlp").rglob("*"):
            if source.is_file():
                expected[source.relative_to(stage)] = source
        for name, source in expected.items():
            if sha256(source) != sha256(payload / name):
                raise SystemExit(f"Installer payload differs: {name}")
        executable = (payload / "opencreator-studio.exe").read_bytes()
        if not executable.startswith(b"MZ"):
            raise SystemExit("The installed launcher is not a Windows executable.")
        if expected_launcher and launcher_checksum(executable) != expected_launcher:
            raise SystemExit("Installer launcher differs from the Tauri build.")
        print("Verified installer payload.", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=[MSVC, GNU], default=MSVC)
    parser.add_argument("--cache", type=Path, default=REPO / "target/windows-deps")
    parser.add_argument("--output", type=Path, default=REPO / "target/windows-release")
    parser.add_argument("--backend-target-dir", type=Path)
    parser.add_argument("--tauri-cli", type=Path, help="Tauri CLI executable, defaults to cargo tauri")
    parser.add_argument("--verify-with", type=Path, help="7-Zip command for payload verification")
    parser.add_argument("--no-sign", action="store_true")
    parser.add_argument("--force", action="store_true", help="Recompress the installer even when inputs match")
    args = parser.parse_args()

    tauri = [args.tauri_cli.resolve()] if args.tauri_cli else ["cargo", "tauri"]
    version = run([*tauri, "--version"], capture=True).strip()
    app_metadata = metadata(DESKTOP, "--no-deps")
    release = Path(app_metadata["target_directory"]) / args.target / "release"
    backend_env = os.environ.copy()
    if args.backend_target_dir:
        backend_env["CARGO_TARGET_DIR"] = str(args.backend_target_dir.resolve())
    backend_target = Path(metadata(REPO, "--no-deps", env=backend_env)["target_directory"])
    run(["cargo", "build", "--release", "--locked", "--target", args.target], cwd=REPO, env=backend_env)
    stage = [
        sys.executable, DESKTOP / "prepare_sidecars.py", "--cache", args.cache.resolve(),
        "--backend", backend_target / args.target / "release/opencreator.exe", "--target", args.target,
    ]
    options = ["--target", args.target, "--ci"]
    if args.target == GNU:
        packages = metadata(DESKTOP, "--filter-platform", args.target)["packages"]
        loader = next(item for item in packages if item["name"] == "webview2-com-sys")
        stage += ["--webview-loader", Path(loader["manifest_path"]).parent / "x64/WebView2Loader.dll"]
        options += ["--config", "tauri.cross.json"]
    if args.no_sign:
        options += ["--no-sign"]
    run(stage)

    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    installer = output / INSTALLER
    stamp = output / "build.json"
    key = build_key(args.target, version)
    saved = json.loads(stamp.read_text(encoding="utf-8")) if stamp.is_file() else {}
    reuse = args.no_sign and not args.force and saved.get("unsigned") and saved.get("key") == key
    if reuse and installer.is_file() and sha256(installer) == saved.get("sha256"):
        print("Build inputs match. Reusing the existing installer.", flush=True)
        if args.verify_with:
            verify(args.verify_with.resolve(), installer, args.target, saved["launcher_sha256"])
    else:
        run([*tauri, "build", *options, "--no-bundle", "--", "--locked"])
        launcher = launcher_checksum((release / "opencreator-studio.exe").read_bytes()) if args.no_sign else None
        run([*tauri, "bundle", *options])
        config = json.loads((DESKTOP / "tauri.conf.json").read_text(encoding="utf-8"))
        bundle = release / "bundle/nsis" / f'{config["productName"]}_{config["version"]}_x64-setup.exe'
        if args.verify_with:
            verify(args.verify_with.resolve(), bundle, args.target, launcher)
        temporary = installer.with_suffix(".tmp")
        try:
            shutil.copyfile(bundle, temporary)
            temporary.replace(installer)
        finally:
            temporary.unlink(missing_ok=True)
        saved = {
            "key": key, "sha256": sha256(installer),
            "launcher_sha256": launcher, "unsigned": args.no_sign,
        }
        temporary_stamp = stamp.with_suffix(".tmp")
        temporary_stamp.write_text(json.dumps(saved, indent=2) + "\n", encoding="utf-8")
        temporary_stamp.replace(stamp)
    installer.with_suffix(".exe.sha256").write_text(f'{saved["sha256"]}  {installer.name}\n', encoding="ascii")
    print(f'{installer} · {installer.stat().st_size / 2**20:.2f} MiB · SHA-256 {saved["sha256"]}')


if __name__ == "__main__":
    main()
