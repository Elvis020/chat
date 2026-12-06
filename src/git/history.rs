//! Commit-history queries used by the native graph.
//!
//! Kept separate from status and working-tree operations so the graph backend
//! can be tested without the Changes panel.
use super::{Diff, blob, checked, command, parse_numstat, path, run};
use std::path::{Path, PathBuf};

/// Produce the same displayable diff representation as working-tree changes.
fn sides(path: &Path, old: Option<Vec<u8>>, new: Option<Vec<u8>>) -> Diff {
    const MAX_DIFF: usize = 2 * 1024 * 1024;
    const MAX_IMAGE: usize = 32 * 1024 * 1024;
    let image_format = || {
        use gpui::ImageFormat::*;
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "png" => Some(Png),
            "jpg" | "jpeg" => Some(Jpeg),
            "gif" => Some(Gif),
            "webp" => Some(Webp),
            "bmp" => Some(Bmp),
            "tif" | "tiff" => Some(Tiff),
            _ => None,
        }
    };
    if let Some(format) = image_format() {
        let side = |bytes: Option<Vec<u8>>| {
            bytes
                .filter(|b| !b.is_empty())
                .map(|b| std::sync::Arc::new(gpui::Image::from_bytes(format, b)))
        };
        let (old, new) = (side(old), side(new));
        return if old
            .iter()
            .chain(&new)
            .any(|image| image.bytes.len() > MAX_IMAGE)
        {
            Diff::Large
        } else {
            Diff::Image { old, new }
        };
    }
    let (old, new) = (old.unwrap_or_default(), new.unwrap_or_default());
    if old.len() > MAX_DIFF || new.len() > MAX_DIFF {
        return Diff::Large;
    }
    let text = |bytes: Vec<u8>| {
        (!bytes.contains(&0))
            .then(|| String::from_utf8(bytes).ok())
            .flatten()
    };
    match (text(old), text(new)) {
        (Some(old), Some(new)) => Diff::Text { old, new },
        _ => Diff::Binary,
    }
}

/// How many commits the commit graph reads.
pub const LOG_LIMIT: usize = 3000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    /// The checked-out branch, or a detached HEAD.
    Head,
    Branch,
    Remote,
    Tag,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub name: String,
    pub kind: RefKind,
}
/// A commit as the commit graph lists it.
#[derive(Clone, Debug)]
pub struct LogCommit {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Seconds since the epoch.
    pub time: i64,
    pub subject: String,
    pub refs: Vec<Ref>,
}

/// `log --format=%D --decorate=full` decorations, e.g. `HEAD -> refs/heads/feature/x`,
/// `refs/remotes/origin/feature/x`, or `tag: refs/tags/v1`.
fn parse_refs(decorations: &str) -> Vec<Ref> {
    let mut out = vec![];
    for part in decorations
        .split(", ")
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let (name, kind) = if let Some(branch) = part.strip_prefix("HEAD -> refs/heads/") {
            (branch, RefKind::Head)
        } else if let Some(branch) = part.strip_prefix("HEAD -> ") {
            (branch, RefKind::Head)
        } else if part == "HEAD" {
            ("HEAD", RefKind::Head)
        } else if let Some(tag) = part.strip_prefix("tag: refs/tags/") {
            (tag, RefKind::Tag)
        } else if let Some(tag) = part.strip_prefix("tag: ") {
            (tag, RefKind::Tag)
        } else if let Some(remote) = part.strip_prefix("refs/remotes/") {
            if remote.ends_with("/HEAD") {
                continue;
            }
            (remote, RefKind::Remote)
        } else if let Some(branch) = part.strip_prefix("refs/heads/") {
            (branch, RefKind::Branch)
        } else if part.ends_with("/HEAD") {
            continue;
        } else {
            (part, RefKind::Branch)
        };
        out.push(Ref {
            name: name.to_owned(),
            kind,
        });
    }
    out
}

/// History newest first, in an order the graph lays out well: of `branch`
/// alone, or of every local and remote-tracking branch and tag. A repository
/// with no commits has an empty history.
pub fn log(root: &Path, limit: usize, branch: Option<&str>) -> Result<Vec<LogCommit>, String> {
    if run(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_err()
        && run(root, &["for-each-ref", "--count=1"]).is_ok_and(|o| o.is_empty())
    {
        return Ok(Vec::new());
    }
    let n = format!("-n{limit}");
    let base = [
        "log",
        "--date-order",
        &n,
        "--no-show-signature",
        "--decorate=full",
        "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D%x1e",
    ];
    let out = match branch {
        // `--end-of-options`, so a branch can't be read as a flag.
        Some(branch) => run(
            root,
            &[&base[..], &["--end-of-options", branch, "--"]].concat(),
        )?,
        // A detached or unborn HEAD may not resolve; the branches still do.
        None => run(
            root,
            &[
                &base[..],
                &["--branches", "--remotes", "--tags", "HEAD", "--"],
            ]
            .concat(),
        )
        .or_else(|_| {
            run(
                root,
                &[&base[..], &["--branches", "--remotes", "--tags", "--"]].concat(),
            )
        })?,
    };
    Ok(parse_log(&String::from_utf8_lossy(&out)))
}

/// Local branches, then remote-tracking ones, by name.
pub fn branches(root: &Path) -> Result<Vec<String>, String> {
    let out = run(
        root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )?;
    Ok(String::from_utf8_lossy(&out)
        .lines()
        .filter(|r| !r.ends_with("/HEAD"))
        .filter_map(|r| {
            r.strip_prefix("refs/heads/")
                .or_else(|| r.strip_prefix("refs/remotes/"))
        })
        .map(String::from)
        .collect())
}

/// Fetch every remote, pruning branches gone from them, with their tags.
pub fn fetch(root: &Path) -> Result<(), String> {
    let mut cmd = command(root);
    // Never wait on a credential prompt nobody can see.
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .args(["fetch", "--all", "--prune", "--tags"]);
    checked(cmd.output()).map(|_| ())
}
fn parse_log(text: &str) -> Vec<LogCommit> {
    text.split('\x1e')
        .filter_map(|record| {
            let f: Vec<&str> = record.trim_start_matches('\n').split('\x1f').collect();
            (f.len() >= 7).then(|| LogCommit {
                sha: f[0].to_owned(),
                parents: f[1].split_whitespace().map(String::from).collect(),
                author: f[2].to_owned(),
                email: f[3].to_owned(),
                time: f[4].trim().parse().unwrap_or(0),
                subject: f[5].to_owned(),
                refs: parse_refs(f[6]),
            })
        })
        .collect()
}

/// Where every branch, tag and HEAD point, to tell whether history moved.
pub fn tips(root: &Path) -> String {
    let refs =
        run(root, &["for-each-ref", "--format=%(objectname) %(refname)"]).unwrap_or_default();
    let head = run(root, &["rev-parse", "-q", "HEAD"]).unwrap_or_default();
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&head).trim(),
        String::from_utf8_lossy(&refs)
    )
}

/// A file a commit changed, against its first parent.
#[derive(Clone, Debug)]
pub struct ChangedFile {
    pub path: PathBuf,
    /// Where a renamed or copied file came from.
    pub old_path: Option<PathBuf>,
    /// `A`, `M`, `D`, `R`, `C` or `T`.
    pub status: u8,
    pub stat: Option<(u32, u32)>,
}
#[derive(Clone, Debug)]
pub struct CommitDetail {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub message: String,
    pub files: Vec<ChangedFile>,
}
impl CommitDetail {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
    /// The message past its subject line.
    pub fn body(&self) -> &str {
        self.message
            .split_once('\n')
            .map(|(_, rest)| rest.trim())
            .unwrap_or_default()
    }
}

/// A commit's message and the files it changed against its first parent.
pub fn commit_detail(root: &Path, sha: &str) -> Result<CommitDetail, String> {
    let out = run(
        root,
        &[
            "log",
            "-1",
            "--no-show-signature",
            "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%B",
            sha,
            "--",
        ],
    )?;
    let text = String::from_utf8_lossy(&out);
    let mut parts = text.splitn(6, '\0');
    let mut next = || parts.next().unwrap_or_default().to_owned();
    let (full, parents, author, email, time, message) =
        (next(), next(), next(), next(), next(), next());
    let parents: Vec<String> = parents.split_whitespace().map(String::from).collect();
    let full = full.trim().to_owned();
    let tree = |format: &str| {
        let mut args = vec![
            "diff-tree",
            "-r",
            "-M",
            "--no-commit-id",
            "--no-ext-diff",
            "-z",
            format,
        ];
        match parents.first() {
            Some(parent) => args.extend([parent.as_str(), full.as_str()]),
            None => args.extend(["--root", full.as_str()]),
        }
        run(root, &args)
    };
    let names = tree("--name-status")?;
    let stats = tree("--numstat")
        .map(|out| parse_numstat(&out))
        .unwrap_or_default();
    let mut fields = names.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut files = Vec::new();
    while let (Some(status), Some(name)) = (fields.next(), fields.next()) {
        let status = status.first().copied().unwrap_or(b'M');
        let (old_path, path) = if matches!(status, b'R' | b'C') {
            let Some(new) = fields.next() else { break };
            (Some(self::path(name)), self::path(new))
        } else {
            (None, self::path(name))
        };
        let stat = stats
            .iter()
            .find(|(p, _)| *p == path)
            .and_then(|(_, stat)| *stat);
        files.push(ChangedFile {
            path,
            old_path,
            status,
            stat,
        });
    }
    Ok(CommitDetail {
        sha: full,
        parents,
        author,
        email,
        time: time.trim().parse().unwrap_or(0),
        message: message.trim_end().to_owned(),
        files,
    })
}

/// One file's change in commit `sha`, against its first parent `parent`.
pub fn commit_diff(
    root: &Path,
    sha: &str,
    parent: Option<&str>,
    file: &ChangedFile,
) -> Result<Diff, String> {
    let before = file.old_path.as_deref().unwrap_or(&file.path);
    let old = match (parent, file.status) {
        (_, b'A') | (None, _) => None,
        (Some(parent), _) => blob(root, before, &format!("{parent}:")),
    };
    let new = (file.status != b'D')
        .then(|| blob(root, &file.path, &format!("{sha}:")))
        .flatten();
    Ok(sides(&file.path, old, new))
}

#[cfg(test)]
mod tests {
    use super::{RefKind, commit_detail, log, parse_refs};
    use std::path::Path;

    fn git(root: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn commit(root: &Path, message: &str) {
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                message,
            ],
        );
    }

    #[test]
    fn decorations_keep_local_and_remote_refs_distinct() {
        let refs = parse_refs(
            "HEAD -> refs/heads/feature/x, refs/remotes/origin/feature/x, tag: refs/tags/v1.2",
        );

        assert_eq!(refs[0].kind, RefKind::Head);
        assert_eq!(refs[0].name, "feature/x");
        assert_eq!(refs[1].kind, RefKind::Remote);
        assert_eq!(refs[1].name, "origin/feature/x");
        assert_eq!(refs[2].kind, RefKind::Tag);
    }

    #[test]
    fn root_and_merge_details_compare_against_the_first_parent() {
        let root = std::env::temp_dir().join(format!("chat-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        std::fs::write(root.join("base"), "base\n").unwrap();
        commit(&root, "root");

        let root_commit = log(&root, 10, None).unwrap().pop().unwrap();
        assert_eq!(
            commit_detail(&root, &root_commit.sha).unwrap().files.len(),
            1
        );

        git(&root, &["switch", "-qc", "side"]);
        std::fs::write(root.join("side"), "side\n").unwrap();
        commit(&root, "side");
        git(&root, &["switch", "-q", "-"]);
        std::fs::write(root.join("main"), "main\n").unwrap();
        commit(&root, "main");
        git(&root, &["merge", "--no-ff", "-qm", "merge side", "side"]);

        let merge = log(&root, 10, None).unwrap().into_iter().next().unwrap();
        assert_eq!(merge.parents.len(), 2);
        let detail = commit_detail(&root, &merge.sha).unwrap();
        assert!(
            detail
                .files
                .iter()
                .any(|file| file.path == Path::new("side"))
        );
        assert!(
            !detail
                .files
                .iter()
                .any(|file| file.path == Path::new("main"))
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
