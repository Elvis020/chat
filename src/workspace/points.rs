//! Small, byte-indexed Markdown point edits for the composer.
//!
//! Every command produces one contiguous replacement. This makes it safe to
//! apply to a rope-backed input without re-scanning after intermediate edits.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    SmartNewline,
    NumberLines,
    MoveUp,
    MoveDown,
    Indent,
    Outdent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub replacement: String,
    /// Absolute UTF-8 byte offset in the text after this replacement.
    pub caret: usize,
}

#[derive(Clone, Copy)]
struct Line {
    start: usize,
    end: usize,
    next: usize,
    fenced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkerKind {
    Ordered,
    Bullet,
}

#[derive(Clone, Copy)]
struct Marker {
    indent: usize,
    prefix_end: usize,
    kind: MarkerKind,
    number: Option<usize>,
    delimiter: u8,
}

/// Plans one Markdown list edit. `selection` is an ordered UTF-8 byte range.
/// Invalid offsets and commands that do not apply return `None`.
pub fn edit(text: &str, selection: Range<usize>, command: Command) -> Option<Edit> {
    if selection.start > selection.end
        || selection.end > text.len()
        || !text.is_char_boundary(selection.start)
        || !text.is_char_boundary(selection.end)
    {
        return None;
    }

    let lines = lines(text);
    match command {
        Command::SmartNewline => smart_newline(text, selection, &lines),
        Command::NumberLines => number_lines(text, selection, &lines),
        Command::MoveUp => move_point(text, selection.start, &lines, true),
        Command::MoveDown => move_point(text, selection.start, &lines, false),
        Command::Indent => indent_lines(text, selection, &lines, true),
        Command::Outdent => indent_lines(text, selection, &lines, false),
    }
}

fn lines(text: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut active_fence = None;

    while start < text.len() {
        let next = text[start..]
            .find('\n')
            .map_or(text.len(), |offset| start + offset + 1);
        let end = if next > start && text.as_bytes()[next - 1] == b'\n' {
            let end = next - 1;
            if end > start && text.as_bytes()[end - 1] == b'\r' {
                end - 1
            } else {
                end
            }
        } else {
            next
        };
        let source = &text[start..end];
        let delimiter = fence_delimiter(source);
        let was_fenced = active_fence.is_some();
        let is_fence = match (active_fence, delimiter) {
            (Some((character, length)), Some((found, found_length))) => {
                character == found && found_length >= length
            }
            (None, Some(_)) => true,
            _ => false,
        };
        out.push(Line {
            start,
            end,
            next,
            fenced: was_fenced || is_fence,
        });
        if let Some(delimiter) = delimiter {
            if active_fence.is_some() && is_fence {
                active_fence = None;
            } else if active_fence.is_none() {
                active_fence = Some(delimiter);
            }
        }
        start = next;
    }

    if text.ends_with('\n') {
        out.push(Line {
            start: text.len(),
            end: text.len(),
            next: text.len(),
            fenced: active_fence.is_some(),
        });
    }

    if out.is_empty() {
        out.push(Line {
            start: 0,
            end: 0,
            next: 0,
            fenced: false,
        });
    }
    out
}

fn fence_delimiter(line: &str) -> Option<(u8, usize)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let character = *rest.as_bytes().first()?;
    if character != b'`' && character != b'~' {
        return None;
    }
    let length = rest.bytes().take_while(|byte| *byte == character).count();
    (length >= 3).then_some((character, length))
}

fn line_at(lines: &[Line], position: usize) -> usize {
    lines
        .iter()
        .position(|line| position < line.next || (line.next == position && line.next == line.end))
        .unwrap_or(lines.len() - 1)
}

fn marker(line: &str) -> Option<Marker> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[indent..];
    let bytes = rest.as_bytes();

    if matches!(bytes.first(), Some(b'-' | b'*' | b'+'))
        && bytes.get(1).is_some_and(u8::is_ascii_whitespace)
    {
        let mut prefix_end = indent + 2;
        while line
            .as_bytes()
            .get(prefix_end)
            .is_some_and(u8::is_ascii_whitespace)
        {
            prefix_end += 1;
        }
        return Some(Marker {
            indent,
            prefix_end,
            kind: MarkerKind::Bullet,
            number: None,
            delimiter: b'-',
        });
    }

    let digits = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if !(1..=9).contains(&digits) || !matches!(bytes.get(digits), Some(b'.' | b')')) {
        return None;
    }
    if !bytes.get(digits + 1).is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    let mut prefix_end = indent + digits + 2;
    while line
        .as_bytes()
        .get(prefix_end)
        .is_some_and(u8::is_ascii_whitespace)
    {
        prefix_end += 1;
    }
    Some(Marker {
        indent,
        prefix_end,
        kind: MarkerKind::Ordered,
        number: rest[..digits].parse().ok(),
        delimiter: bytes[digits],
    })
}

fn smart_newline(text: &str, selection: Range<usize>, lines: &[Line]) -> Option<Edit> {
    let index = line_at(lines, selection.start);
    let line = lines[index];
    let source = &text[line.start..line.end];
    let newline = preferred_newline(text, lines, index);
    let replacement = if line.fenced {
        format!(
            "{newline}{}",
            &source[..source.len() - source.trim_start_matches([' ', '\t']).len()]
        )
    } else if let Some(marker) = marker(source) {
        let task = task_marker(&source[marker.prefix_end..]);
        if task.is_some_and(|length| source[marker.prefix_end + length..].trim().is_empty())
            || (task.is_none() && source[marker.prefix_end..].trim().is_empty())
        {
            return Some(Edit {
                range: line.start..line.end,
                replacement: String::new(),
                caret: line.start,
            });
        }
        let prefix = &source[..marker.prefix_end];
        match marker.kind {
            MarkerKind::Bullet => match task {
                Some(_) => format!("{newline}{}[ ] ", prefix),
                None => format!("{newline}{prefix}"),
            },
            MarkerKind::Ordered => {
                let inserted = format!(
                    "{newline}{}{}{} ",
                    &source[..marker.indent],
                    marker.number?.checked_add(1)?,
                    marker.delimiter as char
                );
                let end = ordered_tail_end(text, lines, index, marker).max(selection.end);
                let raw = format!("{inserted}{}", &text[selection.end..end]);
                let (replacement, caret) = renumber(
                    &raw,
                    marker.indent,
                    marker.number?.checked_add(1)?,
                    inserted.len(),
                );
                return Some(Edit {
                    range: selection.start..end,
                    replacement,
                    caret: selection.start + caret,
                });
            }
        }
    } else {
        newline.to_string()
    };

    Some(Edit {
        range: selection.clone(),
        caret: selection.start + replacement.len(),
        replacement,
    })
}

fn preferred_newline<'a>(text: &'a str, lines: &[Line], index: usize) -> &'a str {
    for line in [Some(index), index.checked_sub(1)].into_iter().flatten() {
        if lines[line].next > lines[line].end {
            return &text[lines[line].end..lines[line].next];
        }
    }
    "\n"
}

fn ordered_tail_end(text: &str, lines: &[Line], start: usize, point: Marker) -> usize {
    let mut boundary = block_end(text, lines, start, point);
    while boundary < text.len() {
        let index = line_at(lines, boundary);
        let Some(marker) = marker(&text[lines[index].start..lines[index].end]) else {
            break;
        };
        if marker.kind != MarkerKind::Ordered || marker.indent != point.indent {
            break;
        }
        boundary = block_end(text, lines, index, point);
    }
    block_content_end(text, lines, boundary)
}

fn number_lines(text: &str, selection: Range<usize>, lines: &[Line]) -> Option<Edit> {
    let first = line_at(lines, selection.start);
    let last_position = if selection.is_empty() {
        selection.start
    } else {
        selection.end - 1
    };
    let last = line_at(lines, last_position);
    let range = lines[first].start..lines[last].end;
    let mut replacement = String::new();
    let mut number = 1;

    for (offset, line) in lines[first..=last].iter().enumerate() {
        if offset != 0 {
            replacement.push_str(&text[lines[first + offset - 1].end..line.start]);
        }
        let source = &text[line.start..line.end];
        let converted = if !line.fenced && !source.trim().is_empty() {
            let (indent, content) = match marker(source) {
                Some(marker) => (&source[..marker.indent], &source[marker.prefix_end..]),
                None => (
                    &source[..source.len() - source.trim_start_matches([' ', '\t']).len()],
                    source.trim_start_matches([' ', '\t']),
                ),
            };
            let result = format!("{indent}{number}. {content}");
            number += 1;
            result
        } else {
            source.to_string()
        };
        replacement.push_str(&converted);
    }

    if replacement == text[range.clone()] {
        return None;
    }
    // Prefix conversion changes source offsets. The replacement endpoint is a
    // guaranteed UTF-8 boundary in the post-edit text.
    let caret = range.start + replacement.len();
    Some(Edit {
        range,
        replacement,
        caret,
    })
}

fn indent_lines(text: &str, selection: Range<usize>, lines: &[Line], indent: bool) -> Option<Edit> {
    let first = line_at(lines, selection.start);
    let last_position = if selection.is_empty() {
        selection.start
    } else {
        selection.end - 1
    };
    let last = line_at(lines, last_position);
    let has_list_line = lines[first..=last]
        .iter()
        .any(|line| !line.fenced && marker(&text[line.start..line.end]).is_some());
    if !has_list_line {
        return None;
    }

    let range = lines[first].start..lines[last].end;
    let mut replacement = String::new();
    let mut delta_to_caret: isize = 0;

    for (offset, line) in lines[first..=last].iter().enumerate() {
        if offset != 0 {
            replacement.push_str(&text[lines[first + offset - 1].end..line.start]);
        }
        let source = &text[line.start..line.end];
        if line.fenced || marker(source).is_none() {
            replacement.push_str(source);
            continue;
        }
        if indent {
            replacement.push_str("  ");
            replacement.push_str(source);
            if selection.end >= line.start {
                delta_to_caret += 2;
            }
        } else {
            let removed = if source.starts_with('\t') {
                1
            } else {
                source.bytes().take(2).take_while(|&b| b == b' ').count()
            };
            replacement.push_str(&source[removed..]);
            if selection.end > line.start {
                delta_to_caret -= (removed as isize).min((selection.end - line.start) as isize);
            }
        }
    }

    if replacement == text[range.clone()] {
        return None;
    }
    let max_caret = range.start + replacement.len();
    let caret = ((selection.end as isize) + delta_to_caret)
        .max(range.start as isize) as usize;
    Some(Edit {
        range,
        replacement,
        caret: caret.min(max_caret),
    })
}

fn task_marker(content: &str) -> Option<usize> {
    let bytes = content.as_bytes();
    (bytes.len() >= 3
        && bytes[0] == b'['
        && bytes[2] == b']'
        && matches!(bytes[1], b' ' | b'x' | b'X')
        && bytes.get(3).is_none_or(u8::is_ascii_whitespace))
    .then_some(if bytes.get(3).is_some() { 4 } else { 3 })
}

fn move_point(text: &str, position: usize, lines: &[Line], up: bool) -> Option<Edit> {
    let current_line = line_at(lines, position);
    let (current, current_marker) = point_owner(text, lines, current_line)?;
    let sibling = if up {
        previous_sibling(text, lines, current, current_marker)?
    } else {
        next_sibling(text, lines, current, current_marker)?
    };
    let current_end =
        block_content_end(text, lines, block_end(text, lines, current, current_marker));
    let sibling_end =
        block_content_end(text, lines, block_end(text, lines, sibling, current_marker));
    let (range, replacement, caret) = if up {
        let sibling_end = block_content_end(text, lines, lines[current].start);
        let before = &text[lines[sibling].start..sibling_end];
        let gap = &text[sibling_end..lines[current].start];
        let point = &text[lines[current].start..current_end];
        (
            lines[sibling].start..current_end,
            format!("{point}{gap}{before}"),
            lines[sibling].start + (position - lines[current].start),
        )
    } else {
        let point = &text[lines[current].start..current_end];
        let gap = &text[current_end..lines[sibling].start];
        let after = &text[lines[sibling].start..sibling_end];
        (
            lines[current].start..sibling_end,
            format!("{after}{gap}{point}"),
            lines[current].start + after.len() + gap.len() + (position - lines[current].start),
        )
    };
    let (replacement, caret) = if current_marker.kind == MarkerKind::Ordered {
        let first = if up { sibling } else { current };
        let first_number = marker(&text[lines[first].start..lines[first].end])?.number?;
        renumber(
            &replacement,
            current_marker.indent,
            first_number,
            caret - range.start,
        )
    } else {
        (replacement, caret - range.start)
    };
    let caret = range.start + caret;
    Some(Edit {
        range,
        replacement,
        caret,
    })
}

fn point_owner(text: &str, lines: &[Line], line: usize) -> Option<(usize, Marker)> {
    if !lines[line].fenced
        && let Some(marker) = marker(&text[lines[line].start..lines[line].end])
    {
        return Some((line, marker));
    }
    for owner in (0..line).rev() {
        if lines[owner].fenced {
            continue;
        }
        let Some(marker) = marker(&text[lines[owner].start..lines[owner].end]) else {
            continue;
        };
        if block_end(text, lines, owner, marker) > lines[line].start {
            return Some((owner, marker));
        }
    }
    None
}

fn previous_sibling(text: &str, lines: &[Line], current: usize, point: Marker) -> Option<usize> {
    for index in (0..current).rev() {
        if lines[index].fenced {
            continue;
        }
        let Some(candidate) = marker(&text[lines[index].start..lines[index].end]) else {
            if !text[lines[index].start..lines[index].end].trim().is_empty()
                && leading_indent(&text[lines[index].start..lines[index].end]) <= point.indent
            {
                return None;
            }
            continue;
        };
        if candidate.indent < point.indent {
            return None;
        }
        if candidate.indent == point.indent {
            return (candidate.kind == point.kind).then_some(index);
        }
    }
    None
}

fn next_sibling(text: &str, lines: &[Line], current: usize, point: Marker) -> Option<usize> {
    for index in current + 1..lines.len() {
        if lines[index].fenced {
            continue;
        }
        let Some(candidate) = marker(&text[lines[index].start..lines[index].end]) else {
            if !text[lines[index].start..lines[index].end].trim().is_empty()
                && leading_indent(&text[lines[index].start..lines[index].end]) <= point.indent
            {
                return None;
            }
            continue;
        };
        if candidate.indent < point.indent {
            return None;
        }
        if candidate.indent == point.indent {
            return (candidate.kind == point.kind).then_some(index);
        }
    }
    None
}

fn block_end(text: &str, lines: &[Line], start: usize, point: Marker) -> usize {
    for index in start + 1..lines.len() {
        if lines[index].fenced {
            if leading_indent(&text[lines[index].start..lines[index].end]) <= point.indent {
                return lines[index].start;
            }
            continue;
        }
        if let Some(candidate) = marker(&text[lines[index].start..lines[index].end])
            && candidate.indent <= point.indent
        {
            return lines[index].start;
        }
        if !text[lines[index].start..lines[index].end].trim().is_empty()
            && leading_indent(&text[lines[index].start..lines[index].end]) <= point.indent
        {
            return lines[index].start;
        }
    }
    text.len()
}

fn leading_indent(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn block_content_end(text: &str, lines: &[Line], boundary: usize) -> usize {
    let mut before = if boundary == text.len() {
        lines.len()
    } else {
        line_at(lines, boundary)
    };
    while before > 0
        && text[lines[before - 1].start..lines[before - 1].end]
            .trim()
            .is_empty()
    {
        before -= 1;
    }
    before.checked_sub(1).map_or(0, |index| lines[index].end)
}

fn renumber(text: &str, indent: usize, mut number: usize, caret: usize) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut adjusted_caret = caret;
    for line in lines(text) {
        let source = &text[line.start..line.end];
        let ending = &text[line.end..line.next];
        if !line.fenced
            && let Some(marker) = marker(source)
            && marker.kind == MarkerKind::Ordered
            && marker.indent == indent
        {
            let replacement_prefix = format!(
                "{}{}{} ",
                &source[..indent],
                number,
                marker.delimiter as char
            );
            if line.start + marker.prefix_end <= caret {
                adjusted_caret = adjusted_caret
                    .saturating_add(replacement_prefix.len())
                    .saturating_sub(marker.prefix_end);
            }
            out.push_str(&replacement_prefix);
            out.push_str(&source[marker.prefix_end..]);
            number += 1;
            out.push_str(ending);
            continue;
        }
        out.push_str(source);
        out.push_str(ending);
    }
    (out, adjusted_caret)
}

#[cfg(test)]
mod tests {
    use super::{Command, Edit, edit};

    fn apply(text: &str, edit: &Edit) -> String {
        format!(
            "{}{}{}",
            &text[..edit.range.start],
            edit.replacement,
            &text[edit.range.end..]
        )
    }

    #[test]
    fn smart_newline_inserts_plain_newlines_continues_lists_and_exits_empty_points() {
        let scope = "Scope";
        let scope_edit = edit(scope, scope.len()..scope.len(), Command::SmartNewline).unwrap();
        assert_eq!(apply(scope, &scope_edit), "Scope\n");

        let fresh = edit("", 0..0, Command::SmartNewline).unwrap();
        assert_eq!(apply("", &fresh), "\n");

        let done = "- [x] Done";
        let done_edit = edit(done, done.len()..done.len(), Command::SmartNewline).unwrap();
        assert_eq!(apply(done, &done_edit), "- [x] Done\n- [ ] ");

        let empty = "- [ ] ";
        let empty_edit = edit(empty, empty.len()..empty.len(), Command::SmartNewline).unwrap();
        assert_eq!(apply(empty, &empty_edit), "");
    }

    #[test]
    fn smart_newline_preserves_fenced_code_indent() {
        let text = "```rs\n  let π = 1;\n```";
        let point = text.find(';').unwrap() + 1;
        let edit = edit(text, point..point, Command::SmartNewline).unwrap();
        assert_eq!(apply(text, &edit), "```rs\n  let π = 1;\n  \n```");
        assert_eq!(edit.caret, point + 3);
    }

    #[test]
    fn number_lines_changes_selected_non_fenced_lines_once() {
        let text = "alpha\n- [ ] beta\n```\n- untouched\n```\nγamma";
        let edit = edit(text, 0..text.len(), Command::NumberLines).unwrap();
        assert_eq!(edit.range, 0..text.len());
        assert_eq!(
            apply(text, &edit),
            "1. alpha\n2. [ ] beta\n```\n- untouched\n```\n3. γamma"
        );
    }

    #[test]
    fn number_lines_never_rewrites_fence_delimiters_or_longer_fence_contents() {
        let text = "````\n``` not a close\n- code\n````\nitem";
        let edit = edit(text, 0..text.len(), Command::NumberLines).unwrap();
        assert_eq!(
            apply(text, &edit),
            "````\n``` not a close\n- code\n````\n1. item"
        );
    }

    #[test]
    fn ordered_newline_inserts_and_renumbers_following_siblings() {
        let text = "9. Scope\n10. Later";
        let point = text.find("Scope").unwrap() + "Scope".len();
        let edit = edit(text, point..point, Command::SmartNewline).unwrap();
        assert_eq!(apply(text, &edit), "9. Scope\n10. \n11. Later");
        assert_eq!(edit.caret, "9. Scope\n10. ".len());
    }

    #[test]
    fn ordered_newline_keeps_parenthesized_delimiters() {
        let text = "1) one\n2) two";
        let point = text.find("one").unwrap() + "one".len();
        let edit = edit(text, point..point, Command::SmartNewline).unwrap();
        assert_eq!(apply(text, &edit), "1) one\n2) \n3) two");
    }

    #[test]
    fn numbering_with_an_emoji_can_end_at_the_next_line_start() {
        let text = "Intro\n\n1. one\n   continued 🦀\n2. two";
        let edit = edit(text, 6..32, Command::NumberLines).unwrap();
        assert_eq!(
            apply(text, &edit),
            "Intro\n\n1. one\n   2. continued 🦀\n2. two"
        );
        assert_eq!(edit.caret, "Intro\n\n1. one\n   2. continued 🦀".len());
    }

    #[test]
    fn eof_after_a_terminal_newline_is_an_empty_line() {
        let text = "- item\n";
        let edit = edit(text, text.len()..text.len(), Command::SmartNewline).unwrap();
        assert_eq!(apply(text, &edit), "- item\n\n");
    }

    #[test]
    fn moves_a_point_with_its_children_and_renumbers() {
        let text = "1. one\n   - child\n2. two\n3. three";
        let point = text.find("2. two").unwrap() + 3;
        let edit = edit(text, point..point, Command::MoveUp).unwrap();
        assert_eq!(edit.range, 0..text.find("3. three").unwrap() - 1);
        assert_eq!(apply(text, &edit), "1. two\n2. one\n   - child\n3. three");
        assert_eq!(edit.caret, 3);
    }

    #[test]
    fn reordering_parenthesized_points_keeps_fenced_examples_unchanged() {
        let text = "1) one\n   ```\n   7) example\n   ```\n2) two";
        let point = text.find("two").unwrap();
        let edit = edit(text, point..point, Command::MoveUp).unwrap();
        assert_eq!(
            apply(text, &edit),
            "1) two\n2) one\n   ```\n   7) example\n   ```"
        );
    }

    #[test]
    fn moving_up_across_a_digit_boundary_keeps_unicode_caret_at_content_start() {
        let text = "9. 🦀\n10. αβ\n11. 中";
        let point = text.find('α').unwrap();
        let edit = edit(text, point..point, Command::MoveUp).unwrap();
        assert_eq!(apply(text, &edit), "9. αβ\n10. 🦀\n11. 中");
        assert_eq!(edit.caret, "9. ".len());
    }

    #[test]
    fn moves_down_without_splitting_utf8_or_attachment_tokens_or_adding_eof_newline() {
        let text = "- α￼\n  continuation\n- β";
        let point = text.find('α').unwrap();
        let edit = edit(text, point..point, Command::MoveDown).unwrap();
        assert_eq!(apply(text, &edit), "- β\n- α￼\n  continuation");
        assert_eq!(edit.caret, "- β\n- ".len());
    }

    #[test]
    fn moves_owner_from_an_indented_continuation_and_preserves_crlf() {
        let text = "- alpha\r\n  detail\r\n- beta\r\n";
        let point = text.find("detail").unwrap();
        let edit = edit(text, point..point, Command::MoveDown).unwrap();
        assert_eq!(apply(text, &edit), "- beta\r\n- alpha\r\n  detail\r\n");
        assert_eq!(edit.caret, "- beta\r\n- alpha\r\n  ".len());
    }

    #[test]
    fn does_not_move_across_a_blank_unrelated_paragraph() {
        let text = "- one\n\nparagraph\n\n- two";
        let point = text.find("two").unwrap();
        assert_eq!(edit(text, point..point, Command::MoveUp), None);
    }

    #[test]
    fn moving_up_leaves_trailing_blank_separator_and_paragraph_fixed() {
        let text = "1. One\n2. Two\n\nA paragraph.";
        let point = text.find("Two").unwrap();
        let edit = edit(text, point..point, Command::MoveUp).unwrap();
        assert_eq!(apply(text, &edit), "1. Two\n2. One\n\nA paragraph.");
    }

    #[test]
    fn moving_up_leaves_standalone_fenced_code_after_a_blank_fixed() {
        let text = "1. One\n2. Two\n\n```\ncode\n```";
        let point = text.find("Two").unwrap();
        let edit = edit(text, point..point, Command::MoveUp).unwrap();
        assert_eq!(apply(text, &edit), "1. Two\n2. One\n\n```\ncode\n```");
    }

    #[test]
    fn moving_a_numbered_point_does_not_cross_a_different_list_kind() {
        let text = "1. One\n- other\n2. Two";
        let point = text.find("Two").unwrap();
        assert_eq!(edit(text, point..point, Command::MoveUp), None);
    }

    #[test]
    fn smart_newline_uses_an_existing_blank_row_and_its_line_ending_style() {
        let lf = "Intro\n";
        let lf_edit = edit(lf, lf.len()..lf.len(), Command::SmartNewline).unwrap();
        assert_eq!(apply(lf, &lf_edit), "Intro\n\n");

        let crlf = "Intro\r\n";
        let crlf_edit = edit(crlf, crlf.len()..crlf.len(), Command::SmartNewline).unwrap();
        assert_eq!(apply(crlf, &crlf_edit), "Intro\r\n\r\n");
    }

    #[test]
    fn indent_and_outdent_adjust_list_lines_and_ignore_plain_text() {
        let plain = "Just text";
        assert_eq!(edit(plain, 0..plain.len(), Command::Indent), None);

        let bullet = "- item";
        let indented = edit(bullet, bullet.len()..bullet.len(), Command::Indent).unwrap();
        assert_eq!(apply(bullet, &indented), "  - item");
        assert_eq!(indented.caret, "  - item".len());

        let outdented = edit("  - item", 4..4, Command::Outdent).unwrap();
        assert_eq!(apply("  - item", &outdented), "- item");
        assert_eq!(outdented.caret, 2);
    }
}
