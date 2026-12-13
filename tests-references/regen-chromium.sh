#!/usr/bin/env bash
# Regenerate expected.json from the .html fixtures with headless Chromium.
# Usage: tests-references/regen-chromium.sh [chromium-binary]
set -euo pipefail
CHROME="${1:-chromium-browser}"
cd "$(dirname "$0")"
python3 - "$CHROME" <<'PY'
import json, re, subprocess, sys, pathlib
chrome = sys.argv[1]
cases = {}
# word-widths.html is NOT a rect fixture (word -> px table for the
# word_widths test): skip it or it lands in expected.json as a bogus case.
for html in sorted(pathlib.Path(".").glob("*.html")):
    if html.name == "word-widths.html":
        continue
    name = html.stem
    dom = subprocess.run([chrome, "--headless=new", "--disable-gpu", "--no-sandbox",
                          "--allow-file-access-from-files",
                          "--window-size=800,600", "--virtual-time-budget=3000",
                          "--dump-dom", f"file://{html.resolve()}"],
                         capture_output=True, text=True, timeout=60).stdout
    m = re.search(r'<pre id="out">(.*?)</pre>', dom, re.S)
    if not m or m.group(1).strip() == "pending":
        sys.exit(f"FAIL {name}: no rects dumped (script did not run?)")
    # M5 follow-up 1: loud failure if Inter was not actually loaded
    # (silent system-font fallback was the M4.2 harness bug). The
    # text-* fixtures write this marker when document.fonts.check
    # reports the loaded spec missing.
    if "FONT_NOT_LOADED" in m.group(1):
        sys.exit(f"FAIL {name}: FONT_NOT_LOADED (document.fonts.check false) — "
                 "fix the @font-face path or the fonts.load await, do not record fallback metrics")
    # Chromium escapes & < > in dump-dom text; JSON numbers/quotes survive.
    import html as htmllib
    cases[name] = json.loads(htmllib.unescape(m.group(1)))
out = {
  "generated_by": "tests-references/regen-chromium.sh",
  "note": "Rects are [x,y,width,height] from getBoundingClientRect() in headless Chromium, body margin 0, *{box-sizing:border-box}. Keys: root, k0..kN in document order. Text cases (text-*) measure a <span> of real words shaped with the bundled Inter (@font-face). Regenerate rather than hand-editing.",
  "cases": {k: cases[k] for k in sorted(cases)},
}
pathlib.Path("expected.json").write_text(json.dumps(out, indent=1) + "\n")
print(f"wrote expected.json ({len(cases)} cases)")
PY
