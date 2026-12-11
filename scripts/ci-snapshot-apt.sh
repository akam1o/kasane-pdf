#!/bin/sh
# The base tools of the `cmyk-policy` job (pr.yml), from the Ubuntu
# archive as of the pins' snapshot (compat/cmyk-policy-reference.json).
#
#   ci-snapshot-apt.sh PINS COPY HIT
#
# Warm (HIT is "true" and COPY holds the snapshot): apt reads the cached
# copy of the snapshot (scripts/ci-snapshot-mirror.py) through `copy:`
# sources that are the image's own sources with only the URI changed:
# Ubuntu's signature on each InRelease, each index against its InRelease
# and each .deb against its index are checked by apt as for the service.
# The service is not contacted. If anything of that fails, the copy is
# dropped and the cold path runs, once.
#
# Cold: as before the copy existed — the CA certificates from the current
# archive, then APT::Snapshot and everything from snapshot.ubuntu.com
# (apt retries a failed request 3 times). The indexes are kept as
# downloaded (uncompressed) and the .debs of this step, with the
# snapshot's CA certificates and what they need, are kept in COPY.staging
# for the copy a run on main saves.
#
# Prints "snapshot source: copy|service" and writes it to GITHUB_OUTPUT
# (`path`) when that is set.
set -eu
pins=$1 copy=$2 hit=$3
snap=$(sed -n 's/.*"apt_snapshot": "\([0-9TZ]*\)".*/\1/p' "$pins")
test -n "$snap"
base="curl git build-essential pkg-config python3"
mirror="$copy/$snap"
sources=/etc/apt/sources.list.d/ubuntu.sources
archives=/var/cache/apt/archives

warm() {
  [ "$hit" = true ] && [ -d "$mirror/dists" ] || return 1
  cp "$sources" /etc/apt/ubuntu.sources.service
  sed -E "s#^URIs: https?://(archive|security)\.ubuntu\.com/ubuntu/?\$#URIs: copy:$mirror/#" \
    /etc/apt/ubuntu.sources.service > "$sources"
  if grep '^URIs:' "$sources" | grep -qv "^URIs: copy:$mirror/\$"; then
    echo "::warning::the image's sources name another archive: the snapshot copy is not used"
    return 1
  fi
  echo 'Acquire::By-Hash "no";' > /etc/apt/apt.conf.d/98kasane-snapshot-copy
  apt-get update -o APT::Update::Error-Mode=any &&
    apt-get install -y --no-install-recommends ca-certificates $base
}

unwarm() {
  echo "::warning::the cached snapshot copy did not serve the packages: reading snapshot.ubuntu.com"
  [ -f /etc/apt/ubuntu.sources.service ] && mv /etc/apt/ubuntu.sources.service "$sources"
  rm -f /etc/apt/apt.conf.d/98kasane-snapshot-copy
  rm -rf /var/lib/apt/lists/* "$archives"/*.deb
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
  # From here on every apt command reads the snapshot (indexes
  # and .debs); any index that cannot be fetched fails the step.
  echo "APT::Snapshot \"$snap\";" > /etc/apt/apt.conf.d/99kasane-snapshot
  apt-get update -o APT::Update::Error-Mode=any -o Acquire::Retries=3 -o Acquire::GzipIndexes=false
  apt-get install -y --no-install-recommends -o Acquire::Retries=3 $base
  # The snapshot's CA certificates and what they brought, for the copy
  # (a warm run installs them from it).
  (cd "$archives" && apt-get download -o Acquire::Retries=3 $(cat /tmp/kasane-pkgs-ca))
  rm -rf "$copy.staging"
  mkdir -p "$copy.staging"
  cp "$archives"/*.deb "$copy.staging"/
fi
rm -f "$archives"/*.deb
echo "snapshot source: $path"
[ -n "${GITHUB_OUTPUT:-}" ] && echo "path=$path" >> "$GITHUB_OUTPUT"
exit 0
