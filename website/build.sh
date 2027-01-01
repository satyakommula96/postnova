#!/bin/sh
# Builds the site into website/dist: the pages, plus the icon and
# screenshots from the app's own resources, so they are never copied by hand.
set -eu
cd "$(dirname "$0")"
rm -rf dist
mkdir -p dist/assets
cp index.html privacy.html cosmic-email-clients.html styles.css site.js robots.txt sitemap.xml dist/
cp og.png dist/assets/
cp ../resources/icons/hicolor/scalable/apps/io.github.satyakommula96.Postnova.svg dist/assets/icon.svg
cp ../resources/screenshots/*.png dist/assets/
