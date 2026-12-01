//! Full-screen source view for the editor (`--features editor`).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthChar;

use crate::app::App;
use crate::editor::{Editor, Mode, Popup};
use crate::theme::theme;

/// The part of `text` between display columns `skip` and `skip + width`.
fn slice_columns(text: &str, skip: usize, width: usize) -> String {
    let mut column = 0;
    let mut out = String::new();
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if column >= skip && column + w <= skip + width {
            out.push(if ch == '\t' { ' ' } else { ch });
        }
        column += w;
        if column >= skip + width {
            break;
        }
    }
    out
}

/// What a character of an LP source line is, for colouring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Plain,
    Comment,
    /// A section word (`Minimize`, `Subject To`, `Bounds`, `End`, ...).
    Keyword,
    Number,
    /// The name before the colon of a labelled row (`c1:`).
    Label,
}

/// Section words that open a line: a line of just these, or an objective
/// sense opening a line.
const SECTION_WORDS: [&str; 24] = [
    "minimize",
    "minimise",
    "minimum",
    "min",
    "maximize",
    "maximise",
    "maximum",
    "max",
    "subject to",
    "such that",
    "s.t.",
    "st",
    "bounds",
    "bound",
    "binary",
    "binaries",
    "bin",
    "generals",
    "general",
    "integers",
    "semi-continuous",
    "sos",
    "sets",
    "end",
];

/// The class of each character of `source`, an LP line. A lexical reading, so
/// it is cheap, needs no syntax tree, and works while the text is mid-edit.
fn classify_line(source: &str) -> Vec<Class> {
    let chars: Vec<char> = source.chars().collect();
    let mut classes = vec![Class::Plain; chars.len()];
    // A backslash starts a comment that runs to the end of the line.
    let code_end = chars.iter().position(|&c| c == '\\').unwrap_or(chars.len());
    for class in &mut classes[code_end..] {
        *class = Class::Comment;
    }
    let code: String = chars[..code_end].iter().collect();
    let lead = chars[..code_end].iter().take_while(|c| c.is_whitespace()).count();

    // A section word at the start of the line (the longest that fits).
    let lower = code.trim().to_ascii_lowercase();
    let section = SECTION_WORDS
        .iter()
        .filter(|word| lower == **word || lower.starts_with(&format!("{word} ")) || lower.starts_with(&format!("{word}:")))
        .max_by_key(|word| word.len());
    let mut from = lead;
    if let Some(word) = section {
        let end = lead + word.chars().count();
        for class in &mut classes[lead..end.min(code_end)] {
            *class = Class::Keyword;
        }
        from = end;
    }

    // Names, numbers and labels in the rest of the code.
    let word = |c: char| {
        c.is_alphanumeric()
            || matches!(c, '_' | '.' | '[' | ']' | '(' | ')' | '$' | '~' | '&' | '#' | '@' | '\'' | '{' | '}' | '!' | '?' | '|')
    };
    let mut at = from;
    let mut first_run = section.is_none();
    while at < code_end {
        if !word(chars[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < code_end && word(chars[at]) {
            at += 1;
        }
        let run: String = chars[start..at].iter().collect();
        let numeric = run.starts_with(|c: char| c.is_ascii_digit() || c == '.') && run.parse::<f64>().is_ok();
        // An exponent's sign is part of the number: `1e-5`.
        let (end, numeric) = if !numeric
            && run.ends_with(['e', 'E'])
            && run[..run.len() - 1].parse::<f64>().is_ok()
            && matches!(chars.get(at), Some('+' | '-'))
            && chars.get(at + 1).is_some_and(char::is_ascii_digit)
        {
            let mut end = at + 1;
            while chars.get(end).is_some_and(char::is_ascii_digit) && end < code_end {
                end += 1;
            }
            (end, true)
        } else {
            (at, numeric)
        };
        if numeric {
            for class in &mut classes[start..end] {
                *class = Class::Number;
            }
            at = end;
        } else if first_run && chars.get(at) == Some(&':') {
            for class in &mut classes[start..at] {
                *class = Class::Label;
            }
        }
        first_run = false;
    }
    classes
}

/// The visible part of an LP source line, coloured by [`classify_line`].
fn highlighted_columns(source: &str, skip: usize, width: usize) -> Vec<Span<'static>> {
    let t = theme();
    let style_of = |class: Class| match class {
        Class::Plain => Style::default().fg(t.text),
        Class::Comment => Style::default().fg(t.muted),
        Class::Keyword => Style::default().fg(t.heading).add_modifier(Modifier::BOLD),
        Class::Number => Style::default().fg(t.info),
        Class::Label => Style::default().fg(t.accent),
    };
    let classes = classify_line(source);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut column = 0;
    for (ch, class) in source.chars().zip(classes) {
        let w = ch.width().unwrap_or(0);
        if column >= skip && column + w <= skip + width {
            let shown = if ch == '\t' { ' ' } else { ch };
            let style = style_of(class);
            match spans.last_mut() {
                Some(last) if last.style == style => last.content.to_mut().push(shown),
                _ => spans.push(Span::styled(shown.to_string(), style)),
            }
        }
        column += w;
        if column >= skip + width {
            break;
        }
    }
    spans
}

pub fn draw_source(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(editor) = app.editor.as_deref_mut() else { return };
    if area.width < 10 || area.height < 3 {
        return;
    }
    let t = theme();
    frame.render_widget(Clear, area);
    let rows = usize::from(area.height) - 1;
    editor.height = rows;
    editor.scroll_to_cursor(rows);

    let gutter = editor.line_count().to_string().len() + 2;
    let text_width = usize::from(area.width).saturating_sub(gutter + 1).max(1);
    let cursor_column = editor.cursor_column();
    let hscroll = (cursor_column + 1).saturating_sub(text_width);
    let cursor_line = editor.cursor_line();

    let mut lines = Vec::with_capacity(rows);
    for row in 0..rows {
        let line = editor.top + row;
        if line >= editor.line_count() {
            lines.push(Line::from(Span::styled("~", Style::default().fg(t.faint))));
            continue;
        }
        let marker = match editor.line_severity(line) {
            Some(severity) if severity == ls_types::DiagnosticSeverity::ERROR => {
                Span::styled("E", Style::default().fg(t.removed).add_modifier(Modifier::BOLD))
            }
            Some(severity) if severity == ls_types::DiagnosticSeverity::WARNING => {
                Span::styled("W", Style::default().fg(t.modified).add_modifier(Modifier::BOLD))
            }
            Some(_) => Span::styled("i", Style::default().fg(t.info)),
            None => Span::raw(" "),
        };
        let number = Span::styled(
            format!("{:>width$} ", line + 1, width = gutter - 1),
            Style::default().fg(if line == cursor_line { t.text } else { t.muted }),
        );
        let source = editor.line_text(line);
        let mut spans = vec![marker, number];
        if editor.mps {
            let style = if source.trim_start().starts_with('*') { Style::default().fg(t.muted) } else { Style::default().fg(t.text) };
            spans.push(Span::styled(slice_columns(source, hscroll, text_width), style));
        } else {
            spans.extend(highlighted_columns(source, hscroll, text_width));
        }
        if line == cursor_line {
            // The cursor line is tinted behind whatever the colouring says.
            for span in &mut spans[2..] {
                span.style = span.style.bg(t.selection_bg_dim);
            }
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), Rect { height: area.height - 1, ..area });

    draw_status(frame, Rect { y: area.y + area.height - 1, height: 1, ..area }, editor);

    if editor.popup.is_some() {
        draw_popup(frame, area, editor);
    } else if matches!(editor.mode, Mode::Normal | Mode::Insert) {
        #[expect(clippy::cast_possible_truncation)] // both are bounded by the terminal size
        let (x, y) = (area.x + (gutter + cursor_column - hscroll) as u16, area.y + (cursor_line - editor.top) as u16);
        frame.set_cursor_position((x, y));
    }
}

fn draw_status(frame: &mut Frame, area: Rect, editor: &Editor) {
    let t = theme();
    let line = match editor.mode {
        Mode::Command => Line::from(format!(":{}", editor.prompt)),
        Mode::Search => Line::from(format!("/{}", editor.prompt)),
        Mode::Normal | Mode::Insert => {
            let mode = if editor.mode == Mode::Insert { " INSERT " } else { " NORMAL " };
            let name = editor.path.file_name().map_or_else(|| editor.path.display().to_string(), |n| n.to_string_lossy().into_owned());
            let mut spans = vec![
                Span::styled(mode, Style::default().fg(t.selection_fg).bg(t.selection_bg).add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {name}{}", if editor.dirty { " [+]" } else { "" }), Style::default().fg(t.text)),
            ];
            let diagnostics = editor.diagnostics.len();
            if diagnostics > 0 {
                spans.push(Span::styled(format!("  {diagnostics} diagnostics"), Style::default().fg(t.modified)));
            }
            if editor.mps {
                spans.push(Span::styled("  MPS: names only", Style::default().fg(t.muted)));
            } else if !editor.lsp {
                spans.push(Span::styled("  plain text", Style::default().fg(t.muted)));
            }
            match &editor.message {
                Some(message) => spans.push(Span::styled(format!("  {message}"), Style::default().fg(t.info))),
                None => spans.push(Span::styled(
                    "  gd gr K ]d [d  :w :q :format :rename :actions  Enter:select entry  Esc:close",
                    Style::default().fg(t.muted),
                )),
            }
            let position = format!(" {}:{} ", editor.cursor_line() + 1, editor.cursor_column() + 1);
            let used: usize = spans.iter().map(Span::width).sum();
            let pad = usize::from(area.width).saturating_sub(used + position.len());
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(Span::styled(position, Style::default().fg(t.muted)));
            Line::from(spans)
        }
    };
    frame.render_widget(Paragraph::new(line), area);
    if matches!(editor.mode, Mode::Command | Mode::Search) {
        #[expect(clippy::cast_possible_truncation)] // a prompt line is far below u16::MAX
        frame.set_cursor_position((area.x + 1 + unicode_width::UnicodeWidthStr::width(editor.prompt.as_str()) as u16, area.y));
    }
}

fn draw_popup(frame: &mut Frame, area: Rect, editor: &Editor) {
    let Some(Popup { title, lines, selected, targets, edits }) = &editor.popup else { return };
    let t = theme();
    let is_list = !targets.is_empty() || !edits.is_empty();
    let width = (lines.iter().map(|l| unicode_width::UnicodeWidthStr::width(l.as_str())).max().unwrap_or(10) + 4)
        .clamp(24, usize::from(area.width));
    let height = (lines.len() + 2).clamp(3, usize::from(area.height).saturating_sub(2).max(3));
    #[expect(clippy::cast_possible_truncation)] // clamped to the terminal size above
    let popup = crate::widgets::centred_rect(area, width as u16, height as u16);
    frame.render_widget(Clear, popup);
    let block = crate::widgets::panel_block(Style::default().fg(t.heading).add_modifier(Modifier::BOLD))
        .title(Span::styled(format!(" {title} "), Style::default().fg(t.heading).add_modifier(Modifier::BOLD)));
    let inner_height = height.saturating_sub(2);
    let first = if is_list { selected.saturating_sub(inner_height.saturating_sub(1)) } else { 0 };
    let body: Vec<Line> = lines
        .iter()
        .enumerate()
        .skip(first)
        .take(inner_height)
        .map(|(index, text)| {
            let style = if is_list && index == *selected { crate::widgets::selection_style(true) } else { Style::default().fg(t.text) };
            Line::from(Span::styled(text.clone(), style))
        })
        .collect();
    frame.render_widget(Paragraph::new(body).block(block), popup);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of each run of `source` with class `class`.
    fn runs(source: &str, class: Class) -> Vec<String> {
        let classes = classify_line(source);
        let mut out = Vec::new();
        let mut current = String::new();
        for (ch, c) in source.chars().zip(classes) {
            if c == class {
                current.push(ch);
            } else if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
        out
    }

    #[test]
    fn section_words_numbers_labels_and_comments_are_told_apart() {
        assert_eq!(runs("Subject To", Class::Keyword), ["Subject To"]);
        assert_eq!(runs("Minimize", Class::Keyword), ["Minimize"]);
        assert_eq!(runs("End", Class::Keyword), ["End"]);
        assert_eq!(runs(" c1: 3 x1 + 2.5 y >= 1e-3 \\ note 7", Class::Label), ["c1"]);
        assert_eq!(runs(" c1: 3 x1 + 2.5 y >= 1e-3 \\ note 7", Class::Number), ["3", "2.5", "1e-3"]);
        assert_eq!(runs(" c1: 3 x1 + 2.5 y >= 1e-3 \\ note 7", Class::Comment), ["\\ note 7"]);
        assert_eq!(runs("max: 3 x", Class::Keyword), ["max"], "a sense opening an objective line");
    }

    #[test]
    fn digits_inside_a_name_are_not_numbers_and_a_name_is_not_a_keyword() {
        assert_eq!(runs("x12 + y_3", Class::Number), Vec::<String>::new());
        assert_eq!(runs("minimal_cost: x >= 2", Class::Keyword), Vec::<String>::new(), "only a whole section word counts");
    }

    #[test]
    fn columns_keep_every_character_and_the_colours() {
        let spans = highlighted_columns("c1: 3 x >= 4", 0, 40);
        let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, "c1: 3 x >= 4");
        let slice: String = highlighted_columns("c1: 3 x >= 4", 4, 3).iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(slice, "3 x", "a horizontal scroll slices by display column");
    }
}
