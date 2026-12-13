#!/usr/bin/env bash
# RuSS visual check (M6.1 follow-up): launches the five examples one
# after another on YOUR machine and prints a short checklist per
# example. The builder's headless Linux box cannot judge window
# feel — resize smoothness, HiDPI sharpness, cursor shapes, focus
# rings, caret blink — so this is the human pass the milestones
# have been waiting for. Close each window (or Ctrl-C it) to move
# to the next example. Total: ~5 minutes.
set -u
cd "$(dirname "$0")"

run() {
  local ex="$1"; shift
  echo
  echo "=================================================================="
  echo "EXAMPLE: cargo run --example $ex"
  echo "=================================================================="
  for line in "$@"; do echo "  [ ] $line"; done
  echo "  (close the window to continue)"
  cargo run -q --example "$ex" || echo "  !! $ex exited with an error (see above)"
}

run rs-card \
  "Resize: stays crisp, re-centers, no stretch/flicker/black bars" \
  "Minimize then restore: redraws correctly" \
  "HiDPI/2x display: edges sharp, border thickness doubles physically" \
  "Idle 30s: CPU ~0% (top / Task Manager)"

run rs-layout \
  "Resize: layout reflows, nothing overlaps or clips wrongly" \
  "Text sharp at 2x (physical-size rasterization check)"

run rs-text \
  "Wrap/reflow on resize matches the window width" \
  "Text especially sharp on HiDPI — if blurry here, physical raster is broken" \
  "Bold/centered/spaced variants render distinctly"

run rs-form \
  "Hover: button brightens; cursor = pointer over button, text over field" \
  "Tab: amber :focus-visible ring; mouse click: NO ring" \
  "Buttons activate with Enter and Space when focused" \
  "Caret blinks; blink stops when the field loses focus" \
  "Backspace deletes a whole emoji and a whole accented letter (one grapheme)" \
  "Type quickly: no dropped or doubled characters" \
  "Drag-select text in the field; Shift+arrows extend selection" \
  "Disabled button: not-allowed cursor, no hover, no click"

run rs-hot \
  "Edit examples/hot.css color -> repaints live, no relayout flicker" \
  "Edit padding -> relayouts live" \
  "Break the CSS syntax -> error overlay appears, last good style kept" \
  "Fix the syntax -> overlay disappears, new style applies" \
  "Hover/focus state survives a reload"

run rs-motion \
  "Hover the card: smooth lift + brighten (transition), no judder" \
  "Press ASSIST button: scales to 0.96 smoothly, clicks still register on the scaled box" \
  "Badge pulses forever; spinner rotates forever (idle CPU is NOT 0% while these run — correct)" \
  "Hover GROW: width eases out (layout animation, slightly heavier feel is expected)" \
  "Bottom block: overlapping children show through each other under opacity 0.5 — judge: acceptable artifact or blocker?" \
  "Cross the window edge / minimize: animation pauses cleanly, resumes on redraw"

echo
echo "Done. Note anything that felt off, even slightly — a feel problem"
echo "is much cheaper now (pre-macro) than after M8. Paste notes back"
echo "with the milestone report."
