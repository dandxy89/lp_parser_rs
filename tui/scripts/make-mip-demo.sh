#!/usr/bin/env bash
# Build the TUI, record tui/scripts/mip-demo.tape, burn in the captions from
# tui/scripts/mip-demo-captions.txt and write the web assets to docs/assets:
#   mip-demo.{mp4,webm,gif,webp} and mip-demo-poster.jpg
#
# Needs: cargo, vhs (with ttyd), ffmpeg (the overlay filter; drawtext is not
# required), ImageMagick, gifsicle, img2webp.
#
#   tui/scripts/make-mip-demo.sh                        # everything
#   RAW=path/to/raw.mp4 tui/scripts/make-mip-demo.sh    # reuse a recording
#
# Environment: CARGO_TARGET_DIR (default: the workspace's target directory),
# WORK (scratch directory, default a fresh temporary one), POSTER_AT (seconds),
# FONT (a monospace font file; default: the first of the common system
# monospace fonts found, else whatever fontconfig calls "monospace").
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

target="${CARGO_TARGET_DIR:-$root/target}"
work="${WORK:-$(mktemp -d "${TMPDIR:-/tmp}/mip-demo.XXXXXX")}"
poster_at="${POSTER_AT:-62}"
out="$root/docs/assets"
captions="$root/tui/scripts/mip-demo-captions.txt"
mkdir -p "$work" "$out"

for tool in cargo vhs ffmpeg ffprobe magick gifsicle img2webp; do
  command -v "$tool" > /dev/null || { echo "missing: $tool" >&2; exit 1; }
done

# A monospace font for the captions: FONT, else the first common system one, else fontconfig's pick.
font="${FONT:-}"
if [[ -z $font ]]; then
  for candidate in /System/Library/Fonts/Menlo.ttc /usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf \
    /usr/share/fonts/dejavu/DejaVuSansMono.ttf /usr/share/fonts/TTF/DejaVuSansMono.ttf; do
    if [[ -f $candidate ]]; then
      font="$candidate"
      break
    fi
  done
fi
if [[ -z $font ]] && command -v fc-match > /dev/null; then
  font="$(fc-match -f '%{file}' monospace)"
fi
[[ -f $font ]] || { echo "no monospace font found; set FONT to a font file" >&2; exit 1; }

if [[ -z ${RAW:-} ]]; then
  # 1. Build. The editor feature is what puts the model diagnostics on screen.
  CARGO_TARGET_DIR="$target" nice cargo build --release -p lp_parser_tui --features editor

  # 2. Record. The tape's placeholders are filled in here.
  raw="$work/raw.mp4"
  sed -e "s|__OUT__|$raw|" -e "s|__BIN__|$target/release|" -e "s|__ROOT__|$root|" \
    tui/scripts/mip-demo.tape > "$work/mip-demo.tape"
  vhs "$work/mip-demo.tape"
else
  raw="$RAW"
fi

# 3. Captions: one PNG per line, composited with overlay, because an ffmpeg
# build may lack the drawtext filter. They sit in the bottom margin, right-aligned, so they never cover
# the terminal.
inputs=(-i "$raw")
chain=""
last="0:v"
n=0
while IFS=, read -r start end text; do
  [[ -z ${start// /} || $start == \#* ]] && continue
  n=$((n + 1))
  png="$work/caption-$n.png"
  magick -background 'rgba(17,17,27,0.88)' -fill '#cdd6f4' -font "$font" -pointsize 19 \
    "label:$text" -bordercolor 'rgba(17,17,27,0.88)' -border 12x7 "$png"
  inputs+=(-i "$png")
  chain+="[$last][$n:v]overlay=x=W-w-50:y=H-h-12:enable='between(t,$start,$end)'[v$n];"
  last="v$n"
done < "$captions"
[[ $n -gt 0 ]] || { echo "no captions in $captions" >&2; exit 1; }
chain="${chain%;}"
captioned="$work/captioned.mp4"
ffmpeg -v error -y "${inputs[@]}" -filter_complex "$chain" -map "[$last]" \
  -c:v libx264 -crf 14 -preset medium -pix_fmt yuv420p "$captioned"

# 4. Web assets. mp4 and webm match docs/assets/demo.*; the GIF and animated
# WebP are the <img> fallbacks.
ffmpeg -v error -y -i "$captioned" -c:v libx264 -crf 27 -preset slow -pix_fmt yuv420p \
  -movflags +faststart -an "$out/mip-demo.mp4"
ffmpeg -v error -y -i "$captioned" -c:v libvpx-vp9 -crf 36 -b:v 0 -row-mt 1 -an "$out/mip-demo.webm"
ffmpeg -v error -y -ss "$poster_at" -i "$captioned" -frames:v 1 -q:v 3 "$out/mip-demo-poster.jpg"

# GIF: 10 fps, 960 wide, one shared palette; gifsicle then drops redundant pixels.
filters="fps=10,scale=960:-1:flags=lanczos"
ffmpeg -v error -y -i "$captioned" -vf "$filters,palettegen=max_colors=96:stats_mode=diff" "$work/palette.png"
ffmpeg -v error -y -i "$captioned" -i "$work/palette.png" \
  -lavfi "$filters[x];[x][1:v]paletteuse=dither=none:diff_mode=rectangle" "$work/mip-demo.gif"
gifsicle -O3 --lossy=30 "$work/mip-demo.gif" -o "$out/mip-demo.gif"

# Animated WebP from the same 10 fps frames.
mkdir -p "$work/frames"
rm -f "$work"/frames/*.png
ffmpeg -v error -y -i "$captioned" -vf "$filters" "$work/frames/%05d.png"
img2webp -lossy -q 70 -kmax 10 -kmin 5 -d 100 -loop 0 "$work"/frames/*.png -o "$out/mip-demo.webp"

ls -l "$out"/mip-demo*
echo "work directory: $work"
