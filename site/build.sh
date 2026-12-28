#!/usr/bin/env bash
# Collects the public pages from web/ into site/public, ready for: wrangler deploy
set -euo pipefail
cd "$(dirname "$0")"
rm -rf public
mkdir -p public/assets
cp _headers ../web/index.html ../web/join.html public/
for name in base.css site.css join.js landing.js map.js scenes.js field.js mark.svg icon.svg icon-32.png apple-touch-icon.png; do
  cp "../web/$name" public/assets/
done
echo "site/public is ready"
