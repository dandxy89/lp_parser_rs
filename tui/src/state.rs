//! Plain state types held by [`crate::app::App`]: the solver and analysis
//! state machines, per-section view state, filters, sort modes, the jumplist,
//! and the command palette's command table.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line, Span};
use ratatui::widgets::ListState;

use crate::diff_model::{DiffEntry, DiffKind, sort_indices_by_delta};
use crate::solver::{InfeasibilityDiagnosis, SolveDiffResult, SolveResult};
use crate::widgets::{delta_column, kind_prefix, kind_style, text};

/// State machine for the LP solver overlay.
#[derive(Debug)]
pub enum SolveState {
    /// No solver activity.
    Idle,
    /// Showing the file picker popup (choose file 1 or 2).
    Picking,
    /// Solver is running in a background thread. `started` is recorded at launch
    /// so the overlay can show elapsed time during long solves.
    Running { file: String, started: Instant },
    /// Solve completed successfully.
    Done(Box<SolveResult>),
    /// Both solvers running in parallel; optional results filled as they complete.
    RunningBoth { file1: String, file2: String, result1: Option<Box<SolveResult>>, result2: Option<Box<SolveResult>>, started: Instant },
    /// Both solves completed; showing comparison view.
    DoneBoth(Box<SolveDiffResult>),
    /// Solve failed with an error message.
    Failed(String),
}

/// State for the what-if prompt overlay (`E` on a selected constraint):
/// edit the constraint's RHS in memory and re-solve against the baseline.
#[derive(Debug, Clone)]
pub struct WhatIfPrompt {
    /// Name of the constraint being edited.
    pub constraint_name: String,
    /// The constraint's current RHS in the baseline problem (file 1).
    pub current_rhs: f64,
    /// Editable buffer for the new RHS value being typed.
    pub input: tui_input::Input,
    /// Validation error from the last confirm attempt, if any.
    pub error: Option<String>,
}

/// A scrollable read-only text overlay, held only while it is open: the
/// diagnostics pane (`D`) and the presolve log (`l` from the `P` picker).
///
/// The lines are built once when the pane opens rather than per frame, because
/// building them is a full pass over the matrix (diagnostics) or over the whole
/// rewrite record (presolve log), and neither changes while the pane is up.
#[derive(Debug, Clone)]
pub struct ScrollPane {
    /// Pre-built display lines.
    pub lines: Vec<Line<'static>>,
    /// Scroll offset, clamped to the content height when the pane is drawn.
    pub scroll: usize,
    /// What `w` writes, as `(filename suffix, body)`. `None` in panes with
    /// nothing to export — the pane carries its own write target so the key
    /// handler does not have to work out which report is on screen.
    pub export: Option<(&'static str, String)>,
}

impl ScrollPane {
    /// Apply a scroll key to this pane.
    ///
    /// Returns `false` when `code` is not a scroll key — every pane treats that
    /// as "close", so the caller does not have to enumerate the alternatives.
    /// Shared by the diagnostics, presolve-log and analysis panes so a key that
    /// works in one works in all of them.
    pub fn scroll_key(&mut self, code: KeyCode, page_size: u16) -> bool {
        debug_assert!(page_size > 0, "page size must be positive");
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Char('g') | KeyCode::Home => self.scroll = 0,
            // Clamped against the real content height when the pane is drawn.
            KeyCode::Char('G') | KeyCode::End => self.scroll = usize::MAX,
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(usize::from(page_size)),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(usize::from(page_size)),
            _ => return false,
        }
        true
    }

    /// Handle any key for a pane: scroll keys (including Ctrl-d/u/f/b) scroll,
    /// Esc and `q` close, everything else is ignored. Returns `false` to close.
    pub fn handle_key(&mut self, key: KeyEvent, page_size: u16) -> bool {
        debug_assert!(page_size > 0, "page size must be positive");
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            let (half, full) = (usize::from(page_size / 2).max(1), usize::from(page_size));
            match key.code {
                KeyCode::Char('d') => self.scroll = self.scroll.saturating_add(half),
                KeyCode::Char('u') => self.scroll = self.scroll.saturating_sub(half),
                KeyCode::Char('f') => self.scroll = self.scroll.saturating_add(full),
                KeyCode::Char('b') => self.scroll = self.scroll.saturating_sub(full),
                _ => {}
            }
            return true;
        }
        self.scroll_key(key.code, page_size) || !matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
    }
}

/// State machine for a slow, read-only analysis that runs off the UI thread and
/// renders into a [`ScrollPane`].
///
/// One state serves every such analysis (the solve profile, the unbounded ray,
/// the IIS, ranging) because they differ only in what they compute. The producer runs on
/// a worker thread and hands back finished lines, so the UI thread never formats
/// a large report.
#[derive(Debug)]
pub enum AnalysisState {
    /// No analysis requested.
    Idle,
    /// Running on a background thread. `started` is recorded at launch so the
    /// overlay can show elapsed time. `cancel` is set when the pane is closed,
    /// for a worker that can be interrupted (see [`AnalysisState::cancel`]).
    Running { label: &'static str, started: Instant, cancel: Arc<AtomicBool> },
    /// Finished; the pane is on screen.
    Done { label: &'static str, pane: ScrollPane },
    /// Failed with a message.
    Failed { label: &'static str, error: String },
}

impl AnalysisState {
    /// The pane to draw, when one is ready.
    pub const fn pane(&self) -> Option<&ScrollPane> {
        match self {
            Self::Done { pane, .. } => Some(pane),
            _ => None,
        }
    }

    /// Whether the overlay should be on screen at all.
    pub const fn is_open(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    /// Ask a running worker to stop. A worker that never reads its flag runs to
    /// the end and its result is dropped.
    pub fn cancel(&self) {
        if let Self::Running { cancel, .. } = self {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// State machine for the infeasibility diagnosis (elastic relaxation) run.
#[derive(Debug)]
pub enum DiagnosisState {
    /// No diagnosis requested.
    Idle,
    /// Elastic relaxation running in a background thread. `started` is recorded
    /// at launch so the summary block can show elapsed time during long runs.
    Running { file: String, started: Instant },
    /// Diagnosis completed.
    Done { file: String, diagnosis: Box<InfeasibilityDiagnosis> },
    /// Diagnosis failed with an error message.
    Failed(String),
}

/// Active tab in the solve results popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SolveTab {
    #[default]
    Summary,
    Variables,
    Constraints,
    Log,
    Duals,
}

impl SolveTab {
    pub const ALL: [Self; 5] = [Self::Summary, Self::Variables, Self::Constraints, Self::Log, Self::Duals];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Summary => "Summary",
            Self::Variables => "Variables",
            Self::Constraints => "Constraints",
            Self::Log => "Log",
            Self::Duals => "Duals",
        }
    }

    /// Cycle to the next tab, wrapping around.
    pub const fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// Cycle to the previous tab, wrapping around.
    pub const fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Preset delta thresholds for cycling with `t`/`T` in the diff view.
pub const DELTA_THRESHOLDS: [f64; 6] = [0.0, 0.0001, 0.001, 0.01, 0.1, 1.0];

/// Default index into `DELTA_THRESHOLDS` (0.0001).
const DEFAULT_THRESHOLD_INDEX: usize = 1;

/// Scroll state for the solve results panel.
#[derive(Debug)]
pub struct SolveViewState {
    pub tab: SolveTab,
    /// Per-tab scroll offsets, indexed by `SolveTab::index()`.
    pub scroll: [usize; 5],
    /// When `true`, the Variables and Constraints tabs in diff view show only changed rows.
    pub diff_only: bool,
    /// Delta threshold for filtering insignificant differences in the diff view.
    pub delta_threshold: f64,
    /// Current index into `DELTA_THRESHOLDS` for cycling.
    pub threshold_index: usize,
}

impl Default for SolveViewState {
    fn default() -> Self {
        Self {
            tab: SolveTab::default(),
            scroll: [0; 5],
            diff_only: false,
            delta_threshold: DELTA_THRESHOLDS[DEFAULT_THRESHOLD_INDEX],
            threshold_index: DEFAULT_THRESHOLD_INDEX,
        }
    }
}

impl SolveViewState {
    /// Cycle to the next preset threshold, wrapping around.
    pub const fn cycle_threshold_forward(&mut self) {
        self.threshold_index = (self.threshold_index + 1) % DELTA_THRESHOLDS.len();
        self.delta_threshold = DELTA_THRESHOLDS[self.threshold_index];
    }

    /// Cycle to the previous preset threshold, wrapping around.
    pub const fn cycle_threshold_backward(&mut self) {
        self.threshold_index = if self.threshold_index == 0 { DELTA_THRESHOLDS.len() - 1 } else { self.threshold_index - 1 };
        self.delta_threshold = DELTA_THRESHOLDS[self.threshold_index];
    }
}

/// A single result from the search pop-up, spanning all sections.
#[derive(Debug, Clone)]
pub struct SearchResult {
    /// Which section this entry belongs to.
    pub section: Section,
    /// Index into the section's `entries` vec.
    pub entry_index: usize,
    /// Fuzzy match score (0 for regex/substring modes).
    pub score: u16,
    /// Byte positions in the name that matched (for highlighting), ascending;
    /// a multi-byte character contributes one per matched byte.
    pub match_indices: Vec<usize>,
    /// Index into the pre-built `search_haystack` for name/kind resolution.
    pub haystack_index: usize,
    /// Diff kind for badge rendering.
    pub kind: DiffKind,
}

/// Which top-level mode the viewer is running in.
///
/// Selected once at startup from the number of positional file arguments and
/// never changes afterwards: one file → [`AppMode::Inspect`] (a single-model
/// explorer), two files → [`AppMode::Diff`] (the original diff viewer). An
/// explicit enum keeps mode-specific behaviour readable instead of scattered
/// `Option`/count checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    /// Comparing two files: the original diff experience, unchanged.
    Diff,
    /// Exploring a single file: sections list every entry with no diff badges.
    Inspect,
}

impl AppMode {
    /// Whether diff-badges/kinds should be shown in the sidebar and detail panel.
    /// Inspect mode lists plain entries with no `[+]/[-]/[~]` prefixes or colours.
    pub const fn shows_diff_badges(self) -> bool {
        matches!(self, Self::Diff)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Summary,
    Variables,
    Constraints,
    Objectives,
    /// Per-file numerical conditioning view (scaling, ranges, issues).
    /// Static like Summary: no name list, content rendered from cached lines.
    Numerics,
}

impl Section {
    pub const ALL: [Self; 5] = [Self::Summary, Self::Variables, Self::Constraints, Self::Objectives, Self::Numerics];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> Self {
        match i {
            0 => Self::Summary,
            1 => Self::Variables,
            2 => Self::Constraints,
            3 => Self::Objectives,
            4 => Self::Numerics,
            _ => unreachable!("Section::from_index called with out-of-range index {i}"),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Summary => "Summary",
            Self::Variables => "Variables",
            Self::Constraints => "Constraints",
            Self::Objectives => "Objectives",
            Self::Numerics => "Numerics",
        }
    }

    /// Abbreviated label for a tab bar too narrow for [`label`](Self::label).
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Summary => "Sum",
            Self::Variables => "Vars",
            Self::Constraints => "Cons",
            Self::Objectives => "Objs",
            Self::Numerics => "Num",
        }
    }

    /// Index into the `section_states` array (0-based, static sections excluded).
    /// Returns `None` for Summary and Numerics, which have no entry list.
    pub(crate) const fn list_index(self) -> Option<usize> {
        match self {
            Self::Summary | Self::Numerics => None,
            Self::Variables => Some(0),
            Self::Constraints => Some(1),
            Self::Objectives => Some(2),
        }
    }
}

/// Which panel currently has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The top-left section selector (4 items).
    SectionSelector,
    /// The name list below the section selector.
    NameList,
    /// The right-hand detail panel.
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffFilter {
    All,
    Added,
    Removed,
    Modified,
    Renamed,
}

impl DiffFilter {
    pub fn matches(self, kind: DiffKind) -> bool {
        match self {
            Self::All => true,
            Self::Added => kind == DiffKind::Added,
            Self::Removed => kind == DiffKind::Removed,
            Self::Modified => kind == DiffKind::Modified,
            Self::Renamed => kind == DiffKind::Renamed,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Added => "Added",
            Self::Removed => "Removed",
            Self::Modified => "Modified",
            Self::Renamed => "Renamed",
        }
    }
}

/// Sort order for the sidebar name lists, cycled with `s` in normal mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortMode {
    /// Alphabetical by entry name (the report's natural order).
    #[default]
    Name,
    /// Descending absolute delta `|new - old|`; no-delta entries follow alphabetically.
    AbsDelta,
    /// Descending relative delta `|new - old| / max(|new|, |old|)`.
    RelDelta,
}

impl SortMode {
    /// Cycle to the next sort mode: Name → `AbsDelta` → `RelDelta` → Name.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Name => Self::AbsDelta,
            Self::AbsDelta => Self::RelDelta,
            Self::RelDelta => Self::Name,
        }
    }

    /// Short status-bar label. `None` for the default name sort (nothing to show).
    #[must_use]
    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::Name => None,
            Self::AbsDelta => Some("sort:|\u{394}|"),
            Self::RelDelta => Some("sort:rel\u{394}"),
        }
    }
}

/// Maximum number of entries in the jumplist before oldest entries are dropped.
const JUMPLIST_CAPACITY: usize = 100;

/// A recorded navigation position in the jumplist.
#[derive(Debug, Clone)]
pub struct JumpEntry {
    pub section: Section,
    /// Name of the selected entry. A name, not a list position or report
    /// index: re-sorting, `ignore_order`, a tolerance change or a watch reload
    /// all move entries, and the jump must land on the same one.
    pub entry_name: Option<String>,
    pub detail_scroll: usize,
    pub filter: DiffFilter,
}

/// A vi-style jumplist for recording and navigating navigation positions.
///
/// Entries are appended when the user changes section, confirms a search selection,
/// or changes filter. `Ctrl+o` goes back, `Ctrl+i` goes forward.
#[derive(Debug)]
pub struct JumpList {
    entries: Vec<JumpEntry>,
    /// Index of the current position in `entries`, or `entries.len()` when the
    /// current position has not been recorded (the usual state after a jump).
    /// When navigating back, cursor decreases; forward, it increases.
    cursor: usize,
}

impl JumpList {
    pub const fn new() -> Self {
        Self { entries: Vec::new(), cursor: 0 }
    }

    /// Push a new jump entry, discarding any forward history.
    pub fn push(&mut self, entry: JumpEntry) {
        debug_assert!(self.cursor <= self.entries.len(), "jumplist cursor {} exceeds entries len {}", self.cursor, self.entries.len());
        // Truncate forward history.
        self.entries.truncate(self.cursor);
        self.entries.push(entry);
        self.drop_oldest_over_capacity();
        self.cursor = self.entries.len();
    }

    /// Trim the oldest entries past [`JUMPLIST_CAPACITY`], keeping the cursor on
    /// the same entry.
    fn drop_oldest_over_capacity(&mut self) {
        if self.entries.len() > JUMPLIST_CAPACITY {
            let excess = self.entries.len() - JUMPLIST_CAPACITY;
            self.entries.drain(..excess);
            self.cursor = self.cursor.saturating_sub(excess);
        }
    }

    /// Move cursor back and return the entry to restore, if any.
    ///
    /// `current` is where the user is now. Leaving the unrecorded newest
    /// position records it first (as vim does), so `go_forward` can return to
    /// it; without that, forward could only ever reach the entry just left.
    pub fn go_back(&mut self, current: JumpEntry) -> Option<&JumpEntry> {
        debug_assert!(self.cursor <= self.entries.len(), "jumplist cursor {} exceeds entries len {}", self.cursor, self.entries.len());
        if self.cursor == 0 {
            return None;
        }
        if self.cursor == self.entries.len() {
            self.entries.push(current);
            self.drop_oldest_over_capacity();
            // The cursor now sits on the position just recorded.
            debug_assert_eq!(self.cursor, self.entries.len() - 1, "cursor must index the recorded current position");
        }
        self.cursor -= 1;
        self.entries.get(self.cursor)
    }

    /// Move cursor forward and return the entry to restore, if any.
    pub fn go_forward(&mut self) -> Option<&JumpEntry> {
        if self.cursor + 1 < self.entries.len() {
            self.cursor += 1;
            self.entries.get(self.cursor)
        } else {
            None
        }
    }
}

/// Per-section view state: list selection and cached filtered indices.
#[derive(Debug)]
pub struct SectionViewState {
    pub list_state: ListState,
    filtered_indices: Vec<usize>,
    /// Pre-built `Line<'static>` per filtered entry, used by the sidebar to
    /// avoid rebuilding `Vec<ListItem>` every frame.  Built in `recompute()`.
    cached_lines: Vec<Line<'static>>,
    dirty: bool,
}

impl SectionViewState {
    pub fn new() -> Self {
        Self { list_state: ListState::default(), filtered_indices: Vec::new(), cached_lines: Vec::new(), dirty: true }
    }

    /// Mark the cache as stale so it will be recomputed on next access.
    pub(crate) const fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// Whether the cache is stale and needs recomputation.
    pub(crate) const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Recompute the filtered indices and cached sidebar lines from the given
    /// entries, filter, and sort mode.
    ///
    /// `show_badges` gates the `[+]/[-]/[~]` diff prefix and its colour: diff mode
    /// passes `true`; inspect mode passes `false` so entries render as plain,
    /// neutrally-coloured names with no diff decoration.
    pub(crate) fn recompute<T: DiffEntry>(
        &mut self,
        entries: &[T],
        filter: DiffFilter,
        ignore_order: bool,
        sort: SortMode,
        show_badges: bool,
    ) {
        // Width of the delta column shown under the delta sorts ("1.00e-12" is 8).
        const DELTA_WIDTH: usize = 8;
        debug_assert!(self.dirty, "recompute called on non-dirty SectionViewState");
        self.filtered_indices.clear();
        self.cached_lines.clear();
        for (i, entry) in entries.iter().enumerate() {
            if ignore_order && entry.is_order_only() {
                continue;
            }
            if filter.matches(entry.kind()) {
                self.filtered_indices.push(i);
            }
        }
        let relative = match sort {
            SortMode::Name => None, // entries are already name-sorted in the report
            SortMode::AbsDelta => Some(false),
            SortMode::RelDelta => Some(true),
        };
        if let Some(relative) = relative {
            sort_indices_by_delta(entries, &mut self.filtered_indices, relative);
        }
        for &i in &self.filtered_indices {
            let entry = &entries[i];
            let line = if show_badges {
                let kind = entry.kind();
                let style = kind_style(kind);
                let mut spans = vec![Span::styled(kind_prefix(kind), style), Span::raw(" ")];
                // Under a delta sort, surface the magnitude driving the order as
                // a fixed-width column so the ranking is readable at a glance.
                if let Some(relative) = relative {
                    let delta = match entry.sort_delta(relative) {
                        Some(delta) => format!("{delta:>DELTA_WIDTH$.2e} "),
                        None => format!("{:>DELTA_WIDTH$} ", ""),
                    };
                    spans.push(Span::styled(delta, delta_column()));
                }
                spans.push(Span::styled(entry.name().to_owned(), style));
                Line::from(spans)
            } else {
                // Inspect mode: plain name, no diff badge, default text colour.
                // No indent either: with no badge column to line up with, it
                // was only dead space after the selection gutter.
                Line::from(vec![Span::styled(entry.name().to_owned(), text())])
            };
            self.cached_lines.push(line);
        }
        debug_assert_eq!(self.filtered_indices.len(), self.cached_lines.len(), "filtered indices and cached lines must be in sync");
        self.dirty = false;
    }

    /// Return the cached filtered indices.
    /// Caller must ensure the cache is not dirty (call `ensure_active_section_cache` first).
    pub fn cached_indices(&self) -> &[usize] {
        debug_assert!(!self.dirty, "cached_indices called on dirty SectionViewState");
        &self.filtered_indices
    }

    /// Return cached indices, cached sidebar lines, and a mutable list state.
    pub fn indices_lines_and_state_mut(&mut self) -> (&[usize], &[Line<'static>], &mut ListState) {
        debug_assert!(!self.dirty, "indices_lines_and_state_mut called on dirty SectionViewState");
        (&self.filtered_indices, &self.cached_lines, &mut self.list_state)
    }
}

/// Which view to show in the detail panel for constraints and objectives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailView {
    /// Parsed (structured) diff view — the default.
    #[default]
    Parsed,
    /// Raw file text side-by-side view.
    Raw,
}

/// Pending yank state for multi-key chords (`yo`, `yn`, `yy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingYank {
    /// No pending yank operation.
    None,
    /// `y` was pressed; waiting for target key (`o`, `n`, or `y`).
    WaitingForTarget,
}

/// Which side of a diff entry to operate on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The old (file 1) version.
    Old,
    /// The new (file 2) version.
    New,
}

/// A command exposed in the `Ctrl+P` command palette.
///
/// Every entry maps onto an action that already has a direct keybinding; the
/// palette is a discoverable, fuzzy-searchable front-end to the same handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommand {
    GoSummary,
    GoVariables,
    GoConstraints,
    GoObjectives,
    GoNumerics,
    FilterAll,
    FilterAdded,
    FilterRemoved,
    FilterModified,
    FilterRenamed,
    ToggleRawView,
    ToggleIgnoreOrder,
    CycleSort,
    CycleRelTol,
    CycleAbsTol,
    CycleTheme,
    Messages,
    ToggleMouse,
    NarrowSidebar,
    WidenSidebar,
    PrevSection,
    NextSection,
    OpenSearch,
    NextMatch,
    PrevMatch,
    JumpBack,
    JumpForward,
    Solve,
    WhatIf,
    Presolve,
    Diagnostics,
    SolveProfile,
    Probe,
    UnboundedRay,
    Iis,
    Ranging,
    ExportCsv,
    YankName,
    YankOld,
    YankNew,
    YankDetail,
    ShowHelp,
    Quit,
}

impl PaletteCommand {
    /// Every command with its palette label and direct-key hint, in display order.
    const CMDS: [(Self, &'static str, &'static str); 43] = [
        (Self::GoSummary, "Go to Summary", "1"),
        (Self::GoVariables, "Go to Variables", "2"),
        (Self::GoConstraints, "Go to Constraints", "3"),
        (Self::GoObjectives, "Go to Objectives", "4"),
        (Self::GoNumerics, "Go to Numerics", "5"),
        (Self::FilterAll, "Filter: All", "a"),
        (Self::FilterAdded, "Filter: Added", "+"),
        (Self::FilterRemoved, "Filter: Removed", "-"),
        (Self::FilterModified, "Filter: Modified", "m"),
        (Self::FilterRenamed, "Filter: Renamed", "="),
        (Self::ToggleRawView, "Toggle raw text view", "r"),
        (Self::ToggleIgnoreOrder, "Toggle ignore coefficient order", "o"),
        (Self::CycleSort, "Cycle sort mode", "s"),
        (Self::CycleRelTol, "Cycle relative tolerance", "t"),
        (Self::CycleAbsTol, "Cycle absolute tolerance", "T"),
        (Self::CycleTheme, "Cycle colour theme", ""),
        (Self::Messages, "Show recent messages", ""),
        (Self::ToggleMouse, "Mouse capture on/off", "M"),
        (Self::NarrowSidebar, "Narrow the sidebar", "<"),
        (Self::WidenSidebar, "Widen the sidebar", ">"),
        (Self::PrevSection, "Previous section", "["),
        (Self::NextSection, "Next section", "]"),
        (Self::OpenSearch, "Search entries", "/"),
        (Self::NextMatch, "Next search match", "n"),
        (Self::PrevMatch, "Previous search match", "N"),
        (Self::JumpBack, "Jump back (jumplist)", "^o"),
        (Self::JumpForward, "Jump forward (jumplist)", "^i"),
        (Self::Solve, "Solve problem (HiGHS)", "S"),
        (Self::WhatIf, "What-if: edit constraint RHS & re-solve", "E"),
        (Self::Presolve, "Rewrite: presolve & compare solves", "P"),
        (Self::Diagnostics, "Diagnostics: why is the solve slow?", "D"),
        (Self::SolveProfile, "Solve profile: compare HiGHS configurations", "B"),
        (Self::Probe, "Probe: where does a MIP stand at the root?", "O"),
        (Self::UnboundedRay, "Unbounded: which variables run to infinity?", "U"),
        (Self::Iis, "Infeasible: the minimal conflicting set (IIS)", "I"),
        (Self::Ranging, "Ranging: how far can a coefficient move?", "R"),
        (Self::ExportCsv, "Export diff to CSV", "w"),
        (Self::YankName, "Yank entry name", "yy"),
        (Self::YankOld, "Yank old side (file 1)", "yo"),
        (Self::YankNew, "Yank new side (file 2)", "yn"),
        (Self::YankDetail, "Yank detail panel", "Y"),
        (Self::ShowHelp, "Show help", "?"),
        (Self::Quit, "Quit", "q"),
    ];

    /// The command whose direct key is the single character `key`, if any.
    ///
    /// The table is the only place these keys are bound: the main view
    /// dispatches through this, and the palette shows the same hint.
    pub fn from_key(key: char) -> Option<Self> {
        let mut buffer = [0; 4];
        let key = &*key.encode_utf8(&mut buffer);
        Self::CMDS.iter().find(|(_, _, hint)| *hint == key).map(|(command, _, _)| *command)
    }

    /// Number of commands offered by the palette.
    pub const COUNT: usize = Self::CMDS.len();

    /// The command at `index` in display order.
    pub const fn at(index: usize) -> Self {
        Self::CMDS[index].0
    }

    /// Look up this command's row in [`Self::CMDS`], which mirrors the enum
    /// declaration order so the discriminant doubles as the table index.
    fn entry(self) -> (Self, &'static str, &'static str) {
        let entry = Self::CMDS[self as usize];
        debug_assert!(entry.0 == self, "CMDS row order must match the enum declaration order");
        entry
    }

    /// Human-readable label shown in the palette and matched against the query.
    pub fn label(self) -> &'static str {
        self.entry().1
    }

    /// Whether this command is offered in inspect (single-file) mode.
    ///
    /// Diff-only actions — kind filters, ignore-order, tolerance cycling, the raw
    /// side-by-side view, delta sorts, and the per-side (file 1 / file 2) yanks —
    /// are hidden from the palette in inspect mode (they also no-op with a status
    /// hint if their direct key is pressed). Everything else, including search,
    /// solve, CSV export, name/detail yank, help and quit, remains.
    pub const fn available_in_inspect(self) -> bool {
        !matches!(
            self,
            Self::FilterAll
                | Self::FilterAdded
                | Self::FilterRemoved
                | Self::FilterModified
                | Self::FilterRenamed
                | Self::ToggleRawView
                | Self::ToggleIgnoreOrder
                | Self::CycleSort
                | Self::CycleRelTol
                | Self::CycleAbsTol
                | Self::YankOld
                | Self::YankNew
        )
    }

    /// The equivalent direct keybinding, shown right-aligned in the palette.
    pub fn hint(self) -> &'static str {
        self.entry().2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_diff_mode_shows_badges_inspect_does_not() {
        assert!(AppMode::Diff.shows_diff_badges(), "diff mode decorates entries with kind badges");
        assert!(!AppMode::Inspect.shows_diff_badges(), "inspect mode lists plain entries");
    }

    #[test]
    fn test_diff_only_palette_commands_hidden_in_inspect() {
        // Diff-only actions: kind filters, ignore-order, tolerance, raw view, delta sorts.
        let disabled = [
            PaletteCommand::FilterAll,
            PaletteCommand::FilterAdded,
            PaletteCommand::FilterRemoved,
            PaletteCommand::FilterModified,
            PaletteCommand::FilterRenamed,
            PaletteCommand::ToggleRawView,
            PaletteCommand::ToggleIgnoreOrder,
            PaletteCommand::CycleSort,
            PaletteCommand::CycleRelTol,
            PaletteCommand::CycleAbsTol,
            PaletteCommand::YankOld,
            PaletteCommand::YankNew,
        ];
        for command in disabled {
            assert!(!command.available_in_inspect(), "{command:?} must be hidden in inspect mode");
        }
    }

    #[test]
    fn test_core_palette_commands_available_in_inspect() {
        // Everything that still does something in a single-file view stays offered.
        let available = [
            PaletteCommand::GoSummary,
            PaletteCommand::GoVariables,
            PaletteCommand::GoConstraints,
            PaletteCommand::GoObjectives,
            PaletteCommand::GoNumerics,
            PaletteCommand::OpenSearch,
            PaletteCommand::NextMatch,
            PaletteCommand::PrevMatch,
            PaletteCommand::JumpBack,
            PaletteCommand::JumpForward,
            PaletteCommand::Solve,
            PaletteCommand::WhatIf,
            PaletteCommand::ExportCsv,
            PaletteCommand::YankName,
            PaletteCommand::YankDetail,
            PaletteCommand::ShowHelp,
            PaletteCommand::Quit,
        ];
        for command in available {
            assert!(command.available_in_inspect(), "{command:?} must remain available in inspect mode");
        }
    }

    /// The table is the single binding site for single-character keys: each is
    /// bound once, and looking it up gives back the command showing that hint.
    #[test]
    fn every_single_key_hint_is_bound_once_and_round_trips() {
        let mut seen = std::collections::HashSet::new();
        for index in 0..PaletteCommand::COUNT {
            let command = PaletteCommand::at(index);
            let hint = command.hint();
            let mut chars = hint.chars();
            if let (Some(key), None) = (chars.next(), chars.next()) {
                assert!(seen.insert(key), "key `{key}` is bound to two commands");
                assert_eq!(PaletteCommand::from_key(key), Some(command));
            }
        }
        // Keys the main view handles itself must not also be in the table.
        for key in ['j', 'k', 'g', 'G', 'h', 'l', 'y', ':', '?', 'v', 'V'] {
            assert!(PaletteCommand::from_key(key).is_none() || key == '?', "`{key}` would be handled in two places");
        }
    }
}
