# TUI demo recordings

- `demo.tape`: the diff and inspect tour behind `tui/assets/demo.gif`.
- `mip-demo.tape`, `mip-demo-captions.txt`, `make-mip-demo.sh`: the MIP tour (source-editor model findings, `O` root probe, `B` capped profile sweep), recorded on `docs/showcase/demo/unit_commitment.lp` and `plant_loads.lp`.

Regenerate the MIP tour from the repository root with `tui/scripts/make-mip-demo.sh`. It builds `lp_diff` with `--features editor`, records the tape with `vhs`, burns the captions in (VHS has no overlay and this ffmpeg has no `drawtext`, so each caption is an ImageMagick PNG composited with `overlay`) and writes `docs/assets/mip-demo.{mp4,webm,gif,webp}` plus `mip-demo-poster.jpg`. Caption times in `mip-demo-captions.txt` are seconds on the finished video; after changing a `Sleep` in the tape, re-check them against the frames.
