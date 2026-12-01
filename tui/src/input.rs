//! Key, mouse and paste handling for [`App`].
//!
//! [`App::handle_key`] routes each key to the topmost open overlay (search,
//! palette, what-if prompt, presolve panes, diagnostics, analysis, solver,
//! help) and otherwise to the main view. Only one overlay receives a key, so
//! a binding like `w` or `1` can mean different things in different overlays
//! without conflict. Actions that start background work (solves, analyses)
//! are also spawned from here.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use crossterm::event::{Event as CrosstermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use lp_parser_rs::problem::LpProblem;
use tui_input::backend::crossterm::EventHandler as _;

use crate::app::{App, Overlay, PaneTarget, SolveRenderCache};
use crate::detail_text::{format_solve_diff_result, format_solve_result};
use crate::presolve::{Rule, Scaling, presolve};
use crate::state::{
    AnalysisState, AppMode, DiagnosisState, DiffFilter, Focus, PaletteCommand, PendingYank, Section, Side, SolveState, SolveTab,
    SolveViewState,
};

/// Lines an overlay moves per mouse-wheel notch, matching the detail panel.
const MOUSE_SCROLL_LINES: usize = 3;

impl App {
    pub fn handle_key(&mut self, key: KeyEvent) {
        // Windows delivers both Press and Release events; with the kitty
        // keyboard protocol other platforms can too. Act on Press only, or
        // every keystroke fires twice.
        if key.kind != KeyEventKind::Press {
            return;
        }

        // An error flash stays up until the user has had a key press to see it.
        if self.yank.level == crate::app::FlashLevel::Err {
            self.yank.clear();
        }

        // Ctrl-C is an unconditional quit regardless of any other mode.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        match self.top_overlay() {
            #[cfg(feature = "editor")]
            Some(Overlay::Editor) => self.handle_editor_key(key),
            Some(Overlay::Search) => self.handle_search_popup_key(key),
            Some(Overlay::Palette) => self.handle_palette_key(key),
            Some(Overlay::WhatIf) => self.handle_what_if_key(key),
            Some(Overlay::PresolveLog) => self.handle_presolve_log_key(key),
            Some(Overlay::PresolveCursor) => self.handle_presolve_key(key),
            Some(Overlay::Diagnostics) => self.handle_diagnostics_key(key),
            Some(Overlay::Analysis) => self.handle_analysis_key(key),
            Some(Overlay::Solve) => self.handle_solve_key(key),
            Some(Overlay::Help) => self.handle_help_key(key),
            None => self.handle_normal_key(key),
        }
    }

    /// Handle a key event while the help overlay is visible.
    ///
    /// Navigation keys scroll the help text (it can exceed the screen on small
    /// terminals); Esc, `q` or `?` dismisses it. `G`'s `usize::MAX` is
    /// clamped to the real content height when the overlay is drawn.
    fn handle_help_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.help_scroll = self.help_scroll.saturating_add(1),
            KeyCode::Char('k') | KeyCode::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
            KeyCode::Char('g') | KeyCode::Home => self.help_scroll = 0,
            KeyCode::Char('G') | KeyCode::End => self.help_scroll = usize::MAX,
            KeyCode::PageDown => self.help_scroll = self.help_scroll.saturating_add(usize::from(self.layout.detail_height.max(1))),
            KeyCode::PageUp => self.help_scroll = self.help_scroll.saturating_sub(usize::from(self.layout.detail_height.max(1))),
            KeyCode::Esc | KeyCode::Char('q' | '?') => {
                self.show_help = false;
                self.help_scroll = 0;
            }
            _ => {}
        }
    }

    /// Open the command palette, resetting its query and filtered list.
    pub(crate) fn open_command_palette(&mut self) {
        self.palette.visible = true;
        self.palette.query.reset();
        self.palette.selected = 0;
        self.recompute_palette();
    }

    /// Route bracketed-paste text to whichever text input is open.
    ///
    /// Newlines never belong in a single-line query, and a trailing one (from
    /// copying a whole line) would otherwise confirm the input prematurely.
    pub fn handle_paste(&mut self, text: &str) {
        #[cfg(feature = "editor")]
        if let Some(editor) = &mut self.editor {
            editor.paste_text(text);
            return;
        }
        let insert = |input: &mut tui_input::Input| {
            for character in text.chars().filter(|c| !c.is_control()) {
                input.handle(tui_input::InputRequest::InsertChar(character));
            }
        };
        if self.search_popup.visible {
            insert(&mut self.search_popup.query);
            self.recompute_search_popup();
        } else if self.palette.visible {
            insert(&mut self.palette.query);
            self.recompute_palette();
        } else if let Some(prompt) = &mut self.what_if {
            for character in text.chars().filter(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')) {
                prompt.input.handle(tui_input::InputRequest::InsertChar(character));
            }
            prompt.error = None;
        }
        // No input open: pasted text has no target — ignore.
    }

    /// Recompute the palette's filtered command list from the current query.
    ///
    /// In inspect mode the diff-only commands are excluded entirely so the
    /// palette only offers actions that actually do something.
    fn recompute_palette(&mut self) {
        self.palette.selected = 0;
        self.palette.filtered.clear();
        let inspect = self.mode == AppMode::Inspect;
        let available = |index: usize| !inspect || PaletteCommand::at(index).available_in_inspect();
        if self.palette.query.value().is_empty() {
            self.palette.filtered.extend((0..PaletteCommand::COUNT).filter(|&i| available(i)));
            return;
        }
        let labels: Vec<String> = (0..PaletteCommand::COUNT).map(|i| PaletteCommand::at(i).label().to_owned()).collect();
        let config = frizbee::Config::default();
        for matched in frizbee::Matcher::new(self.palette.query.value(), &config).match_list_indices(&labels) {
            let index = matched.index as usize;
            if available(index) {
                self.palette.filtered.push(index);
            }
        }
    }

    /// Handle a key event while the command palette is visible.
    ///
    /// Esc/Enter/↑/↓ (plus Ctrl+p/Ctrl+n) control the palette; everything else
    /// goes to the query input, which supports readline-style editing
    /// (←/→, Home/End, Ctrl+W, Ctrl+U, …).
    fn handle_palette_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match (key.code, ctrl) {
            (KeyCode::Esc, _) => self.palette.visible = false,
            (KeyCode::Enter, _) => self.confirm_palette(),
            (KeyCode::Down, _) | (KeyCode::Char('n'), true) => {
                if !self.palette.filtered.is_empty() {
                    self.palette.selected = (self.palette.selected + 1).min(self.palette.filtered.len() - 1);
                }
            }
            (KeyCode::Up, _) | (KeyCode::Char('p'), true) => {
                self.palette.selected = self.palette.selected.saturating_sub(1);
            }
            _ => {
                if let Some(change) = self.palette.query.handle_event(&CrosstermEvent::Key(key))
                    && change.value
                {
                    self.recompute_palette();
                }
            }
        }
    }

    /// Execute the highlighted palette command and close the palette.
    fn confirm_palette(&mut self) {
        let command = self.palette.filtered.get(self.palette.selected).map(|&i| PaletteCommand::at(i));
        self.palette.visible = false;
        if let Some(command) = command {
            self.run_palette_command(command);
        }
    }

    /// Dispatch a palette command to the same handler as its direct keybinding.
    fn run_palette_command(&mut self, command: PaletteCommand) {
        match command {
            PaletteCommand::GoSummary => self.set_section(Section::Summary),
            PaletteCommand::GoVariables => self.set_section(Section::Variables),
            PaletteCommand::GoConstraints => self.set_section(Section::Constraints),
            PaletteCommand::GoObjectives => self.set_section(Section::Objectives),
            PaletteCommand::GoNumerics => self.set_section(Section::Numerics),
            PaletteCommand::FilterAll => self.set_filter(DiffFilter::All),
            PaletteCommand::FilterAdded => self.set_filter(DiffFilter::Added),
            PaletteCommand::FilterRemoved => self.set_filter(DiffFilter::Removed),
            PaletteCommand::FilterModified => self.set_filter(DiffFilter::Modified),
            PaletteCommand::FilterRenamed => self.set_filter(DiffFilter::Renamed),
            PaletteCommand::ToggleRawView => self.toggle_detail_view(),
            PaletteCommand::ToggleIgnoreOrder => self.toggle_ignore_order(),
            PaletteCommand::CycleSort => self.cycle_sort_mode(),
            PaletteCommand::CycleTheme => self.cycle_theme(),
            PaletteCommand::Messages => self.show_messages(),
            PaletteCommand::ToggleMouse => self.toggle_mouse_capture(),
            PaletteCommand::NarrowSidebar => self.resize_sidebar(false),
            PaletteCommand::WidenSidebar => self.resize_sidebar(true),
            PaletteCommand::PrevSection => self.cycle_section(false),
            PaletteCommand::NextSection => self.cycle_section(true),
            PaletteCommand::CycleRelTol => self.cycle_rel_tol(),
            PaletteCommand::CycleAbsTol => self.cycle_abs_tol(),
            PaletteCommand::OpenSearch => self.open_search_popup(),
            PaletteCommand::NextMatch => self.repeat_search(true),
            PaletteCommand::PrevMatch => self.repeat_search(false),
            PaletteCommand::JumpBack => self.jump_back(),
            PaletteCommand::JumpForward => self.jump_forward(),
            PaletteCommand::Solve => self.start_solve(),
            PaletteCommand::WhatIf => self.open_what_if(),
            PaletteCommand::Presolve => self.open_presolve(),
            PaletteCommand::Diagnostics => self.open_diagnostics(),
            PaletteCommand::SolveProfile => self.open_profile(),
            PaletteCommand::Probe => self.open_probe(),
            PaletteCommand::UnboundedRay => self.open_unbounded_ray(),
            PaletteCommand::Iis => self.open_iis(),
            PaletteCommand::Ranging => self.open_ranging(),
            PaletteCommand::ExportCsv => self.export_csv(),
            PaletteCommand::YankName => self.yank_name(),
            PaletteCommand::YankOld => self.yank_side(Side::Old),
            PaletteCommand::YankNew => self.yank_side(Side::New),
            PaletteCommand::YankDetail => self.yank_detail(),
            PaletteCommand::ShowHelp => {
                self.show_help = true;
                self.help_scroll = 0;
            }
            PaletteCommand::Quit => self.should_quit = true,
        }
    }

    /// Handle a key event while the search pop-up is visible.
    ///
    /// ↑/↓ (plus Ctrl+p/Ctrl+n and Ctrl+k/Ctrl+j) move through the results;
    /// plain `j`/`k` are typed into the query — entry names routinely contain
    /// them (`x_j`, `k_max`), so they must never be stolen for navigation.
    /// Everything unmatched goes to the query input, which supports
    /// readline-style editing (←/→, Home/End, Ctrl+W, Ctrl+U, …).
    fn handle_search_popup_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match (key.code, ctrl) {
            (KeyCode::Esc, _) => {
                self.search_popup.visible = false;
            }
            (KeyCode::Enter, _) => {
                self.confirm_search_selection();
            }
            (KeyCode::Down, _) | (KeyCode::Char('n' | 'j'), true) => {
                if !self.search_popup.results.is_empty() {
                    self.search_popup.selected = (self.search_popup.selected + 1).min(self.search_popup.results.len() - 1);
                    self.search_popup.scroll = 0;
                }
            }
            (KeyCode::Up, _) | (KeyCode::Char('p' | 'k'), true) => {
                self.search_popup.selected = self.search_popup.selected.saturating_sub(1);
                self.search_popup.scroll = 0;
            }
            (KeyCode::Tab, _) => {
                // Replace query with the selected result's full name.
                if let Some(result) = self.search_popup.results.get(self.search_popup.selected) {
                    self.search_popup.query = tui_input::Input::new(self.search_name_buffer[result.haystack_index].clone());
                    self.recompute_search_popup();
                }
            }
            _ => {
                if let Some(change) = self.search_popup.query.handle_event(&CrosstermEvent::Key(key))
                    && change.value
                {
                    self.recompute_search_popup();
                }
            }
        }
    }

    /// Handle a key event in normal (non-search) mode.
    fn handle_normal_key(&mut self, key: KeyEvent) {
        // Handle pending yank chord first.
        if self.pending_yank == PendingYank::WaitingForTarget {
            self.pending_yank = PendingYank::None;
            match key.code {
                // Old/new side yanks are per-file (file 1 / file 2) — diff-only.
                KeyCode::Char('o' | 'n') if self.mode == AppMode::Inspect => {
                    self.flash_diff_only();
                    return;
                }
                KeyCode::Char('o') => {
                    self.yank_side(Side::Old);
                    return;
                }
                KeyCode::Char('n') => {
                    self.yank_side(Side::New);
                    return;
                }
                KeyCode::Char('y') => {
                    self.yank_name();
                    return;
                }
                _ => {} // fall through to process the key normally
            }
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && self.handle_ctrl_key(key) {
            return;
        }

        match key.code {
            // The Vim habit for "commands"; the palette is the same list.
            KeyCode::Char(':') => self.open_command_palette(),
            // With only two cycle targets, backward equals forward.
            KeyCode::Tab | KeyCode::BackTab => self.cycle_focus_forward(),

            // Navigation (vi-style and arrow keys).
            KeyCode::Char('j') | KeyCode::Down => self.navigate_down(),
            KeyCode::Char('k') | KeyCode::Up => self.navigate_up(),
            KeyCode::Char('g') | KeyCode::Home => self.jump_to_top(),
            KeyCode::Char('G') | KeyCode::End => self.jump_to_bottom(),
            // A page is the focused panel's visible height, as for Ctrl-f / Ctrl-b.
            KeyCode::PageDown => self.page_down(self.focused_panel_rows()),
            KeyCode::PageUp => self.page_up(self.focused_panel_rows()),

            KeyCode::Enter => self.handle_enter(),
            KeyCode::Esc => self.handle_escape(),

            // h/l focus movement (left/right between sidebar and detail).
            // On the tab bar (reached by a click) the arrows are its own axis.
            KeyCode::Right if self.focus == Focus::SectionSelector => self.step_section(true),
            KeyCode::Left if self.focus == Focus::SectionSelector => self.step_section(false),
            KeyCode::Char('l') | KeyCode::Right => self.focus_detail(),
            KeyCode::Char('h') | KeyCode::Left => self.focus_sidebar(),

            // Unlike the palette's "Show help", the key toggles.
            KeyCode::Char('?') => {
                self.show_help = !self.show_help;
                self.help_scroll = 0;
            }

            // Yank (clipboard): `y` begins a chord, `Y` yanks detail immediately.
            KeyCode::Char('y') => self.pending_yank = PendingYank::WaitingForTarget,

            #[cfg(feature = "editor")]
            KeyCode::Char('v') => self.open_source(false),
            #[cfg(feature = "editor")]
            KeyCode::Char('V') => self.open_source(true),
            // Release binaries are built without the editor; say so rather than
            // leave the key looking broken.
            #[cfg(not(feature = "editor"))]
            KeyCode::Char('v' | 'V') => self.flash_warn("The source editor is not built in: rebuild with --features editor"),

            // Every other single-character key is the command table's: the one
            // place a key is bound to an action, shared with the palette.
            KeyCode::Char(c) => {
                if let Some(command) = PaletteCommand::from_key(c) {
                    self.run_command_from_key(command);
                }
            }

            _ => {}
        }
    }

    /// Run `command` from its direct key. Diff-only commands show a hint in
    /// inspect mode, where the palette hides them.
    fn run_command_from_key(&mut self, command: PaletteCommand) {
        if self.mode == AppMode::Inspect && !command.available_in_inspect() {
            self.flash_diff_only();
        } else {
            self.run_palette_command(command);
        }
    }

    /// Start a solve: inspect mode solves the single file directly; diff mode
    /// opens the file picker (file 1 / file 2 / both).
    pub(crate) fn start_solve(&mut self) {
        match self.mode {
            AppMode::Inspect => {
                let problem = Arc::clone(&self.problem1);
                let label = self.file1_path.display().to_string();
                self.spawn_solver(problem, label);
            }
            AppMode::Diff => self.solver.state = SolveState::Picking,
        }
    }

    /// Rows visible inside the focused panel (its height less the border); `0`
    /// for the tab bar, where paging does nothing.
    fn focused_panel_rows(&self) -> usize {
        match self.focus {
            Focus::NameList => self.layout.name_list_height.saturating_sub(2) as usize,
            Focus::Detail => self.layout.detail_height.saturating_sub(2) as usize,
            Focus::SectionSelector => 0,
        }
    }

    /// Handle Ctrl-modified keys. Returns `true` if the key was consumed.
    fn handle_ctrl_key(&mut self, key: KeyEvent) -> bool {
        let visible = self.focused_panel_rows();
        match key.code {
            KeyCode::Char('d') => self.page_down(visible / 2),
            KeyCode::Char('u') => self.page_up(visible / 2),
            KeyCode::Char('f') => self.page_down(visible),
            KeyCode::Char('b') => self.page_up(visible),
            KeyCode::Char('o') => self.jump_back(),
            KeyCode::Char('i') => self.jump_forward(),
            KeyCode::Char('p') => self.open_command_palette(),
            _ => return false,
        }
        true
    }

    fn focus_detail(&mut self) {
        if self.focus != Focus::Detail {
            self.focus = Focus::Detail;
            self.detail_scroll = 0;
        }
    }

    fn focus_sidebar(&mut self) {
        if self.focus == Focus::Detail {
            if self.has_name_list() && self.active_name_list_state_mut().selected().is_some() {
                self.focus = Focus::NameList;
            } else {
                self.focus = Focus::SectionSelector;
            }
        }
    }

    fn open_search_popup(&mut self) {
        self.search_popup.visible = true;
        self.search_popup.query.reset();
        self.search_popup.results.clear();
        self.search_popup.selected = 0;
        self.search_popup.scroll = 0;
        self.recompute_search_popup();
    }

    /// Cycle the active section forward (`true`) or backward (`false`), wrapping
    /// around. Bound to `]` / `[` and reachable from any focus, so changing
    /// section never requires first parking focus on the tab bar.
    fn cycle_section(&mut self, forward: bool) {
        let count = Section::ALL.len();
        let current = self.active_section.index();
        let next = if forward { (current + 1) % count } else { (current + count - 1) % count };
        self.set_section(Section::from_index(next));
    }

    /// Move focus into the section's content after a section change: the name
    /// list when it has entries, otherwise the detail panel. After `2` or `]`
    /// the user lands on the variable list and `j`/`k` scroll it straight away,
    /// rather than focus being parked on the tab bar.
    fn focus_section_content(&mut self) {
        if self.has_name_list() {
            if self.active_name_list_state_mut().selected().is_none() {
                self.active_name_list_state_mut().select(Some(0));
            }
            self.focus = Focus::NameList;
        } else {
            self.focus = Focus::Detail;
        }
        self.detail_scroll = 0;
    }

    /// Toggle focus between the name list and the detail panel.
    ///
    /// The tab bar (`SectionSelector`) is not part of the `Tab` cycle:
    /// sections are switched with `1`–`5` or `[`/`]`. A click on the tab bar can
    /// still leave focus there; `Tab` then moves into the content.
    fn cycle_focus_forward(&mut self) {
        self.focus = match self.focus {
            Focus::NameList => {
                self.detail_scroll = 0;
                Focus::Detail
            }
            Focus::Detail | Focus::SectionSelector => {
                if self.has_name_list() {
                    if self.active_name_list_state_mut().selected().is_none() {
                        self.active_name_list_state_mut().select(Some(0));
                    }
                    Focus::NameList
                } else {
                    self.detail_scroll = 0;
                    Focus::Detail
                }
            }
        };
    }

    /// Move to the next (`true`) or previous section, stopping at the ends.
    /// The tab bar's own motion: `←`/`→` and the wheel over it.
    fn step_section(&mut self, forward: bool) {
        let current = self.active_section.index();
        let next = if forward { (current + 1).min(Section::ALL.len() - 1) } else { current.saturating_sub(1) };
        self.select_section_via_selector(Section::from_index(next));
    }

    fn navigate_down(&mut self) {
        match self.focus {
            // Down leaves the tab bar for the content below it; the tab bar's
            // own axis is horizontal.
            Focus::SectionSelector => self.handle_enter(),
            Focus::NameList => {
                let len = self.name_list_len();
                if len == 0 {
                    return;
                }
                let state = self.active_name_list_state_mut();
                let current = state.selected().unwrap_or(0);
                let new = (current + 1).min(len - 1);
                state.select(Some(new));
                self.detail_scroll = 0;
            }
            Focus::Detail => {
                self.detail_scroll = self.detail_scroll.saturating_add(1).min(self.max_detail_scroll());
            }
        }
    }

    fn navigate_up(&mut self) {
        match self.focus {
            Focus::SectionSelector => {}
            Focus::NameList => {
                let len = self.name_list_len();
                if len == 0 {
                    return;
                }
                let state = self.active_name_list_state_mut();
                let current = state.selected().unwrap_or(0);
                let new = current.saturating_sub(1);
                state.select(Some(new));
                self.detail_scroll = 0;
            }
            Focus::Detail => {
                self.detail_scroll = self.detail_scroll.saturating_sub(1);
            }
        }
    }

    fn jump_to_top(&mut self) {
        match self.focus {
            Focus::SectionSelector => {
                self.select_section_via_selector(Section::Summary);
            }
            Focus::NameList => {
                let len = self.name_list_len();
                if len > 0 {
                    self.active_name_list_state_mut().select(Some(0));
                    self.detail_scroll = 0;
                }
            }
            Focus::Detail => {
                self.detail_scroll = 0;
            }
        }
    }

    fn jump_to_bottom(&mut self) {
        match self.focus {
            Focus::SectionSelector => {
                self.select_section_via_selector(Section::Numerics);
            }
            Focus::NameList => {
                let len = self.name_list_len();
                if len > 0 {
                    self.active_name_list_state_mut().select(Some(len - 1));
                    self.detail_scroll = 0;
                }
            }
            Focus::Detail => {
                // Content height (from last frame's layout) minus the visible
                // window: the last line of content lands on the bottom row.
                self.detail_scroll = self.max_detail_scroll();
            }
        }
    }

    /// Enter drops focus deeper: `SectionSelector` → `NameList` → Detail.
    fn handle_enter(&mut self) {
        match self.focus {
            Focus::SectionSelector => {
                if self.has_name_list() {
                    if self.active_name_list_state_mut().selected().is_none() {
                        self.active_name_list_state_mut().select(Some(0));
                    }
                    self.focus = Focus::NameList;
                } else if matches!(self.active_section, Section::Summary | Section::Numerics) {
                    self.focus = Focus::Detail;
                    self.detail_scroll = 0;
                }
            }
            Focus::NameList => {
                self.focus = Focus::Detail;
                self.detail_scroll = 0;
            }
            Focus::Detail => {}
        }
    }

    /// `Esc` backs out one step without ever parking focus on the tab bar: the
    /// detail panel returns to its list, and the list clears an active filter.
    /// With nothing to back out of it does nothing.
    fn handle_escape(&mut self) {
        match self.focus {
            Focus::Detail => {
                if self.has_name_list() && self.active_name_list_state_mut().selected().is_some() {
                    self.focus = Focus::NameList;
                }
            }
            Focus::NameList => {
                if self.filter != DiffFilter::All {
                    self.set_filter(DiffFilter::All);
                }
            }
            Focus::SectionSelector => {}
        }
    }

    /// Handle a key event while the solver overlay is visible.
    fn handle_solve_key(&mut self, key: KeyEvent) {
        match &self.solver.state {
            SolveState::Idle => unreachable!("handle_solve_key called in Idle state"),
            SolveState::Picking => self.handle_solve_picker_key(key),
            SolveState::Running { .. } | SolveState::RunningBoth { .. } => self.handle_solve_running_key(key),
            SolveState::Done(_) => self.handle_solve_done_key(key),
            SolveState::DoneBoth(_) => self.handle_solve_done_both_key(key),
            SolveState::Failed(_) => {
                if key.code == KeyCode::Esc {
                    self.solver.state = SolveState::Idle;
                }
            }
        }
    }

    /// Handle a key while a solve runs: `Esc` cancels it; `q` asks before
    /// quitting, since quitting throws the solve away.
    fn handle_solve_running_key(&mut self, key: KeyEvent) {
        if self.solver.confirm_quit {
            match key.code {
                KeyCode::Char('y' | 'Y') => self.should_quit = true,
                _ => self.solver.confirm_quit = false,
            }
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.solver.cancel_running();
                self.flash_status("Solve cancelled");
            }
            KeyCode::Char('q') => self.solver.confirm_quit = true,
            _ => {}
        }
    }

    /// Refuse to start a solve while a cancelled one is still winding down:
    /// the two would compete for the machine, and the old one cannot be
    /// interrupted before `HiGHS` has the model. Returns `true` when refused.
    ///
    /// An infeasibility diagnosis is a solve too, so one still running (or
    /// discarded and still stopping) refuses in the same way.
    fn refuse_while_solving(&mut self) -> bool {
        if self.solver.solve_in_flight() {
            self.flash_warn("The last solve is still stopping \u{2014} try again in a moment");
            return true;
        }
        if self.solver.diagnosis_in_flight() {
            self.flash_warn("The last diagnosis is still stopping \u{2014} try again in a moment");
            return true;
        }
        false
    }

    /// Handle keys in the solver file picker state.
    fn handle_solve_picker_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.solver.state = SolveState::Idle,
            KeyCode::Char('1') => {
                let problem = Arc::clone(&self.problem1);
                let label = self.file1_path.display().to_string();
                self.spawn_solver(problem, label);
            }
            KeyCode::Char('2') => {
                let problem = Arc::clone(&self.problem2);
                let label = self.file2_path.display().to_string();
                self.spawn_solver(problem, label);
            }
            KeyCode::Char('3') => self.spawn_both_solvers(),
            _ => {}
        }
    }

    /// Handle shared navigation keys for solve results views (Done and `DoneBoth`).
    /// Returns `true` if the key was consumed by shared navigation.
    fn handle_solve_results_nav(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.solver.close_overlay(),
            KeyCode::Char('1') => self.switch_solve_tab(SolveTab::Summary),
            KeyCode::Char('2') => self.switch_solve_tab(SolveTab::Variables),
            KeyCode::Char('3') => self.switch_solve_tab(SolveTab::Constraints),
            KeyCode::Char('4') => self.switch_solve_tab(SolveTab::Log),
            KeyCode::Char('5') => self.switch_solve_tab(SolveTab::Duals),
            KeyCode::Tab => self.switch_solve_tab(self.solver.view.tab.next()),
            KeyCode::BackTab => self.switch_solve_tab(self.solver.view.tab.prev()),
            KeyCode::Char('j') | KeyCode::Down => {
                let tab_index = self.solver.view.tab.index();
                self.solver.view.scroll[tab_index] = self.solver.view.scroll[tab_index].saturating_add(1);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let tab_index = self.solver.view.tab.index();
                self.solver.view.scroll[tab_index] = self.solver.view.scroll[tab_index].saturating_sub(1);
            }
            KeyCode::Char('g') | KeyCode::Home => self.solver.view.scroll[self.solver.view.tab.index()] = 0,
            // Clamped against the real content height when the overlay is drawn.
            KeyCode::Char('G') | KeyCode::End => self.solver.view.scroll[self.solver.view.tab.index()] = usize::MAX,
            KeyCode::PageDown | KeyCode::PageUp => {
                let page = usize::from(self.layout.detail_height.max(1));
                let scroll = &mut self.solver.view.scroll[self.solver.view.tab.index()];
                *scroll = if key.code == KeyCode::PageDown { scroll.saturating_add(page) } else { scroll.saturating_sub(page) };
            }
            _ => return false,
        }
        true
    }

    /// Handle keys in the solver done/results state.
    fn handle_solve_done_key(&mut self, key: KeyEvent) {
        if self.handle_solve_results_nav(key) {
            return;
        }
        match key.code {
            KeyCode::Char('y') => {
                if let SolveState::Done(result) = &self.solver.state {
                    let text = format_solve_result(result);
                    self.set_yank_flash("Yanked solve results", &text);
                }
            }
            KeyCode::Char('e') => self.start_diagnosis_single(),
            KeyCode::Char('I') => self.open_iis_for_solve(),
            KeyCode::Char('w') => {
                let written = match &self.solver.state {
                    SolveState::Done(result) => Some(
                        std::env::current_dir()
                            .map_err(|e| e.to_string())
                            .and_then(|dir| crate::solver::write_result_csv(result, &dir).map_err(|e| e.to_string())),
                    ),
                    _ => None,
                };
                if let Some(written) = written {
                    self.flash_csv_write(written);
                }
            }
            _ => {}
        }
    }

    /// Flash the status bar with the outcome of a solve CSV write.
    fn flash_csv_write(&mut self, written: Result<(String, String), String>) {
        match written {
            Ok((file1, file2)) => self.flash_ok(format!("Wrote {file1} and {file2}")),
            Err(e) => self.flash_error(format!("CSV write failed: {e}")),
        }
    }

    /// Start an infeasibility diagnosis for the single-solve result, if it is
    /// infeasible and no diagnosis is already running or complete.
    fn start_diagnosis_single(&mut self) {
        if !matches!(self.solver.diagnosis, DiagnosisState::Idle | DiagnosisState::Failed(_)) {
            return;
        }
        let SolveState::Done(result) = &self.solver.state else {
            return;
        };
        if !crate::solver::status_is_infeasible(&result.status) {
            return;
        }
        let Some(problem) = self.solver.solved_problem.clone() else {
            self.solver.diagnosis = DiagnosisState::Failed("No problem retained for diagnosis".to_owned());
            return;
        };
        // The solved problem is one of the two app problems; label it accordingly.
        let label = if Arc::ptr_eq(&problem, &self.problem2) {
            self.file2_path.display().to_string()
        } else {
            self.file1_path.display().to_string()
        };
        self.spawn_diagnosis(problem, label);
    }

    /// Start an infeasibility diagnosis in the comparison view.
    ///
    /// Diagnoses whichever side is infeasible; when both sides are infeasible,
    /// file 1 is diagnosed.
    fn start_diagnosis_both(&mut self) {
        if !matches!(self.solver.diagnosis, DiagnosisState::Idle | DiagnosisState::Failed(_)) {
            return;
        }
        let SolveState::DoneBoth(diff) = &self.solver.state else {
            return;
        };
        let (problem, label) = if crate::solver::status_is_infeasible(&diff.result1.status) {
            (Arc::clone(&self.problem1), diff.file1_label.clone())
        } else if crate::solver::status_is_infeasible(&diff.result2.status) {
            // Side 2 is the modified model in a what-if run, `problem2` otherwise.
            let problem = self.solver.what_if_problem.clone().unwrap_or_else(|| Arc::clone(&self.problem2));
            (problem, diff.file2_label.clone())
        } else {
            return; // neither side is infeasible — nothing to diagnose
        };
        self.spawn_diagnosis(problem, label);
    }

    /// Spawn the elastic-relaxation diagnosis in a background thread,
    /// mirroring the `spawn_solver` mpsc pattern so the UI never blocks.
    fn spawn_diagnosis(&mut self, problem: Arc<LpProblem>, file_label: String) {
        debug_assert!(
            !matches!(self.solver.diagnosis, DiagnosisState::Running { .. }),
            "spawn_diagnosis called while a diagnosis is already running"
        );
        // A discarded diagnosis may still be winding down; two at once would
        // compete for the machine.
        if self.refuse_while_solving() {
            return;
        }
        let cancel = self.solver.arm_diagnosis();
        self.solver.diagnosis = DiagnosisState::Running { file: file_label, started: Instant::now() };

        let (sender, receiver) = mpsc::channel();
        self.solver.receive_diagnosis = Some(receiver);

        std::thread::spawn(move || {
            let result = crate::solver::diagnose_infeasibility_cancellable(&problem, &cancel);
            // The receiver is dropped if the user dismissed the overlay, so a
            // failed send is expected and deliberately silent: stderr is the
            // alternate screen ratatui is drawing into.
            drop(sender.send(result));
        });
    }

    /// Reopen the cached solve for `key`, if one is held. Returns `true` when
    /// the overlay was restored and no solve is needed.
    ///
    /// The formatted lines are rebuilt rather than cached: the terminal may
    /// have been resized since the solve ran. The view comes back with the
    /// result: the user lands on the tab and scroll offset they closed, and a
    /// comparison's threshold label matches the threshold its rows were
    /// diffed at.
    fn restore_cached_solve(&mut self, key: &str) -> bool {
        let Some(cached) = self.solver.take_cached(key) else {
            return false;
        };
        let width = self.solve_popup_inner_width();
        self.solver.render_cache = match &cached.state {
            SolveState::Done(result) => SolveRenderCache::Single(crate::widgets::solve::build_single_solve_cache(result, width)),
            SolveState::DoneBoth(diff) => crate::widgets::solve::build_diff_solve_cache(diff, width),
            other => unreachable!("only completed solves are cached, got {other:?}"),
        };
        self.solver.state = cached.state;
        self.solver.solved_problem = cached.solved_problem;
        self.solver.what_if_problem = cached.what_if_problem;
        self.solver.view = cached.view;
        key.clone_into(&mut self.solver.key);
        self.solver.reset_diagnosis();
        self.flash_status("Restored cached solve (unchanged input)");
        true
    }

    /// Spawn the solver in a background thread for the given problem.
    fn spawn_solver(&mut self, problem: Arc<LpProblem>, file_label: String) {
        if self.restore_cached_solve(&file_label) {
            return;
        }
        if self.refuse_while_solving() {
            self.solver.state = SolveState::Idle;
            return;
        }
        let cancel = self.solver.arm_cancel();
        self.solver.state = SolveState::Running { file: file_label.clone(), started: Instant::now() };
        self.solver.key = file_label;
        self.solver.view = SolveViewState::default();
        self.solver.reset_diagnosis();
        self.solver.solved_problem = Some(Arc::clone(&problem));
        self.solver.what_if_problem = None;

        let (sender, receiver) = mpsc::channel();
        self.solver.receive = Some(receiver);

        std::thread::spawn(move || {
            let result = crate::solver::solve_problem_cancellable(&problem, &cancel);
            // The receiver is dropped if the user dismissed the overlay, so a
            // failed send is expected and deliberately silent: stderr is the
            // alternate screen ratatui is drawing into.
            drop(sender.send(result));
        });
    }

    /// Handle keys in the solver done-both/comparison state.
    fn handle_solve_done_both_key(&mut self, key: KeyEvent) {
        if self.handle_solve_results_nav(key) {
            return;
        }
        match key.code {
            KeyCode::Char('d') => {
                self.solver.view.diff_only = !self.solver.view.diff_only;
            }
            KeyCode::Char('t') => {
                self.solver.view.cycle_threshold_forward();
                self.recompute_solve_diff();
            }
            KeyCode::Char('T') => {
                self.solver.view.cycle_threshold_backward();
                self.recompute_solve_diff();
            }
            KeyCode::Char('y') => {
                if let SolveState::DoneBoth(diff) = &self.solver.state {
                    let text = format_solve_diff_result(diff);
                    self.set_yank_flash("Yanked solve comparison", &text);
                }
            }
            KeyCode::Char('e') => self.start_diagnosis_both(),
            KeyCode::Char('I') => self.open_iis_for_solve(),
            KeyCode::Char('w') => {
                let written = match &self.solver.state {
                    SolveState::DoneBoth(diff) => Some(
                        std::env::current_dir()
                            .map_err(|e| e.to_string())
                            .and_then(|dir| crate::solver::write_diff_csv(diff, &dir).map_err(|e| e.to_string())),
                    ),
                    _ => None,
                };
                if let Some(written) = written {
                    self.flash_csv_write(written);
                }
            }
            _ => {}
        }
    }

    /// Solve both files, one after the other, for the "Both (diff)" option.
    fn spawn_both_solvers(&mut self) {
        let label1 = self.file1_path.display().to_string();
        let label2 = self.file2_path.display().to_string();
        self.solver.what_if_problem = None;
        self.spawn_solver_pair(Arc::clone(&self.problem1), label1, Arc::clone(&self.problem2), label2, Scaling::default());
    }

    /// Spawn two solves, transitioning into `RunningBoth` with the given side
    /// labels. Shared by "Both (diff)", the what-if flow and the rewrite
    /// comparison.
    ///
    /// `scaling2` undoes any change of units the second problem was rewritten
    /// with, so both sides of the comparison report the same quantities. It is
    /// the identity for every caller but the rewrite.
    fn spawn_solver_pair(&mut self, problem1: Arc<LpProblem>, label1: String, problem2: Arc<LpProblem>, label2: String, scaling2: Scaling) {
        // Unit separator: labels are file paths or what-if descriptions, neither of which contains it.
        let key = format!("{label1}\u{1f}{label2}");
        if self.restore_cached_solve(&key) {
            return;
        }
        if self.refuse_while_solving() {
            self.solver.state = SolveState::Idle;
            return;
        }
        let cancel = self.solver.arm_cancel();
        self.solver.state = SolveState::RunningBoth { file1: label1, file2: label2, result1: None, result2: None, started: Instant::now() };
        self.solver.key = key;
        self.solver.view = SolveViewState::default();
        self.solver.reset_diagnosis();
        self.solver.solved_problem = None;

        let (sender1, receiver1) = mpsc::channel();
        let (sender2, receiver2) = mpsc::channel();
        self.solver.receive = Some(receiver1);
        self.solver.receive2 = Some(receiver2);

        // One thread, in order: side 1's result reaches the UI while side 2 is
        // still running, and the two solves never compete for the machine.
        // Receivers are dropped if the user dismissed the overlay, so a failed
        // send is expected and deliberately silent: stderr is the alternate
        // screen ratatui is drawing into. Side 2 is skipped once nobody is
        // waiting for it.
        std::thread::spawn(move || {
            let result = crate::solver::solve_problem_cancellable(&problem1, &cancel);
            if sender1.send(result).is_err() || cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let mut result = crate::solver::solve_problem_cancellable(&problem2, &cancel);
            if let Ok(solved) = &mut result {
                scaling2.unscale(solved);
            }
            drop(sender2.send(result));
        });
    }

    /// Open the what-if prompt for the currently selected constraint.
    ///
    /// The edit always targets the baseline model (file 1); the constraint
    /// must exist there as a standard (non-SOS) constraint. In diff mode with
    /// rename rules the report name may not resolve against file 1, in which
    /// case a hint is flashed instead.
    fn open_what_if(&mut self) {
        if self.active_section != Section::Constraints {
            self.flash_warn("What-if: select a constraint first (section 3)");
            return;
        }
        let Some(name) = self.selected_constraint_name() else {
            self.flash_warn("What-if: select a constraint first");
            return;
        };
        let Some(current_rhs) = baseline_constraint_rhs(&self.problem1, &name) else {
            self.flash_warn("What-if: constraint is not a standard constraint in file 1");
            return;
        };
        self.what_if =
            Some(crate::state::WhatIfPrompt { constraint_name: name, current_rhs, input: tui_input::Input::default(), error: None });
    }

    /// Handle a key event while the what-if prompt is open.
    ///
    /// Plain characters are limited to a float literal (incl. scientific
    /// notation); editing keys (←/→, Backspace, Ctrl+W, …) pass through to the
    /// input unfiltered.
    fn handle_what_if_key(&mut self, key: KeyEvent) {
        debug_assert!(self.what_if.is_some(), "handle_what_if_key called without an open prompt");
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.what_if = None,
            KeyCode::Enter => self.confirm_what_if(),
            // Reject characters that cannot appear in a float literal (Ctrl+chars
            // are editing shortcuts — Ctrl+W, Ctrl+U — and pass through).
            KeyCode::Char(character) if !ctrl && !character.is_ascii_digit() && !matches!(character, '.' | '-' | '+' | 'e' | 'E') => {}
            _ => {
                if let Some(prompt) = &mut self.what_if
                    && let Some(change) = prompt.input.handle_event(&CrosstermEvent::Key(key))
                    && change.value
                {
                    prompt.error = None;
                }
            }
        }
    }

    /// Validate the what-if input, build the modified problem, and launch the
    /// baseline-vs-modified comparison solve.
    fn confirm_what_if(&mut self) {
        let Some(prompt) = &self.what_if else {
            return;
        };
        let new_rhs = match prompt.input.value().trim().parse::<f64>() {
            Ok(value) if value.is_finite() => value,
            _ => {
                if let Some(prompt) = &mut self.what_if {
                    prompt.error = Some("enter a finite number".to_owned());
                }
                return;
            }
        };
        let constraint_name = prompt.constraint_name.clone();
        let current_rhs = prompt.current_rhs;

        let mut modified = (*self.problem1).clone();
        if let Err(error) = modified.update_constraint_rhs(&constraint_name, new_rhs) {
            if let Some(prompt) = &mut self.what_if {
                prompt.error = Some(error.to_string());
            }
            return;
        }
        let modified = Arc::new(modified);

        let label1 = format!("baseline: {}", self.file1_path.display());
        let label2 = format!("what-if: {constraint_name} rhs {current_rhs} \u{2192} {new_rhs}");
        self.what_if = None;
        self.spawn_solver_pair(Arc::clone(&self.problem1), label1, Arc::clone(&modified), label2, Scaling::default());
        // Set after spawn_solver_pair: it clears solver bookkeeping for a fresh run.
        self.solver.what_if_problem = Some(modified);
    }

    /// Open the presolve rule picker (`P`).
    const fn open_presolve(&mut self) {
        self.presolve_cursor = Some(0);
    }

    /// Handle a key event while the presolve rule picker is open.
    fn handle_presolve_key(&mut self, key: KeyEvent) {
        let Some(cursor) = self.presolve_cursor else {
            debug_assert!(false, "handle_presolve_key called without an open picker");
            return;
        };
        debug_assert!(cursor < Rule::COUNT, "presolve cursor {cursor} out of range");
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.presolve_cursor = None,
            KeyCode::Char('j') | KeyCode::Down => self.presolve_cursor = Some((cursor + 1) % Rule::COUNT),
            KeyCode::Char('k') | KeyCode::Up => self.presolve_cursor = Some((cursor + Rule::COUNT - 1) % Rule::COUNT),
            KeyCode::Char(' ') => self.presolve_rules[cursor] = !self.presolve_rules[cursor],
            // `a` toggles the whole set: all off if any are on, else all on.
            KeyCode::Char('a') => {
                let any_on = self.presolve_rules.iter().any(|on| *on);
                self.presolve_rules = [!any_on; Rule::COUNT];
            }
            KeyCode::Enter => self.confirm_presolve(),
            KeyCode::Char('w') => self.write_presolved(),
            KeyCode::Char('l') => self.open_presolve_log(),
            KeyCode::Char('H') => self.open_highs_presolve_log(),
            _ => {}
        }
    }

    /// Open the presolve log pane (`l` from the picker): every row dropped,
    /// column fixed and bound moved by the currently ticked rules.
    ///
    /// Runs the rewrite rather than reading the last one, so the log always
    /// matches the rules on screen. The run is discarded — only its record is
    /// kept — which is why an infeasible verdict is shown here rather than
    /// treated as a failure: the log is precisely what explains it.
    ///
    /// With no rule ticked our rewrite has nothing to say, so the question
    /// falls through to the solver's own presolve on the unmodified model —
    /// which is the useful reading of an empty rule set.
    fn open_presolve_log(&mut self) {
        if self.presolve_rules.iter().all(|on| !on) {
            self.open_highs_presolve_log();
            return;
        }
        let (problem, rules) = (Arc::clone(&self.problem1), self.presolve_rules);
        self.spawn_pane(PaneTarget::PresolveLog, "Presolve log", move || {
            let (_, stats) = presolve(&problem, rules);
            let lines = crate::widgets::presolve::log_lines(&stats);
            let export = ("presolve_log.txt", stats.log_text());
            Ok((crate::state::ScrollPane { lines, scroll: 0, export: Some(export) }, Some(stats)))
        });
    }

    /// Open the `HiGHS` presolve report (`H` from the picker): which rows and
    /// columns the *solver* throws away before it starts, on the file as
    /// written, with none of our rewrites applied.
    ///
    /// Runs on a worker thread: the presolve is a fraction of a solve, but on a
    /// large model that is still long enough to freeze the UI.
    fn open_highs_presolve_log(&mut self) {
        let problem = Arc::clone(&self.problem1);
        self.spawn_pane(PaneTarget::PresolveLog, "HiGHS presolve", move || {
            let report = crate::highs_presolve::highs_presolve(&problem)?;
            let lines = crate::widgets::presolve::highs_log_lines(&report);
            let export = ("highs_presolve.txt", crate::highs_presolve::log_text(&report));
            Ok((crate::state::ScrollPane { lines, scroll: 0, export: Some(export) }, None))
        });
    }

    /// Run `build` on a worker thread and install its pane when it finishes.
    fn spawn_pane<F>(&mut self, target: PaneTarget, label: &'static str, build: F)
    where
        F: FnOnce() -> crate::app::PaneResult + Send + 'static,
    {
        if self.pane_job.is_some() {
            self.flash_warn(format!("{label}: another pane is still building"));
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.pane_job = Some(crate::app::PaneJob { target, label, receiver });
        self.flash_status(format!("{label}: working\u{2026}"));
        std::thread::spawn(move || {
            // A dropped receiver (the model was reloaded meanwhile) is expected, and
            // stderr is the alternate screen, so a failed send stays silent.
            drop(sender.send(build()));
        });
    }

    /// Handle a key event while the presolve log pane is open.
    fn handle_presolve_log_key(&mut self, key: KeyEvent) {
        let page_size = self.layout.detail_height.max(1);
        // `w` needs the stats, which the pane's mutable borrow would rule out.
        if matches!(key.code, KeyCode::Char('w')) {
            self.write_presolve_log();
            return;
        }
        let Some(pane) = &mut self.presolve_log else {
            debug_assert!(false, "handle_presolve_log_key called with the pane closed");
            return;
        };
        if !pane.handle_key(key, page_size) {
            self.presolve_log = None;
        }
    }

    /// Write the open pane's report to `<file1 stem>_<suffix>` in the working
    /// directory, alongside where `w` in the picker writes the rewritten model.
    ///
    /// The pane carries both the suffix and the body, so this works the same
    /// for our rewrite's log and for the `HiGHS` report.
    fn write_presolve_log(&mut self) {
        let Some(pane) = &self.presolve_log else {
            debug_assert!(false, "write_presolve_log called with the pane closed");
            return;
        };
        let Some((suffix, body)) = &pane.export else {
            debug_assert!(false, "the presolve log pane always carries an export");
            return;
        };
        let (suffix, body) = (*suffix, body.clone());
        self.write_report(suffix, &body);
    }

    /// Write `body` to `<file1 stem>_<suffix>` in the working directory and
    /// flash the outcome. Shared by every pane that exports with `w`.
    fn write_report(&mut self, suffix: &str, body: &str) {
        debug_assert!(!suffix.is_empty(), "an export needs a filename suffix");
        let lines = body.lines().count();
        let stem = self.file1_path.file_stem().unwrap_or_else(|| std::ffi::OsStr::new("model")).to_string_lossy().into_owned();
        let filename = format!("{stem}_{suffix}");
        let written = std::env::current_dir().and_then(|dir| std::fs::write(dir.join(&filename), body));
        match written {
            Ok(()) => self.flash_ok(format!("Wrote {filename} \u{2014} {lines} line(s)")),
            Err(error) => self.flash_error(format!("Report write failed: {error}")),
        }
    }

    /// Apply the enabled rules to the baseline problem.
    ///
    /// Returns `None` — after flashing why — when the result is not worth
    /// using: no rule selected, the model proved infeasible, or nothing fired.
    fn rewrite_baseline(&mut self) -> Option<(LpProblem, crate::presolve::PresolveStats)> {
        if self.presolve_rules.iter().all(|on| !on) {
            self.flash_warn("Rewrite: enable at least one rule (space toggles)");
            return None;
        }

        let (rewritten, stats) = presolve(&self.problem1, self.presolve_rules);
        self.presolve_cursor = None;

        if let Some(reason) = &stats.infeasible {
            self.flash_warn(format!("Rewrite proved the model infeasible: {reason}"));
            self.last_presolve = Some(stats);
            return None;
        }
        if stats.is_noop() {
            self.flash_status("Rewrite: no rule fired \u{2014} the model is already reduced");
            self.last_presolve = Some(stats);
            return None;
        }
        Some((rewritten, stats))
    }

    /// Write the rewritten model to `<file1 stem>_presolved.lp` in the working
    /// directory, so it can be fed to a solver or diffed outside the TUI.
    ///
    /// Always LP format, whatever the input was: the rewrite is a model, and LP
    /// is the readable way to look at one.
    fn write_presolved(&mut self) {
        let Some((rewritten, stats)) = self.rewrite_baseline() else {
            return;
        };
        let stem = self.file1_path.file_stem().unwrap_or_else(|| std::ffi::OsStr::new("model")).to_string_lossy().into_owned();
        let filename = format!("{stem}_presolved.lp");
        // Unlike the comparison solve, a file on disk has nothing to unscale
        // it: whoever solves it gets the rewritten units, so say so.
        let units = if stats.scaling.cols.is_empty() { "" } else { " (scaled units)" };
        let written: Result<(), Box<dyn std::error::Error>> = lp_parser_rs::writer::write_lp_string(&rewritten)
            .map_err(Into::into)
            .and_then(|lp| std::env::current_dir().and_then(|dir| std::fs::write(dir.join(&filename), lp)).map_err(Into::into));
        match written {
            Ok(()) => self.flash_ok(format!("Wrote {filename}{units} \u{2014} {}", stats.headline())),
            Err(error) => self.flash_error(format!("Rewrite write failed: {error}")),
        }
        self.last_presolve = Some(stats);
    }

    /// Rewrite the baseline problem with the selected rules and launch an
    /// original-vs-rewritten comparison solve.
    ///
    /// The rewrite preserves the optimal solution set, so the comparison is a
    /// check as much as a benchmark: the objective values must agree, and the
    /// solve times say whether the rewrite was worth it.
    fn confirm_presolve(&mut self) {
        let Some((rewritten, stats)) = self.rewrite_baseline() else {
            return;
        };

        let label1 = format!("original: {}", self.file1_path.display());
        // Not `headline`: this is the solve cache key, and a run time would
        // make every run a miss.
        let label2 = stats.comparison_label();
        // The scaling rules leave the rewritten model in different units; the
        // pair undoes them on the way back so both sides diff like for like.
        let scaling = stats.scaling.clone();
        self.last_presolve = Some(stats);

        let rewritten = Arc::new(rewritten);
        // Sequential: the whole point of the comparison is the solve times, so
        // the two runs must not compete for the machine.
        self.spawn_solver_pair(Arc::clone(&self.problem1), label1, Arc::clone(&rewritten), label2, scaling);
        // Set after spawn_solver_pair: it clears solver bookkeeping for a fresh run.
        self.solver.what_if_problem = Some(rewritten);
    }

    /// Open the diagnostics pane, analysing the baseline problem against the
    /// most recent solve.
    ///
    /// The analysis runs once on a worker thread rather than per frame: it is a
    /// full pass over the matrix, and the result only changes when the model or
    /// the solve does.
    pub(crate) fn open_diagnostics(&mut self) {
        let (problem, solve) = (Arc::clone(&self.problem1), self.latest_solve_result().cloned());
        self.spawn_pane(PaneTarget::Diagnostics, "Diagnostics", move || {
            let diagnostics = crate::diagnostics::analyse(&problem, solve.as_ref());
            let lines = crate::widgets::diagnostics::build_lines(&diagnostics);
            Ok((crate::state::ScrollPane { lines, scroll: 0, export: None }, None))
        });
    }

    /// Handle a key event while the diagnostics pane is open.
    fn handle_diagnostics_key(&mut self, key: KeyEvent) {
        let page_size = self.layout.detail_height.max(1);
        let Some(pane) = &mut self.diagnostics else {
            debug_assert!(false, "handle_diagnostics_key called with the pane closed");
            return;
        };
        if !pane.handle_key(key, page_size) {
            self.diagnostics = None;
        }
    }

    /// Handle a key event while the analysis pane is open.
    ///
    /// `w` writes the report; Esc/`q` close the pane (any key while it is
    /// running or failed, where there is nothing to scroll) — the worker's send then fails harmlessly.
    fn handle_analysis_key(&mut self, key: KeyEvent) {
        let page_size = self.layout.detail_height.max(1);
        if matches!(key.code, KeyCode::Char('w')) {
            if let Some((suffix, body)) = self.analysis.pane().and_then(|pane| pane.export.clone()) {
                self.write_report(suffix, &body);
            }
            return;
        }
        let scrolled = match &mut self.analysis {
            AnalysisState::Done { pane, .. } => pane.handle_key(key, page_size),
            // Nothing to scroll while it runs or after it failed: any key closes.
            _ => false,
        };
        if !scrolled {
            self.close_analysis();
        }
    }

    /// Discard any in-flight or finished analysis.
    fn close_analysis(&mut self) {
        self.analysis.cancel();
        self.analysis = AnalysisState::Idle;
        self.receive_analysis = None;
    }

    /// Run `build` against the baseline model on a worker thread, showing its
    /// finished pane under `label`.
    ///
    /// `build` returns the rendered lines, not the report: formatting a large
    /// table is itself slow enough to drop frames, so it happens off-thread too.
    fn spawn_analysis<F>(&mut self, label: &'static str, build: F)
    where
        F: FnOnce(&LpProblem) -> Result<crate::state::ScrollPane, String> + Send + 'static,
    {
        self.spawn_analysis_on(label, Arc::clone(&self.problem1), build);
    }

    /// [`spawn_analysis`](Self::spawn_analysis) against `problem` rather than
    /// the baseline.
    fn spawn_analysis_on<F>(&mut self, label: &'static str, problem: Arc<LpProblem>, build: F)
    where
        F: FnOnce(&LpProblem) -> Result<crate::state::ScrollPane, String> + Send + 'static,
    {
        self.spawn_cancellable_analysis(label, problem, move |problem, _| build(problem));
    }

    /// [`spawn_analysis_on`](Self::spawn_analysis_on) for a worker that polls
    /// `cancel`, which is set when the pane is closed so it can stop early.
    fn spawn_cancellable_analysis<F>(&mut self, label: &'static str, problem: Arc<LpProblem>, build: F)
    where
        F: FnOnce(&LpProblem, &AtomicBool) -> Result<crate::state::ScrollPane, String> + Send + 'static,
    {
        if matches!(self.analysis, AnalysisState::Running { .. }) {
            self.flash_warn(format!("{label}: already running"));
            return;
        }
        if problem.variables.is_empty() {
            self.flash_warn(format!("{label}: the model has no variables"));
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.analysis = AnalysisState::Running { label, started: Instant::now(), cancel: Arc::clone(&cancel) };
        let (sender, receiver) = mpsc::channel();
        self.receive_analysis = Some(receiver);

        std::thread::spawn(move || {
            // The receiver is dropped when the user closes the pane early, which
            // is a supported action ("any key to cancel"), so a failed send is
            // expected and deliberately silent: stderr is the alternate screen
            // ratatui is drawing into, and printing there garbles the frame.
            drop(sender.send(build(&problem, &cancel)));
        });
    }

    /// `U` — which variables make this model unbounded.
    pub(crate) fn open_unbounded_ray(&mut self) {
        self.spawn_analysis("Unbounded ray", |problem| {
            let report = crate::highs_query::unbounded_ray(problem)?;
            Ok(crate::state::ScrollPane {
                lines: crate::widgets::highs_query::ray_lines(&report),
                scroll: 0,
                export: Some(("unbounded_ray.txt", crate::widgets::highs_query::ray_export(&report))),
            })
        });
    }

    /// `I` — the minimal set of constraints and bounds that cannot hold together.
    pub(crate) fn open_iis(&mut self) {
        self.spawn_analysis("Irreducible infeasible subsystem", iis_pane);
    }

    /// `I` from the solve overlay — the IIS of the model whose result is on
    /// screen, which may be file 2 or a what-if/rewrite side rather than the
    /// baseline.
    fn open_iis_for_solve(&mut self) {
        match self.solve_view_problem() {
            Some(problem) => self.spawn_analysis_on("Irreducible infeasible subsystem", problem, iis_pane),
            None => self.open_iis(),
        }
    }

    /// The model behind the completed solve on screen: the solved model for a
    /// single solve, and for a comparison the infeasible side (side 1 when both
    /// or neither are), mirroring which side `e` diagnoses.
    fn solve_view_problem(&self) -> Option<Arc<LpProblem>> {
        match &self.solver.state {
            SolveState::Done(_) => self.solver.solved_problem.clone(),
            SolveState::DoneBoth(diff) => {
                let side2_only =
                    !crate::solver::status_is_infeasible(&diff.result1.status) && crate::solver::status_is_infeasible(&diff.result2.status);
                Some(if side2_only {
                    // Side 2 is the modified model in a what-if or rewrite run, `problem2` otherwise.
                    self.solver.what_if_problem.clone().unwrap_or_else(|| Arc::clone(&self.problem2))
                } else {
                    Arc::clone(&self.problem1)
                })
            }
            _ => None,
        }
    }

    /// `R` — how far each coefficient can move before the basis changes.
    pub(crate) fn open_ranging(&mut self) {
        // Captured before the worker starts: the selection can move while the
        // analysis runs, and the report should describe what was on screen when
        // it was asked for.
        let selected = self.selected_entry_name().map(str::to_owned);
        self.spawn_analysis("Ranging", move |problem| {
            let report = crate::highs_query::ranging(problem)?;
            Ok(crate::state::ScrollPane {
                lines: crate::widgets::highs_query::ranging_lines(&report, selected.as_deref()),
                scroll: 0,
                export: Some(("ranging.txt", crate::widgets::highs_query::ranging_export(&report))),
            })
        });
    }

    /// `B` — solve the model under several `HiGHS` configurations and compare.
    pub(crate) fn open_profile(&mut self) {
        self.spawn_analysis("Solve profile", |problem| {
            let profile = crate::profile::run_profile(problem)?;
            Ok(crate::state::ScrollPane {
                lines: crate::widgets::profile::build_lines(&profile),
                scroll: 0,
                export: Some(("solve_profile.txt", crate::widgets::profile::export_text(&profile))),
            })
        });
    }

    /// `O` — triage a MIP at its root: relaxation, cuts, incumbent, fractional columns.
    ///
    /// Up to four stages of 30 s each (a presolve, the LP relaxation, the root,
    /// and a search when nodes are allowed).
    /// Closing the pane sets the worker's cancel flag, which `HiGHS` polls, so the
    /// solves stop instead of running on to their limits.
    pub(crate) fn open_probe(&mut self) {
        self.spawn_cancellable_analysis("MIP probe", Arc::clone(&self.problem1), |problem, cancel| {
            let solver = lp_highs::protocol::SolverId {
                name: "HiGHS".to_owned(),
                version: lp_highs::highs_version(),
                helper: concat!("lp_diff ", env!("CARGO_PKG_VERSION")).to_owned(),
            };
            let outcome = lp_highs::probe::probe_problem(problem, &lp_highs::probe::ProbeParams::default(), solver, cancel, &mut |_| {})
                .map_err(|error| error.to_string())?;
            Ok(crate::state::ScrollPane {
                lines: crate::widgets::probe::build_lines(&outcome),
                scroll: 0,
                export: Some(("mip_probe.txt", crate::widgets::probe::export_text(&outcome))),
            })
        });
    }

    /// The most recent solve result of the baseline model (`problem1`), if one
    /// is still to hand.
    ///
    /// Prefers the live overlay state, then the newest cached solve. A single
    /// solve counts only when it solved `problem1` — a solve of file 2 joined
    /// onto file 1's rows would pair values with the wrong constraints. A
    /// "both" comparison contributes its first side, which is always
    /// `problem1` (every comparison is spawned with the baseline as side 1).
    fn latest_solve_result(&self) -> Option<&crate::solver::SolveResult> {
        let is_baseline = |solved: Option<&Arc<LpProblem>>| solved.is_some_and(|problem| Arc::ptr_eq(problem, &self.problem1));
        let live = match &self.solver.state {
            SolveState::Done(result) if is_baseline(self.solver.solved_problem.as_ref()) => Some(&**result),
            SolveState::DoneBoth(diff) => Some(&diff.result1),
            _ => None,
        };
        live.or_else(|| {
            self.solver.cache.iter().rev().find_map(|cached| match &cached.state {
                SolveState::Done(result) if is_baseline(cached.solved_problem.as_ref()) => Some(&**result),
                SolveState::DoneBoth(diff) => Some(&diff.result1),
                _ => None,
            })
        })
    }

    /// Return the report name of the currently selected constraint entry.
    fn selected_constraint_name(&self) -> Option<String> {
        debug_assert!(self.active_section == Section::Constraints, "selected_constraint_name called outside the Constraints section");
        let entry_index = self.selected_entry_index()?;
        self.report.constraints.entries.get(entry_index).map(|entry| entry.name.clone())
    }

    /// Switch the solve popup to a different tab, preserving per-tab scroll position.
    const fn switch_solve_tab(&mut self, tab: SolveTab) {
        self.solver.view.tab = tab;
    }

    /// Switch to `new_section` from the section selector, refreshing caches and
    /// selection only when the section actually changes.
    fn select_section_via_selector(&mut self, new_section: Section) {
        if self.active_section != new_section {
            self.set_active_section(new_section);
            self.coeff_row_cache = None;
            self.ensure_active_section_cache();
            self.reselect_entry(None);
            self.detail_scroll = 0;
        }
    }

    pub(crate) fn set_section(&mut self, section: Section) {
        self.record_jump();
        self.set_active_section(section);
        // Section caches depend on filter, sort and report only; each is
        // invalidated when one of those changes, so a plain switch keeps them.
        self.coeff_row_cache = None;
        self.ensure_active_section_cache();
        self.reselect_entry(None);
        self.detail_scroll = 0;
        // Land focus on the section's content so navigation keys act on it
        // immediately, rather than on the tab bar.
        self.focus_section_content();
    }

    pub(crate) fn set_filter(&mut self, filter: DiffFilter) {
        if self.filter != filter {
            self.record_jump();
            let selected = self.selected_entry_index();
            self.apply_filter(filter);
            self.invalidate_cache();
            self.ensure_active_section_cache();
            self.reselect_entry(selected);
        }
    }

    /// Handle a mouse event: scroll wheels and left-click panel selection.
    pub fn handle_mouse(&mut self, event: MouseEvent) {
        if !mouse_event_is_actionable(event.kind) {
            return;
        }
        // An open overlay owns the mouse: the wheel scrolls it where it
        // scrolls, and nothing reaches the lists behind it.
        if self.has_overlay() {
            match self.top_overlay() {
                Some(Overlay::Search) => return self.handle_picker_mouse(true, event),
                Some(Overlay::Palette) => return self.handle_picker_mouse(false, event),
                Some(Overlay::Solve) if self.click_solve_tab(event) => return,
                _ => {}
            }
            let wheel = match event.kind {
                MouseEventKind::ScrollDown => Some(true),
                MouseEventKind::ScrollUp => Some(false),
                _ => None,
            };
            if let (Some(down), Some(scroll)) = (wheel, self.overlay_scroll_mut()) {
                // Each pane clamps its offset to the content when drawn.
                *scroll = if down { scroll.saturating_add(MOUSE_SCROLL_LINES) } else { scroll.saturating_sub(MOUSE_SCROLL_LINES) };
            } else if self.show_help && matches!(event.kind, MouseEventKind::Down(MouseButton::Left)) && !self.overlay_above_help() {
                self.show_help = false;
                self.help_scroll = 0;
            }
            return;
        }

        let column = event.column;
        let row = event.row;

        let over_section_selector = self.layout.section_selector.contains((column, row).into());
        let over_name_list = self.layout.name_list.contains((column, row).into());
        let over_detail = self.layout.detail.contains((column, row).into());

        match event.kind {
            MouseEventKind::ScrollDown => self.handle_mouse_scroll_down(over_section_selector, over_name_list, over_detail),
            MouseEventKind::ScrollUp => self.handle_mouse_scroll_up(over_section_selector, over_name_list, over_detail),
            MouseEventKind::Down(MouseButton::Left) => {
                self.handle_mouse_click(over_section_selector, over_name_list, over_detail, column, row);
            }
            _ => {}
        }
    }

    /// The wheel and left clicks in the search pop-up (`search`) or the command
    /// palette: the wheel moves the highlight a notch, a click highlights the
    /// row under it, and a click on the highlighted row runs it.
    fn handle_picker_mouse(&mut self, search: bool, event: MouseEvent) {
        let screen = self.layout.screen;
        let (len, selected) = if search {
            (self.search_popup.results.len(), self.search_popup.selected)
        } else {
            (self.palette.filtered.len(), self.palette.selected)
        };
        if len == 0 {
            return;
        }
        let target = match event.kind {
            MouseEventKind::ScrollDown => Some((selected + MOUSE_SCROLL_LINES).min(len - 1)),
            MouseEventKind::ScrollUp => Some(selected.saturating_sub(MOUSE_SCROLL_LINES)),
            MouseEventKind::Down(MouseButton::Left) => {
                let rows = if search {
                    crate::widgets::search_popup::result_rows(screen, self.search_popup.regex_error.is_some())
                } else {
                    crate::widgets::palette::list_rows(screen)
                };
                if !rows.contains((event.column, event.row).into()) {
                    return;
                }
                // The list scrolls so the highlight is the last visible row once past the first screenful.
                let offset = selected.saturating_sub(usize::from(rows.height).saturating_sub(1));
                let clicked = offset + usize::from(event.row - rows.y);
                if clicked >= len {
                    return;
                }
                if clicked == selected {
                    if search {
                        self.confirm_search_selection();
                    } else {
                        self.confirm_palette();
                    }
                    return;
                }
                Some(clicked)
            }
            _ => None,
        };
        if let Some(target) = target {
            if search {
                self.search_popup.selected = target;
                self.search_popup.scroll = 0;
            } else {
                self.palette.selected = target;
            }
        }
    }

    /// A left click on the solve results' tab bar switches to that tab.
    /// Returns whether the event was such a click.
    fn click_solve_tab(&mut self, event: MouseEvent) -> bool {
        if !matches!(event.kind, MouseEventKind::Down(MouseButton::Left))
            || !matches!(self.solver.state, SolveState::Done(_) | SolveState::DoneBoth(_))
        {
            return false;
        }
        let (row, bounds) = self.layout.solve_tabs;
        if event.row != row {
            return false;
        }
        let Some(index) = bounds.iter().position(|&(start, end)| event.column >= start && event.column < end) else {
            return false;
        };
        self.switch_solve_tab(SolveTab::ALL[index]);
        true
    }

    /// The scroll offset of the topmost open overlay, taken in `handle_key`'s
    /// priority order, or `None` when that overlay does not scroll (a prompt,
    /// a picker, a running solve or analysis).
    fn overlay_scroll_mut(&mut self) -> Option<&mut usize> {
        match self.top_overlay()? {
            Overlay::PresolveLog => self.presolve_log.as_mut().map(|pane| &mut pane.scroll),
            Overlay::Diagnostics => self.diagnostics.as_mut().map(|pane| &mut pane.scroll),
            Overlay::Analysis => match &mut self.analysis {
                AnalysisState::Done { pane, .. } => Some(&mut pane.scroll),
                _ => None,
            },
            Overlay::Solve => match self.solver.state {
                SolveState::Done(_) | SolveState::DoneBoth(_) => {
                    let tab = self.solver.view.tab.index();
                    Some(&mut self.solver.view.scroll[tab])
                }
                _ => None,
            },
            Overlay::Help => Some(&mut self.help_scroll),
            _ => None,
        }
    }

    /// Scroll the name list by one wheel notch ([`MOUSE_SCROLL_LINES`] rows, as
    /// the detail panel does) without touching focus.
    /// `down` controls direction: `true` moves selection down, `false` moves up.
    fn scroll_name_list(&mut self, down: bool) {
        let len = self.name_list_len();
        if len == 0 {
            return;
        }
        let state = self.active_name_list_state_mut();
        let current = state.selected().unwrap_or(0);
        let new = if down { (current + MOUSE_SCROLL_LINES).min(len - 1) } else { current.saturating_sub(MOUSE_SCROLL_LINES) };
        state.select(Some(new));
        self.detail_scroll = 0;
    }

    fn handle_mouse_scroll_down(&mut self, over_section_selector: bool, over_name_list: bool, over_detail: bool) {
        if over_section_selector {
            self.step_section(true);
        } else if over_name_list {
            if self.has_name_list() && self.active_name_list_state_mut().selected().is_none() {
                self.active_name_list_state_mut().select(Some(0));
            }
            self.scroll_name_list(true);
        } else if over_detail {
            self.detail_scroll = self.detail_scroll.saturating_add(3).min(self.max_detail_scroll());
        }
    }

    fn handle_mouse_scroll_up(&mut self, over_section_selector: bool, over_name_list: bool, over_detail: bool) {
        if over_section_selector {
            self.step_section(false);
        } else if over_name_list {
            self.scroll_name_list(false);
        } else if over_detail {
            self.detail_scroll = self.detail_scroll.saturating_sub(3);
        }
    }

    fn handle_mouse_click(&mut self, over_section_selector: bool, over_name_list: bool, over_detail: bool, column: u16, row: u16) {
        if over_section_selector {
            self.focus = Focus::SectionSelector;
            // The tab bar is a single row: map the click column to a tab.
            if let Some(index) = self.layout.tab_bounds.iter().position(|&(start, end)| column >= start && column < end) {
                let new_section = Section::from_index(index);
                if self.active_section != new_section {
                    self.set_section(new_section);
                }
            }
        } else if over_name_list && self.active_section.list_index().is_none() {
            // The Overview shown for Summary and Numerics: each row opens its section.
            if let Some(&section) =
                self.name_list_row(row).and_then(|relative_row| crate::widgets::sidebar::OVERVIEW_SECTIONS.get(relative_row))
            {
                self.set_section(section);
            }
        } else if over_name_list {
            self.focus = Focus::NameList;
            let len = self.name_list_len();
            if len > 0
                && let Some(relative_row) = self.name_list_row(row)
            {
                let scroll_offset = self.active_name_list_state_mut().offset();
                let clicked_index = relative_row + scroll_offset;
                if clicked_index < len {
                    self.active_name_list_state_mut().select(Some(clicked_index));
                    self.detail_scroll = 0;
                }
            }
        } else if over_detail {
            self.focus = Focus::Detail;
        }
    }

    /// The row within the name list's bordered content area that screen row
    /// `row` falls on, or `None` for its top or bottom border (a click there
    /// would otherwise select a row outside the visible window).
    fn name_list_row(&self, row: u16) -> Option<usize> {
        let area = self.layout.name_list;
        let (first, last) = (area.y.saturating_add(1), area.bottom().saturating_sub(2));
        (row >= first && row <= last).then(|| usize::from(row - first))
    }
}

/// Whether [`App::handle_mouse`] reacts to a mouse event of this kind: the
/// wheel and a left click. Everything else — above all the stream of `Moved`
/// (and `Drag`) events that any-motion tracking reports — is ignored, and the
/// event loop skips the repaint for it.
pub(crate) const fn mouse_event_is_actionable(kind: MouseEventKind) -> bool {
    matches!(kind, MouseEventKind::ScrollDown | MouseEventKind::ScrollUp | MouseEventKind::Down(MouseButton::Left))
}

/// Return the RHS of a standard constraint in `problem`, or `None` if the
/// constraint is missing or is an SOS constraint.
pub(crate) fn baseline_constraint_rhs(problem: &LpProblem, name: &str) -> Option<f64> {
    let id = problem.name_id(name)?;
    match problem.constraints.get(&id)? {
        lp_parser_rs::model::Constraint::Standard { rhs, .. }
        | lp_parser_rs::model::Constraint::Indicator { rhs, .. }
        | lp_parser_rs::model::Constraint::Quadratic { rhs, .. } => Some(*rhs),
        lp_parser_rs::model::Constraint::SOS { .. } | lp_parser_rs::model::Constraint::General { .. } => None,
    }
}

/// Build the IIS pane for `problem`; runs on the analysis worker thread.
fn iis_pane(problem: &LpProblem) -> Result<crate::state::ScrollPane, String> {
    let report = crate::highs_query::iis(problem)?;
    Ok(crate::state::ScrollPane {
        lines: crate::widgets::highs_query::iis_lines(&report),
        scroll: 0,
        export: Some(("iis.txt", crate::widgets::highs_query::iis_export(&report))),
    })
}

#[cfg(feature = "editor")]
impl App {
    /// Open the source of file 1 (`second` = false) or file 2 in the editor,
    /// at the selected entry. In inspect mode there is only the one file.
    pub(crate) fn open_source(&mut self, second: bool) {
        let (path, text) =
            if second && self.mode == AppMode::Diff { (&self.file2_path, &self.raw_text2) } else { (&self.file1_path, &self.raw_text1) };
        let is_lp = !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mps"));
        let selected = self.selected_entry_name().map(str::to_owned);
        let mut editor = crate::editor::Editor::open(path, text, is_lp);
        if let Some(name) = selected {
            editor.goto_name(&name);
        }
        self.editor = Some(Box::new(editor));
    }

    fn handle_editor_key(&mut self, key: KeyEvent) {
        use crate::editor::Outcome;
        let Some(editor) = &mut self.editor else { return };
        let height = editor.height;
        let outcome = editor.handle_key(key, height);
        let saved = std::mem::take(&mut editor.saved);
        if saved {
            self.reload_after_save();
        }
        match outcome {
            Outcome::Stay => {}
            Outcome::Close => self.editor = None,
            Outcome::SelectEntry(name) => {
                self.editor = None;
                let found = [Section::Constraints, Section::Objectives, Section::Variables]
                    .into_iter()
                    .find_map(|section| self.entry_index_by_name(section, &name).map(|index| (section, index)));
                match found {
                    Some((section, index)) => self.jump_to_entry(section, index),
                    None => self.flash_warn(format!("`{name}` is not an entry in the parsed model")),
                }
            }
        }
    }

    /// Re-parse the files after the editor wrote one, so the parsed views match
    /// the disk. The parse and the report build run on the reload worker; the
    /// result is installed from the event loop's tick.
    fn reload_after_save(&mut self) {
        self.spawn_reload();
        self.watch.after_save = true;
        // The save is the change that triggered this reload: do not reload for it a second time.
        if self.watch.enabled {
            self.enable_watch();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_if_clone_modify_leaves_baseline_untouched() {
        let baseline = Arc::new(LpProblem::parse("min\nobj: x\nst\nc1: x >= 2\nend").expect("tiny LP must parse"));
        assert_eq!(baseline_constraint_rhs(&baseline, "c1"), Some(2.0));
        assert_eq!(baseline_constraint_rhs(&baseline, "missing"), None);

        let mut modified = (*baseline).clone();
        modified.update_constraint_rhs("c1", 5.0).expect("rhs update must succeed");
        assert_eq!(baseline_constraint_rhs(&modified, "c1"), Some(5.0), "modified copy must carry the new rhs");
        assert_eq!(baseline_constraint_rhs(&baseline, "c1"), Some(2.0), "baseline must be untouched by the what-if edit");
    }

    /// A click on an Overview row (Summary and Numerics) opens that section.
    #[test]
    fn clicking_an_overview_row_opens_its_section() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        assert_eq!(app.active_section, Section::Summary, "fixture: starts on Summary");
        app.layout.name_list = ratatui::layout::Rect::new(0, 1, 20, 20);
        let click = |row| MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: 4, row, modifiers: KeyModifiers::NONE };
        app.handle_mouse(click(3));
        assert_eq!(app.active_section, Section::Constraints, "the second row is Constraints");
        assert!(app.selected_entry_index().is_some(), "and lands on its first entry");
    }

    #[test]
    fn only_the_wheel_and_a_left_click_are_actionable() {
        assert!(mouse_event_is_actionable(MouseEventKind::ScrollDown));
        assert!(mouse_event_is_actionable(MouseEventKind::ScrollUp));
        assert!(mouse_event_is_actionable(MouseEventKind::Down(MouseButton::Left)));
        assert!(!mouse_event_is_actionable(MouseEventKind::Moved), "motion must not trigger a repaint");
        assert!(!mouse_event_is_actionable(MouseEventKind::Drag(MouseButton::Left)));
        assert!(!mouse_event_is_actionable(MouseEventKind::Up(MouseButton::Left)));
    }

    /// Regression: a click on the name list's bottom border selected the row
    /// just below the visible window.
    #[test]
    fn clicking_the_name_list_border_selects_nothing() {
        let rows: Vec<String> = (0..60).map(|i| format!("c{i:02}: x + y >= {i}")).collect();
        let mut app = crate::snapshot_tests::inspect_app_from(&format!("min\nobj: x + y\nst\n{}\nend\n", rows.join("\n")));
        app.set_section(Section::Constraints);
        // Ten rows tall: a top border, eight list rows (1..=8), a bottom border.
        app.layout.name_list = ratatui::layout::Rect::new(0, 0, 20, 10);
        app.active_name_list_state_mut().select(Some(0));
        let click = |row| MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: 4, row, modifiers: KeyModifiers::NONE };

        app.handle_mouse(click(9));
        assert_eq!(app.active_name_list_state_mut().selected(), Some(0), "the bottom border selects nothing");
        app.handle_mouse(click(0));
        assert_eq!(app.active_name_list_state_mut().selected(), Some(0), "nor does the top border");
        app.handle_mouse(click(8));
        assert_eq!(app.active_name_list_state_mut().selected(), Some(7), "the last visible row is still clickable");
    }

    /// `Esc` interrupts a running solve; `q` asks first; and no new solve can
    /// start while the cancelled one's worker is still winding down.
    #[test]
    fn a_running_solve_can_be_cancelled_and_quit_is_confirmed() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        let worker = app.solver.arm_cancel();
        app.solver.state = SolveState::Running { file: "model.lp".to_owned(), started: Instant::now() };

        app.handle_key(KeyEvent::from(KeyCode::Char('q')));
        assert!(app.solver.confirm_quit && !app.should_quit, "q asks before quitting a running solve");
        app.handle_key(KeyEvent::from(KeyCode::Char('n')));
        assert!(!app.solver.confirm_quit && !app.should_quit, "anything but y keeps solving");

        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(matches!(app.solver.state, SolveState::Idle), "Esc closes the overlay");
        assert!(worker.load(std::sync::atomic::Ordering::Relaxed), "Esc interrupts HiGHS");

        // The worker still holds its clone: a new solve must wait for it.
        app.handle_key(KeyEvent::from(KeyCode::Char('S')));
        assert!(matches!(app.solver.state, SolveState::Idle), "no second solve while the first is stopping");
        drop(worker);
        assert!(!app.solver.solve_in_flight(), "the worker's exit frees the solver");

        app.solver.arm_cancel();
        app.solver.state = SolveState::Running { file: "model.lp".to_owned(), started: Instant::now() };
        app.handle_key(KeyEvent::from(KeyCode::Char('q')));
        app.handle_key(KeyEvent::from(KeyCode::Char('y')));
        assert!(app.should_quit, "y confirms the quit");
    }

    /// Regression: a diagnosis was invisible to the in-flight check, so a
    /// discarded one kept running uncancelled while a new solve or a second
    /// diagnosis started alongside it.
    #[test]
    fn a_discarded_diagnosis_is_cancelled_and_blocks_new_solves_until_it_stops() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        let worker = app.solver.arm_diagnosis();
        app.solver.diagnosis = DiagnosisState::Running { file: "model.lp".to_owned(), started: Instant::now() };

        app.solver.reset_diagnosis();
        assert!(worker.load(std::sync::atomic::Ordering::Relaxed), "discarding the diagnosis interrupts HiGHS");
        assert!(app.solver.diagnosis_in_flight(), "its worker is still winding down");

        app.handle_key(KeyEvent::from(KeyCode::Char('S')));
        assert!(matches!(app.solver.state, SolveState::Idle), "no solve starts while the diagnosis is stopping");
        assert!(app.refuse_while_solving(), "and no second diagnosis either");

        drop(worker);
        assert!(!app.solver.diagnosis_in_flight(), "the worker's exit frees the solver");
        assert!(!app.refuse_while_solving());
    }

    /// A comparison whose second side is infeasible, as the solve overlay holds it.
    fn app_with_side2_infeasible() -> App {
        let mut app = crate::snapshot_tests::diff_app_from(crate::snapshot_tests::BASE_LP, crate::snapshot_tests::INFEASIBLE_LP);
        let result1 = crate::solver::solve_problem(&app.problem1).expect("base solves");
        let result2 = crate::solver::solve_problem(&app.problem2).expect("infeasible model still solves");
        assert!(crate::solver::status_is_infeasible(&result2.status), "fixture must be infeasible");
        let diff = crate::solver::diff_results("a.lp".to_owned(), "b.lp".to_owned(), result1, result2, 0.0);
        app.solver.state = SolveState::DoneBoth(Box::new(diff));
        app
    }

    /// Regression: `I` in the solve overlay always analysed file 1, even when
    /// the infeasible model on screen was file 2 or a what-if side.
    #[test]
    fn iis_from_the_solve_overlay_analyses_the_side_on_screen() {
        let mut app = app_with_side2_infeasible();
        let problem = app.solve_view_problem().expect("a completed comparison names a side");
        assert!(Arc::ptr_eq(&problem, &app.problem2), "the infeasible side 2 must be analysed");

        let what_if = Arc::new((*app.problem2).clone());
        app.solver.what_if_problem = Some(Arc::clone(&what_if));
        let problem = app.solve_view_problem().expect("a completed comparison names a side");
        assert!(Arc::ptr_eq(&problem, &what_if), "a what-if side 2 must be analysed, not file 2");

        let result = crate::solver::solve_problem(&app.problem2).expect("solves");
        app.solver.state = SolveState::Done(Box::new(result));
        app.solver.solved_problem = Some(Arc::clone(&app.problem2));
        let problem = app.solve_view_problem().expect("a completed solve names its model");
        assert!(Arc::ptr_eq(&problem, &app.problem2), "a single solve of file 2 must analyse file 2");
    }

    /// Regression: only a few overlays blocked the mouse, so with the solve
    /// overlay or a pane open the wheel and clicks moved the list behind it.
    #[test]
    fn the_mouse_scrolls_an_open_overlay_and_never_the_list_behind() {
        let mut app = app_with_side2_infeasible();
        app.set_section(Section::Constraints);
        app.layout.name_list = ratatui::layout::Rect::new(0, 0, 30, 20);
        let before = app.active_name_list_state_mut().selected();
        let mouse = |kind| MouseEvent { kind, column: 5, row: 3, modifiers: KeyModifiers::NONE };

        app.handle_mouse(mouse(MouseEventKind::ScrollDown));
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left)));
        assert_eq!(app.active_name_list_state_mut().selected(), before, "the list behind the solve overlay must not move");
        let tab = app.solver.view.tab.index();
        assert_eq!(app.solver.view.scroll[tab], MOUSE_SCROLL_LINES, "the wheel scrolls the solve overlay");

        app.solver.close_overlay();
        app.diagnostics = Some(crate::state::ScrollPane { lines: Vec::new(), scroll: 0, export: None });
        app.handle_mouse(mouse(MouseEventKind::ScrollDown));
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left)));
        assert_eq!(app.active_name_list_state_mut().selected(), before, "the list behind a pane must not move");
        assert_eq!(app.diagnostics.as_ref().map(|pane| pane.scroll), Some(MOUSE_SCROLL_LINES), "the wheel scrolls the pane");
    }

    /// Regression: a restored comparison kept whatever view was current, so
    /// its threshold label no longer matched the threshold its rows used.
    #[test]
    fn a_restored_comparison_brings_back_its_threshold() {
        let mut app = app_with_side2_infeasible();
        app.solver.view.cycle_threshold_forward();
        app.recompute_solve_diff();
        let threshold_index = app.solver.view.threshold_index;
        app.solver.key = "pair".to_owned();
        app.solver.close_overlay();

        // Another solve in between starts from the default view.
        app.solver.view = SolveViewState::default();
        assert_ne!(app.solver.view.threshold_index, threshold_index, "fixture: the thresholds must differ");

        assert!(app.restore_cached_solve("pair"), "the comparison must be cached");
        assert_eq!(app.solver.view.threshold_index, threshold_index, "the view must come back with its result");
    }

    /// Regression: `D` joined the newest solve onto file 1's structure even
    /// when that solve was of file 2.
    #[test]
    fn diagnostics_only_use_a_solve_of_the_baseline_model() {
        let mut app = crate::snapshot_tests::diff_app_from(crate::snapshot_tests::BASE_LP, crate::snapshot_tests::INFEASIBLE_LP);
        let result2 = crate::solver::solve_problem(&app.problem2).expect("solves");
        app.solver.state = SolveState::Done(Box::new(result2));
        app.solver.solved_problem = Some(Arc::clone(&app.problem2));
        assert!(app.latest_solve_result().is_none(), "a solve of file 2 must not pair with file 1");

        let result1 = crate::solver::solve_problem(&app.problem1).expect("solves");
        app.solver.state = SolveState::Done(Box::new(result1));
        app.solver.solved_problem = Some(Arc::clone(&app.problem1));
        assert!(app.latest_solve_result().is_some(), "a solve of file 1 pairs with file 1");

        // Filed in the cache, the file 1 solve is still found behind a newer file 2 one.
        app.solver.key = "a.lp".to_owned();
        app.solver.close_overlay();
        let result2 = crate::solver::solve_problem(&app.problem2).expect("solves");
        app.solver.state = SolveState::Done(Box::new(result2));
        app.solver.solved_problem = Some(Arc::clone(&app.problem2));
        app.solver.key = "b.lp".to_owned();
        app.solver.close_overlay();
        let found = app.latest_solve_result().expect("the cached file 1 solve must be found");
        assert_eq!(found.status, "Optimal", "the found solve is file 1's, not infeasible file 2's");
    }

    /// A finished analysis pane must scroll and close like the other read-only
    /// panes. Built directly rather than by pressing `B`, which would solve.
    #[test]
    fn the_analysis_pane_scrolls_and_closes() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::REDUCIBLE_LP);
        app.layout.detail_height = 10;
        app.analysis = AnalysisState::Done {
            label: "Solve profile",
            pane: crate::state::ScrollPane {
                lines: (0..100).map(|i| ratatui::text::Line::from(format!("line {i}"))).collect(),
                scroll: 0,
                export: None,
            },
        };

        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.analysis.pane().expect("still open").scroll, 1, "j scrolls down");
        app.handle_key(KeyEvent::from(KeyCode::Char('k')));
        assert_eq!(app.analysis.pane().expect("still open").scroll, 0, "k scrolls back up");
        app.handle_key(KeyEvent::from(KeyCode::PageDown));
        assert_eq!(app.analysis.pane().expect("still open").scroll, 10, "PageDown moves by a page");

        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(!app.analysis.is_open(), "Esc closes the pane");
    }

    /// A key pressed while the analysis is still running cancels it, rather
    /// than leaving an overlay the user cannot dismiss.
    #[test]
    fn a_running_analysis_can_be_cancelled() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::REDUCIBLE_LP);
        app.analysis = AnalysisState::Running { label: "Solve profile", started: Instant::now(), cancel: Arc::default() };

        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(!app.analysis.is_open(), "Esc cancels a running analysis");
        assert!(app.receive_analysis.is_none(), "cancelling must drop the channel");
    }

    /// Closing the pane tells the worker to stop, so a probe's solves do not
    /// run on to their limits.
    #[test]
    fn closing_a_running_analysis_sets_its_cancel_flag() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::REDUCIBLE_LP);
        let cancel = Arc::new(AtomicBool::new(false));
        app.analysis = AnalysisState::Running { label: "MIP probe", started: Instant::now(), cancel: Arc::clone(&cancel) };

        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed), "the worker is told to stop");
    }

    /// The analysis overlay must take keys ahead of normal mode, or `j` would
    /// move the sidebar selection behind the pane.
    #[test]
    fn the_analysis_pane_takes_keys_ahead_of_normal_mode() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::REDUCIBLE_LP);
        app.set_section(Section::Variables);
        let before = app.active_name_list_state_mut().selected();

        app.analysis = AnalysisState::Done {
            label: "Solve profile",
            pane: crate::state::ScrollPane {
                lines: (0..100).map(|i| ratatui::text::Line::from(format!("line {i}"))).collect(),
                scroll: 0,
                export: None,
            },
        };
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));

        assert_eq!(app.active_name_list_state_mut().selected(), before, "the list behind the pane must not move");
    }

    /// `P` then `l` must reach the log pane, and `Esc` must leave it — the key
    /// routing is the half a snapshot of the pane cannot cover.
    #[test]
    fn l_in_the_picker_opens_the_presolve_log_and_esc_closes_it() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::REDUCIBLE_LP);

        app.handle_key(KeyEvent::from(KeyCode::Char('P')));
        assert!(app.presolve_cursor.is_some(), "P opens the picker");

        app.handle_key(KeyEvent::from(KeyCode::Char('l')));
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while app.pane_job.is_some() {
            assert!(Instant::now() < deadline, "the worker never finished");
            app.poll_solve();
            std::thread::yield_now();
        }
        let pane = app.presolve_log.as_ref().expect("l opens the log pane");
        assert!(!pane.lines.is_empty(), "the pane is built with the run's lines");
        assert!(app.presolve_cursor.is_none(), "the picker closes behind it");
        assert!(app.last_presolve.as_ref().is_some_and(|stats| !stats.log.is_empty()), "the run behind the pane is recorded");

        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(app.presolve_log.is_none(), "Esc closes the log pane");
    }

    fn wait_for_analysis(app: &mut App) {
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        while matches!(app.analysis, AnalysisState::Running { .. }) {
            assert!(Instant::now() < deadline, "the worker never finished");
            app.poll_solve();
            std::thread::yield_now();
        }
    }

    /// `O` probes a MIP at its root and shows what was measured apart from
    /// what is guessed.
    #[test]
    fn o_probes_a_mip_and_labels_the_heuristic_reading() {
        let mut app = crate::snapshot_tests::inspect_app_from(
            "Minimize\n obj: 100 y1 + 100 y2 + x1 + x2\nSubject To\n demand: x1 + x2 >= 50\n link1: x1 - 1000 y1 <= 0\n link2: x2 - 1000 y2 <= 0\nBinary\n y1 y2\nEnd\n",
        );
        app.handle_key(KeyEvent::from(KeyCode::Char('O')));
        wait_for_analysis(&mut app);
        let pane = app.analysis.pane().expect("O opens the probe pane");
        let text: Vec<String> = pane.lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>()).collect();
        assert!(text.iter().any(|l| l.contains("root bound 55")), "{text:?}");
        assert!(text.iter().any(|l| l.contains("Heuristic reading")), "{text:?}");
        assert_eq!(pane.export.as_ref().map(|(name, _)| *name), Some("mip_probe.txt"));
    }

    /// A model with nothing to branch on is refused with a reason, not probed.
    #[test]
    fn o_on_a_pure_lp_says_there_is_no_root_to_probe() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        app.handle_key(KeyEvent::from(KeyCode::Char('O')));
        wait_for_analysis(&mut app);
        assert!(
            matches!(&app.analysis, AnalysisState::Failed { error, .. } if error.contains("no integer or binary columns")),
            "an LP has no root to probe"
        );
    }

    /// `a` is all-or-nothing in one key: everything off if anything is on,
    /// everything on otherwise.
    #[test]
    fn a_toggles_the_whole_rule_set() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::REDUCIBLE_LP);
        app.handle_key(KeyEvent::from(KeyCode::Char('P')));
        assert!(app.presolve_rules.iter().any(|on| *on), "defaults start with rules on");
        app.handle_key(KeyEvent::from(KeyCode::Char('a')));
        assert!(app.presolve_rules.iter().all(|on| !*on), "a with any on turns everything off: {:?}", app.presolve_rules);
        app.handle_key(KeyEvent::from(KeyCode::Char('a')));
        assert!(app.presolve_rules.iter().all(|on| *on), "a with none on turns everything on");
    }

    #[cfg(feature = "editor")]
    #[test]
    fn v_opens_the_source_at_the_selection_and_enter_selects_back() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        app.handle_key(KeyEvent::from(KeyCode::Char('3')));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        let selected = app.selected_entry_name().map(str::to_owned).expect("a constraint is selected");
        app.handle_key(KeyEvent::from(KeyCode::Char('v')));
        let editor = app.editor.as_ref().expect("v opens the editor");
        assert!(editor.lsp, "an .lp file gets language features");
        assert!(editor.doc.text.contains(&selected));
        assert!(editor.doc.text[editor.cursor..].starts_with(&selected), "the cursor starts on the selected entry's label");

        // Keys go to the editor, not the main view: `q` must not quit.
        app.handle_key(KeyEvent::from(KeyCode::Char('q')));
        assert!(!app.should_quit);
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.editor.is_none(), "Enter returns to the parsed view");
        assert_eq!(app.selected_entry_name(), Some(selected.as_str()), "on the entry under the cursor");
    }

    /// An inspect app whose variable list is long enough to page through.
    fn app_with_many_variables() -> App {
        let terms = (0..60).map(|i| format!("v{i}")).collect::<Vec<_>>();
        let source = format!(
            "min\nobj: {}\nst\nc1: {} >= 1\nbounds\n{}\nend\n",
            terms.join(" + "),
            terms.join(" + "),
            terms.iter().map(|v| format!("0 <= {v} <= 5")).collect::<Vec<_>>().join("\n")
        );
        let mut app = crate::snapshot_tests::inspect_app_from(&source);
        app.set_section(Section::Variables);
        app.layout.name_list_height = 12;
        app.layout.detail_height = 12;
        app
    }

    #[test]
    fn page_keys_move_the_focused_list_by_its_visible_height() {
        let mut app = app_with_many_variables();
        assert_eq!(app.focus, Focus::NameList);
        app.handle_key(KeyEvent::from(KeyCode::PageDown));
        assert_eq!(app.active_name_list_state_mut().selected(), Some(10), "12 rows less the border");
        app.handle_key(KeyEvent::from(KeyCode::PageDown));
        assert_eq!(app.active_name_list_state_mut().selected(), Some(20));
        app.handle_key(KeyEvent::from(KeyCode::PageUp));
        assert_eq!(app.active_name_list_state_mut().selected(), Some(10));
    }

    #[test]
    fn left_and_right_move_between_the_panels_like_h_and_l() {
        let mut app = app_with_many_variables();
        app.handle_key(KeyEvent::from(KeyCode::Right));
        assert_eq!(app.focus, Focus::Detail, "Right is l");
        app.handle_key(KeyEvent::from(KeyCode::Left));
        assert_eq!(app.focus, Focus::NameList, "Left is h");
    }

    #[test]
    fn the_wheel_moves_the_list_by_as_many_rows_as_it_scrolls_the_detail() {
        let mut app = app_with_many_variables();
        app.layout.name_list = ratatui::layout::Rect::new(0, 0, 30, 12);
        let mouse = |kind| MouseEvent { kind, column: 5, row: 3, modifiers: KeyModifiers::NONE };
        let before = app.active_name_list_state_mut().selected().unwrap_or(0);
        app.handle_mouse(mouse(MouseEventKind::ScrollDown));
        assert_eq!(app.active_name_list_state_mut().selected(), Some(before + MOUSE_SCROLL_LINES));
        app.handle_mouse(mouse(MouseEventKind::ScrollUp));
        assert_eq!(app.active_name_list_state_mut().selected(), Some(before));
    }

    /// Draw `app` once at 100x30 so the layout rectangles mouse events need are set.
    fn draw_once(app: &mut App) {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).expect("test terminal");
        terminal.draw(|frame| crate::ui::draw(frame, app)).expect("draws");
    }

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column, row, modifiers: KeyModifiers::NONE }
    }

    #[test]
    fn the_wheel_and_clicks_drive_the_search_results() {
        let mut app = app_with_many_variables();
        app.open_search_popup();
        draw_once(&mut app);
        assert!(app.search_popup.results.len() > 6, "the fixture has many entries");
        app.handle_mouse(MouseEvent { kind: MouseEventKind::ScrollDown, column: 20, row: 10, modifiers: KeyModifiers::NONE });
        assert_eq!(app.search_popup.selected, MOUSE_SCROLL_LINES, "the wheel moves the highlight a notch");
        let rows = crate::widgets::search_popup::result_rows(app.layout.screen, false);
        app.handle_mouse(click(rows.x + 2, rows.y + 1));
        assert_eq!(app.search_popup.selected, 1, "a click highlights the row under it");
        assert!(app.search_popup.visible, "a first click only highlights");
        app.handle_mouse(click(rows.x + 2, rows.y + 1));
        assert!(!app.search_popup.visible, "a click on the highlighted row jumps to it");
    }

    #[test]
    fn the_wheel_and_clicks_drive_the_palette() {
        let mut app = app_with_many_variables();
        app.palette.visible = true;
        app.recompute_palette();
        draw_once(&mut app);
        app.handle_mouse(MouseEvent { kind: MouseEventKind::ScrollDown, column: 40, row: 10, modifiers: KeyModifiers::NONE });
        assert_eq!(app.palette.selected, MOUSE_SCROLL_LINES);
        let rows = crate::widgets::palette::list_rows(app.layout.screen);
        app.handle_mouse(click(rows.x + 2, rows.y));
        assert_eq!(app.palette.selected, 0, "a click highlights the row under it");
        assert!(app.palette.visible);
    }

    #[test]
    fn clicking_a_solve_tab_switches_to_it() {
        let mut app = crate::snapshot_tests::solve_comparison_app(SolveTab::Summary);
        draw_once(&mut app);
        let (row, bounds) = app.layout.solve_tabs;
        app.handle_mouse(click(bounds[2].0 + 1, row));
        assert_eq!(app.solver.view.tab, SolveTab::Constraints);
        app.handle_mouse(click(bounds[4].0, row));
        assert_eq!(app.solver.view.tab, SolveTab::Duals);
        app.handle_mouse(click(bounds[4].0, row + 3));
        assert_eq!(app.solver.view.tab, SolveTab::Duals, "a click below the tab bar changes nothing");
    }

    #[test]
    fn esc_in_the_list_clears_a_filter_and_never_parks_focus_on_the_tab_bar() {
        let mut app = crate::snapshot_tests::diff_app_from(crate::snapshot_tests::BASE_LP, crate::snapshot_tests::INFEASIBLE_LP);
        app.set_section(Section::Constraints);
        app.focus = Focus::NameList;
        app.set_filter(DiffFilter::Modified);
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.filter, DiffFilter::All, "Esc clears the filter");
        assert_eq!(app.focus, Focus::NameList);

        let section = app.active_section;
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.focus, Focus::NameList, "with no filter Esc does nothing");
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.active_section, section, "so a following j moves the list, not the section");
    }

    #[test]
    fn esc_in_the_detail_returns_to_the_list() {
        let mut app = app_with_many_variables();
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.focus, Focus::Detail);
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.focus, Focus::NameList);
    }

    #[test]
    fn the_tab_bar_moves_sideways_with_the_arrows_and_down_enters_the_content() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        assert_eq!(app.focus, Focus::SectionSelector, "a fresh app starts on the tab bar");
        assert_eq!(app.active_section, Section::Summary);
        app.handle_key(KeyEvent::from(KeyCode::Right));
        assert_eq!(app.active_section, Section::Variables, "Right is the next tab");
        app.handle_key(KeyEvent::from(KeyCode::Left));
        assert_eq!(app.active_section, Section::Summary, "Left is the previous tab");
        app.handle_key(KeyEvent::from(KeyCode::Char('k')));
        assert_eq!(app.active_section, Section::Summary, "vertical keys do not drive the tab bar");
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.focus, Focus::Detail, "j enters the summary below the tab bar");
        assert_eq!(app.active_section, Section::Summary);
    }

    #[test]
    fn the_wheel_over_the_tab_bar_steps_sections_whatever_has_focus() {
        let mut app = app_with_many_variables();
        app.layout.section_selector = ratatui::layout::Rect::new(0, 0, 80, 1);
        app.focus = Focus::NameList;
        let mouse = |kind| MouseEvent { kind, column: 5, row: 0, modifiers: KeyModifiers::NONE };
        app.handle_mouse(mouse(MouseEventKind::ScrollDown));
        assert_eq!(app.active_section, Section::Constraints);
        app.handle_mouse(mouse(MouseEventKind::ScrollUp));
        assert_eq!(app.active_section, Section::Variables);
    }

    #[cfg(not(feature = "editor"))]
    #[test]
    fn v_without_the_editor_says_so_instead_of_doing_nothing() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        app.handle_key(KeyEvent::from(KeyCode::Char('v')));
        assert!(app.yank.message.contains("--features editor"), "{:?}", app.yank.message);
        assert_eq!(app.yank.level, crate::app::FlashLevel::Warn);
        app.yank.clear();
        app.handle_key(KeyEvent::from(KeyCode::Char('V')));
        assert!(app.yank.message.contains("not built in"));
    }
}
