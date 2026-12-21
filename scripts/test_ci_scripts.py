#!/usr/bin/env python3
"""Tests of the CI's own decisions (pr.yml compat-smoke):

  * scripts/ci-gate.py — the gate passes only when every job succeeded,
    a full-gate job skipped on a pull request aside;
  * scripts/check-workflows.py — each weakening of the gate it is meant
    to catch is caught, and the committed workflows pass;
  * scripts/release-check.py — only a successful full gate on the
    exact commit (and, when required, its nightly) lets it be released;
  * fuzz/ci-run-sharded.sh — a failing, killed or missing shard fails
    the run, the seeds are all dealt (file names with spaces included),
    and bad arguments, no seeds or an empty shard are refused.

    python3 scripts/test_ci_scripts.py
"""
import contextlib
import importlib.util
import io
import json
import sys
import os
import subprocess
import tempfile
import types
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, ROOT / file)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


gate = load("ci_gate", "scripts/ci-gate.py")
cw = load("check_workflows", "scripts/check-workflows.py")
PR = ROOT / ".github/workflows/pr.yml"
GUARD = ROOT / ".github/workflows/pr-guard.yml"
OTHERS = [p for p in sorted((ROOT / ".github/workflows").glob("*.yml")) if p not in (PR, GUARD)]


class E2Fetch(unittest.TestCase):
    """scripts/courier-reference/setup-e2.py fetch: a transient failure of
    the archive snapshot is asked again (a few times, waiting); anything
    else, or the last failure, fails the setup; what is fetched is still
    checked against the lock."""

    @classmethod
    def setUpClass(cls):
        sys.path.insert(0, str(ROOT / "scripts" / "courier-reference"))
        cls.e2 = load("setup_e2", "scripts/courier-reference/setup-e2.py")

    def opener(self, outcomes):
        import email.message
        import urllib.error

        calls = []

        def urlopen(req, timeout):
            calls.append(req.full_url)
            o = outcomes.pop(0)
            if isinstance(o, int):
                h = email.message.Message()
                if o == 503:
                    h["Retry-After"] = "7"
                raise urllib.error.HTTPError(req.full_url, o, "x", h, None)
            if isinstance(o, Exception):
                raise o
            return contextlib.nullcontext(io.BytesIO(o))

        return urlopen, calls

    def test_transient_failures_are_asked_again(self):
        import urllib.error

        urlopen, calls = self.opener([503, 502, urllib.error.URLError("reset"), b"deb"])
        waits = []
        self.assertEqual(self.e2.fetch("https://x/a.deb", sleep=waits.append, urlopen=urlopen), b"deb")
        self.assertEqual(len(calls), 4)
        self.assertEqual(waits, [7, 4, 8])  # Retry-After, then 2**(i+1)

    def test_dropped_timed_out_and_cut_short_connections_are_asked_again(self):
        import http.client
        import ssl

        urlopen, calls = self.opener(
            [http.client.IncompleteRead(b"x"), TimeoutError(), ssl.SSLEOFError(), b"deb"]
        )
        waits = []
        self.assertEqual(self.e2.fetch("https://x/a.deb", sleep=waits.append, urlopen=urlopen), b"deb")
        self.assertEqual(waits, [2, 4, 8])

    def test_retry_after_is_capped(self):
        import email.message
        import urllib.error

        def urlopen(req, timeout, n=[0]):
            n[0] += 1
            if n[0] == 1:
                h = email.message.Message()
                h["Retry-After"] = "600"
                raise urllib.error.HTTPError(req.full_url, 503, "x", h, None)
            return contextlib.nullcontext(io.BytesIO(b"deb"))

        waits = []
        self.assertEqual(self.e2.fetch("https://x/a.deb", sleep=waits.append, urlopen=urlopen), b"deb")
        self.assertEqual(waits, [60])

    def test_other_errors_and_the_last_failure_raise(self):
        import urllib.error

        urlopen, calls = self.opener([404])
        with self.assertRaises(urllib.error.HTTPError):
            self.e2.fetch("https://x/a.deb", sleep=lambda s: None, urlopen=urlopen)
        self.assertEqual(len(calls), 1)
        urlopen, calls = self.opener([503] * 5)
        with self.assertRaises(urllib.error.HTTPError):
            self.e2.fetch("https://x/a.deb", sleep=lambda s: None, urlopen=urlopen)
        self.assertEqual(len(calls), 5)
        urlopen, calls = self.opener([urllib.error.URLError("reset")] * 5)
        with self.assertRaises(urllib.error.URLError):
            self.e2.fetch("https://x/a.deb", sleep=lambda s: None, urlopen=urlopen)
        self.assertEqual(len(calls), 5)

    def test_what_is_fetched_is_checked_against_the_lock(self):
        lock = {"snapshot": "https://x"}
        p = {"path": "pool/a.deb", "sha256": "0" * 64}
        orig = self.e2.fetch
        self.e2.fetch = lambda url, deadline=None: b"not the package"
        try:
            with self.assertRaises(SystemExit) as e:
                self.e2.package(p, lock, None)
            self.assertIn("is not the lock's", str(e.exception))
        finally:
            self.e2.fetch = orig

    def test_the_cache_is_checked_against_the_lock(self):
        """A cached package is used only when it is the lock's; one that is
        not is discarded and downloaded again (and a download that is not
        the lock's is never cached); with nothing to download, it fails."""
        import hashlib
        import tempfile
        import urllib.error

        good = self.deb()
        lock = {"snapshot": "https://x"}
        p = {"path": "pool/a.deb", "sha256": hashlib.sha256(good).hexdigest()}
        orig = self.e2.fetch
        fetched = []
        try:
            with tempfile.TemporaryDirectory() as cache:
                path = os.path.join(cache, "a.deb")
                # A hit: no download.
                open(path, "wb").write(good)
                self.e2.fetch = lambda url, deadline=None: fetched.append(url) or good
                self.assertIn("x/y", self.e2.package(p, lock, cache))
                self.assertEqual(fetched, [])
                # Damaged, truncated, missing: downloaded, checked, cached.
                for bad in (good[:-1] + b"\0", good[:10], None):
                    if bad is None:
                        os.remove(path)
                    else:
                        open(path, "wb").write(bad)
                    self.assertIn("x/y", self.e2.package(p, lock, cache))
                    self.assertEqual(open(path, "rb").read(), good)
                self.assertEqual(len(fetched), 3)
                # Damaged and the download is not the lock's either: exit 1,
                # nothing cached.
                open(path, "wb").write(b"junk")
                self.e2.fetch = lambda url, deadline=None: b"also junk"
                with self.assertRaises(SystemExit):
                    self.e2.package(p, lock, cache)
                self.assertFalse(os.path.exists(path))
                # Damaged and the snapshot unreachable: the error, not the file.
                open(path, "wb").write(b"junk")

                def down(url, deadline=None):
                    raise urllib.error.URLError("down")
                self.e2.fetch = down
                with self.assertRaises(urllib.error.URLError):
                    self.e2.package(p, lock, cache)
        finally:
            self.e2.fetch = orig

    def deb(self):
        """A minimal .deb (ar: debian-binary, control.tar.gz, data.tar.gz
        holding x/y) that e2lib.deb_members reads."""
        import tarfile

        def tgz(members):
            b = io.BytesIO()
            with tarfile.open(fileobj=b, mode="w:gz") as t:
                for name, body in members:
                    i = tarfile.TarInfo(name)
                    i.size = len(body)
                    t.addfile(i, io.BytesIO(body))
            return b.getvalue()

        def ar(members):
            out = b"!<arch>\n"
            for name, body in members:
                out += f"{name:<16}{0:<12}{0:<6}{0:<6}{100644:<8}{len(body):<10}`\n".encode() + body
                if len(body) % 2:
                    out += b"\n"
            return out

        return ar([("debian-binary", b"2.0\n"), ("control.tar.gz", tgz([("./control", b"x")])),
                   ("data.tar.gz", tgz([("./x/y", b"z")]))])

    def test_downloads_stop_at_the_deadline(self):
        urlopen, calls = self.opener([503, 503, b"deb"])
        t = [0.0]

        def sleep(s):
            t[0] += s
        with self.assertRaises(SystemExit) as e:
            self.e2.fetch("https://x/a.deb", sleep=sleep, urlopen=urlopen, deadline=10.0, clock=lambda: t[0])
        self.assertIn("longer than", str(e.exception))
        self.assertEqual(len(calls), 2)  # 503 (wait 7), 503 (wait 4): past 10 s, no third request
        # No request may run past the deadline either.
        timeouts = []

        def urlopen(req, timeout):
            timeouts.append(timeout)
            return contextlib.nullcontext(io.BytesIO(b"deb"))
        self.e2.fetch("https://x/a.deb", urlopen=urlopen, deadline=1000.0, clock=lambda: 900.0)
        self.e2.fetch("https://x/a.deb", urlopen=urlopen)
        self.assertEqual(timeouts, [100.0, 300])


class SnapshotCopy(unittest.TestCase):
    """The cmyk-policy job's copy of the archive snapshot
    (scripts/ci-snapshot-mirror.py, ci-snapshot-apt.sh) and the pins'
    check that apt reads the snapshot (scripts/ci-reference-pins.py)."""

    SNAP = "20261130T000000Z"

    @classmethod
    def setUpClass(cls):
        cls.mirror = load("snapshot_mirror", "scripts/ci-snapshot-mirror.py")
        cls.pins = load("reference_pins", "scripts/ci-reference-pins.py")

    def tree(self, tmp):
        """apt's lists and archives after a run that read the snapshot."""
        import hashlib

        lists, debs = os.path.join(tmp, "lists"), os.path.join(tmp, "archives")
        os.makedirs(lists)
        os.makedirs(debs)
        pre = f"snapshot.ubuntu.com_ubuntu_{self.SNAP}_dists_"
        good = b"a package"
        packages = (f"Package: a\nFilename: pool/main/a/a/a_2.0-1_amd64.deb\n"
                    f"SHA256: {hashlib.sha256(good).hexdigest()}\n\n")
        files = {pre + "resolute_InRelease": b"signed",
                 pre + "resolute_main_binary-amd64_Packages": packages.encode(),
                 # Not the snapshot's: never copied.
                 "archive.ubuntu.com_ubuntu_dists_resolute_InRelease": b"current",
                 "lock": b""}
        for n, b in files.items():
            open(os.path.join(lists, n), "wb").write(b)
        # The archive name carries the epoch; the pool name does not.
        open(os.path.join(debs, "a_1%3a2.0-1_amd64.deb"), "wb").write(good)
        open(os.path.join(debs, "b_1.0_amd64.deb"), "wb").write(b"in no index")
        return lists, debs

    def pins_of(self, closure=None):
        import hashlib
        return {"apt_snapshot": self.SNAP,
                "packages": [{"name": "a", "version": "1:2.0-1",
                              "sha256": hashlib.sha256(b"a package").hexdigest()}],
                "closure": closure or {}}

    def inrelease(self, body=b"signed"):
        import hashlib
        return f"{hashlib.sha256(body).hexdigest()}  dists/resolute/InRelease\n"

    def test_the_copy_is_written_only_when_it_can_serve_the_job(self):
        import hashlib
        with tempfile.TemporaryDirectory() as tmp:
            lists, debs = self.tree(tmp)
            out = os.path.join(tmp, "copy")
            root = os.path.join(out, self.SNAP)

            def build(pins, inrelease):
                with contextlib.redirect_stdout(io.StringIO()) as o:
                    rc = self.mirror.build(self.SNAP, out, (debs,), lists=lists, pins=pins, inrelease=inrelease)
                return rc, o.getvalue()
            self.assertEqual(build(self.pins_of(), self.inrelease())[0], 0)
            self.assertTrue(os.path.isdir(root))
            for pins, inrelease, why in [
                # Another InRelease than the snapshot's recorded one.
                (self.pins_of(), self.inrelease(b"another date"), "recorded"),
                # An InRelease recorded but not in the copy.
                (self.pins_of(), self.inrelease() + self.inrelease().replace("resolute/", "resolute-updates/"), "recorded"),
                # A closure .deb the copy lacks (b's SHA-256 is in no index).
                (self.pins_of({"b_1.0_amd64.deb": hashlib.sha256(b"in no index").hexdigest()}),
                 self.inrelease(), "b_1.0_amd64.deb: pinned, not in the copy"),
            ]:
                rc, out_text = build(pins, inrelease)
                self.assertEqual(rc, 1, why)
                self.assertIn(why, out_text)
                self.assertFalse(os.path.exists(root), why)
            # The command line takes the pins and the recorded InRelease files.
            pins_path, inrel_path = os.path.join(tmp, "pins.json"), os.path.join(tmp, "inrel")
            open(pins_path, "w").write(json.dumps(self.pins_of()))
            open(inrel_path, "w").write("")
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(self.mirror.main(["m", "build", pins_path, inrel_path, out]), 1)
                self.assertEqual(self.mirror.main(["m", "build", "20261130T000000Z", out]), 2)

    def test_the_repository_records_the_snapshots_inrelease_files(self):
        text = (ROOT / "compat/cmyk-policy-snapshot-inrelease.sha256").read_text()
        rows = [l.split("  ") for l in text.splitlines()]
        self.assertEqual(sorted(r[1] for r in rows),
                         sorted(f"dists/{s}/InRelease" for s in
                          ("resolute", "resolute-backports", "resolute-security", "resolute-updates")))
        import re
        self.assertTrue(all(re.fullmatch(r"[0-9a-f]{64}", r[0]) for r in rows))

    def test_the_job_keeps_the_debs_and_checks_the_copy(self):
        text = (ROOT / "scripts/ci-snapshot-apt.sh").read_text()
        # The image's docker-clean deletes the .debs the copy is built from.
        self.assertLess(text.index("rm -f /etc/apt/apt.conf.d/docker-clean"), text.index("apt-get"))
        warm = text[text.index("warm() {"):text.index("unwarm() {")]
        self.assertIn('sha256sum --check --strict --quiet "$inrelease"', warm)
        self.assertLess(warm.index("sha256sum"), warm.index("apt-get"))
        self.assertIn("--download-only $want", warm)
        # Exactly the pinned and closure .debs, or the service is read.
        self.assertLess(warm.index('rm -f "$archives"/*.deb'), warm.index("--download-only $want"))
        self.assertIn("if got != want:", warm)
        self.assertNotIn("APT::Snapshot", warm)
        stage = text[text.index("stage() {"):text.index("if warm; then")]
        # What a warm run installs into the image as it was: not the
        # versions of the current archive the cold run installed first.
        self.assertLess(text.index("cp /var/lib/dpkg/status /tmp/kasane-dpkg-status-image"), text.index("apt-get"))
        self.assertIn("-o Dir::State::status=/tmp/kasane-dpkg-status-image ca-certificates $base", stage)
        self.assertNotIn("apt-get download", text)
        self.assertGreater(stage.index('touch "$copy.staging/complete"'), stage.index('cp "$archives"/*.deb'))

    def test_the_copy_holds_only_what_the_snapshot_indexes_list(self):
        with tempfile.TemporaryDirectory() as tmp:
            lists, debs = self.tree(tmp)
            out = os.path.join(tmp, "copy")
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(self.mirror.build(self.SNAP, out, (debs,), lists=lists), 0)
            got = sorted(os.path.relpath(os.path.join(d, f), out) for d, _, fs in os.walk(out) for f in fs)
            self.assertEqual(got, [f"{self.SNAP}/dists/resolute/InRelease",
                                   f"{self.SNAP}/dists/resolute/main/binary-amd64/Packages",
                                   f"{self.SNAP}/pool/main/a/a/a_2.0-1_amd64.deb"])
            # No InRelease of that snapshot: nothing to copy, an error.
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(self.mirror.build("20991231T000000Z", out, (debs,), lists=lists), 1)
                self.assertEqual(self.mirror.build("../x", out, (debs,), lists=lists), 1)

    def runner(self, snapshot, targets, rc=0):
        def run(argv, **kw):
            if argv[0] == "apt-config":
                out = f'APT::Snapshot "{snapshot}";\n' if snapshot else ""
                return types.SimpleNamespace(returncode=0, stdout=out)
            return types.SimpleNamespace(returncode=rc, stdout="".join(t + "\n" for t in targets))
        return run

    def test_apt_reads_the_snapshot_or_only_its_trusted_copy(self):
        f, copy = self.pins.snapshot_in_force, f"copy:{self.pins.COPY}/{self.SNAP}/"
        self.assertTrue(f(self.SNAP, run=self.runner(self.SNAP, [])))
        self.assertTrue(f(self.SNAP, run=self.runner(None, [f"{copy} yes"] * 3)))
        for snapshot, targets, rc in [
            ("20261201T000000Z", [], 0),                            # another snapshot
            (None, [], 0),                                          # nothing read
            (None, [f"{copy} no"], 0),                              # unsigned
            (None, [f"{copy} yes", "http://archive.ubuntu.com/ubuntu/ yes"], 0),  # the live archive too
            (None, [f"copy:{self.pins.COPY}/20261201T000000Z/ yes"], 0),           # another snapshot's copy
            (None, [f"copy:/tmp/x/{self.SNAP}/ yes"], 0),           # a copy elsewhere
            (None, [f"{copy} yes"], 100),                           # apt failed
        ]:
            self.assertFalse(f(self.SNAP, run=self.runner(snapshot, targets, rc)), (snapshot, targets, rc))
        self.assertFalse(f("", run=self.runner(None, [])))

    def test_the_workflow_restores_and_saves_one_copy(self):
        job = yaml.safe_load(PR.read_text())["jobs"]["cmyk-policy"]
        steps = job["steps"]
        uses = [st.get("uses", "") for st in steps]
        restore = next(st for st in steps if st.get("uses", "").startswith("actions/cache/restore@"))
        save = next(st for st in steps if st.get("uses", "").startswith("actions/cache/save@"))
        self.assertEqual(restore["with"]["key"], save["with"]["key"])
        self.assertNotIn("restore-keys", restore["with"])
        self.assertEqual(save["if"], "success() && github.ref == 'refs/heads/main'")
        copy = next(st for st in steps if st.get("id") == "copy")
        self.assertEqual(copy["if"], "steps.base.outputs.path == 'service'")
        # A copy not written leaves nothing to save.
        self.assertGreater(copy["run"].index("rm -rf /var/cache/kasane-snapshot\n"), copy["run"].index("else"))
        # Only from a complete staging of the base step's packages.
        self.assertLess(copy["run"].index("kasane-snapshot.staging/complete"), copy["run"].index("ci-snapshot-mirror.py"))
        self.assertIn("compat/cmyk-policy-snapshot-inrelease.sha256", restore["with"]["key"])
        runs = [st.get("run", "") for st in steps]
        # The copy is read before the pins, and the pins are checked whatever the source.
        i_base = next(i for i, r in enumerate(runs) if "ci-snapshot-apt.sh" in r)
        i_pins = next(i for i, r in enumerate(runs) if "ci-reference-pins.py install" in r)
        self.assertLess(uses.index(restore["uses"]), i_base)
        self.assertLess(i_base, i_pins)
        self.assertNotIn("if", steps[i_pins])


class AptInstall(unittest.TestCase):
    """scripts/ci-apt-install.py: the Ubuntu archive's stanzas only, and
    every failure fails (apt is replaced by a recording stand-in)."""

    @classmethod
    def setUpClass(cls):
        cls.m = load("apt_install", "scripts/ci-apt-install.py")

    SOURCES = {
        "ubuntu.sources": (
            "## comment\n"
            "Types: deb\n"
            "URIs: mirror+file:/etc/apt/apt-mirrors.txt\n"
            "Suites: resolute resolute-updates\n"
            "  resolute-backports\n"
            "Components: main universe restricted multiverse\n"
            "Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n"
            "\n"
            "Types: deb\n"
            "URIs: http://security.ubuntu.com/ubuntu/ http://other.example/ubuntu/\n"
            "Suites: resolute-security\n"
            "Components: main universe\n"
            "Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n"
            "\n"
            "Types: deb-src\n"
            "URIs: http://archive.ubuntu.com/ubuntu/\n"
            "Suites: resolute\n"
            "Components: main\n"
            "Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n"
            "\n"
            "Enabled: no\n"
            "Types: deb\n"
            "URIs: http://archive.ubuntu.com/ubuntu/\n"
            "Suites: resolute-proposed\n"
            "Components: main\n"
            "Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n"
        ),
        "sources.list": "# deb http://archive.ubuntu.com/ubuntu resolute main\n",
        "extra.list": "deb http://example.invalid/ubuntu resolute main\n",
        "microsoft-prod.sources": (
            "Types: deb\n"
            "URIs: https://packages.microsoft.com/ubuntu/26.04/prod\n"
            "Suites: resolute\n"
            "Components: main\n"
            "Signed-By: /usr/share/keyrings/microsoft-prod.gpg\n"
        ),
    }

    def read(self, p):
        return self.SOURCES[os.path.basename(p)]

    def test_only_the_archive_stanzas_are_kept_as_written(self):
        kept, dropped = self.m.ubuntu_stanzas([p for p in self.SOURCES if p.endswith(".sources")], self.read)
        self.assertEqual(len(kept), 2)
        self.assertIn("URIs: mirror+file:/etc/apt/apt-mirrors.txt", kept[0])
        self.assertIn("  resolute-backports", kept[0])
        self.assertIn("URIs: http://security.ubuntu.com/ubuntu/ http://other.example/ubuntu/", kept[1])
        self.assertTrue(all("Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg" in k for k in kept))
        self.assertFalse(any("microsoft" in k or "deb-src" in k or "proposed" in k for k in kept))
        self.assertEqual(len(dropped), 3)
        self.assertEqual(self.m.field(kept[0].splitlines(), "Suites"),
                         "resolute resolute-updates resolute-backports")

    def runner(self, update=0, targets=None, install=0, status=None, calls=None, listing=0):
        def run(argv, **kw):
            calls.append(argv)
            sub = argv[1] if argv[0] == "apt-get" else argv[0]
            if sub == "update":
                return types.SimpleNamespace(returncode=update, stdout="")
            if sub == "indextargets":
                return types.SimpleNamespace(returncode=listing, stdout="".join(t + "\n" for t in targets))
            if sub == "install":
                return types.SimpleNamespace(returncode=install, stdout="")
            return types.SimpleNamespace(returncode=0, stdout=status)
        return run

    def install(self, **kw):
        with tempfile.TemporaryDirectory() as d:
            idx = os.path.join(d, "an-index")
            open(idx, "w").close()
            kw.setdefault("targets", [idx])
            kw.setdefault("status", "qpdf ii 12.3.2-1 amd64\nstrace ii 6.19 amd64\n")
            calls = []
            with contextlib.redirect_stdout(io.StringIO()) as out:
                rc = self.m.install(["qpdf", "strace"], run=self.runner(calls=calls, **kw),
                                    paths=["ubuntu.sources", "microsoft-prod.sources"], read=self.read,
                                    workdir=os.path.join(d, "w"), one_line=["sources.list", "extra.list"])
            written = open(os.path.join(d, "w/sources.list.d/ubuntu.sources")).read()
            return rc, calls, out.getvalue(), written

    def test_success_reads_only_its_own_sources_and_indexes(self):
        rc, calls, out, written = self.install()
        self.assertEqual(rc, 0, out)
        self.assertNotIn("microsoft", written)
        update = next(c for c in calls if c[:2] == ["apt-get", "update"])
        install = next(c for c in calls if c[:2] == ["apt-get", "install"])
        self.assertIn("APT::Update::Error-Mode=any", update)
        for c in (update, install):
            opts = " ".join(c)
            self.assertIn("Dir::Etc::SourceParts=", opts)
            self.assertIn("Dir::State::Lists=", opts)
            self.assertIn("Dir::Etc::SourceList=", opts)
        self.assertEqual([o for o in update if o.startswith("Dir::")], [o for o in install if o.startswith("Dir::")])
        self.assertIn("qpdf ii 12.3.2-1 amd64", out)
        self.assertIn("Acquire::Retries=3", install)
        # A one-line source is not read, and said so; a commented one is not mentioned.
        self.assertIn("not read (one-line format): extra.list", out)
        self.assertNotIn("sources.list\n", out)

    def test_every_failure_fails(self):
        for kw, why in [
            ({"update": 100}, "apt-get update failed"),
            ({"targets": ["/nonexistent/index"]}, "indexes not fetched"),
            ({"targets": []}, "indexes not fetched"),
            ({"listing": 100}, "indexes not fetched"),
            ({"install": 100}, "apt-get install failed"),
            ({"status": "qpdf ii 12.3.2-1 amd64\n"}, "not installed: strace"),
            ({"status": "qpdf ii 12.3.2-1 amd64\nstrace rc 6.19 amd64\n"}, "not installed: strace"),
        ]:
            rc, calls, out, _ = self.install(**kw)
            self.assertEqual(rc, 1, kw)
            self.assertIn(why, out, kw)
        # A failed update installs nothing.
        rc, calls, out, _ = self.install(update=100)
        self.assertFalse(any(c[:2] == ["apt-get", "install"] for c in calls))

    def test_no_archive_stanza_fails(self):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            rc = self.m.install(["qpdf"], run=lambda *a, **k: self.fail("apt run"),
                                paths=["microsoft-prod.sources"], read=self.read, one_line=[])
        self.assertEqual(rc, 1)
        self.assertIn("no source signed with", out.getvalue())

    def test_the_nightly_installs_through_it(self):
        text = (ROOT / ".github/workflows/nightly.yml").read_text()
        self.assertNotIn("apt-get", text)
        self.assertGreaterEqual(text.count("sudo python3 scripts/ci-apt-install.py "), 4)


class NightlyMeasurement(unittest.TestCase):
    """M1 in nightly.yml: the second witness and the numeric comparison
    run, with their options, in steps nothing switches off; no workflow
    writes a baseline."""

    NIGHTLY = ROOT / ".github/workflows/nightly.yml"

    def problems(self, mutate):
        wf = yaml.safe_load(self.NIGHTLY.read_text())
        mutate(wf)
        cw.problems.clear()
        with contextlib.redirect_stdout(io.StringIO()):
            cw.check_nightly_measurement(self.NIGHTLY, wf)
            for p in (ROOT / ".github/workflows").glob("*.yml"):
                cw.check_no_baseline_writes(p, wf if p == self.NIGHTLY else yaml.safe_load(p.read_text()))
        out = list(cw.problems)
        cw.problems.clear()
        return out

    def step(self, wf, text):
        return next(st for st in wf["jobs"]["full-corpus"]["steps"] if text in (st.get("run") or ""))

    def test_committed_nightly_passes(self):
        self.assertEqual(self.problems(lambda wf: None), [])

    def test_weakenings_are_caught(self):
        def edit(text, a, b):
            return lambda wf: self.step(wf, text).__setitem__("run", self.step(wf, text)["run"].replace(a, b))

        cases = {
            "--require-same-env dropped": edit("ci-regression.py check", " --require-same-env", ""),
            "--attribution dropped": edit("ci-regression.py check", "--attribution /tmp/full/attribution.json ", ""),
            "--env dropped": edit("ci-regression.py check", "--env /tmp/full/env.json ", ""),
            "the check made to pass": edit("ci-regression.py check", '"$GITHUB_STEP_SUMMARY"', '"$GITHUB_STEP_SUMMARY" || true'),
            "the witness printed, not run": edit("compat-attribute.py", "python3 scripts/compat-attribute.py",
                                                 "echo scripts/compat-attribute.py"),
            "the witness step switched off": lambda wf: self.step(wf, "compat-attribute.py").__setitem__("if", "false"),
            "the witness allowed to fail": lambda wf: self.step(wf, "compat-attribute.py").__setitem__(
                "continue-on-error", True),
            "the environment not recorded": edit("ci-regression.py env", "python3 scripts/ci-regression.py env", ": "),
            "a baseline written by the workflow": edit(
                "ci-regression.py check", "python3 scripts/ci-regression.py check",
                "python3 scripts/ci-regression.py update-baseline /tmp/full/latest.json "
                "compat/baselines/corpus-full.json --env /tmp/full/env.json --write\n"
                "python3 scripts/ci-regression.py check"),
            "a baseline copied in": edit("ci-regression.py check", "python3 scripts/ci-regression.py check",
                                         "cp /tmp/full/x.json compat/baselines/corpus-full.json\n"
                                         "python3 scripts/ci-regression.py check"),
            "the redaction comparison made to pass": edit(
                "check-redact-corpus.py", "--summary-md \"$GITHUB_STEP_SUMMARY\" || failed=1",
                "--summary-md \"$GITHUB_STEP_SUMMARY\" || true"),
            "the redaction comparison printed, not run": edit(
                "check-redact-corpus.py", "python3 scripts/check-redact-corpus.py", "echo scripts/check-redact-corpus.py"),
            "redaction results copied into the committed ones": edit(
                "check-redact-corpus.py", "exit $failed", "cp /tmp/redact-projection/*.json compat/redaction/ci/\nexit $failed"),
            "a summary redirected into the baselines": edit(
                "ci-regression.py check", "python3 scripts/ci-regression.py check",
                "python3 scripts/ci-regression.py summarize /tmp/full/latest.json > compat/baselines/corpus-full.json\n"
                "python3 scripts/ci-regression.py check"),
        }
        for name, mutate in cases.items():
            with self.subTest(name):
                self.assertTrue(self.problems(mutate), f"not caught: {name}")


class Gate(unittest.TestCase):
    def jobs(self):
        return sorted(yaml.safe_load(PR.read_text())["jobs"]["gate"]["needs"])

    def test_every_combination(self):
        for event in ("pull_request", "push", "workflow_dispatch"):
            for job in self.jobs():
                for result in ("success", "failure", "cancelled", "skipped"):
                    needs = {j: {"result": "success"} for j in self.jobs()}
                    needs[job] = {"result": result}
                    passes = not gate.failures(needs, event)
                    expect = result == "success" or (result == "skipped" and event == "pull_request" and job in gate.FULL)
                    self.assertEqual(passes, expect, (event, job, result))

    def test_no_jobs_is_not_a_pass(self):
        self.assertTrue(gate.failures({}, "push"))

    def test_missing_unknown_and_unexpected_results(self):
        ok = {j: {"result": "success"} for j in self.jobs()}
        for event in ("pull_request", "push"):
            missing = dict(ok)
            missing.pop("compat-smoke")
            self.assertIn("compat-smoke", gate.failures(missing, event))
            unknown = dict(ok, engine={})
            self.assertIn("engine", gate.failures(unknown, event))
            null = dict(ok, engine={"result": None})
            self.assertIn("engine", gate.failures(null, event))
            extra = dict(ok, renamed={"result": "success"})
            self.assertIn("renamed", gate.failures(extra, event))

    def test_expected_is_the_workflow(self):
        self.assertEqual(set(self.jobs()), set(gate.EXPECTED))


class Workflows(unittest.TestCase):
    def problems(self, mutate, mutate_guard=None, extra=None, drop_pr=False):
        wf = yaml.safe_load(PR.read_text())
        guard = yaml.safe_load(GUARD.read_text())
        mutate(wf)
        if mutate_guard:
            mutate_guard(guard)
        cw.problems.clear()
        with contextlib.redirect_stdout(io.StringIO()):
            cw.check_gate(PR, wf)
            cw.check_caches(PR, wf)
            cw.check_guard(GUARD, guard)
            wfs = ([] if drop_pr else [(PR, wf)]) + [(GUARD, guard)] + [(p, yaml.safe_load(p.read_text())) for p in OTHERS]
            if extra:
                wfs.append(extra)
            cw.check_names(wfs)
        out = list(cw.problems)
        cw.problems.clear()
        return out

    def step(self, wf, job, text):
        return next(st for st in wf["jobs"][job]["steps"] if text in (st.get("run") or ""))

    def must_run(self, name, required, mutate):
        path = ROOT / ".github/workflows" / name
        wf = yaml.safe_load(path.read_text())
        mutate(wf)
        cw.problems.clear()
        with contextlib.redirect_stdout(io.StringIO()):
            cw.check_must_run(path, wf, required)
        out = list(cw.problems)
        cw.problems.clear()
        return out

    def test_the_history_modes_cannot_be_dropped(self):
        def edit(job, old, new):
            def f(wf):
                st = self.step(wf, job, old)
                st["run"] = st["run"].replace(old, new)
            return f
        self.assertEqual(self.must_run("nightly.yml", cw.NIGHTLY_MUST_RUN, lambda wf: None), [])
        self.assertEqual(self.must_run("advisory-history-tag.yml", cw.TAG_HISTORY_MUST_RUN, lambda wf: None), [])
        for name, required, job, old, new in (
                # The mode no longer passed, a branch no longer main, an
                # unknown ref no longer refused (guessed as either mode).
                ("nightly.yml", cw.NIGHTLY_MUST_RUN, "advisory-history", "kasane-pdf $mode", "kasane-pdf"),
                ("nightly.yml", cw.NIGHTLY_MUST_RUN, "advisory-history", 'mode="--mode main"', 'mode=""'),
                ("nightly.yml", cw.NIGHTLY_MUST_RUN, "advisory-history", '*) echo "::error::cannot tell',
                 '*) mode="--mode main"; echo "cannot tell'),
                # The tag judged in main mode, or with this branch's history
                # or build instead of the tag's.
                ("advisory-history-tag.yml", cw.TAG_HISTORY_MUST_RUN, "advisory-history-tag", "--mode release-tag",
                 "--mode main"),
                ("advisory-history-tag.yml", cw.TAG_HISTORY_MUST_RUN, "advisory-history-tag",
                 "--expected /tmp/tag/compat/advisories/history.json", "--expected compat/advisories/history.json"),
                ("advisory-history-tag.yml", cw.TAG_HISTORY_MUST_RUN, "advisory-history-tag",
                 "--candidate /tmp/tag/target/release/kasane-pdf", "--candidate target/release/kasane-pdf")):
            self.assertTrue(self.must_run(name, required, edit(job, old, new)), (name, new))

    def test_committed_workflows_pass(self):
        self.assertEqual(self.problems(lambda wf: None), [])

    def test_the_renderer_baseline_check_cannot_be_dropped(self):
        step = lambda wf: self.step(wf, "compat-smoke", "check-renderer-baselines.py")
        for name, mutate in {
            "switched off": lambda wf: step(wf).__setitem__("if", "false"),
            "allowed to fail": lambda wf: step(wf).__setitem__("continue-on-error", True),
            "removed": lambda wf: wf["jobs"]["compat-smoke"]["steps"].remove(step(wf)),
            "one platform only": lambda wf: step(wf).__setitem__("run", step(wf)["run"].replace(
                "linux-x86_64,darwin-arm64", "linux-x86_64")),
        }.items():
            self.assertTrue(self.problems(mutate), name)

    def test_weakenings_are_caught(self):
        on = lambda wf: wf.get("on") if "on" in wf else wf[True]
        cases = {
            "a security step switched off": lambda wf: self.step(wf, "compat-smoke", "verify-redact.py").__setitem__("if", "false"),
            "the advisory check switched off": lambda wf: self.step(wf, "compat-smoke", "--expect-safe").__setitem__("if", "false"),
            "--expect-safe dropped": lambda wf: self.step(wf, "compat-smoke", "--expect-safe").__setitem__(
                "run", self.step(wf, "compat-smoke", "--expect-safe")["run"].replace(" --expect-safe", "")),
            "the engine tests switched off": lambda wf: self.step(wf, "engine", "cargo nextest run").__setitem__("if", "false"),
            "doctests dropped": lambda wf: wf["jobs"]["engine"]["steps"].remove(self.step(wf, "engine", "cargo test --doc")),
            "a fuzz step for a target the matrix lacks": lambda wf: self.step(wf, "render-fuzz-smoke", "ci-run-sharded.sh").__setitem__(
                "if", "matrix.target == 'nothing'"),
            "the security job made full-gate only": lambda wf: wf["jobs"]["compat-smoke"].__setitem__("if", cw.FULL_ONLY_IF),
            "a job outside the gate": lambda wf: wf["jobs"]["gate"]["needs"].remove("wasm"),
            "the gate not always()": lambda wf: wf["jobs"]["gate"].pop("if"),
            "the gate not deciding": lambda wf: self.step(wf, "gate", "ci-gate.py").__setitem__("run", "true"),
            "a full-gate job ci-gate.py does not know": lambda wf: wf["jobs"]["wasm"].__setitem__("if", cw.FULL_ONLY_IF),
            "a timeout removed": lambda wf: wf["jobs"]["engine"].pop("timeout-minutes"),
            "continue-on-error": lambda wf: wf["jobs"]["engine"].__setitem__("continue-on-error", True),
            "a cache written from pull requests": lambda wf: next(
                st for st in wf["jobs"]["engine"]["steps"] if "rust-cache" in (st.get("uses") or ""))["with"].__setitem__(
                "save-if", "${{ github.ref != 'refs/heads/main' }}"),
            "dispatch removed": lambda wf: on(wf).pop("workflow_dispatch"),
            "pushes to main not run": lambda wf: on(wf)["push"].__setitem__("branches", ["other"]),
            "a required check renamed": lambda wf: wf["jobs"]["engine"].__setitem__("name", "tests"),
            "the gate's decision switched off by `if: false`": lambda wf: self.step(wf, "gate", "ci-gate.py").__setitem__("if", False),
            "a fuzz target dropped from the matrix": lambda wf: wf["jobs"]["render-fuzz-smoke"]["strategy"]["matrix"]["include"].pop(1),
            "redact_model shards left uncovered": lambda wf: wf["jobs"]["render-fuzz-smoke"]["strategy"]["matrix"]["include"].pop(3),
            "a cache saved from any ref (`|| true`)": lambda wf: next(
                st for st in wf["jobs"]["engine"]["steps"] if "rust-cache" in (st.get("uses") or ""))["with"].__setitem__(
                "save-if", "${{ github.ref == 'refs/heads/main' || true }}"),
        }
        new_job = {"name": "new check", "runs-on": "ubuntu-latest", "timeout-minutes": 5, "steps": [{"run": "true"}]}

        def add_job(wf, in_gate):
            wf["jobs"]["new-check"] = dict(new_job)
            if in_gate:
                wf["jobs"]["gate"]["needs"].append("new-check")

        cases.update({
            "pull requests filtered by path": lambda wf: on(wf).__setitem__("pull_request", {"paths": ["src/**"]}),
            "the gate renamed": lambda wf: wf["jobs"]["gate"].__setitem__("name", "Gate"),
            "a new job outside the gate": lambda wf: add_job(wf, False),
            "a new job the gate script does not expect": lambda wf: add_job(wf, True),
        })
        for name, mutate in cases.items():
            with self.subTest(name):
                self.assertTrue(self.problems(mutate), f"not caught: {name}")
        nothing = lambda wf: None
        guard_cases = {
            "the guard may write": lambda g: g.__setitem__("permissions", {"contents": "write"}),
            "the guard checks out the pull request": lambda g: g["jobs"]["guard"]["steps"][0]["with"].__setitem__(
                "ref", "${{ github.event.pull_request.head.sha }}"),
            "the guard runs another action": lambda g: g["jobs"]["guard"]["steps"].append({"uses": "x/y@" + "0" * 40}),
            "the guard on pull_request": lambda g: g.__setitem__("on", {"pull_request": None}),
            "the guard not checking": lambda g: g["jobs"]["guard"]["steps"].pop(2),
        }
        for name, mutate in guard_cases.items():
            with self.subTest(name):
                self.assertTrue(self.problems(nothing, mutate_guard=mutate), f"not caught: {name}")
        def run_of(wf, job, text):
            return self.step(wf, job, text)

        def guard_step(g, text):
            return next(st for st in g["jobs"]["guard"]["steps"] if text in (st.get("run") or ""))

        later = {
            "the gate's command printed, not run": lambda wf: run_of(wf, "gate", "ci-gate.py").__setitem__(
                "run", "echo scripts/ci-gate.py"),
            "the gate's command made to pass": lambda wf: run_of(wf, "gate", "ci-gate.py").__setitem__(
                "run", "python3 scripts/ci-gate.py || true"),
            "the gate's results not passed in": lambda wf: run_of(wf, "gate", "ci-gate.py").__setitem__(
                "env", {"NEEDS": "{}", "EVENT": "pull_request"}),
            "clippy printed, not run": lambda wf: run_of(wf, "engine", "cargo clippy --all-targets").__setitem__(
                "run", "echo cargo clippy --all-targets -- -D warnings"),
            "the advisory check made to pass": lambda wf: run_of(wf, "compat-smoke", "--expect-safe").__setitem__(
                "run", run_of(wf, "compat-smoke", "--expect-safe")["run"].replace("--expect-safe", "--expect-safe || true")),
            "the engine job run in another directory": lambda wf: wf["jobs"]["engine"].__setitem__(
                "defaults", {"run": {"working-directory": "compat/runner"}}),
            "the whole workflow run in another directory": lambda wf: wf.__setitem__(
                "defaults", {"run": {"working-directory": "compat/runner"}}),
            "the gate run in another directory": lambda wf: wf["jobs"]["gate"].__setitem__(
                "defaults", {"run": {"working-directory": "compat/runner"}}),
            "the Linux renderer check switched off": lambda wf: run_of(wf, "renderers-linux", "verify-renderers.py").__setitem__(
                "if", "false"),
            "the Linux renderer check made to pass": lambda wf: run_of(wf, "renderers-linux", "verify-renderers.py").__setitem__(
                "run", run_of(wf, "renderers-linux", "verify-renderers.py")["run"] + " || true"),
            "the Linux renderer job run on pull requests only": lambda wf: wf["jobs"]["renderers-linux"].pop("if"),
            "the advisory check without the expected states": lambda wf: run_of(wf, "compat-smoke", "--expect-safe").__setitem__(
                "run", run_of(wf, "compat-smoke", "--expect-safe")["run"].replace("--expected compat/advisories/history.json", "")),
            "a job named by an expression that can be `gate`": lambda wf: wf["jobs"]["wasm"].__setitem__(
                "name", "${{ 'gate' }}"),
        }
        for name, mutate in later.items():
            with self.subTest(name):
                self.assertTrue(self.problems(mutate), f"not caught: {name}")
        later_guard = {
            "the guard job switched off": lambda g: g["jobs"]["guard"].__setitem__("if", "false"),
            "the guard's data check switched off": lambda g: guard_step(g, "--data-only data").__setitem__("if", "false"),
            "the fork check removed": lambda g: g["jobs"]["guard"]["steps"].remove(guard_step(g, "--fork-changes")),
            "the fork check made to pass": lambda g: guard_step(g, "--fork-changes").__setitem__(
                "run", guard_step(g, "--fork-changes")["run"] + " || true"),
            "the fork decision told it is never a fork": lambda g: guard_step(g, "--fork-changes").__setitem__(
                "env", {"FORK": "false"}),
            "the guard's checkout shallow": lambda g: g["jobs"]["guard"]["steps"][0]["with"].pop("fetch-depth"),
            "the guard's checkout elsewhere": lambda g: g["jobs"]["guard"]["steps"][0]["with"].__setitem__("path", "."),
            "the guard checks out by a lookalike action": lambda g: g["jobs"]["guard"]["steps"][0].__setitem__(
                "uses", "evil/actions/checkout@" + "0" * 40),
        }
        for name, mutate in later_guard.items():
            with self.subTest(name):
                self.assertTrue(self.problems(nothing, mutate_guard=mutate), f"not caught: {name}")
        with self.subTest("pr.yml replaced by another workflow with the required names"):
            fake = {"on": {"pull_request": None}, "jobs": {
                "a": {"name": "test / fmt / clippy", "steps": [{"run": "true"}]},
                "b": {"name": "compat + round-trip smoke (fixtures)", "steps": [{"run": "true"}]},
                "c": {"name": "gate", "steps": [{"run": "true"}]}}}
            self.assertTrue(self.problems(nothing, extra=(Path("replacement.yml"), fake), drop_pr=True))
        nightly_path = ROOT / ".github/workflows/nightly.yml"
        for name, mutate in {
            "the advisory history switched off": lambda n: next(st for st in n["jobs"]["advisory-history"]["steps"]
                                                               if "advisory-history.py run" in (st.get("run") or "")).__setitem__("if", "false"),
            "the advisory history job removed": lambda n: n["jobs"].pop("advisory-history"),
            "private inputs in the nightly": lambda n: next(st for st in n["jobs"]["advisory-history"]["steps"]
                                                           if "advisory-history.py run" in (st.get("run") or "")).__setitem__(
                "run", "python3 scripts/advisory-history.py run --dump /tmp/advisories --candidate x --private-inputs /p"),
        }.items():
            with self.subTest(name):
                n = yaml.safe_load(nightly_path.read_text())
                mutate(n)
                cw.problems.clear()
                with contextlib.redirect_stdout(io.StringIO()):
                    cw.check_must_run(nightly_path, n, cw.NIGHTLY_MUST_RUN)
                self.assertTrue(list(cw.problems), f"not caught: {name}")
                cw.problems.clear()
        with self.subTest("a job named `gate` in another workflow"):
            other = {"on": {"pull_request": None}, "jobs": {"x": {"name": "gate", "if": "false", "steps": [{"run": "true"}]}}}
            self.assertTrue(self.problems(nothing, extra=(Path("other.yml"), other)))


class DataOnly(unittest.TestCase):
    """check-workflows.py --data-only on a copy of the tree, and the guard's
    fork decision on the paths git really reports."""

    def tree(self):
        d = Path(tempfile.mkdtemp())
        for rel in [".github/workflows/" + p.name for p in (ROOT / ".github/workflows").iterdir()] + [
                "scripts/ci-gate.py", "compat/fetch-corpus.py", "scripts/cjk-assets.sha256", "scripts/fetch-cjk-assets.sh"]:
            (d / rel).parent.mkdir(parents=True, exist_ok=True)
            (d / rel).write_bytes((ROOT / rel).read_bytes())
        return d

    def check(self, d):
        return subprocess.run([sys.executable, str(ROOT / "scripts/check-workflows.py"), "--data-only", str(d)],
                              capture_output=True, text=True)

    def test_the_tree_passes(self):
        r = self.check(self.tree())
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_a_yaml_workflow_with_a_gate(self):
        d = self.tree()
        (d / ".github/workflows/duplicate.yaml").write_text(
            "on: pull_request\njobs:\n  x:\n    name: gate\n    runs-on: ubuntu-latest\n    steps:\n      - run: 'true'\n")
        self.assertNotEqual(self.check(d).returncode, 0)

    def test_pr_yml_removed(self):
        d = self.tree()
        (d / ".github/workflows/pr.yml").unlink()
        self.assertNotEqual(self.check(d).returncode, 0)

    def git(self, d, *args):
        subprocess.run(["git", "-C", str(d), *args], check=True, capture_output=True)

    def changed(self, setup):
        d = Path(tempfile.mkdtemp())
        self.git(d, "init", "-q", "-b", "main")
        self.git(d, "config", "user.email", "t@example.invalid")
        self.git(d, "config", "user.name", "t")
        (d / "scripts").mkdir()
        (d / "scripts/check.py").write_text("x\n")
        (d / "README").write_text("r\n")
        self.git(d, "add", "-A")
        self.git(d, "commit", "-qm", "base")
        self.git(d, "checkout", "-qb", "pr")
        setup(d)
        self.git(d, "add", "-A")
        self.git(d, "commit", "-qm", "pr")
        out = subprocess.run(["git", "-C", str(d), "diff", "--no-renames", "--name-only", "-z", "main...pr"],
                             capture_output=True, check=True).stdout
        return cw.ci_changes(out)

    def test_a_rename_out_of_a_ci_path(self):
        def rename(d):
            (d / "compat").mkdir()
            (d / "scripts/check.py").rename(d / "compat/check.py")
        self.assertEqual(self.changed(rename), [b"scripts/check.py"])

    def test_unusual_names(self):
        for name in ["scripts/check-\u00e9.py", "scripts/a\tb.py", "scripts/a\nb.py", ".github/workflows/x y.yml"]:
            with self.subTest(name=name):
                def add(d, name=name):
                    (d / name).parent.mkdir(parents=True, exist_ok=True)
                    (d / name).write_text("x\n")
                self.assertEqual(self.changed(add), [name.encode()])

    def test_other_paths_are_not_ci(self):
        self.assertEqual(self.changed(lambda d: (d / "README").write_text("changed\n")), [])

    def test_fork_decision(self):
        f = Path(tempfile.mkdtemp()) / "changed.z"
        cli = lambda fork: subprocess.run([sys.executable, str(ROOT / "scripts/check-workflows.py"), "--fork-changes",
                                           str(f), fork], capture_output=True, text=True).returncode
        f.write_bytes(b"src/lib.rs\0scripts/verify-redact.py\0")
        self.assertNotEqual(cli("true"), 0)
        self.assertEqual(cli("false"), 0)
        f.write_bytes(b"src/lib.rs\0docs/x.md\0")
        self.assertEqual(cli("true"), 0)


class TrackedFiles(unittest.TestCase):
    """Nothing generated or private is committed: no build directory
    (`target/`, `target-*/`), nothing of the corpus or its reports."""

    def test_no_build_outputs_or_corpus_files_are_tracked(self):
        out = subprocess.run(["git", "-C", str(ROOT), "ls-files", "-z"], check=True, capture_output=True).stdout
        bad = [p for p in out.decode().split("\0") if p and (
            any(part == "target" or part.startswith("target-") for part in p.split("/")[:-1])
            or p.startswith(("compat/corpus/", "compat/reports/")) or p == "compat/corpus.env")]
        self.assertEqual(bad, [])


class ReleaseCheck(unittest.TestCase):
    """scripts/release-check.py: only a full gate, CodeQL and (when
    required) a nightly whose corpus job really ran, on the exact commit."""

    rc = load("release_check", "scripts/release-check.py")
    SHA = "a" * 40
    CORPUS_OK = {"name": "full compatibility + round-trip (636)", "conclusion": "success", "steps": [
        {"name": "redaction corpus — four option sets", "conclusion": "success"},
        {"name": "full run (all pages)", "conclusion": "success"},
        {"name": "regression check and quality gate", "conclusion": "success"}]}

    def run_(self, rid, path="pr.yml", event="push", conclusion="success", sha=SHA):
        if "/" not in path:
            path = f".github/workflows/{path}"
        return {"id": rid, "path": path, "event": event, "conclusion": conclusion, "head_sha": sha}

    def gate(self, conclusion="success"):
        return [{"name": "gate", "conclusion": conclusion}]

    def base(self):
        return [self.run_(1), self.run_(9, path="codeql-release.yml")], {1: self.gate()}

    def problems(self, runs, jobs, ancestor=True, nightly=False):
        return self.rc.verdict(self.SHA, runs, jobs, ancestor, nightly)

    def test_the_corpus_job_is_found_whatever_the_corpus_size(self):
        runs, jobs = self.base()
        runs = runs + [self.run_(5, path="nightly.yml", event="workflow_dispatch")]
        for name in ("full compatibility + round-trip (511)", "full compatibility + round-trip (700)"):
            jobs[5] = [dict(self.CORPUS_OK, name=name)]
            self.assertEqual(self.problems(runs, jobs, nightly=True), [], name)
        jobs[5] = [dict(self.CORPUS_OK, name="another job")]
        self.assertNotEqual(self.problems(runs, jobs, nightly=True), [])

    def test_full_gate_and_codeql_on_the_commit_pass(self):
        runs, jobs = self.base()
        self.assertEqual(self.problems(runs, jobs), [])
        dispatch = [self.run_(1, event="workflow_dispatch"), self.run_(9, path="codeql-release.yml", event="workflow_dispatch")]
        self.assertEqual(self.problems(dispatch, jobs), [])

    def test_what_does_not_count(self):
        codeql = self.run_(9, path="codeql-release.yml")
        default_setup = self.run_(8, path="dynamic/github-code-scanning/codeql", event="dynamic")
        cases = {
            "only the default setup's analysis": ([self.run_(1), default_setup], {1: self.gate()}),
            "codeql-release failed, the default setup's analysis green": (
                [self.run_(1), default_setup, self.run_(9, path="codeql-release.yml", conclusion="failure")], {1: self.gate()}),
            "a pull request's run (fast gate)": ([self.run_(1, event="pull_request"), codeql], {1: self.gate()}),
            "a failed run": ([self.run_(1, conclusion="failure"), codeql], {1: self.gate("failure")}),
            "a cancelled run": ([self.run_(1, conclusion="cancelled"), codeql], {1: self.gate("cancelled")}),
            "a run still going": ([self.run_(1, conclusion=None), codeql], {1: self.gate(None)}),
            "gate skipped": ([self.run_(1), codeql], {1: self.gate("skipped")}),
            "no gate job": ([self.run_(1), codeql], {1: []}),
            "another commit's run": ([self.run_(1, sha="b" * 40), codeql], {1: self.gate()}),
            "another workflow": ([self.run_(1, path="nightly.yml"), codeql], {1: self.gate()}),
            "no CodeQL": ([self.run_(1)], {1: self.gate()}),
            "CodeQL failed": ([self.run_(1), self.run_(9, path="codeql-release.yml", conclusion="failure")], {1: self.gate()}),
            "CodeQL of another commit": ([self.run_(1), self.run_(9, path="codeql-release.yml", sha="b" * 40)], {1: self.gate()}),
            "no run at all": ([], {}),
        }
        for name, (runs, jobs) in cases.items():
            with self.subTest(name):
                self.assertTrue(self.problems(runs, jobs), name)

    def test_main_must_fast_forward(self):
        runs, jobs = self.base()
        self.assertTrue(self.problems(runs, jobs, ancestor=False))

    def test_nightly_corpus_on_the_commit_when_required(self):
        runs, jobs = self.base()
        self.assertTrue(self.problems(runs, jobs, nightly=True))
        skipped = dict(self.CORPUS_OK, conclusion="skipped", steps=[])
        partial = dict(self.CORPUS_OK, steps=self.CORPUS_OK["steps"][1:])
        cases = {
            "another commit's nightly": (self.run_(2, path="nightly.yml", sha="b" * 40), [self.CORPUS_OK]),
            "a failed nightly": (self.run_(2, path="nightly.yml", conclusion="failure"), [self.CORPUS_OK]),
            "a green nightly whose corpus job was skipped": (self.run_(2, path="nightly.yml"), [skipped]),
            "a green nightly without the corpus job": (self.run_(2, path="nightly.yml"), []),
            "the redaction corpus step missing": (self.run_(2, path="nightly.yml"), [partial]),
        }
        for name, (run, njobs) in cases.items():
            with self.subTest(name):
                self.assertTrue(self.problems(runs + [run], {**jobs, 2: njobs}, nightly=True), name)
        good = runs + [self.run_(2, path="nightly.yml", event="workflow_dispatch")]
        self.assertEqual(self.problems(good, {**jobs, 2: [self.CORPUS_OK]}, nightly=True), [])


    def test_after_publication(self):
        pp = self.rc.published_problems
        index = [{"vers": "0.10.0"}, {"vers": "0.11.0"}]
        hist = {"versions": ["0.10.0", "0.11.0"], "expected": {"a.pdf": {"0.10.0": "LEAK", "0.11.0": "REFUSED"}}}
        self.assertEqual(pp("0.11.0", index, "t", "t", hist), [])
        # Before the history update: the state the tag's nightly had.
        old = {"versions": ["0.10.0"], "expected": {"a.pdf": {"0.10.0": "LEAK"}}}
        self.assertTrue(any("does not list 0.11.0" in p for p in pp("0.11.0", index, "t", "t", old)))
        # Listed, but an input without its 0.11.0 state.
        half = {"versions": ["0.10.0", "0.11.0"], "expected": {"a.pdf": {"0.11.0": "REFUSED"}, "b.pdf": {}}}
        self.assertTrue(any("no expected state of 0.11.0 for 1" in p for p in pp("0.11.0", index, "t", "t", half)))
        # Not on crates.io, yanked, another commit, no tag, no history.
        self.assertTrue(pp("0.12.0", index, "t", "t", hist))
        self.assertTrue(pp("0.11.0", [{"vers": "0.11.0", "yanked": True}], "t", "t", hist))
        self.assertTrue(any("does not name" in p for p in pp("0.11.0", index, "x", "t", hist)))
        self.assertTrue(any("does not name" in p for p in pp("0.11.0", index, None, "t", hist)))
        self.assertTrue(any("no tag" in p for p in pp("0.11.0", index, "t", None, hist)))
        self.assertTrue(any("unreadable" in p for p in pp("0.11.0", index, "t", "t", None)))
        # The release is judged, never excluded, and every state is one.
        ex = {"versions": ["0.10.0"], "excluded_versions": {"0.11.0": "never built"}, "expected": {"a.pdf": {}}}
        self.assertTrue(any("does not list 0.11.0" in p for p in pp("0.11.0", index, "t", "t", ex)))
        for state in ("SAFE", "", None, "CRASH", "TIMEOUT"):
            bad = {"versions": ["0.10.0", "0.11.0"], "expected": {"a.pdf": {"0.10.0": "LEAK", "0.11.0": state}}}
            self.assertTrue(any("no expected state" in p for p in pp("0.11.0", index, "t", "t", bad)), state)
        self.assertTrue(pp("0.11.0", index, "t", "t", {"versions": ["0.11.0"], "expected": {}}))

class Projection(unittest.TestCase):
    """scripts/redact-results-projection.py keeps no free text."""

    FREE_TEXT = "Quarterly figures for ACME"

    def project(self, data):
        d = Path(tempfile.mkdtemp())
        (d / "in.json").write_text(json.dumps(data))
        r = subprocess.run([sys.executable, str(ROOT / "scripts/redact-results-projection.py"), str(d / "in.json"), str(d / "out.json")],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        return (d / "out.json").read_text()

    def test_eval_results(self):
        out = self.project({"results": [
            {"id": "f1", "kind": "word", "category": "c", "outcome": "unexpected", "reason": self.FREE_TEXT,
             "detail": self.FREE_TEXT, "producer": self.FREE_TEXT, "rect": [1, 2, 3, 4], "unknown_count": 7,
             "check_by_hand": self.FREE_TEXT, "outside_words_lost": 2},
            {"id": "f2", "kind": "line", "category": "c", "outcome": self.FREE_TEXT}],
            "skipped": [["f3", self.FREE_TEXT]]})
        self.assertNotIn(self.FREE_TEXT, out)
        self.assertNotIn("unknown_count", out)
        self.assertNotIn("rect", out)
        p = json.loads(out)["results"]
        self.assertEqual((p[0]["outcome"], p[0]["check_by_hand"], p[0]["outside_words_lost"]), ("unexpected", True, 2))
        self.assertEqual(p[1]["outcome"], "unexpected")

    def test_refusal_results(self):
        out = self.project({"summary": {"refused_runs": 2, "first_reasons": {self.FREE_TEXT: 1, "JavaScript name tree": 1}},
                            "runs": [{"id": "f1", "kind": "word", "first_reason": self.FREE_TEXT, "first_detail": self.FREE_TEXT,
                                      "walk_error": self.FREE_TEXT, "walk_categories": [self.FREE_TEXT, "tiling pattern"],
                                      "examples": {"x": self.FREE_TEXT}, "rect": [1, 2, 3, 4]}]})
        self.assertNotIn(self.FREE_TEXT, out)
        p = json.loads(out)
        self.assertEqual(p["runs"][0]["first_reason"], "other")
        self.assertEqual(p["runs"][0]["walk_categories"], ["other", "tiling pattern"])
        self.assertEqual(p["summary"]["first_reasons"], {"other": 1, "JavaScript name tree": 1})


class CoverageOnly(unittest.TestCase):
    """KASANE_FUZZ_COVERAGE_ONLY (the fuzz targets' oracles off) is
    allowed on the cmin step only, and fuzz/ci-run.sh refuses it."""

    FUZZ = ROOT / ".github/workflows/fuzz-nightly.yml"

    def problems(self, mutate):
        wf = yaml.safe_load(self.FUZZ.read_text())
        mutate(wf)
        cw.problems.clear()
        with contextlib.redirect_stdout(io.StringIO()):
            cw.check_coverage_only(self.FUZZ, wf)
        out = list(cw.problems)
        cw.problems.clear()
        return out

    def step(self, wf, text):
        # The coverage-only cmin step for "fuzz cmin"; the first other match otherwise.
        steps = [st for st in wf["jobs"]["render"]["steps"] if text in (st.get("run") or "")]
        return next((st for st in steps if "KASANE_FUZZ_COVERAGE_ONLY" in (st.get("env") or {})), steps[0])

    def test_committed_workflow_passes(self):
        self.assertEqual(self.problems(lambda wf: None), [])
        self.assertEqual(self.step(yaml.safe_load(self.FUZZ.read_text()), "fuzz cmin")["env"],
                         {"KASANE_FUZZ_COVERAGE_ONLY": "1"})

    def test_misplaced_settings_are_caught(self):
        on = {"KASANE_FUZZ_COVERAGE_ONLY": "1"}
        cases = {
            "on the fuzz step": lambda wf: self.step(wf, "ci-run.sh").__setitem__("env", dict(on)),
            "for the job": lambda wf: wf["jobs"]["render"].__setitem__("env", dict(on)),
            "for the workflow": lambda wf: wf.__setitem__("env", dict(wf.get("env") or {}, **on)),
            "inside the fuzz command": lambda wf: self.step(wf, "ci-run.sh").__setitem__(
                "run", "KASANE_FUZZ_COVERAGE_ONLY=1 " + self.step(wf, "ci-run.sh")["run"]),
            "the cmin step also fuzzing": lambda wf: self.step(wf, "fuzz cmin").__setitem__(
                "run", self.step(wf, "fuzz cmin")["run"] + "\nfuzz/ci-run.sh x y -- -runs=1"),
            "the cmin step running the target directly": lambda wf: self.step(wf, "fuzz cmin").__setitem__(
                "run", self.step(wf, "fuzz cmin")["run"] + "\ntarget/x86_64-unknown-linux-gnu/release/render_content -runs=100"),
            "written to $GITHUB_ENV on the cmin step": lambda wf: self.step(wf, "fuzz cmin").__setitem__(
                "run", 'echo "KASANE_FUZZ_COVERAGE_ONLY=1" >> "$GITHUB_ENV"\n' + self.step(wf, "fuzz cmin")["run"]),
            "exported on another step": lambda wf: self.step(wf, "ci-run.sh").__setitem__(
                "run", "export KASANE_FUZZ_COVERAGE_ONLY=1\n" + self.step(wf, "ci-run.sh")["run"]),
            "a step whose only cmin is a comment": lambda wf: (
                self.step(wf, "ci-run.sh").__setitem__("env", dict(on)),
                self.step(wf, "ci-run.sh").__setitem__("run", "# fuzz cmin\n" + self.step(wf, "ci-run.sh")["run"])),
            "cmin without its time bound": lambda wf: self.step(wf, "fuzz cmin").__setitem__(
                "run", self.step(wf, "fuzz cmin")["run"].replace("timeout 600 ", "")),
            "a time bound of zero (none)": lambda wf: self.step(wf, "fuzz cmin").__setitem__(
                "run", self.step(wf, "fuzz cmin")["run"].replace("timeout 600 ", "timeout 0 ")),
            "a command substituted into a cmin argument": lambda wf: self.step(wf, "fuzz cmin").__setitem__(
                "run", self.step(wf, "fuzz cmin")["run"].replace(
                    '"corpus/${{ matrix.target }}" -- -set',
                    '"$(target/x86_64-unknown-linux-gnu/release/render_content -runs=100)" -- -set')),
            "a command substituted into the count": lambda wf: self.step(wf, "fuzz cmin").__setitem__(
                "run", self.step(wf, "fuzz cmin")["run"].replace(
                    'find "corpus/${{ matrix.target }}"', 'find "$(render_content -runs=1)"')),
            "a backtick in an argument": lambda wf: self.step(wf, "fuzz cmin").__setitem__(
                "run", self.step(wf, "fuzz cmin")["run"].replace('-O "${{ matrix.target }}"', '-O "`id`"')),
        }
        for name, mutate in cases.items():
            with self.subTest(name):
                self.assertTrue(self.problems(mutate), f"not caught: {name}")

    def test_ci_run_refuses_it(self):
        for value in ("1", ""):
            with self.subTest(value=value):
                r = subprocess.run(["bash", str(ROOT / "fuzz/ci-run.sh"), "render_content", "/nonexistent", "--", "-runs=1"],
                                   capture_output=True, text=True,
                                   env=dict(os.environ, KASANE_FUZZ_COVERAGE_ONLY=value, FUZZ_TOOLCHAIN="none"))
                self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
                self.assertIn("KASANE_FUZZ_COVERAGE_ONLY is set", r.stdout + r.stderr)


class Shards(unittest.TestCase):
    """fuzz/ci-run-sharded.sh with a stub in place of fuzz/ci-run.sh."""

    STUB = """#!/usr/bin/env bash
dir=$2
k=$(basename "$dir")
ls "$dir" >> "$STUB_LOG"
case "${STUB_MODE:-ok}:$k" in
  fail:shard-2) echo "ci-run: x status=1"; exit 1 ;;
  kill:shard-1) kill -9 $$ ;;
esac
echo "ci-run: x status=0 finished=1"
echo "Done 1 runs in 0 second(s)"
"""

    def run_sharded(self, seeds, args, mode="ok"):
        d = Path(tempfile.mkdtemp())
        sd = d / "seeds"
        sd.mkdir()
        for name in seeds:
            (sd / name).write_text(name)
        stub = d / "stub.sh"
        stub.write_text(self.STUB)
        stub.chmod(0o755)
        log = d / "log"
        log.write_text("")
        env = dict(os.environ, FUZZ_CI_RUN=str(stub), STUB_LOG=str(log), STUB_MODE=mode)
        r = subprocess.run(["bash", str(ROOT / "fuzz/ci-run-sharded.sh"), "t", str(sd), *map(str, args)],
                           capture_output=True, text=True, env=env)
        return r.returncode, r.stdout + r.stderr, [ln for ln in log.read_text().splitlines() if ln]

    def test_all_seeds_dealt_names_with_spaces(self):
        seeds = ["a b", "c", "d e f", "g", "h"]
        code, out, dealt = self.run_sharded(seeds, [2, 5, 10])
        self.assertEqual(code, 0, out)
        self.assertEqual(sorted(dealt), sorted(seeds))

    def test_a_range_of_shards(self):
        code, out, dealt = self.run_sharded(["1", "2", "3", "4"], [4, 5, 10, 3, 4])
        self.assertEqual(code, 0, out)
        self.assertEqual(sorted(dealt), ["3", "4"])

    def test_a_failing_shard_fails(self):
        code, out, _ = self.run_sharded(["1", "2", "3"], [3, 5, 10], mode="fail")
        self.assertNotEqual(code, 0, out)

    def test_a_killed_shard_fails(self):
        code, out, _ = self.run_sharded(["1", "2", "3"], [3, 5, 10], mode="kill")
        self.assertNotEqual(code, 0, out)

    def test_refused_setups(self):
        for seeds, args in [
            ([], [1, 5, 10]),                       # no seeds
            (["1", "2"], [3, 5, 10]),               # a shard would be empty
            (["1", "2", "3"], [3, 5, 10, 3, 2]),    # first > last
            (["1", "2", "3"], [3, 5, 10, 0, 2]),    # first < 1
            (["1", "2", "3"], [3, 5, 10, 2, 4]),    # last > shards
            (["1", "2", "3"], [0, 5, 10]),          # no shards
            (["1", "2", "3"], [3, "x", 10]),        # not a number
            (["1", "2", "3"], [3, 5]),              # missing argument
        ]:
            with self.subTest(seeds=seeds, args=args):
                code, out, _ = self.run_sharded(seeds, args)
                self.assertNotEqual(code, 0, out)


crb = load("check_renderer_baselines", "scripts/check-renderer-baselines.py")


class RendererBaselines(unittest.TestCase):
    """scripts/check-renderer-baselines.py on synthetic dumps, histories and
    baselines: the advisory inputs and both platforms' baselines agree."""

    INPUTS = {  # file: (expectation, commands, candidate state)
        "a-text.pdf": ("safe-text:S", "redact --page 1 --rect 1 1 2 2", "REMOVED"),
        "a-refused.pdf": ("refused", "redact --page 1 --rect 1 1 2 2", "REFUSED"),
        "a-quiet.pdf": ("quiet:M", "redact --page 1 --rect 1 1 2 2|experimental-remove-text 1 --rect 1 1 2 2",
                        "REFUSED"),
        "a-kept.pdf": ("kept-bytes:K", "redact --page 1 --rect 1 1 2 2", "KEPT"),
        "a-render.pdf": ("fast", "render --page 1", "FAST"),  # no redact command: not a renderer case
    }

    def setUp(self):
        self.d = Path(tempfile.mkdtemp())
        self.dump = self.d / "dump"
        self.dump.mkdir()
        for f, (expect, cmds, _) in self.INPUTS.items():
            (self.dump / f"manifest-{f[:-4]}.tsv").write_text(f"{f}\tGHSA-test\t{cmds}\t{expect}\n")
        self.history = {"expected": {f: {"0.1.0": "LEAK", "candidate": st} for f, (_, _, st) in self.INPUTS.items()}}
        self.cases = {"vr:other": {"outcome": "ok", "renderers": self.renders()}}
        for f, (_, cmds, st) in self.INPUTS.items():
            if "redact " in cmds:
                out = "refused" if st == "REFUSED" else "ok"
                self.cases[f"adv:{f[:-4]}"] = {"outcome": out, "renderers": {} if out == "refused" else self.renders()}
        self.write()

    @staticmethod
    def renders():
        one = {"antialias": 0, "changed": 0, "font_substitution": 0, "snap": 0, "ink_left": 0, "secret_extracted": False}
        return {r: dict(one) for r in ("poppler", "mupdf", "pdfjs")}

    def baseline(self, platform, cases=None):
        return {"cases": self.cases if cases is None else cases, "dpi": 72, "platform": platform,
                "reason": "test", "schema_version": 1,
                "tools": {"poppler": "1", "mupdf": "1", "pdfjs": "1"}}

    def write(self, linux=None, mac=None):
        (self.d / "history.json").write_text(json.dumps(self.history))
        for platform, text in (("linux-x86_64", linux), ("darwin-arm64", mac)):
            (self.d / f"baseline-{platform}.json").write_text(
                text if isinstance(text, str) else json.dumps(text or self.baseline(platform)))

    # The script cases (`vr:`, `syn-`) the check requires, instead of
    # verify-redact.py's and verify-renderers.py's own.
    DECLARED = {"vr:other": "ok"}

    def run_check(self, platforms="linux-x86_64,darwin-arm64"):
        buf = io.StringIO()
        real = crb.script_cases
        crb.script_cases = lambda: dict(self.DECLARED)
        self.addCleanup(setattr, crb, "script_cases", real)
        with contextlib.redirect_stdout(buf):
            code = crb.main(["--dump", str(self.dump), "--history", str(self.d / "history.json"),
                             "--baselines", str(self.d), "--platforms", platforms])
        return code, buf.getvalue()

    def with_cases(self, platform, change):
        cases = json.loads(json.dumps(self.cases))
        change(cases)
        return self.baseline(platform, cases)

    def test_consistent(self):
        self.assertEqual(self.run_check(), (0, "check-renderer-baselines: consistent (linux-x86_64, darwin-arm64)\n"))

    def test_a_script_case_without_its_entries(self):
        # Declared by verify-redact.py, not in the baselines; one in the
        # baselines no script declares; one with another outcome.
        self.DECLARED = {"vr:other": "refused", "vr:new": "ok", "syn-x": "ok"}
        self.cases["syn-gone"] = {"outcome": "refused", "renderers": {}}
        self.write()
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        for platform in ("linux-x86_64", "darwin-arm64"):
            self.assertIn(f"{platform}:missing:vr:new", out)
            self.assertIn(f"{platform}:missing:syn-x", out)
            self.assertIn(f"{platform}:not_a_case:syn-gone", out)
            self.assertIn(f"{platform}:outcome:vr:other:ok!=refused", out)

    def test_the_real_script_cases_are_read(self):
        got = crb.script_cases()
        self.assertIn("vr:text", got)
        self.assertIn("syn-xfa", got)
        self.assertTrue(set(got.values()) <= {"ok", "refused"})

    def test_a_synthetic_case_without_a_declared_outcome(self):
        vr = types.SimpleNamespace(CASES=[("text", b"", [], "ok")])
        for made, declared in (({"syn-a", "syn-b"}, {"syn-a": "ok"}), ({"syn-a"}, {"syn-a": "ok", "syn-b": "ok"})):
            vrend = types.SimpleNamespace(load_verify_redact=lambda: vr, SYNTHETIC_OUTCOME=declared,
                                          synthetic_cases=lambda _vr, made=made: [(n, b"", []) for n in made])
            with self.assertRaises(SystemExit) as e:
                crb.declared_cases(vrend)
            self.assertIn("syn-b", str(e.exception))
        vrend.synthetic_cases = lambda _vr: [("syn-a", b"", []), ("syn-b", b"", [])]
        self.assertEqual(crb.declared_cases(vrend), {"vr:text": "ok", "syn-a": "ok", "syn-b": "ok"})

    def test_1_a_new_input_without_its_entries(self):
        (self.dump / "manifest-a-new.tsv").write_text("a-new.pdf\tGHSA-test\tredact --page 1 --rect 1 1 2 2\tquiet:Q\n")
        self.history["expected"]["a-new.pdf"] = {"0.1.0": "LEAK", "candidate": "REFUSED"}
        self.write()
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("linux-x86_64:missing:adv:a-new", out)
        self.assertIn("darwin-arm64:missing:adv:a-new", out)

    def test_2_3_an_entry_missing_or_extra(self):
        self.write(linux=self.with_cases("linux-x86_64", lambda c: c.pop("adv:a-text")),
                   mac=self.with_cases("darwin-arm64", lambda c: c.update({"adv:gone": {"outcome": "refused",
                                                                                        "renderers": {}}})))
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("linux-x86_64:missing:adv:a-text", out)
        self.assertIn("darwin-arm64:not_an_input:adv:gone", out)
        self.assertNotIn("darwin-arm64:missing", out)

    def test_4_a_key_twice(self):
        text = json.dumps(self.baseline("linux-x86_64"))
        text = text.replace('"cases": {', '"cases": {"adv:a-text": {"outcome": "ok", "renderers": {}}, ', 1)
        self.write(linux=text)
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("linux-x86_64:unreadable", out)
        # A manifest listing an input twice cannot run.
        (self.dump / "manifest-dup.tsv").write_text("a-text.pdf\tGHSA-test\tredact --page 1\tsafe-text:S\n")
        self.write()
        self.assertEqual(self.run_check()[0], 2)

    def test_5_order_alone_changes_nothing(self):
        rev = dict(reversed(list(self.cases.items())))
        self.write(linux=self.baseline("linux-x86_64", rev))
        self.assertEqual(self.run_check()[0], 0)

    def test_6_7_each_platform_on_its_own(self):
        for platform in ("linux-x86_64", "darwin-arm64"):
            other = "darwin-arm64" if platform == "linux-x86_64" else "linux-x86_64"
            bad = self.with_cases(platform, lambda c: c.pop("adv:a-quiet"))
            self.write(**({"linux": bad} if platform == "linux-x86_64" else {"mac": bad}))
            code, out = self.run_check()
            self.assertEqual(code, 1, out)
            self.assertIn(f"{platform}:missing:adv:a-quiet", out)
            self.assertNotIn(f"{other}:missing", out)
        # Every platform is required: a file missing is a failure.
        os.remove(self.d / "baseline-darwin-arm64.json")
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("darwin-arm64:unreadable", out)
        # And the platforms checked are the known ones only.
        self.assertEqual(self.run_check("linux-x86_64,windows-x86_64")[0], 2)
        self.assertEqual(self.run_check("")[0], 2)

    def test_8_an_outcome_that_is_not_one(self):
        self.write(linux=self.with_cases("linux-x86_64", lambda c: c["adv:a-text"].update(outcome="safe")))
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("linux-x86_64:malformed_case:adv:a-text", out)
        # The outcome the input must have: refused where history.json
        # expects the candidate to refuse, and the reverse.
        self.write(linux=self.with_cases("linux-x86_64", lambda c: c["adv:a-quiet"].update(
            outcome="ok", renderers=self.renders())))
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("linux-x86_64:outcome:adv:a-quiet:ok!=refused", out)
        # A candidate state that is no redaction outcome.
        self.history["expected"]["a-text.pdf"]["candidate"] = "LEAK"
        self.write()
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("no_outcome:a-text.pdf", out)

    def test_9_refused_with_renders_and_ok_without(self):
        self.write(linux=self.with_cases("linux-x86_64", lambda c: c["adv:a-refused"].update(
            renderers=self.renders())),
                   mac=self.with_cases("darwin-arm64", lambda c: c["adv:a-text"].update(renderers={})))
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("linux-x86_64:refused_with_renders:adv:a-refused", out)
        self.assertIn("darwin-arm64:ok_without_renders:adv:a-text", out)

    def test_9b_renderer_results_in_their_shape(self):
        for bad in (None, {}, {"changed": "3"}, {"changed": -1}, {"changed": 1.5}, {"changed": True},
                    {"changed": None}):
            def change(c, bad=bad):
                m = c["adv:a-text"]["renderers"]["poppler"]
                if bad is None or bad == {}:
                    c["adv:a-text"]["renderers"]["poppler"] = bad
                else:
                    m.update(bad)
            self.write(linux=self.with_cases("linux-x86_64", change))
            code, out = self.run_check()
            self.assertEqual(code, 1, (bad, out))
            self.assertIn("linux-x86_64:malformed_render:adv:a-text:poppler", out)
        for change, what in ((lambda m: m.pop("ink_left"), "no ink count"),
                             (lambda m: m.update(ink_left_not_judged=0), "both ink counts"),
                             (lambda m: m.update(secret_extracted="no"), "a flag that is no boolean"),
                             (lambda m: m.update(extra=0), "an unknown field")):
            self.write(mac=self.with_cases("darwin-arm64", lambda c: change(c["adv:a-text"]["renderers"]["mupdf"])))
            self.assertIn("darwin-arm64:malformed_render:adv:a-text:mupdf", self.run_check()[1], what)
        # A baseline that records a leak is no baseline.
        for leak in ({"ink_left": 3}, {"secret_extracted": True}, {"public_lost": True}):
            self.write(linux=self.with_cases("linux-x86_64", lambda c: c["adv:a-text"]["renderers"]["pdfjs"].update(leak)))
            self.assertIn("linux-x86_64:leak_recorded:adv:a-text:pdfjs", self.run_check()[1], leak)
        b = self.baseline("linux-x86_64")
        b["dpi"] = 0
        self.write(linux=b)
        self.assertIn("linux-x86_64:dpi", self.run_check()[1])

    def test_10_not_json_or_not_the_shape(self):
        self.write(linux="{not json")
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("linux-x86_64:unreadable", out)
        b = self.baseline("linux-x86_64")
        b["platform"] = "darwin-arm64"
        self.write(linux=b)
        self.assertIn("linux-x86_64:platform_or_schema", self.run_check()[1])
        b = self.baseline("linux-x86_64")
        del b["reason"]
        self.write(linux=b)
        self.assertIn("linux-x86_64:shape", self.run_check()[1])
        (self.d / "history.json").write_text("[]")
        self.assertEqual(self.run_check()[0], 1)

    def test_the_dump_and_the_history_agree(self):
        del self.history["expected"]["a-kept.pdf"]
        self.history["expected"]["a-ghost.pdf"] = {"candidate": "REFUSED"}
        self.write()
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("input_not_in_history:a-kept.pdf", out)
        self.assertIn("history_input_not_dumped:a-ghost.pdf", out)
        for f in self.dump.iterdir():
            f.unlink()
        self.assertEqual(self.run_check()[1].splitlines()[0], "PROBLEM: no_inputs")
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(crb.main(["--dump", str(self.d / "absent")]), 2)

class RedactSelection(unittest.TestCase):
    """The redaction corpus evaluates the committed selection, in its
    order, whatever the manifest gains; an id it cannot evaluate is an
    error, never silently dropped."""

    def setUp(self):
        self.mod = load("eval_redact_corpus", "scripts/eval-redact-corpus.py")
        self.files = [
            {"id": "b", "category": "office", "expect": "pass", "encrypted": "false", "producer": "x"},
            {"id": "a", "category": "office", "expect": "pass", "encrypted": "false", "producer": "y"},
            {"id": "c", "category": "scan", "expect": "pass", "encrypted": "true", "producer": "z"},
        ]

    def write(self, text):
        d = tempfile.mkdtemp()
        p = os.path.join(d, "selection.txt")
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(text)
        return p

    def test_order_and_comments(self):
        p = self.write("# header\nb\n\na  # note\n")
        self.assertEqual([f["id"] for f in self.mod.selected(self.files, p)], ["b", "a"])

    def test_without_a_file_the_rule_applies(self):
        self.assertIsNone(self.mod.selected(self.files, "/nonexistent/selection.txt"))

    def test_an_id_it_cannot_evaluate_is_an_error(self):
        for fid in ("missing", "c"):
            with self.assertRaises(SystemExit):
                self.mod.selected(self.files, self.write(fid + "\n"))


class ProducerString(unittest.TestCase):
    """fetch-corpus.py decodes a literal string's escapes (ISO 32000-1
    §7.3.4.2) before the producer family is taken from it."""

    def setUp(self):
        self.mod = load("fetch_corpus", "compat/fetch-corpus.py")

    def test_escapes(self):
        for raw, text in ((rb"(Skia\057PDF m120)", "Skia/PDF m120"), (rb"(a\(b\)c\\d)", "a(b)c\\d"),
                          (rb"(x\ny\t)", "x\ny\t"), (rb"(\101\0102)", "A\b2"), (b"(ab\\\ncd)", "abcd"),
                          (b"(ab\\\r\ncd)", "abcd"), (rb"(\q)", "q"), (rb"(a\8b)", "a8b"), (rb"(\9)", "9")):
            self.assertEqual(self.mod._pdf_string(raw), text)

    def test_family_of_an_escaped_producer(self):
        self.assertEqual(self.mod.normalise_producer(self.mod._pdf_string(rb"(Skia\057PDF m120)")),
                         "Skia (Chrome)")


if __name__ == "__main__":
    unittest.main(verbosity=1)
