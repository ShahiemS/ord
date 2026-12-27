"""Plan, prepare and sign an Ord release. Only the workflow publishes it."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

STABLE = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
TARGETS = {
    "x86_64-unknown-linux-musl": "ubuntu-24.04",
    "aarch64-unknown-linux-musl": "ubuntu-24.04-arm",
    "x86_64-apple-darwin": "macos-15-intel",
    "aarch64-apple-darwin": "macos-15",
}
PACKAGE = r'(?m)(^\[package\]\nname = "ord-hosting-test"\nversion = ")([^"]+)(")'
LOCK = PACKAGE.replace(r'\[package\]', r'\[\[package\]\]')


def current():
    match = re.search(PACKAGE, Path("Cargo.toml").read_text())
    if not match or not STABLE.fullmatch(match[2]):
        raise ValueError("Expected a stable Ord version in Cargo.toml")
    return match[2]


def next_version(version, tags, bump):
    versions = [tuple(map(int, version.split(".")))]
    for tag in tags:
        match = STABLE.fullmatch(tag.removeprefix("v"))
        if match:
            versions.append(tuple(map(int, match.groups())))
    parts = list(max(versions))
    index = ["major", "minor", "patch"].index(bump)
    parts[index] += 1
    parts[index + 1:] = [0] * (2 - index)
    return ".".join(map(str, parts))


def targets_for(profile):
    if profile == "fast":
        return ["x86_64-unknown-linux-musl"]
    if profile == "full":
        return list(TARGETS)
    raise ValueError(f"Unknown release profile: {profile}")


def dependency_key(lock):
    # A release only bumps Ord's own version. Keep dependency versions and checksums.
    normalized, count = re.subn(LOCK, r'\g<1>workspace\g<3>', lock)
    if count != 1:
        raise ValueError("Expected one Ord package in Cargo.lock")
    return hashlib.sha256(normalized.encode()).hexdigest()


def plan(bump, profile):
    tags = subprocess.check_output(["git", "tag", "--list"], text=True).splitlines()
    version = next_version(current(), tags, bump)
    jobs = [{"target": t, "os": TARGETS[t]} for t in targets_for(profile)]
    print(f"version={version}")
    print("matrix=" + json.dumps({"include": jobs}))
    print("dependencies=" + dependency_key(Path("Cargo.lock").read_text()))


def prepare(version):
    old = current()
    if not STABLE.fullmatch(version) or tuple(map(int, version.split("."))) <= tuple(map(int, old.split("."))):
        raise ValueError("Release version must increase")
    changes = {}
    for path, pattern in [(Path("Cargo.toml"), PACKAGE), (Path("Cargo.lock"), LOCK)]:
        text = path.read_text()
        matches = list(re.finditer(pattern, text))
        if len(matches) != 1 or matches[0][2] != old:
            raise ValueError(f"Unexpected package version in {path}")
        match = matches[0]
        changes[path] = text[:match.start(2)] + version + text[match.end(2):]
    for path, text in changes.items():
        path.write_text(text)


def package(version, profile):
    if version != current():
        raise ValueError("Wrong source version")
    dist = Path("dist")
    targets = targets_for(profile)
    if {p.name for p in dist.iterdir()} != {"ord-" + t for t in targets}:
        raise ValueError("Missing or unexpected platform binaries")
    key = os.environ.pop("ORD_RELEASE_PRIVATE_KEY")
    source = os.environ["ORD_RELEASE_FROM"]
    if not key.strip() or not source.strip():
        raise ValueError("Signing key and supported source versions are required")
    with tempfile.TemporaryDirectory() as tmp:
        secret = Path(tmp) / "key"
        secret.write_text(key + "\n")
        for target in targets:
            binary = dist / ("ord-" + target)
            if binary.is_symlink() or not 0 < binary.stat().st_size <= 268435456:
                raise ValueError(f"Invalid file for {target}")
            manifest = {
                "protocol": 1, "version": version, "target": target, "from": source,
                "min_mysql_major": 8, "min_mariadb": "10.6.0",
                "min_os_major": 13 if "apple" in target else (4 if target.startswith("x86_64") else 5),
                "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
            }
            data, sig = binary.with_suffix(".json"), binary.with_suffix(".sig")
            data.write_text(json.dumps(manifest, sort_keys=True) + "\n")
            openssl = ["openssl", "dgst", "-sha256"]
            subprocess.run(openssl + ["-sign", secret, "-out", sig, data], check=True)
            subprocess.run(openssl + ["-verify", "release-public.pem", "-signature", sig, data], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["plan", "prepare", "package"])
    parser.add_argument("value")
    parser.add_argument("--profile", choices=["fast", "full"], default="full")
    args = parser.parse_args()
    if args.command == "plan":
        plan(args.value, args.profile)
    elif args.command == "prepare":
        prepare(args.value)
    else:
        package(args.value, args.profile)
