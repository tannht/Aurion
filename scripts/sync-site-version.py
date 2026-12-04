#!/usr/bin/env python3
"""Stamp the app's version (crates/app/tauri.conf.json) onto the website.

The site's current version is read from its JSON-LD softwareVersion; every
occurrence of it in site/index.html and site/i18n/*.json (download links, the
"Version x.y.z" lines and their translations) is replaced. Run before deploying.
"""
import json
import pathlib
import re
import sys

root = pathlib.Path(__file__).resolve().parent.parent
app = json.loads((root / "crates/app/tauri.conf.json").read_text())["version"]
index = root / "site/index.html"
m = re.search(r'"softwareVersion":\s*"([^"]+)"', index.read_text())
if not m:
    sys.exit("softwareVersion not found in site/index.html")
old = m.group(1)
if old == app:
    print(f"site already at {app}")
    sys.exit(0)

# Match the version only where it stands alone, so 0.1.0 never touches 10.1.0.
pat = re.compile(r"(?<![\d.])" + re.escape(old) + r"(?![\d])")
for f in [index, *sorted((root / "site/i18n").glob("*.json"))]:
    text = f.read_text()
    new, n = pat.subn(app, text)
    if n:
        f.write_text(new)
        print(f"{f.relative_to(root)}: {n}")
print(f"site {old} -> {app}")
