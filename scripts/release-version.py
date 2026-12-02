#!/usr/bin/env python3
"""ProtoGrid version and release-channel helper.

The rules live in docs/versioning.md, the release procedure in
docs/releasing.md. This script is the mechanical part: it derives the next
number, propagates one version through every published file, and refuses to
let a tag/release go out with a mismatched or invalid version.

Commands:
    current                 print the workspace version
    show                    version, channel, tag and prerelease flag
    bump major|minor|patch  print the next stable core version
    prerelease CHANNEL N    print X.Y.Z-CHANNEL.N for the current core
    set VERSION             write VERSION to every versioned file
    check [--tag TAG]       verify all files (and an optional tag)
    notes VERSION           print the CHANGELOG section for a release
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHANNELS = ("alpha", "beta", "rc")

# New versions must carry a counter: 1.2.3-beta.1. The no-counter form is
# accepted only so old tags such as v0.6.0-beta can still be inspected.
VERSION_RE = re.compile(
    r"^(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)"
    r"(?:-(?P<channel>alpha|beta|rc|dev)\.(?P<counter>[1-9]\d*))?$"
)
LEGACY_VERSION_RE = re.compile(
    r"^(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)"
    r"(?:-(?P<channel>alpha|beta|rc))?$"
)
WORKSPACE_RE = re.compile(
    r"(?ms)^\[workspace\.package\][ \t]*$.*?^version = \"(?P<version>[^\"]+)\""
)
CARGO_LOCK_RE = re.compile(
    r'(?m)^name = "(?P<name>protogrid-core|protogrid-desktop|protogrid-mobile)"\n'
    r'version = "(?P<version>[^"]+)"'
)
NSI_APP_RE = re.compile(r'(?m)^(!define APP_VERSION ")(?P<version>[^"]+)(")')
NSI_PRODUCT_RE = re.compile(r'(?m)^(VIProductVersion ")(?P<version>[^"]+)(")')
GRADLE_RE = re.compile(
    r'(?m)^(val versionNameEnv = System\.getenv\("VERSION_NAME"\)\?\.takeIf '
    r'\{ it\.isNotBlank\(\) \} \?: ")(?P<version>[^"]+)(")'
)
SITE_SOFTWARE_RE = re.compile(r'("softwareVersion": ")(?P<version>[^"]+)(")')
SITE_EYEBROW_RE = re.compile(
    r'(<p class="eyebrow"><span class="pulse" aria-hidden="true"></span> )v[^<]+(</p>)'
)
README_STATUS_RE = re.compile(
    r"(\*\*Статус:\*\* [^\[]*)\[v[^\]]+\]"
    r"\(https://github\.com/GimmickFive/ProtoGrid/releases/tag/v[^)]+\)"
)
CHANGELOG_HEADING_RE = re.compile(r"(?m)^## \[(?P<version>[^\]]+)\]")
CHANGELOG_LINK_RE = re.compile(
    r"(?m)^\[(?P<version>[^\]]+)\]: https://github\.com/GimmickFive/ProtoGrid/"
)

GITHUB_RELEASE_BASE = "https://github.com/GimmickFive/ProtoGrid/releases/download"

# Публичные GitHub-прокси нужны, когда github.com из России медленный или
# недоступен. Порядок задаёт порядок ссылок в notes и на сайте — держать
# синхронно с site/index.html.
MIRRORS = (
    ("ghfast.top", "https://ghfast.top/"),
    ("ghproxy.net", "https://ghproxy.net/"),
    ("gh-proxy.com", "https://gh-proxy.com/"),
)

DESKTOP_ASSETS = (
    ("Установщик Windows", "ProtoGrid-{version}-windows-x64-setup.exe"),
    ("Портативная версия Windows", "ProtoGrid-{version}-windows-x64-portable.zip"),
)
ANDROID_ASSETS = (
    ("Android APK", "ProtoGrid-{version}-arm64-v8a.apk"),
    ("Android Lite APK", "ProtoGrid-{version}-lite-arm64-v8a.apk"),
)


@dataclass(frozen=True)
class Version:
    major: int
    minor: int
    patch: int
    channel: str | None = None
    counter: int | None = None

    @property
    def core(self) -> tuple[int, int, int]:
        return (self.major, self.minor, self.patch)

    @property
    def core_text(self) -> str:
        return f"{self.major}.{self.minor}.{self.patch}"

    @property
    def numeric(self) -> str:
        """Windows VERSIONINFO wants MAJOR.MINOR.PATCH.BUILD."""
        return f"{self.core_text}.0"

    @property
    def tag(self) -> str:
        return f"v{self}"

    @property
    def prerelease(self) -> bool:
        return self.channel is not None and self.channel != "dev"

    def __str__(self) -> str:
        if self.channel is None:
            return self.core_text
        if self.counter is None:
            return f"{self.core_text}-{self.channel}"
        return f"{self.core_text}-{self.channel}.{self.counter}"


def parse_version(text: str, *, strict: bool = True) -> Version:
    text = text.strip()
    match = VERSION_RE.fullmatch(text)
    if match:
        data = match.groupdict()
        return Version(
            int(data["major"]),
            int(data["minor"]),
            int(data["patch"]),
            data["channel"],
            int(data["counter"]) if data["counter"] else None,
        )
    if strict:
        raise SystemExit(
            f"invalid version {text!r}: expected MAJOR.MINOR.PATCH or "
            "MAJOR.MINOR.PATCH-{alpha|beta|rc|dev}.N (N starts at 1)"
        )
    legacy = LEGACY_VERSION_RE.fullmatch(text)
    if legacy:
        data = legacy.groupdict()
        return Version(
            int(data["major"]),
            int(data["minor"]),
            int(data["patch"]),
            data["channel"],
            None,
        )
    raise SystemExit(f"invalid version {text!r}")


def workspace_version() -> Version:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = WORKSPACE_RE.search(text)
    if not match:
        raise SystemExit("Cargo.toml: [workspace.package] version not found")
    return parse_version(match.group("version"), strict=False)


def read(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except FileNotFoundError:
        raise SystemExit(f"missing file: {path.relative_to(ROOT)}")


def write(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8", newline="")


def replace_once(text: str, pattern: re.Pattern[str], replacement: str, label: str) -> str:
    updated, count = pattern.subn(replacement, text)
    if count != 1:
        raise SystemExit(f"{label}: expected exactly one match, found {count}")
    return updated


def update_version_in_text(text: str, version: Version, *, lock: bool = False) -> str:
    if lock:
        def lock_replacement(match: re.Match[str]) -> str:
            return f'name = "{match.group("name")}"\nversion = "{version}"'

        updated, count = CARGO_LOCK_RE.subn(lock_replacement, text)
        if count != 3:
            raise SystemExit(
                f"Cargo.lock: expected 3 protogrid packages, found {count}"
            )
        return updated
    return text


def set_version(version: Version) -> None:
    files: list[tuple[Path, list[tuple[re.Pattern[str], str, str]]]] = [
        (
            ROOT / "Cargo.toml",
            [(re.compile(r'(?m)^version = "([^"]+)"'), f'version = "{version}"', "Cargo.toml")],
        ),
        (
            ROOT / "installer/protogrid.nsi",
            [
                (NSI_APP_RE, rf'\g<1>{version}\g<3>', "installer APP_VERSION"),
                (NSI_PRODUCT_RE, rf'\g<1>{version.numeric}\g<3>', "installer VIProductVersion"),
            ],
        ),
        (
            ROOT / "apps/protogrid-android/app/build.gradle.kts",
            [(GRADLE_RE, rf'\g<1>{version}\g<3>', "Android versionName fallback")],
        ),
        (
            ROOT / "site/index.html",
            [
                (SITE_SOFTWARE_RE, rf'\g<1>{version}\g<3>', "site softwareVersion"),
                (SITE_EYEBROW_RE, rf'\g<1>v{version}\g<2>', "site release eyebrow"),
            ],
        ),
        (
            ROOT / "README.md",
            [
                (
                    README_STATUS_RE,
                    rf'\g<1>[v{version}](https://github.com/GimmickFive/ProtoGrid/releases/tag/v{version})',
                    "README status link",
                )
            ],
        ),
    ]

    for path, edits in files:
        text = read(path)
        for pattern, replacement, label in edits:
            text = replace_once(text, pattern, replacement, label)
        write(path, text)
        print(f"updated {path.relative_to(ROOT)}")

    lock_path = ROOT / "Cargo.lock"
    lock_text = update_version_in_text(read(lock_path), version, lock=True)
    write(lock_path, lock_text)
    print("updated Cargo.lock")

    print(f"\nversion set to {version} ({channel_of(version)})")
    print(f"tag: {version.tag}")
    print("next: add the CHANGELOG section, then run check --tag <tag>")


def channel_of(version: Version) -> str:
    return version.channel or "stable"


def check(tag: str | None) -> None:
    version = workspace_version()
    errors: list[str] = []
    warnings: list[str] = []

    if version.channel is not None and version.counter is None:
        warnings.append(
            f"{version}: legacy prerelease without .N; new releases must use "
            "alpha.N, beta.N or rc.N"
        )

    def expect(path: str, pattern: re.Pattern[str], wanted: str, label: str) -> None:
        text = read(ROOT / path)
        found = [match.group("version") for match in pattern.finditer(text)]
        if not found:
            errors.append(f"{path}: {label} not found")
        elif any(value != wanted for value in found):
            errors.append(
                f"{path}: {label} is {', '.join(repr(v) for v in found)}, expected {wanted!r}"
            )

    cargo_text = read(ROOT / "Cargo.toml")
    match = WORKSPACE_RE.search(cargo_text)
    if not match:
        errors.append("Cargo.toml: [workspace.package] version not found")

    expect(
        "installer/protogrid.nsi",
        NSI_APP_RE,
        str(version),
        "APP_VERSION",
    )
    expect(
        "installer/protogrid.nsi",
        NSI_PRODUCT_RE,
        version.numeric,
        "VIProductVersion",
    )
    expect(
        "apps/protogrid-android/app/build.gradle.kts",
        GRADLE_RE,
        str(version),
        "versionName fallback",
    )
    expect("site/index.html", SITE_SOFTWARE_RE, str(version), "softwareVersion")

    site_text = read(ROOT / "site/index.html")
    eyebrow = SITE_EYEBROW_RE.search(site_text)
    if not eyebrow:
        errors.append("site/index.html: release eyebrow not found")
    elif f"v{version}" not in eyebrow.group(0):
        errors.append(
            f"site/index.html: release eyebrow does not show v{version}"
        )

    readme_text = read(ROOT / "README.md")
    status = README_STATUS_RE.search(readme_text)
    if not status:
        errors.append("README.md: status link not found")
    elif f"/tag/v{version})" not in status.group(0):
        errors.append(f"README.md: status link does not point to v{version}")

    lock_text = read(ROOT / "Cargo.lock")
    lock_versions = {
        match.group("name"): match.group("version")
        for match in CARGO_LOCK_RE.finditer(lock_text)
    }
    if len(lock_versions) != 3:
        errors.append(
            f"Cargo.lock: expected 3 protogrid packages, found {len(lock_versions)}"
        )
    for name, value in lock_versions.items():
        if value != str(version):
            errors.append(f"Cargo.lock: {name} is {value}, expected {version}")

    changelog_text = read(ROOT / "CHANGELOG.md")
    headings = [match.group("version") for match in CHANGELOG_HEADING_RE.finditer(changelog_text)]
    if str(version) not in headings:
        errors.append(f"CHANGELOG.md: no ## [{version}] section")
    links = [match.group("version") for match in CHANGELOG_LINK_RE.finditer(changelog_text)]
    if str(version) not in links:
        errors.append(f"CHANGELOG.md: no [{version}]: compare/release link")

    if version.channel == "dev" and tag:
        errors.append("dev builds are never tagged or published")

    if tag:
        expected = {version.tag, f"android-v{version}"}
        if tag not in expected:
            errors.append(
                f"tag {tag!r} does not match version {version}: expected "
                f"{version.tag!r} or 'android-v{version}'"
            )
        if version.prerelease and tag == version.tag:
            warnings.append(
                f"{tag} is a prerelease: create the GitHub release with --prerelease"
            )
        if not version.prerelease and tag == version.tag:
            warnings.append(
                f"{tag} is stable: create the GitHub release without --prerelease "
                "and mark it latest"
            )

    if warnings:
        for warning in warnings:
            print(f"warning: {warning}", file=sys.stderr)
    if errors:
        for error in errors:
            print(f"error: {error}", file=sys.stderr)
        raise SystemExit(1)

    print(f"ok: {version} ({channel_of(version)}) is consistent everywhere")
    if tag:
        print(f"ok: tag {tag} matches")


def changelog_notes(version: Version) -> str:
    text = read(ROOT / "CHANGELOG.md")
    lines = text.splitlines()
    heading = f"## [{version}]"
    start = next((index for index, line in enumerate(lines) if line.startswith(heading)), None)
    if start is None:
        raise SystemExit(f"CHANGELOG.md: no {heading} section")
    end = next(
        (
            index
            for index in range(start + 1, len(lines))
            if lines[index].startswith("## [")
        ),
        len(lines),
    )
    body = "\n".join(lines[start + 1 : end]).strip()
    if not body:
        raise SystemExit(f"CHANGELOG.md: {heading} section is empty")
    print(body)


def mirror_notes(version: Version, *, android_only: bool = False) -> str:
    """Markdown block with public GitHub-proxy links for the release assets.

    The files are attached after the release is created (Windows by hand, APKs
    by the Android workflow), so the names come from the release convention
    rather than from the GitHub API. Android-only releases skip desktop files.
    """
    assets = ANDROID_ASSETS if android_only else DESKTOP_ASSETS + ANDROID_ASSETS
    lines = [
        "### Зеркала",
        "",
        "GitHub может быть медленным или недоступен из России. Те же файлы "
        "через публичные GitHub-прокси:",
        "",
        "| Файл | " + " | ".join(name for name, _ in MIRRORS) + " |",
        "| --- | " + " | ".join("---" for _ in MIRRORS) + " |",
    ]
    for label, pattern in assets:
        name = pattern.format(version=version)
        direct = f"{GITHUB_RELEASE_BASE}/{version.tag}/{name}"
        cells = [
            f"[{mirror_name}]({prefix}{direct})"
            for mirror_name, prefix in MIRRORS
        ]
        lines.append(f"| {label} | " + " | ".join(cells) + " |")
    lines += [
        "",
        "Зеркала — сторонние сервисы: если ссылка не открывается, скачайте "
        "файл со страницы релиза на GitHub.",
    ]
    return "\n".join(lines)


def next_version(part: str) -> Version:
    version = workspace_version()
    major, minor, patch = version.core
    if part == "major":
        return Version(major + 1, 0, 0)
    if part == "minor":
        return Version(major, minor + 1, 0)
    if part == "patch":
        return Version(major, minor, patch + 1)
    raise SystemExit(f"unknown part {part!r}")


def prerelease_version(channel: str, counter: int, base: str | None) -> Version:
    if channel not in CHANNELS:
        raise SystemExit(f"unknown channel {channel!r}; use alpha, beta or rc")
    if counter < 1:
        raise SystemExit("prerelease counter starts at 1")
    if base:
        core = parse_version(base).core
    else:
        core = workspace_version().core
    return Version(core[0], core[1], core[2], channel, counter)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="ProtoGrid version helper (see docs/versioning.md)"
    )
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("current", help="print the workspace version")
    sub.add_parser("show", help="print version, channel and release tag")

    bump = sub.add_parser("bump", help="print the next stable core version")
    bump.add_argument("part", choices=("major", "minor", "patch"))

    pre = sub.add_parser("prerelease", help="print X.Y.Z-CHANNEL.N")
    pre.add_argument("channel", choices=CHANNELS)
    pre.add_argument("counter", type=int)
    pre.add_argument("--base", help="core version to use (default: current)")

    set_cmd = sub.add_parser("set", help="write a version to every versioned file")
    set_cmd.add_argument("version")

    check_cmd = sub.add_parser("check", help="verify all versioned files")
    check_cmd.add_argument("--tag", help="also verify a release tag")

    notes = sub.add_parser("notes", help="print the CHANGELOG section for a version")
    notes.add_argument("version")
    notes.add_argument(
        "--mirrors",
        action="store_true",
        help="append public GitHub-proxy download links for the release assets",
    )
    notes.add_argument(
        "--android-only",
        action="store_true",
        help="with --mirrors: list only APKs (android-v* releases)",
    )

    mirrors = sub.add_parser(
        "mirrors", help="print public GitHub-proxy links for the release assets"
    )
    mirrors.add_argument("version")
    mirrors.add_argument(
        "--android-only",
        action="store_true",
        help="list only APKs (android-v* releases)",
    )

    args = parser.parse_args()

    if args.command == "current":
        print(workspace_version())
    elif args.command == "show":
        version = workspace_version()
        print(f"version: {version}")
        print(f"channel: {channel_of(version)}")
        print(f"tag: {version.tag}")
        print(f"prerelease: {'true' if version.prerelease else 'false'}")
        print(f"Windows numeric version: {version.numeric}")
    elif args.command == "bump":
        print(next_version(args.part))
    elif args.command == "prerelease":
        print(prerelease_version(args.channel, args.counter, args.base))
    elif args.command == "set":
        set_version(parse_version(args.version))
    elif args.command == "check":
        check(args.tag)
    elif args.command == "notes":
        version = parse_version(args.version, strict=False)
        changelog_notes(version)
        if args.mirrors:
            print()
            print(mirror_notes(version, android_only=args.android_only))
    elif args.command == "mirrors":
        version = parse_version(args.version, strict=False)
        print(mirror_notes(version, android_only=args.android_only))


if __name__ == "__main__":
    main()
