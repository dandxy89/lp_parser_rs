# VHS tape for the MIP tour of the lp_diff TUI.
#
# Render through tui/scripts/make-mip-demo.sh, which fills in the placeholders
# below, burns in the captions and writes the web assets. Run on its own it
# produces only the raw, uncaptioned recording.
#
# Story, in four beats (every pane is a real result, nothing is staged):
#   1. The source editor (`v`, needs --features editor) shows the model
#      diagnostics: big-m-loose with its tightening, big-m-unbounded, the
#      integrality leak, weak-aggregated-link and wide-integer-domain.
#   2. `O` probes the small model at its root.
#   3. `O` again on a larger model whose weak bound earns a heuristic verdict.
#   4. `B` runs the capped profile sweep.
#
# The editor never saves: the tightening is applied, shown and undone, and the
# fixture on disk stays as committed.

Output "__OUT__"

Set Shell "bash"
Set FontSize 14
Set Width 1440
Set Height 810
Set Theme "Catppuccin Mocha"
Set CursorBlink false
Set TypingSpeed 40ms

# --- setup (off camera) ---
Hide
Type 'export PATH=__BIN__:$PATH && cd __ROOT__ && clear'
Enter
Sleep 500ms
Show

# ===========================================================================
# Beat 1 - the model, then its source with the MIP findings in the gutter
# ===========================================================================
Type "lp_diff docs/showcase/demo/unit_commitment.lp --theme dark"
Sleep 500ms
Enter
Sleep 3s

Type "v"
Sleep 3.5s

# First stop is the model-wide scaling note; step past it to max_1.
Type "]d"
Sleep 300ms
Type "]d"
Sleep 4s

# The code action proposes the tighter M; apply it, then undo.
Type ":actions"
Enter
Sleep 3s
Enter
Sleep 3s
Type "u"
Sleep 1.5s

# big-m-unbounded: q has no finite upper bound, so M cannot be checked.
Type "/ramp"
Enter
Sleep 400ms
Type "]d"
Sleep 4s

# big-m-integrality-leak: M = 1e7 against the integrality tolerance.
Type "/trim_link"
Enter
Sleep 400ms
Type "]d"
Sleep 4s

# weak-aggregated-link: one inequality links three variables to one binary.
Type "/agg_link"
Enter
Sleep 400ms
Type "]d"
Sleep 4s

# wide-integer-domain: an integer ranging over [0, 100000].
Type "/wide_need"
Enter
Sleep 400ms
Type "]d"
Sleep 300ms
Type "]d"
Sleep 4s

Type ":q!"
Enter
Sleep 1s

# ===========================================================================
# Beat 2 - probe the small model at its root
# ===========================================================================
Type "O"
Sleep 6500ms
Escape
Sleep 800ms

# ===========================================================================
# Beat 3 - a model with a weak bound: measured figures, then a heuristic verdict
# ===========================================================================
Hide
Type "q"
Sleep 400ms
Type "clear"
Enter
Show

Type "lp_diff docs/showcase/demo/plant_loads.lp --theme dark"
Sleep 500ms
Enter
Sleep 2.5s

Type "O"
Sleep 7s
Escape
Sleep 800ms

# ===========================================================================
# Beat 4 - the profile sweep, baseline capped
# ===========================================================================
Type "B"
Sleep 7s

# End on the profile pane; quit off camera.
Hide
Escape
Type "q"
