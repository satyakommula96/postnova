#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Makes a signed apt repository out of Debian packages: a folder of static
# files, for any web server.
#
#   packaging/apt-repo.sh <folder with .deb files> <output folder> <its address>
#
# Signs with the one secret key in the GnuPG home (GNUPGHOME), and puts its
# public half beside the packages as postnova.asc. Needs apt-ftparchive
# (the "apt-utils" package). See packaging/README.md.

set -euo pipefail

debs=$(realpath "$1")
url=${3%/}
mkdir -p "$2"
out=$(realpath "$2")
if [[ -n "$(ls -A "$out")" ]]; then
    echo "$out is not empty" >&2
    exit 1
fi

key=$(gpg --batch --list-secret-keys --with-colons | awk -F: '$1 == "fpr" { print $10; exit }')
[[ -n "$key" ]] || { echo "no secret key to sign with" >&2; exit 1; }

mkdir -p "$out/pool"
cp "$debs"/*.deb "$out/pool/"
cd "$out"

archs=()
for deb in pool/*.deb; do archs+=("$(dpkg-deb --field "$deb" Architecture)"); done
mapfile -t archs < <(printf '%s\n' "${archs[@]}" | sort -u)
for arch in "${archs[@]}"; do
    dir=dists/stable/main/binary-$arch
    mkdir -p "$dir"
    apt-ftparchive --arch "$arch" packages pool > "$dir/Packages"
    gzip -9 -n -k "$dir/Packages"
done

apt-ftparchive \
    -o APT::FTPArchive::Release::Origin=Postnova \
    -o APT::FTPArchive::Release::Label=Postnova \
    -o APT::FTPArchive::Release::Suite=stable \
    -o APT::FTPArchive::Release::Codename=stable \
    -o APT::FTPArchive::Release::Components=main \
    -o APT::FTPArchive::Release::Architectures="${archs[*]}" \
    release dists/stable > Release
mv Release dists/stable/Release
gpg --batch --yes --local-user "$key" --clearsign --output dists/stable/InRelease dists/stable/Release
gpg --batch --yes --local-user "$key" --armor --detach-sign --output dists/stable/Release.gpg dists/stable/Release
gpg --batch --armor --export "$key" > postnova.asc

cat > postnova.sources <<EOF
Types: deb
URIs: $url
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/postnova.asc
EOF

cat > index.html <<EOF
<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Postnova's apt repository</title>
<h1>Postnova's apt repository</h1>
<p>For Pop!_OS and Ubuntu 24.04 and later, on ${archs[*]}:</p>
<pre>sudo mkdir -p /etc/apt/keyrings
sudo curl -fsSL -o /etc/apt/keyrings/postnova.asc $url/postnova.asc
sudo curl -fsSL -o /etc/apt/sources.list.d/postnova.sources $url/postnova.sources
sudo apt update
sudo apt install cosmic-ext-postnova</pre>
<p>The key's fingerprint: <code>$key</code></p>
<p><a href="https://github.com/satyakommula96/postnova">Postnova on GitHub</a></p>
</html>
EOF
echo "Made $out for ${archs[*]}, signed by $key"
