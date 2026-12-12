#!/usr/bin/env python3
"""Install Ubuntu packages on a GitHub runner from the Ubuntu archive
only (nightly.yml).

    sudo python3 scripts/ci-apt-install.py PACKAGE...

The runner's APT configuration lists other repositories besides the
Ubuntu archive (packages.microsoft.com, for instance). The jobs need
none of them, but `apt-get update` fails when any of them does. Here,
apt reads only the deb822 stanzas of /etc/apt/sources.list.d/*.sources
that are signed with the Ubuntu archive key (`Signed-By:` KEYRING), each
copied unchanged — its URIs (a mirror list included), suites, components
and key — into a directory of its own, with its own index directory: the
other repositories' indexes, fresh or old, are never read. Every index
of those stanzas must be fetched and verified (APT::Update::Error-Mode
any, the usual signature checks), and every PACKAGE must end up
installed (dpkg status `ii`); otherwise the step fails. One-line entries
(/etc/apt/sources.list, *.list) are not read; they are listed in the log.
"""
import glob
import os
import re
import subprocess
import sys
import tempfile

KEYRING = "/usr/share/keyrings/ubuntu-archive-keyring.gpg"
SOURCES = "/etc/apt/sources.list.d"
ONE_LINE = ("/etc/apt/sources.list", "/etc/apt/sources.list.d/*.list")


def stanzas(text):
    """The deb822 stanzas of `text`, each a list of lines (comments out)."""
    out, cur = [], []
    for line in text.splitlines():
        if line.startswith("#"):
            continue
        if line.strip():
            cur.append(line)
        elif cur:
            out.append(cur)
            cur = []
    if cur:
        out.append(cur)
    return out


def field(stanza, name):
    """The value of `name` (continuation lines joined), or None."""
    value, current = None, None
    for line in stanza:
        if line[:1] in (" ", "\t"):
            if current == name.lower() and value is not None:
                value += " " + line.strip()
            continue
        m = re.match(r"([A-Za-z0-9-]+):(.*)$", line)
        if m:
            current = m.group(1).lower()
            if current == name.lower():
                value = m.group(2).strip()
    return value


def ubuntu_stanzas(paths, read=lambda p: open(p).read()):
    """(kept, dropped): the stanzas signed with KEYRING, as written, and a
    description of every other one."""
    kept, dropped = [], []
    for p in sorted(paths):
        for s in stanzas(read(p)):
            enabled = (field(s, "Enabled") or "yes").lower() != "no"
            if enabled and field(s, "Signed-By") == KEYRING and "deb" in (field(s, "Types") or "").split():
                kept.append("\n".join(s))
            else:
                dropped.append(f"{os.path.basename(p)}: {field(s, 'URIs')} (Signed-By {field(s, 'Signed-By')})")
    return kept, dropped


def sandbox_user():
    """The uid of apt's sandbox user `_apt`, if there is one."""
    try:
        import pwd
        return pwd.getpwnam("_apt").pw_uid
    except (ImportError, KeyError):
        return None


def options(d):
    """apt options that read only the stanzas in `d`, with indexes in `d`."""
    return [
        "-o", f"Dir::Etc::SourceList={d}/none.list",
        "-o", f"Dir::Etc::SourceParts={d}/sources.list.d",
        "-o", f"Dir::State::Lists={d}/lists",
        "-o", "Dir::Cache::pkgcache=",
        "-o", "Dir::Cache::srcpkgcache=",
    ]


def install(packages, run=subprocess.run, paths=None, read=lambda p: open(p).read(), workdir=None,
            one_line=None):
    paths = glob.glob(os.path.join(SOURCES, "*.sources")) if paths is None else paths
    if one_line is None:
        one_line = [p for pattern in ONE_LINE for p in glob.glob(pattern)]
    kept, dropped = ubuntu_stanzas(paths, read)
    for d in dropped:
        print(f"ci-apt-install: not read: {d}")
    for p in one_line:
        if any(l.strip() and not l.lstrip().startswith("#") for l in read(p).splitlines()):
            print(f"ci-apt-install: not read (one-line format): {p}")
    if not kept:
        print(f"ci-apt-install: no source signed with {KEYRING} in {SOURCES}")
        return 1
    d = workdir or tempfile.mkdtemp(prefix="kasane-apt-")
    os.makedirs(f"{d}/sources.list.d", exist_ok=True)
    os.makedirs(f"{d}/lists/partial", exist_ok=True)
    # As /var/lib/apt/lists: apt's download methods run as its sandbox
    # user, which must read the directory and write `partial`.
    for p in (d, f"{d}/sources.list.d", f"{d}/lists"):
        os.chmod(p, 0o755)
    sandbox = sandbox_user()
    # Only root (the step runs under sudo) can hand the directory over.
    if sandbox is not None and os.geteuid() == 0:
        os.chown(f"{d}/lists/partial", sandbox, 0)
        os.chmod(f"{d}/lists/partial", 0o700)
    open(f"{d}/none.list", "w").close()
    with open(f"{d}/sources.list.d/ubuntu.sources", "w") as f:
        f.write("\n\n".join(kept) + "\n")
    opts = options(d)
    print(f"ci-apt-install: reading {len(kept)} Ubuntu archive stanza(s)")
    r = run(["apt-get", "update", "-o", "APT::Update::Error-Mode=any", "-o", "Acquire::Retries=3", *opts])
    if r.returncode != 0:
        print("ci-apt-install: apt-get update failed")
        return 1
    # Every index those stanzas name was fetched (and verified).
    t = run(["apt-get", "indextargets", *opts, "--format", "$(FILENAME)"], capture_output=True, text=True)
    # (a failed listing fails too, below)
    files = [l for l in (t.stdout or "").splitlines() if l.strip()]
    missing = [f for f in files if not os.path.exists(f)]
    if t.returncode != 0 or not files or missing:
        print(f"ci-apt-install: indexes not fetched: {missing or 'none listed'}")
        return 1
    r = run(["apt-get", "install", "-y", "--no-install-recommends", "-o", "Acquire::Retries=3", *opts, *packages])
    if r.returncode != 0:
        print("ci-apt-install: apt-get install failed")
        return 1
    q = run(["dpkg-query", "-W", "-f", "${Package} ${db:Status-Abbrev} ${Version} ${Architecture}\n", *packages],
            capture_output=True, text=True)
    got = {}
    for line in (q.stdout or "").splitlines():
        parts = line.split()
        if len(parts) >= 4:
            got[parts[0]] = parts
    bad = [p for p in packages if p not in got or got[p][1] != "ii"]
    for p in packages:
        if p in got:
            print(f"ci-apt-install: {' '.join(got[p])}")
    if bad:
        print(f"ci-apt-install: not installed: {' '.join(bad)}")
        return 1
    return 0


def main(argv):
    if len(argv) < 2 or argv[1].startswith("-"):
        sys.stderr.write(__doc__)
        return 2
    return install(argv[1:])


if __name__ == "__main__":
    sys.exit(main(sys.argv))
