#!/bin/bash
# Fails when the icon source would not draw the same everywhere: text, raster
# images, filters, scripts or references outside the file.
#   scripts/check-icon.sh [SVG]
set -euo pipefail
python3 -I - "${1:-$(dirname "$0")/../assets/icon.svg}" <<'PY'
import re, sys, xml.etree.ElementTree as ET

path = sys.argv[1]
banned = {"text", "tspan", "textPath", "font", "image", "feImage", "foreignObject",
          "filter", "script", "style"}
problems = []
with open(path, encoding="utf-8") as file:
    source = file.read()
if "<?xml-stylesheet" in source or "<!DOCTYPE" in source:
    problems.append("a stylesheet instruction or DOCTYPE")
for element in ET.fromstring(source).iter():
    name = element.tag.rsplit("}", 1)[-1]
    if name in banned:
        problems.append(f"a <{name}> element")
    for key, value in element.attrib.items():
        targets = re.findall(r"url\(\s*[\"']?([^)\"']*)", value)
        if key.rsplit("}", 1)[-1] == "href":
            targets.append(value)
        problems += [f"an external reference to {t}" for t in targets if not t.startswith("#")]
if problems:
    sys.exit(f"{path} is not portable: it has " + ", ".join(problems))
PY
