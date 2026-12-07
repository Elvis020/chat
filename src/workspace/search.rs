//! Searching what threads say, not just what they're called. The text is
//! copied out of the threads and matched on a background thread; hits come
//! back grouped by thread, each paragraph that holds the query listed once.
use crate::model::{Block, Thread};
use ignore::WalkBuilder;
use std::{
    collections::HashSet,
    ops::Range,
    path::{Path, PathBuf},
};

/// Paragraphs listed under one thread; the rest are counted.
pub const SHOWN: usize = 4;
/// Characters of a long paragraph kept around its first match.
const EXCERPT: usize = 180;
const LEAD: usize = 50;

/// One thread's searchable text: its id and its messages, in order, each
/// with the index of the block it's from.
pub struct Doc {
    pub id: usize,
    texts: Vec<(usize, String)>,
}

/// A paragraph that holds the query, cut down to fit, with where it matched,
/// and where it is: its block, and how many matching paragraphs come before
/// it in that block, to find it again where the transcript draws it.
pub struct Snippet {
    pub text: String,
    pub marks: Vec<Range<usize>>,
    pub block: usize,
    pub nth: usize,
}

pub struct Hit {
    pub thread: usize,
    pub snippets: Vec<Snippet>,
    /// Matching paragraphs past the first `SHOWN`.
    pub more: usize,
}

/// What a finished search found, and for which project and query.
pub struct Results {
    pub project: usize,
    pub query: String,
    pub hits: Vec<Hit>,
}

impl Results {
    pub fn get(&self, thread: usize) -> Option<&Hit> {
        self.hits.iter().find(|h| h.thread == thread)
    }
}

/// A thread's text to search, from its blocks in memory: what was said each
/// way, leaving out tool output and the agent's private reasoning.
pub fn doc(thread: &Thread) -> Doc {
    Doc {
        id: thread.id,
        texts: thread
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| match b {
                Block::User(m) => Some((i, m.text.to_string())),
                Block::Text(t) => Some((i, t.clone())),
                _ => None,
            })
            .collect(),
    }
}

/// A thread's text to search, as the database found it: (block, text) pairs.
pub fn doc_from(id: usize, texts: Vec<(usize, String)>) -> Doc {
    Doc { id, texts }
}

/// Every thread with a paragraph that holds `query`, ignoring case.
pub fn run(docs: &[Doc], query: &str) -> Vec<Hit> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    docs.iter()
        .filter_map(|doc| {
            let mut seen = HashSet::new();
            let mut snippets = Vec::new();
            let mut count = 0;
            for (block, text) in &doc.texts {
                let mut nth = 0;
                for paragraph in paragraphs(text) {
                    let text = collapse(paragraph);
                    let marks = find(&text, &needle);
                    if marks.is_empty() {
                        continue;
                    }
                    nth += 1;
                    if !seen.insert(text.clone()) {
                        continue;
                    }
                    count += 1;
                    if snippets.len() < SHOWN {
                        snippets.push(excerpt(text, marks, *block, nth - 1));
                    }
                }
            }
            (count > 0).then(|| Hit { thread: doc.id, more: count - snippets.len(), snippets })
        })
        .collect()
}

/// Where `needle` (already lowercase) appears in `hay`, as byte ranges of `hay`.
pub fn find(hay: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    // Lowercasing can change a character's length, so keep where each byte
    // of the lowered text came from.
    let mut lowered = String::with_capacity(hay.len());
    let mut origin = Vec::with_capacity(hay.len() + 1);
    for (at, c) in hay.char_indices() {
        for l in c.to_lowercase() {
            let before = lowered.len();
            lowered.push(l);
            origin.extend(std::iter::repeat_n(at, lowered.len() - before));
        }
    }
    origin.push(hay.len());
    let end_of = |i: usize| {
        // The match ends with the character that produced its last byte.
        let start = origin[i - 1];
        start + hay[start..].chars().next().map_or(0, char::len_utf8)
    };
    let mut marks: Vec<Range<usize>> = Vec::new();
    let mut from = 0;
    while let Some(found) = lowered[from..].find(needle) {
        let start = from + found;
        let end = start + needle.len();
        let range = origin[start]..end_of(end);
        match marks.last_mut() {
            Some(last) if last.end >= range.start => last.end = last.end.max(range.end),
            _ => marks.push(range),
        }
        from = end;
    }
    marks
}

/// Text split at blank lines.
fn paragraphs(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || loop {
        if rest.is_empty() {
            return None;
        }
        let (para, next) = match blank_line(rest) {
            Some(r) => (&rest[..r.start], &rest[r.end..]),
            None => (rest, ""),
        };
        rest = next;
        if !para.trim().is_empty() {
            return Some(para);
        }
    })
}

/// The first run of a newline, optional spaces, then another newline.
fn blank_line(text: &str) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(n) = text[i..].find('\n') {
        let start = i + n;
        let mut j = start + 1;
        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r') {
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'\n' {
            let mut end = j + 1;
            while end < bytes.len() && matches!(bytes[end], b' ' | b'\t' | b'\r' | b'\n') {
                end += 1;
            }
            return Some(start..end);
        }
        i = start + 1;
    }
    None
}

/// One line of single spaces.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A long paragraph cut to the stretch around its first match.
fn excerpt(text: String, marks: Vec<Range<usize>>, block: usize, nth: usize) -> Snippet {
    if text.chars().count() <= EXCERPT {
        return Snippet { text, marks, block, nth };
    }
    let first = marks[0].start;
    let lead = text[..first].chars().count();
    let skip = lead.saturating_sub(LEAD);
    let start = text.char_indices().nth(skip).map_or(0, |(i, _)| i);
    let end = text[start..].char_indices().nth(EXCERPT).map_or(text.len(), |(i, _)| start + i);
    let (pre, post) = (if start > 0 { "…" } else { "" }, if end < text.len() { "…" } else { "" });
    let shift = pre.len();
    let marks = marks
        .into_iter()
        .filter(|m| m.start >= start && m.end <= end)
        .map(|m| m.start - start + shift..m.end - start + shift)
        .collect();
    Snippet { text: format!("{pre}{}{post}", &text[start..end]), marks, block, nth }
}

/// Maximum file size scanned by `search_project_files` (2 MiB).
const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// A single matching line in a project file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeMatch {
    pub path: PathBuf,
    pub line_number: usize,
    pub line_text: String,
    pub match_ranges: Vec<Range<usize>>,
}

/// Fast project-wide case-insensitive text search using `ignore::WalkBuilder`.
/// Respects `.gitignore`, skips binary and oversized files, and stops after `max_results`.
pub fn search_project_files(root: &Path, query: &str, max_results: usize) -> Vec<CodeMatch> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || max_results == 0 || !root.exists() {
        return Vec::new();
    }

    let mut results = Vec::new();
    let walker = WalkBuilder::new(root)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .hidden(true)
        .sort_by_file_name(|a, b| a.cmp(b))
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        if entry.metadata().is_ok_and(|m| m.len() > MAX_SEARCH_FILE_BYTES) {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let rel_path = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(entry.path())
            .to_path_buf();

        for (idx, line) in text.lines().enumerate() {
            let match_ranges = find(line, &needle);
            if !match_ranges.is_empty() {
                results.push(CodeMatch {
                    path: rel_path.clone(),
                    line_number: idx + 1,
                    line_text: line.to_owned(),
                    match_ranges,
                });
                if results.len() >= max_results {
                    return results;
                }
            }
        }
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(id: usize, texts: &[&str]) -> Doc {
        Doc { id, texts: texts.iter().enumerate().map(|(i, t)| (i, t.to_string())).collect() }
    }

    #[test]
    fn groups_paragraphs_by_thread_once_each() {
        let docs = [
            doc(1, &["Fix the Parser.\n\nIt crashes on empty input.", "fix the  parser."]),
            doc(2, &["nothing here"]),
            doc(3, &["the parser\n  \nand the lexer"]),
        ];
        let hits = run(&docs, "PARSER");
        assert_eq!(hits.iter().map(|h| h.thread).collect::<Vec<_>>(), [1, 3]);
        // Same words, different case: still two paragraphs as written.
        assert_eq!(hits[0].snippets.len(), 2);
        assert_eq!(hits[0].snippets[0].text, "Fix the Parser.");
        assert_eq!(hits[0].snippets[0].marks, [8..14]);
        assert_eq!(hits[1].snippets[0].text, "the parser");
    }

    #[test]
    fn repeated_paragraphs_are_listed_once() {
        let docs = [doc(1, &["run the tests", "run the tests", "run   the\ntests"])];
        let hits = run(&docs, "tests");
        assert_eq!(hits[0].snippets.len(), 1);
        assert_eq!(hits[0].more, 0);
    }

    #[test]
    fn counts_what_isnt_shown() {
        let texts = (0..7).map(|n| (n, format!("match {n}"))).collect();
        let docs = [Doc { id: 1, texts }];
        let hits = run(&docs, "match");
        assert_eq!((hits[0].snippets.len(), hits[0].more), (SHOWN, 7 - SHOWN));
    }

    #[test]
    fn matches_map_back_through_case_changes() {
        // 'İ' lowercases to two characters; the mark must still land on "x".
        assert_eq!(find("İx", "x"), [2..3]);
        assert_eq!(find("Straße STRASSE", "straße"), [0..7]);
        assert_eq!(find("aaaa", "aa"), [0..4]);
    }

    #[test]
    fn long_paragraphs_are_cut_around_the_match() {
        let text = format!("{} needle {}", "a ".repeat(200), "b ".repeat(200));
        let hits = run(&[doc(1, &[&text])], "needle");
        let s = &hits[0].snippets[0];
        assert!(s.text.starts_with('…') && s.text.ends_with('…'));
        assert_eq!(&s.text[s.marks[0].clone()], "needle");
    }

    #[test]
    fn snippets_know_where_they_are() {
        let hits = run(&[doc(1, &["no", "a fox\n\nno fox here\n\nfox again", "the fox"])], "fox");
        let at = hits[0].snippets.iter().map(|s| (s.block, s.nth)).collect::<Vec<_>>();
        assert_eq!(at, [(1, 0), (1, 1), (1, 2), (2, 0)]);
    }

    #[test]
    fn project_search_respects_gitignore_skips_binary_and_caps_results() {
        let root = std::env::temp_dir().join(format!(
            "chat-search-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("ignored_dir")).unwrap();
        // `ignore` crate requires a `.git` directory for `.gitignore` to apply by default.
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored_dir/\n*.log\n").unwrap();

        std::fs::write(root.join("src/main.rs"), "fn main() {\n    let target = 1;\n    let TARGET_TWO = 2;\n}\n").unwrap();
        std::fs::write(root.join("ignored_dir/skip.rs"), "let target = 99;\n").unwrap();
        std::fs::write(root.join("debug.log"), "target in log\n").unwrap();
        std::fs::write(root.join("src/bin.dat"), b"target\x00binary").unwrap();

        let matches = search_project_files(&root, "target", 10);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(matches[0].line_number, 2);
        assert_eq!(matches[0].match_ranges, [8..14]);
        assert_eq!(matches[1].line_number, 3);
        assert_eq!(matches[1].match_ranges, [8..14]);

        let capped = search_project_files(&root, "target", 1);
        assert_eq!(capped.len(), 1);
        assert!(search_project_files(&root, "   ", 10).is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }
}
