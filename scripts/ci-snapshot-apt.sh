#!/bin/sh
# The base tools of the `cmyk-policy` job (pr.yml), from the Ubuntu
# archive as of the pins' snapshot (compat/cmyk-policy-reference.json).
#
#   ci-snapshot-apt.sh PINS INRELEASE COPY HIT
#
# Warm (HIT is "true" and COPY holds the snapshot): apt reads the cached
# copy of the snapshot (scripts/ci-snapshot-mirror.py) through `copy:`
# sources that are the image's own sources with only the URI changed.
# The copy's InRelease files must be the snapshot's (INRELEASE: their
# SHA-256s, recorded in the repository); Ubuntu's signature on each, each
# index against its InRelease and each .deb against its index are checked
# by apt as for the service, and the pinned packages must be in the copy.
# The service is not contacted. If anything of that fails, the copy is
# dropped and the cold path runs, once.
#
# Cold: as before the copy existed — the CA certificates from the current
# archive, then APT::Snapshot and everything from snapshot.ubuntu.com
# (apt retries a failed request 3 times). The indexes are kept as
# downloaded (uncompressed) and the .debs of this step, with the
# snapshot's CA certificates and what they need, are kept in COPY.staging
# for the copy a run on main saves (a failure there is only a warning,
# and no `complete` mark: no copy is built).
#
# Prints "snapshot source: copy|service" and writes it to GITHUB_OUTPUT
# (`path`) when that is set.
set -eu
pins=$1 inrelease=$(realpath "$2") copy=$3 hit=$4
snap=$(sed -n 's/.*"apt_snapshot": "\([0-9TZ]*\)".*/\1/p' "$pins")
test -n "$snap"
base="curl git build-essential pkg-config python3"
mirror="$copy/$snap"
sources=/etc/apt/sources.list.d/ubuntu.sources
archives=/var/cache/apt/archives
# The image deletes every .deb after dpkg and apt update; the job keeps
# them for the pins' check and the copy, and deletes them itself.
rm -f /etc/apt/apt.conf.d/docker-clean

warm() {
  [ "$hit" = true ] && [ -d "$mirror/dists" ] || return 1
  if ! (cd "$mirror" && sha256sum --check --strict --quiet "$inrelease"); then
    echo "::warning::the cached snapshot copy's InRelease files are not the recorded ones"
    return 1
  fi
  cp "$sources" /etc/apt/ubuntu.sources.service || return 1
  sed -E "s#^URIs: https?://(archive|security)\.ubuntu\.com/ubuntu/?\$#URIs: copy:$mirror/#" \
    /etc/apt/ubuntu.sources.service > "$sources" || return 1
  if grep '^URIs:' "$sources" | grep -qv "^URIs: copy:$mirror/\$"; then
    echo "::warning::the image's sources name another archive: the snapshot copy is not used"
    return 1
  fi
  echo 'Acquire::By-Hash "no";' > /etc/apt/apt.conf.d/98kasane-snapshot-copy || return 1
  apt-get update -o APT::Update::Error-Mode=any || return 1
  apt-get install -y --no-install-recommends ca-certificates $base || return 1
  # The pinned packages and what they need, from the copy, or the copy
  # is not used (ci-reference-pins.py checks them after this).
  want=$(python3 -c 'import json, sys; print(" ".join(p["name"] + "=" + p["version"] for p in json.load(open(sys.argv[1]))["packages"]))' "$pins") || return 1
  apt-get install -y --no-install-recommends --download-only $want || return 1
}

unwarm() {
  echo "::warning::the cached snapshot copy did not serve the packages: reading snapshot.ubuntu.com"
  if [ -f /etc/apt/ubuntu.sources.service ]; then
    mv /etc/apt/ubuntu.sources.service "$sources" || exit 1
  fi
  rm -f /etc/apt/apt.conf.d/98kasane-snapshot-copy
  rm -rf /var/lib/apt/lists/* "$archives"/*.deb
}

stage() {
  # The snapshot's CA certificates and what they brought, for the copy
  # (a warm run installs them from it).
  if [ -s /tmp/kasane-pkgs-ca ]; then
    (cd "$archives" && apt-get download -o Acquire::Retries=3 $(cat /tmp/kasane-pkgs-ca)) || return 1
  fi
  rm -rf "$copy.staging" && mkdir -p "$copy.staging" &&
    cp "$archives"/*.deb "$copy.staging"/ &&
    touch "$copy.staging/complete"
}

if warm; then
  path=copy
else
  [ "$hit" = true ] && unwarm
  path=service
  # The snapshot service is HTTPS only: the CA certificates come
  # first, from the current archive (apt's signed index).
  apt-get update -o APT::Update::Error-Mode=any
  dpkg-query -W -f '${Package}\n' | sort > /tmp/kasane-pkgs-before
  apt-get install -y --no-install-recommends ca-certificates
  dpkg-query -W -f '${Package}\n' | sort | comm -13 /tmp/kasane-pkgs-before - > /tmp/kasane-pkgs-ca
  rm -f "$archives"/*.deb
  # From here on every apt command reads the snapshot (indexes
  # and .debs); any index that cannot be fetched fails the step.
  echo "APT::Snapshot \"$snap\";" > /etc/apt/apt.conf.d/99kasane-snapshot
  apt-get update -o APT::Update::Error-Mode=any -o Acquire::Retries=3 -o Acquire::GzipIndexes=false
  apt-get install -y --no-install-recommends -o Acquire::Retries=3 $base
  stage || echo "::warning::the packages of this step could not be kept for the snapshot copy"
fi
rm -f "$archives"/*.deb
echo "snapshot source: $path"
[ -n "${GITHUB_OUTPUT:-}" ] && echo "path=$path" >> "$GITHUB_OUTPUT"
exit 0
