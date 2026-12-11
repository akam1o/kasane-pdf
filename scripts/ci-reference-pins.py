#!/usr/bin/env python3
"""The pinned reference of the `cmyk-policy` job (pr.yml): the packages
it installs, checked against compat/cmyk-policy-reference.json.

    ci-reference-pins.py install PINS     download every pinned package at its
                                          version, check each .deb's SHA-256 and
                                          every other .deb of the transaction
                                          against `closure`, then install them
    ci-reference-pins.py check PINS       the installed versions and `mutool -v`

A package whose version or SHA-256 differs from the pin, a dependency
.deb not in `closure` or with another SHA-256, a `closure` entry not
downloaded, a pin without a SHA-256, or a `mutool` of another version
fails (exit 1): the job never runs with another reference than the
pinned one. apt must read the archive at the pins' `apt_snapshot`
(APT::Snapshot, set by the workflow before this), or only the cached copy
of that snapshot (scripts/ci-snapshot-apt.sh: every index target a
trusted `copy:` of COPY/apt_snapshot/): otherwise it fails too.
"""
import glob
import hashlib
import json
import os
import re
import subprocess
import sys

ARCHIVES = "/var/cache/apt/archives"
# The cached copy of the snapshot (pr.yml, scripts/ci-snapshot-apt.sh).
COPY = "/var/cache/kasane-snapshot"


def load(path):
    with open(path) as fh:
        pins = json.load(fh)
    for p in pins["packages"]:
        if not re.fullmatch(r"[0-9a-f]{64}", p.get("sha256") or ""):
            sys.exit(f"pin {p['name']}: no SHA-256 (record it from a run's download)")
    return pins


def sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def deb_of(name, version):
    v = version.replace(":", "%3a")
    found = glob.glob(os.path.join(ARCHIVES, f"{name}_{v}_*.deb"))
    return found[0] if len(found) == 1 else None


def snapshot_in_force(want, run=subprocess.run):
    """apt reads the pinned moment of the archive: its configured snapshot
    (APT::Snapshot) is `want`, or every index it reads is a trusted
    (signed) one of the cached copy of `want` — nothing else."""
    r = run(["apt-config", "dump", "APT::Snapshot"], capture_output=True, text=True)
    m = re.search(r'APT::Snapshot "([^"]*)"', r.stdout or "")
    if m and m.group(1) == want:
        return True
    if not want or not re.fullmatch(r"[0-9]{8}T[0-9]{6}Z", want):
        return False
    r = run(["apt-get", "indextargets", "--format", "$(REPO_URI) $(TRUSTED)"], capture_output=True, text=True)
    rows = {l.strip() for l in (r.stdout or "").splitlines() if l.strip()}
    return r.returncode == 0 and rows == {f"copy:{COPY}/{want}/ yes"}


def install(pins_path):
    with open(pins_path) as fh:
        pins = json.load(fh)
    if not snapshot_in_force(pins.get("apt_snapshot")):
        print(f"PIN MISMATCH: apt does not read the snapshot {pins.get('apt_snapshot')} (APT::Snapshot or its cached copy)")
        return 1
    # A pin without a version (only while it is being recorded) takes the
    # archive's: the run prints it and fails.
    want = [f"{p['name']}={p['version']}" if p.get("version") else p["name"] for p in pins["packages"]]
    subprocess.run(["apt-get", "install", "-y", "--no-install-recommends", "--download-only", *want], check=True)
    bad = []
    for p in pins["packages"]:
        version = p.get("version")
        if not version:
            found = sorted(glob.glob(os.path.join(ARCHIVES, f"{p['name']}_*.deb")))
            deb = found[0] if len(found) == 1 else None
            version = os.path.basename(deb).split("_")[1].replace("%3a", ":") if deb else None
        else:
            deb = deb_of(p["name"], version)
        got = sha(deb) if deb else None
        print(f"pin: {p['name']} {version} {got}")
        if got is None or got != p.get("sha256"):
            bad.append(f"{p['name']} {version}: SHA-256 {got}, pinned {p.get('version')} {p.get('sha256')}")
    pinned = {os.path.basename(deb_of(p["name"], p["version"]) or "") for p in pins["packages"] if p.get("version")}
    closure = pins.get("closure") or {}
    got_closure = {}
    for deb in sorted(glob.glob(os.path.join(ARCHIVES, "*.deb"))):
        name = os.path.basename(deb)
        if name in pinned:
            continue
        got_closure[name] = sha(deb)
        print(f"closure: {name} {got_closure[name]}")
    for name in sorted(set(got_closure) | set(closure)):
        if got_closure.get(name) != closure.get(name):
            bad.append(f"closure {name}: SHA-256 {got_closure.get(name)}, pinned {closure.get(name)}")
    if bad:
        for b in bad:
            print("PIN MISMATCH:", b)
        return 1
    subprocess.run(["apt-get", "install", "-y", "--no-install-recommends", *want], check=True)
    return check(pins_path)


def check(pins_path):
    pins = load(pins_path)
    bad = []
    for p in pins["packages"]:
        r = subprocess.run(["dpkg-query", "-W", "-f=${Version}", p["name"]], capture_output=True, text=True)
        if r.returncode != 0 or r.stdout.strip() != p["version"]:
            bad.append(f"{p['name']}: installed {r.stdout.strip() or 'none'}, pinned {p['version']}")
    r = subprocess.run(["mutool", "-v"], capture_output=True, text=True)
    m = re.search(r"mutool version (\S+)", (r.stdout or "") + (r.stderr or ""))
    if not m or m.group(1) != pins["mutool_version"]:
        bad.append(f"mutool version {m.group(1) if m else 'unknown'}, pinned {pins['mutool_version']}")
    for b in bad:
        print("PIN MISMATCH:", b)
    if not bad:
        print(f"reference pinned: mutool {pins['mutool_version']}, image {pins['image']}")
    return 1 if bad else 0


def main(argv):
    if len(argv) != 3 or argv[1] not in ("install", "check"):
        sys.stderr.write(__doc__)
        return 2
    return install(argv[2]) if argv[1] == "install" else check(argv[2])


if __name__ == "__main__":
    sys.exit(main(sys.argv))
