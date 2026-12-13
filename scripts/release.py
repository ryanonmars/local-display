#!/usr/bin/env python3
"""Local desktop release workflow. See docs/RELEASING.md."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import tomllib
from urllib.parse import urlsplit
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target"
SPARKLE_VERSION = "2.10.1"
SPARKLE_SHA256 = "1a856d2a9edb8e628de88121d7be04cf0e2167f8641650b78fca00b14244cf27"
SPARKLE = TARGET / "release-tools" / "sparkle" / SPARKLE_VERSION
SPARKLE_NS = "http://www.andymatuschak.org/xml-namespaces/sparkle"
RELEASE_ID = "local.localdisplay.development"
TEST_ID = "local.localdisplay.updatetest"


def run(*args, capture=False, env=None):
    result = subprocess.run(args, cwd=ROOT, check=True, text=True,
                            stdout=subprocess.PIPE if capture else None, env=env)
    return result.stdout.strip() if capture else None


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def workspace():
    with (ROOT / "Cargo.toml").open("rb") as stream:
        return tomllib.load(stream)["workspace"]


def version_info():
    config = workspace()
    version = config["package"]["version"]
    validate_version(version)
    return version, config["metadata"]["release"]["macos"]


def validate_version(version):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", version):
        raise ValueError("The workspace version must use MAJOR.MINOR.PATCH.")


def preview_tag(version, preview):
    return f"v{version}-preview.{preview}" if preview else f"v{version}"


def plan(_):
    version, mac = version_info()
    print(f"macOS stable: v{version}, bundle build {mac['build']}, arm64 candidate")
    print("Windows: x64 receiver preview, physical qualification pending")
    print("Linux: no receiver or release artifact")
    print("Existing tags:")
    print(run("git", "tag", "--list", f"v{version}*", capture=True))


def sparkle(_=None):
    if not (SPARKLE / "Sparkle.framework" / "Sparkle").is_file():
        SPARKLE.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=SPARKLE.parent) as directory:
            stage = Path(directory)
            archive = stage / f"Sparkle-{SPARKLE_VERSION}.tar.xz"
            url = f"https://github.com/sparkle-project/Sparkle/releases/download/{SPARKLE_VERSION}/{archive.name}"
            run("curl", "--fail", "--location", "--proto", "=https", "--proto-redir", "=https",
                "--output", archive, url)
            if sha256(archive) != SPARKLE_SHA256:
                raise ValueError("The Sparkle SDK digest differs from the pinned GitHub release digest.")
            extracted = stage / "sdk"
            extracted.mkdir()
            run("tar", "-xJf", archive, "-C", extracted)
            extracted.rename(SPARKLE)
    print(SPARKLE)
    return SPARKLE


def web_url(value, test):
    parts = urlsplit(value)
    if parts.username or parts.password or parts.query or parts.fragment or not parts.hostname:
        raise ValueError("Use a static update URL without credentials, query, or fragment.")
    if parts.scheme != "https" and not (
        test and parts.scheme == "http" and parts.hostname in {"127.0.0.1", "localhost", "::1"}
    ):
        raise ValueError("Use HTTPS for release URLs, or loopback HTTP for isolated update tests.")
    return value


def release_env(cargo_home=None):
    env = dict(os.environ, CARGO_PROFILE_RELEASE_STRIP="debuginfo")
    if cargo_home:
        env["CARGO_HOME"] = str(cargo_home)
    cargo_home = Path(env.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
    rustup_home = Path(env.get("RUSTUP_HOME", Path.home() / ".rustup")).resolve()
    mappings = (
        (ROOT, "/source/local-display"), (cargo_home, "/source/cargo"), (rustup_home, "/source/rustup")
    )
    flags = [f"--remap-path-prefix={path}={replacement}" for path, replacement in mappings]
    existing = env.get("CARGO_ENCODED_RUSTFLAGS")
    if existing is not None:
        flags.extend(existing.split("\x1f") if existing else [])
    elif env.get("RUSTFLAGS"):
        raise ValueError("Use CARGO_ENCODED_RUSTFLAGS to pass flags to the release builder.")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    if sys.platform == "darwin":
        env["CC_SHELL_ESCAPED_FLAGS"] = "1"
        native_flags = shlex.join(f"-ffile-prefix-map={path}={replacement}" for path, replacement in mappings)
        for name in ("CFLAGS", "CXXFLAGS"):
            env[name] = f"{env.get(name, '')} {native_flags}".strip()
    return env


def build_macos_executable(executable, arch, minimum_os, sdk, test):
    cpu = "aarch64" if arch == "arm64" else "x86_64"
    triple = f"{cpu}-apple-darwin"

    def build(target, env, *options):
        env["MACOSX_DEPLOYMENT_TARGET"] = minimum_os
        if sdk:
            env["LOCAL_DISPLAY_SPARKLE_SDK"] = str(sdk)
        else:
            env.pop("LOCAL_DISPLAY_SPARKLE_SDK", None)
        run("cargo", "build", "--locked", "--release", "--target-dir", target,
            "--target", triple, "-p", "display-desktop", *options, env=env)
        shutil.copy2(target / triple / "release" / executable.name, executable)

    if test:
        build(TARGET, os.environ.copy())
        return

    # GPUI embeds a Metal library that records shader source and output paths.
    # Rust and C path remapping cannot reach Metal's embedded build metadata.
    # Compile it from a fresh Cargo cache and target with neutral absolute paths.
    with tempfile.TemporaryDirectory(dir="/private/tmp", prefix="local-display-build-") as temporary:
        neutral = Path(temporary)
        origin = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry"
        cargo_home = neutral / "cargo"
        for group in ("cache", "index", "src"):
            destination = cargo_home / "registry" / group
            destination.mkdir(parents=True)
            entries = list((origin / group).glob("index.crates.io-*"))
            if not entries:
                raise ValueError("Prime the public Cargo registry cache with cargo fetch --locked.")
            for entry in entries:
                run("cp", "-cR", entry, destination / entry.name)
        build(neutral / "target", release_env(cargo_home), "--offline")
    check_for_local_path(executable)


def signing_identity(value):
    identities = run("security", "find-identity", "-v", "-p", "codesigning", capture=True)
    matches = [fingerprint for fingerprint, name in re.findall(
        r'^\s*\d+\) ([0-9A-F]{40}) "(Developer ID Application:[^"\n]+)"', identities, re.M
    ) if value in (fingerprint, name)]
    if len(matches) != 1:
        raise ValueError("Select one valid Developer ID Application identity by exact name or SHA-1.")
    return matches[0]


def macos_build(args):
    version, mac = version_info()
    if args.test_version:
        if not args.test:
            raise ValueError("--test-version requires an isolated --test build.")
        validate_version(args.test_version)
        version = args.test_version
    if args.build_number is not None and not args.test:
        raise ValueError("Change the release build number in Cargo.toml. Overrides are for isolated tests.")
    build = args.build_number if args.build_number is not None else mac["build"]
    if not 1 <= build <= 9999:
        raise ValueError("The Apple build number must be an integer from 1 through 9999.")
    tag = preview_tag(version, args.preview)
    distributable = not args.test and not args.local_candidate
    if distributable and run("git", "tag", "--list", tag, capture=True):
        raise ValueError(f"Tag {tag} already exists. Select a new version before building.")
    dirty = bool(run("git", "status", "--porcelain", "--untracked-files=normal", capture=True))
    if dirty and distributable:
        raise ValueError("Build release candidates from a clean checkout. Use --test for local work.")
    if not args.feed_url and distributable:
        raise ValueError("Release candidates require a signed update feed URL.")
    if not args.notices and distributable:
        raise ValueError("Pass the reviewed third-party notices for the macOS release.")
    if args.local_candidate and args.feed_url:
        raise ValueError("For a local candidate, leave networking for updates disabled.")
    sdk = sparkle() if args.feed_url else None
    identity = signing_identity(args.signing_identity)
    revision = run("git", "rev-parse", "HEAD", capture=True)
    scope = "release-tests" if args.test else "release-candidates" if args.local_candidate else "releases"
    root = TARGET / scope / f"macos-{tag.removeprefix('v')}-{build}-{args.arch}"
    if args.local_candidate:
        root = root.with_name(f"{root.name}-{revision[:8]}")
    if root.exists():
        raise ValueError(f"Build output already exists: {root}")
    root.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=root.parent) as temporary:
        stage = Path(temporary) / root.name
        name = "Local Display Update Test" if args.test else "Local Display"
        app = stage / f"{name}.app"
        contents = app / "Contents"
        executable = contents / "MacOS" / "display-desktop"
        executable.parent.mkdir(parents=True)
        resources = contents / "Resources"
        resources.mkdir()
        plist = {
            "CFBundleDisplayName": name,
            "CFBundleExecutable": executable.name,
            "CFBundleIdentifier": TEST_ID if args.test else RELEASE_ID,
            "CFBundleName": name,
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": version,
            "CFBundleVersion": str(build),
            "LSMinimumSystemVersion": mac["minimum-os"],
            "LocalDisplayReleaseChannel": "preview" if args.preview else "stable",
            "LocalDisplayReleaseTag": tag,
            "LocalDisplaySourceRevision": revision + ("-dirty" if dirty else ""),
            "NSScreenCaptureUsageDescription": "Send the display you choose to your paired receiver.",
            "NSLocalNetworkUsageDescription": "Find and connect directly to your paired display on the local network.",
            "NSBonjourServices": ["_ldpresence._udp", "_ldpair._tcp", "_ldisplay._udp"],
        }
        if args.test:
            plist["LocalDisplayUpdateTest"] = True
        if args.local_candidate:
            plist["LocalDisplayLocalCandidate"] = True
        if sdk:
            feed_url = web_url(args.feed_url, args.test)
            public_key = run(sdk / "bin" / "generate_keys", "--account", args.sparkle_account, "-p", capture=True)
            if len(base64.b64decode(public_key, validate=True)) != 32:
                raise ValueError("The Sparkle Keychain account must hold a valid Ed25519 key.")
            plist.update(LocalDisplayUpdatesEnabled=True, SUFeedURL=feed_url, SUPublicEDKey=public_key,
                         SUEnableAutomaticChecks=True, SUAllowsAutomaticUpdates=False,
                         SUEnableSystemProfiling=False, SURequireSignedFeed=True,
                         SUSignedFeedFailureExpirationInterval=0, SUVerifyUpdateBeforeExtraction=True,
                         SUEnableJavaScript=False, SUAllowsPackageUpdates=False)
            if feed_url.startswith("http://"):
                plist["NSAppTransportSecurity"] = {"NSAllowsLocalNetworking": True}
        build_macos_executable(executable, args.arch, mac["minimum-os"], sdk, args.test)
        run("lipo", "-verify_arch", args.arch, executable)
        if not run("xcrun", "dwarfdump", "--uuid", executable, capture=True).startswith("UUID: "):
            raise ValueError("The executable needs a UUID for macOS Local Network attribution.")
        if args.icon:
            add_icon(args.icon.resolve(strict=True), resources, plist)
        if args.notices:
            shutil.copy2(args.notices, resources / "THIRD-PARTY-NOTICES.txt")
        if sdk:
            framework = contents / "Frameworks" / "Sparkle.framework"
            framework.parent.mkdir()
            run("ditto", sdk / "Sparkle.framework", framework)
            # An unsandboxed host uses Sparkle's bundled installer without XPC Services.
            sparkle_assets = framework / "Versions" / "B"
            shutil.rmtree(sparkle_assets / "XPCServices")
            (framework / "XPCServices").unlink()
            for helper in (sparkle_assets / "Autoupdate", sparkle_assets / "Updater.app", framework):
                sign_macos(helper, identity)
            shutil.copy2(sdk / "LICENSE", resources / "Sparkle-LICENSE.txt")
        with (contents / "Info.plist").open("wb") as stream:
            plistlib.dump(plist, stream)
        sign_macos(app, identity)
        run("codesign", "--verify", "--deep", "--strict", "--verbose=2", app)
        stage.rename(root)
    print(root / f"{name}.app")


def add_icon(icon, resources, plist):
    with tempfile.TemporaryDirectory(dir=resources.parent) as temporary:
        iconset = Path(temporary) / "AppIcon.iconset"
        iconset.mkdir()
        for size in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                suffix = "@2x" if scale == 2 else ""
                path = iconset / f"icon_{size}x{size}{suffix}.png"
                run("sips", "-z", str(size * scale), str(size * scale), icon, "--out", path, capture=True)
        run("iconutil", "-c", "icns", "-o", resources / "AppIcon.icns", iconset)
    plist["CFBundleIconFile"] = "AppIcon"


def sign_macos(path, identity):
    run("codesign", "--force", "--sign", identity, "--options", "runtime", "--timestamp", path)


def notarize(path, profile):
    result = json.loads(run("xcrun", "notarytool", "submit", path, "--keychain-profile", profile,
                            "--wait", "--output-format", "json", capture=True))
    print(f"Notary submission {result.get('id', 'unknown')}: {result.get('status', 'unknown')}")
    if result.get("status") != "Accepted":
        raise ValueError("Apple did not accept the submission. Inspect it with xcrun notarytool log.")


def bundle_info(app):
    with (app / "Contents" / "Info.plist").open("rb") as stream:
        return plistlib.load(stream)


def macos_package(args):
    app = args.app.resolve(strict=True)
    info = bundle_info(app)
    if info.get("LocalDisplayLocalCandidate"):
        raise ValueError("Local candidates must be rebuilt in release mode before distribution.")
    test = info["CFBundleIdentifier"] == TEST_ID and info.get("LocalDisplayUpdateTest") is True
    if not test and info["CFBundleIdentifier"] != RELEASE_ID:
        raise ValueError("Expected a Local Display release or isolated update-test bundle.")
    if not test and not args.notary_profile:
        raise ValueError("Distribution packaging requires a Keychain notary profile.")
    run("codesign", "--verify", "--deep", "--strict", "--verbose=2", app)
    out = app.parent
    arch = run("lipo", "-archs", app / "Contents" / "MacOS" / info["CFBundleExecutable"], capture=True)
    if arch not in ("arm64", "x86_64"):
        raise ValueError("This workflow packages one explicitly built architecture at a time.")
    label = f"local-display-{out.name}" if test else f"local-display-{info['LocalDisplayReleaseTag']}-macos-{arch}"
    destination = out / "assets"
    if destination.exists():
        raise ValueError(f"Packaging output already exists: {destination}")
    with tempfile.TemporaryDirectory(dir=out) as temporary:
        stage = Path(temporary)
        assets = stage / "assets"
        assets.mkdir()
        identity = signing_identity(args.signing_identity) if args.notary_profile else None
        # Keep the original signed build. Staple a copy used in both distribution archives.
        packaged_app = stage / app.name
        run("ditto", app, packaged_app)
        archive = assets / f"{label}.zip"
        if args.notary_profile:
            check_for_local_path(packaged_app / "Contents" / "MacOS" / info["CFBundleExecutable"])
            submission = stage / "notary-submission.zip"
            run("ditto", "-c", "-k", "--keepParent", packaged_app, submission)
            notarize(submission, args.notary_profile)
            run("xcrun", "stapler", "staple", packaged_app)
            run("xcrun", "stapler", "validate", packaged_app)
            run("spctl", "--assess", "--type", "execute", "--verbose=3", packaged_app)
        run("ditto", "-c", "-k", "--keepParent", packaged_app, archive)
        write_checksum(archive)
        if not test:
            volume = stage / "volume"
            volume.mkdir()
            packaged_app.rename(volume / app.name)
            (volume / "Applications").symlink_to("/Applications")
            dmg = assets / f"{label}.dmg"
            run("hdiutil", "create", "-srcfolder", volume, "-volname", "Local Display", "-format", "UDZO", dmg)
            run("codesign", "--sign", identity, "--timestamp", dmg)
            notarize(dmg, args.notary_profile)
            run("xcrun", "stapler", "staple", dmg)
            run("xcrun", "stapler", "validate", dmg)
            run("spctl", "--assess", "--type", "open", "--context", "context:primary-signature", "--verbose=3", dmg)
            write_checksum(dmg)
        assets.rename(destination)
    print(destination)


def write_checksum(path):
    path.with_suffix(path.suffix + ".sha256").write_text(f"{sha256(path)}  {path.name}\n")


def check_for_local_path(executable):
    data = executable.read_bytes().lower()
    markers = {str(Path.home()), str(ROOT), os.environ.get("CARGO_HOME"), os.environ.get("RUSTUP_HOME")}
    if len(Path.home().name) >= 8:
        markers.add(Path.home().name)
    if any(marker and marker.lower().encode(encoding) in data for marker in markers
           for encoding in ("utf-8", "utf-16le")):
        raise ValueError("The executable contains a local path or account marker. Inspect compiler path remapping.")


def windows_package(args):
    if sys.platform != "win32":
        raise ValueError("Build a Windows preview from an x64 Visual Studio developer prompt on Windows.")
    version, _ = version_info()
    tag = preview_tag(version, args.preview)
    if run("git", "tag", "--list", tag, capture=True):
        raise ValueError(f"Tag {tag} already exists. Select a new preview number.")
    if run("git", "status", "--porcelain", "--untracked-files=normal", capture=True):
        raise ValueError("Build a Windows release preview from a clean checkout.")
    output = TARGET / "releases" / f"windows-{tag}"
    if output.exists():
        raise ValueError(f"Packaging output already exists: {output}")
    env = release_env()
    env["LOCAL_DISPLAY_WINDOWS_PREVIEW"] = str(args.preview)
    update_settings = {
        "LOCAL_DISPLAY_UPDATE_MANIFEST_URL": args.manifest_url,
        "LOCAL_DISPLAY_UPDATE_SIGNATURE_URL": args.manifest_signature_url,
        "LOCAL_DISPLAY_UPDATE_PUBLIC_KEY": args.manifest_public_key,
    }
    if any(update_settings.values()):
        if not all(update_settings.values()) or not re.fullmatch(r"[0-9A-Fa-f]{64}", args.manifest_public_key):
            raise ValueError("Provide both HTTPS metadata URLs and the 32-byte Ed25519 public key in hex.")
        web_url(args.manifest_url, False)
        web_url(args.manifest_signature_url, False)
    for name, value in update_settings.items():
        if value:
            env[name] = value
        else:
            env.pop(name, None)
    run("cargo", "build", "--locked", "--target-dir", TARGET, "--release",
        "--target", "x86_64-pc-windows-msvc", "-p", "display-desktop", env=env)
    executable = TARGET / "x86_64-pc-windows-msvc" / "release" / "display-desktop.exe"
    pe = executable.read_bytes()
    header = struct.unpack_from("<I", pe, 0x3C)[0]
    if (pe[header:header + 4] != b"PE\x00\x00" or struct.unpack_from("<H", pe, header + 4)[0] != 0x8664
            or struct.unpack_from("<H", pe, header + 24 + 68)[0] != 2):
        raise ValueError("Expected a native Windows x64 PE using the GUI subsystem.")
    check_for_local_path(executable)
    signing_env = dict(os.environ, LOCAL_DISPLAY_VERIFY_EXE=str(executable))
    status = run("powershell", "-NoProfile", "-Command",
                 "(Get-AuthenticodeSignature -LiteralPath $env:LOCAL_DISPLAY_VERIFY_EXE).Status",
                 capture=True, env=signing_env)
    if status not in {"NotSigned", "Valid"}:
        raise ValueError(f"Unexpected executable Authenticode status: {status}")
    output.parent.mkdir(parents=True, exist_ok=True)
    label = f"local-display-{tag}-windows-x64"
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        stage = Path(temporary) / output.name
        stage.mkdir()
        archive = stage / f"{label}.zip"
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
            bundle.write(executable, f"{label}/{executable.name}")
            bundle.write(args.notices, f"{label}/THIRD-PARTY-NOTICES.txt")
            bundle.writestr(f"{label}/README.txt", (
                f"Local Display {tag.removeprefix('v')} | Windows x64 receiver preview\n"
                f"Authenticode: {status}\n"
                "Extract this folder and open display-desktop.exe.\n"
                "Use Windows 11 x64 and the current GPU driver. Windows N requires Media Feature Pack.\n"
                "Install the current Microsoft Visual C++ x64 Redistributable if requested by Windows.\n"
                "Runtime installer: https://aka.ms/vc14/vc_redist.x64.exe\n"
                "This build awaits current physical performance qualification.\n"
            ))
        write_checksum(archive)
        stage.rename(output)
    print(output / archive.name)


def manifest(args):
    artifact = args.artifact.resolve(strict=True)
    notes = args.notes.read_text()
    size = artifact.stat().st_size
    if size == 0 or len(notes.encode()) > 16 * 1024:
        raise ValueError("Provide a nonempty release artifact and at most 16 KiB of UTF-8 release notes.")
    key = args.signing_key.resolve(strict=True)
    if key.is_relative_to(ROOT) or (os.name == "posix" and key.stat().st_mode & 0o077):
        raise ValueError("Store the manifest signing key outside the repository with owner-only file permissions.")
    output = args.output.resolve()
    signature = output.with_suffix(output.suffix + ".sig")
    if output.exists() or signature.exists():
        raise ValueError("Select fresh output paths for the manifest and signature.")
    url = web_url(args.url, False)
    if Path(urlsplit(url).path).name != artifact.name:
        raise ValueError("The artifact URL must use the local artifact's filename.")
    version, _ = version_info()
    version = preview_tag(version, args.preview).removeprefix("v")
    if args.platform == "windows" and (not args.preview or args.architecture != "x86_64"):
        raise ValueError("Windows currently supports only x86_64 preview builds.")
    floors = args.minimum_os.split(".")
    if len(floors) != 3 or any(not value.isdecimal() for value in floors):
        raise ValueError("Minimum OS must contain three unsigned numbers separated by dots.")
    minimum_os = [int(value) for value in floors]
    if minimum_os[0] == 0 or any(value > 0xFFFF_FFFF for value in minimum_os):
        raise ValueError("Minimum OS must have a nonzero major version and fit in three 32-bit integers.")
    created = int(time.time())
    data = {"schema": 1, "generated_at": created, "expires_at": created + args.days * 86400,
            "releases": [{"version": version, "channel": "preview" if args.preview else "stable",
                          "platform": args.platform, "architecture": args.architecture,
                          "minimum_os": minimum_os, "url": url, "size": size,
                          "sha256": sha256(artifact), "notes": notes}]}
    encoded = (json.dumps(data, ensure_ascii=False, indent=2) + "\n").encode()
    if len(encoded) > 256 * 1024:
        raise ValueError("The metadata exceeds the signed manifest size limit.")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        stage = Path(temporary)
        payload = stage / output.name
        payload.write_bytes(encoded)
        public = stage / "public.der"
        signed = stage / signature.name
        run(args.openssl, "pkey", "-in", key, "-pubout", "-outform", "DER", "-out", public)
        spki = public.read_bytes()
        ed25519_prefix = bytes.fromhex("302a300506032b6570032100")
        if not spki.startswith(ed25519_prefix) or len(spki) != len(ed25519_prefix) + 32:
            raise ValueError("Select an Ed25519 signing key.")
        run(args.openssl, "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", payload, "-out", signed)
        run(args.openssl, "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
            "-inkey", public, "-in", payload, "-sigfile", signed)
        if signed.stat().st_size != 64:
            raise ValueError("The update signature must be 64 raw bytes.")
        payload.rename(output)
        signed.rename(signature)
        print(f"Ed25519 public key (hex): {spki[len(ed25519_prefix):].hex()}")


def release_status(repo, tag):
    visibility = json.loads(run("gh", "repo", "view", repo, "--json", "visibility", capture=True))["visibility"]
    if visibility != "PUBLIC":
        raise ValueError("The target repository must be public for the public releases workflow.")
    return json.loads(run("gh", "release", "view", tag, "--repo", repo, "--json", "isDraft", capture=True))


def upload(args):
    if not release_status(args.repo, args.tag)["isDraft"]:
        raise ValueError("Upload release artifacts to a reviewed draft before publication.")
    paths = [path.resolve(strict=True) for path in args.files]
    if any(not path.is_relative_to(TARGET / "releases") for path in paths):
        raise ValueError("Upload only explicitly selected artifacts under target/releases.")
    run("gh", "release", "upload", args.tag, "--repo", args.repo, *paths)


def verify_download(args):
    if release_status(args.repo, args.tag)["isDraft"]:
        raise ValueError("The release is still a draft.")
    artifact = args.artifact.resolve(strict=True)
    with tempfile.TemporaryDirectory() as temporary:
        run("gh", "release", "download", args.tag, "--repo", args.repo, "--dir", temporary,
            "--pattern", artifact.name)
        downloaded = Path(temporary) / artifact.name
        if sha256(downloaded) != sha256(artifact):
            raise ValueError("The published download differs from the locally approved artifact.")
        if sys.platform == "darwin" and "-macos-" in downloaded.name and downloaded.suffix == ".dmg":
            run("xcrun", "stapler", "validate", downloaded)
            run("spctl", "--assess", "--type", "open", "--context", "context:primary-signature", downloaded)
    print(f"Verified published download against local artifact: {artifact.name}")


def appcast(args):
    sdk = sparkle()
    archive = args.archive.resolve(strict=True)
    with zipfile.ZipFile(archive) as zipped:
        entries = [entry for entry in zipped.namelist() if entry.endswith(".app/Contents/Info.plist")
                   and entry.count("/") == 2]
        if len(entries) != 1:
            raise ValueError("The update ZIP must contain one top-level app.")
        info = plistlib.loads(zipped.read(entries[0]))
    test = info.get("CFBundleIdentifier") == TEST_ID and info.get("LocalDisplayUpdateTest") is True
    if not test and info["CFBundleIdentifier"] != RELEASE_ID:
        raise ValueError("Expected a Local Display release or isolated update-test bundle.")
    if not (info.get("SURequireSignedFeed") and info.get("SUVerifyUpdateBeforeExtraction")):
        raise ValueError("The application must require signed feeds and verify before extracting updates.")
    public_key = run(sdk / "bin" / "generate_keys", "--account", args.sparkle_account, "-p", capture=True)
    if info["SUPublicEDKey"] != public_key:
        raise ValueError("The Sparkle Keychain account does not match the application's public key.")
    signing_args = ["--account", args.sparkle_account]
    if args.test_key:
        key = args.test_key.resolve(strict=True)
        if not test or key.is_relative_to(ROOT) or key.stat().st_mode & 0o077:
            raise ValueError("Key files are only allowed for isolated tests, outside the repository, with owner-only permissions.")
        signing_args = ["--ed-key-file", key]
    prefix = web_url(args.download_url_prefix, test)
    feed_url = web_url(info["SUFeedURL"], test)
    filename = Path(urlsplit(feed_url).path).name
    if not filename.endswith(".xml") or not prefix.endswith("/"):
        raise ValueError("Use an .xml appcast URL and a download URL prefix ending with a slash.")
    channel = info["LocalDisplayReleaseChannel"]
    output = args.output.resolve()
    if output.name != filename or output.exists():
        raise ValueError(f"Select a new output path named {filename}.")
    verify = [sdk / "bin" / "sign_update", "--verify", *signing_args]
    if args.previous:
        run(*verify, args.previous)
        previous = ET.parse(args.previous)
        previous_builds = [item.text for item in previous.findall(f".//{{{SPARKLE_NS}}}version")]
        previous_builds.extend(item.attrib[f"{{{SPARKLE_NS}}}version"] for item in previous.findall(".//enclosure")
                               if f"{{{SPARKLE_NS}}}version" in item.attrib)
        if any(int(value) >= int(info["CFBundleVersion"]) for value in previous_builds):
            raise ValueError("Increment the build number beyond every previous update in the feed.")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        stage = Path(temporary)
        shutil.copy2(archive, stage / archive.name)
        shutil.copy2(args.notes, stage / archive.with_suffix(".md").name)
        if args.previous:
            shutil.copy2(args.previous, stage / filename)
        options = ["--channel", "preview"] if channel == "preview" else []
        generated = stage / filename
        run(sdk / "bin" / "generate_appcast", *signing_args,
            "--embed-release-notes", "--maximum-deltas", "0", "--versions", info["CFBundleVersion"],
            "--download-url-prefix", prefix, "-o", generated, *options, stage)
        run(*verify, generated)
        enclosures = ET.parse(generated).findall(".//enclosure")
        expected = prefix + archive.name
        signatures = [item.get(f"{{{SPARKLE_NS}}}edSignature") for item in enclosures if item.get("url") == expected]
        if len(signatures) != 1 or not signatures[0]:
            raise ValueError("Sparkle did not produce a signed enclosure for the update archive URL.")
        run(*verify, archive, signatures[0])
        generated.rename(output)
    print(output)


def release_notes(args):
    version, _ = version_info()
    tag = preview_tag(version, args.preview)
    log = run("git", "log", "--format=- %s (%h)", f"{args.since}..HEAD", "--", capture=True)
    print(f"# Local Display {tag.removeprefix('v')}\n\n{log}")


def preview_number(value):
    number = int(value)
    if not 1 <= number <= 65535:
        raise argparse.ArgumentTypeError("Use a preview number from 1 through 65535.")
    return number


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("plan").set_defaults(action=plan)
    commands.add_parser("sparkle").set_defaults(action=sparkle)
    build = commands.add_parser("macos-build")
    scope = build.add_mutually_exclusive_group()
    scope.add_argument("--test", action="store_true")
    scope.add_argument("--local-candidate", action="store_true")
    build.add_argument("--preview", type=preview_number)
    build.add_argument("--build-number", type=int)
    build.add_argument("--test-version")
    build.add_argument("--arch", choices=("arm64", "x86_64"), default="arm64")
    build.add_argument("--signing-identity", required=True)
    build.add_argument("--feed-url")
    build.add_argument("--icon", type=Path)
    build.add_argument("--notices", type=Path)
    build.add_argument("--sparkle-account", default="local-display-desktop-release")
    build.set_defaults(action=macos_build)
    package = commands.add_parser("macos-package")
    package.add_argument("app", type=Path)
    package.add_argument("--signing-identity", required=True)
    package.add_argument("--notary-profile")
    package.set_defaults(action=macos_package)
    feed = commands.add_parser("appcast")
    feed.add_argument("archive", type=Path)
    feed.add_argument("--output", required=True, type=Path)
    feed.add_argument("--notes", required=True, type=Path)
    feed.add_argument("--previous", type=Path)
    feed.add_argument("--download-url-prefix", required=True)
    feed.add_argument("--sparkle-account", default="local-display-desktop-release")
    feed.add_argument("--test-key", type=Path)
    feed.set_defaults(action=appcast)
    notes = commands.add_parser("notes")
    notes.add_argument("--since", required=True)
    notes.add_argument("--preview", type=preview_number)
    notes.set_defaults(action=release_notes)
    windows = commands.add_parser("windows-package")
    windows.add_argument("--preview", required=True, type=preview_number)
    windows.add_argument("--notices", required=True, type=Path)
    windows.add_argument("--manifest-url")
    windows.add_argument("--manifest-signature-url")
    windows.add_argument("--manifest-public-key")
    windows.set_defaults(action=windows_package)
    metadata = commands.add_parser("manifest")
    metadata.add_argument("artifact", type=Path)
    metadata.add_argument("--output", required=True, type=Path)
    metadata.add_argument("--url", required=True)
    metadata.add_argument("--notes", required=True, type=Path)
    metadata.add_argument("--signing-key", required=True, type=Path)
    metadata.add_argument("--openssl", default="openssl")
    metadata.add_argument("--days", choices=range(1, 31), type=int, default=14)
    metadata.add_argument("--preview", type=preview_number)
    metadata.add_argument("--platform", choices=("windows", "linux"), required=True)
    metadata.add_argument("--architecture", choices=("x86_64", "aarch64"), required=True)
    metadata.add_argument("--minimum-os", required=True)
    metadata.set_defaults(action=manifest)
    upload_cmd = commands.add_parser("upload")
    upload_cmd.add_argument("--repo", required=True)
    upload_cmd.add_argument("--tag", required=True)
    upload_cmd.add_argument("files", nargs="+", type=Path)
    upload_cmd.set_defaults(action=upload)
    verify_cmd = commands.add_parser("verify-download")
    verify_cmd.add_argument("--repo", required=True)
    verify_cmd.add_argument("--tag", required=True)
    verify_cmd.add_argument("artifact", type=Path)
    verify_cmd.set_defaults(action=verify_download)
    args = parser.parse_args()
    try:
        args.action(args)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Release command failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
