#!/bin/sh
# Release builder only. Keep Git and Node private to mpa, off the user's PATH.
set -eu
dest=${1:?usage: linux-runtime.sh RELEASE_DIRECTORY}/runtime
mkdir -p "$dest/bin" "$dest/licenses"
cp packaging/package*.json "$dest/"
npm ci --prefix "$dest" --ignore-scripts --no-bin-links --no-audit --no-fund
docker run --rm --network none node:24.22.3-bookworm sh -ec '
    mkdir -p /tmp/runtime/bin /tmp/runtime/licenses
    cp /usr/bin/git /usr/local/bin/node /tmp/runtime/bin/
    cp /etc/ssl/certs/ca-certificates.crt /tmp/runtime/
    cp /usr/share/doc/git/copyright /tmp/runtime/licenses/git
    cp /usr/share/common-licenses/GPL-2 /tmp/runtime/licenses/
    cp /usr/local/LICENSE /tmp/runtime/licenses/node
    cp -R /usr/share/git-core/templates /tmp/runtime/templates
    git --version > /tmp/runtime/licenses/versions
    node --version >> /tmp/runtime/licenses/versions
    tar -C /tmp/runtime -cf - .
' > "$dest/tools.tar"
tar -C "$dest" -xf "$dest/tools.tar"
rm "$dest/tools.tar"
