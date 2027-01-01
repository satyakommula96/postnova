#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Builds an RPM package (Fedora 40, openSUSE Tumbleweed and later) from the
# release binary: target/rpm/cosmic-ext-postnova-<version>-1.<arch>.rpm
# Needs rpmbuild (Debian/Ubuntu: the "rpm" package).
#
#   just rpm            # or: packaging/rpm.sh
#   sudo dnf install ./target/rpm/cosmic-ext-postnova-*.rpm

set -euo pipefail

cd "$(dirname "$0")/.."

name=cosmic-ext-postnova
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# RPM has no "-" in versions; "~" sorts 0.7.0~rc.1 before 0.7.0.
version=${version//-/\~}
arch=$(uname -m)
out=$PWD/target/rpm
stage=$out/stage

cargo build --profile dist --locked -p "$name" -p "$name-applet"

rm -rf "$out"
just rootdir="$stage" target-dir=target/dist install
strip --strip-unneeded "$stage/usr/bin/$name" "$stage/usr/bin/$name-applet"
install -Dm0644 LICENSE "$stage/usr/share/licenses/$name/LICENSE"

cat > "$out/$name.spec" <<EOF
Name:     $name
Version:  $version
Release:  1
Summary:  Email client for the COSMIC(TM) desktop
License:  GPL-3.0-only
URL:      https://github.com/satyakommula96/postnova
# By library, as the distributions name their packages differently. These
# are opened when needed, which rpmbuild does not see in the binary.
Requires: libxkbcommon.so.0()(64bit)
Requires: libfontconfig.so.1()(64bit)
Requires: libdbus-1.so.3()(64bit)
Recommends: gnome-keyring
Recommends: gnupg2

%description
A native mail client built with libcosmic: IMAP sync with push (IDLE),
SMTP sending, Gmail and Microsoft sign-in, conversations, full-text search,
and HTML email drawn by a built-in Rust renderer with remote images blocked
until allowed.

Passwords are kept in the desktop keyring (Secret Service), so a keyring
such as gnome-keyring must be running.

Includes a panel applet with the unread count (Settings > Desktop > Panel >
Applets).

%install
cp -a "$stage/." "%{buildroot}/"

%files
/usr/bin/*
/usr/share/applications/*
/usr/share/metainfo/*
/usr/share/icons/hicolor/*/apps/*
%license /usr/share/licenses/$name
EOF

# The binaries are stripped already; no debug packages.
rpmbuild -bb --target "$arch" \
    --define "_topdir $out/build" --define "_rpmdir $out/build/RPMS" \
    --define "debug_package %{nil}" --define "__strip /bin/true" \
    "$out/$name.spec"
mv "$out/build/RPMS/$arch/"*.rpm "$out/"
rm -rf "$out/build" "$stage"
echo "Built $(ls "$out"/*.rpm)"
