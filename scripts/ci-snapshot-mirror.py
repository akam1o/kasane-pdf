#!/usr/bin/env python3
"""A partial copy of the Ubuntu archive snapshot for the `cmyk-policy`
job (pr.yml), so that a later run can read it when snapshot.ubuntu.com
fails to answer.

    ci-snapshot-mirror.py build SNAPSHOT DIR [DEBS...]
        after the job installed its packages from the snapshot service:
        copy what apt read, the .debs of /var/cache/apt/archives and of
        each DEBS directory (scripts/ci-snapshot-apt.sh reads the copy)

`build` lays out, under DIR/SNAPSHOT, what apt fetched from the snapshot
service as that service has it: each suite's signed InRelease, the
package indexes apt downloaded (kept uncompressed, as InRelease lists
them), and every .deb at its pool path. A .deb is copied only when one
of those indexes lists its SHA-256 (at that entry's pool path); nothing
else is copied.

The copy is a transport, not a source of trust. apt, reading it through
`copy:`, checks each InRelease against the image's archive keyring, each
index against its InRelease, and each .deb against its index, as it
checks what it downloads; scripts/ci-reference-pins.py then checks the
pinned packages and their closure against the repository's pins. A copy
that is not complete or not what InRelease signs makes apt fail; the
job then reads the snapshot service, once. Only a run on main saves the
copy (actions/cache), after a run that read the service.

A file of the copy is never taken from the job's working tree or the
repository: only from apt's own lists and archives.
"""
import gzip
import hashlib
import lzma
import os
import re
import shutil
import sys

LISTS = "/var/lib/apt/lists"
ARCHIVES = "/var/cache/apt/archives"
SNAPSHOT_RE = re.compile(r"[0-9]{8}T[0-9]{6}Z")


def prefix(snapshot):
    return f"snapshot.ubuntu.com_ubuntu_{snapshot}_dists_"


def index_paths(names, snapshot):
    """{list file name: path under the snapshot} for the snapshot's
    InRelease files and package indexes among `names`."""
    out = {}
    pre = prefix(snapshot)
    for n in names:
        if not n.startswith(pre):
            continue
        rest = n[len(pre):]
        m = re.fullmatch(r"([a-z0-9-]+)_InRelease", rest)
        if m:
            out[n] = f"dists/{m.group(1)}/InRelease"
            continue
        m = re.fullmatch(r"([a-z0-9-]+)_([a-z0-9-]+)_binary-([a-z0-9]+)_Packages(\.gz|\.xz)?", rest)
        if m:
            out[n] = f"dists/{m.group(1)}/{m.group(2)}/binary-{m.group(3)}/Packages{m.group(4) or ''}"
    return out


def read_index(path):
    data = open(path, "rb").read()
    if path.endswith(".gz"):
        data = gzip.decompress(data)
    elif path.endswith(".xz"):
        data = lzma.decompress(data)
    return data.decode("utf-8", "replace")


def pool_entries(text):
    """{sha256: Filename} of a Packages index. By SHA-256 alone: apt's
    archive names carry the epoch (`1%3a2.0-1`), pool names do not."""
    out = {}
    for stanza in text.split("\n\n"):
        f = re.search(r"^Filename: (\S+)$", stanza, re.M)
        s = re.search(r"^SHA256: ([0-9a-f]{64})$", stanza, re.M)
        if f and s:
            out[s.group(1)] = f.group(1)
    return out


def sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def build(snapshot, out, archives=(ARCHIVES,), lists=LISTS):
    if not SNAPSHOT_RE.fullmatch(snapshot):
        print(f"snapshot-mirror: {snapshot!r} is not a snapshot id")
        return 1
    root = os.path.join(out, snapshot)
    shutil.rmtree(root, ignore_errors=True)
    idx = index_paths(sorted(os.listdir(lists)), snapshot)
    if not any(p.endswith("/InRelease") for p in idx.values()):
        print(f"snapshot-mirror: no InRelease of {snapshot} in {lists}")
        return 1
    pool = {}
    for name, rel in sorted(idx.items()):
        dest = os.path.join(root, rel)
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        shutil.copyfile(os.path.join(lists, name), dest)
        if "/Packages" in rel:
            pool.update(pool_entries(read_index(os.path.join(lists, name))))
    copied = set()
    skipped = 0
    for d in archives:
        for deb in sorted(os.listdir(d)):
            if not deb.endswith(".deb") or deb in copied:
                continue
            path = os.path.join(d, deb)
            rel = pool.get(sha(path))
            if rel is None:
                print(f"snapshot-mirror: {deb} is in no index of {snapshot} with its SHA-256: not copied")
                skipped += 1
                continue
            dest = os.path.join(root, rel)
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            shutil.copyfile(path, dest)
            copied.add(deb)
    print(f"snapshot-mirror: {snapshot}: {len(idx)} index files, {len(copied)} packages ({skipped} not copied)")
    return 0


def main(argv):
    if len(argv) < 4 or argv[1] != "build":
        sys.stderr.write(__doc__)
        return 2
    return build(argv[2], argv[3], (ARCHIVES, *argv[4:]))


if __name__ == "__main__":
    sys.exit(main(sys.argv))
