//! What changed in a repository since its last commit, for the user to review.

use crate::worktree::git;
use std::{fs, io, path::Path};

/// Of all files together. More would not be read anyway.
const MAX_LINES: usize = 20_000;
const MAX_NEW_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    /// From the root of the repository.
    pub path: String,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: LineKind,
    /// In the new file, or in the old one for a removed line.
    pub number: Option<u32>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Same,
    Added,
    Removed,
    /// Tells about the lines around it.
    Note,
}

impl FileDiff {
    pub fn count(&self, kind: LineKind) -> usize {
        self.lines.iter().filter(|line| line.kind == kind).count()
    }
}

fn note(text: impl Into<String>) -> Line {
    Line {
        kind: LineKind::Note,
        number: None,
        text: text.into(),
    }
}

/// The user's settings could change the format.
const FORMAT: [&str; 8] = [
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--submodule=short",
    "--unified=3",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];
const PLAIN_PATHS: [&str; 2] = ["-c", "core.quotePath=false"];

/// What a commit changed. For a merge, that is what it brought into the branch.
pub fn of_commit(root: &Path, id: &str) -> io::Result<Vec<FileDiff>> {
    let show = ["show", "--format=", "-m", "--first-parent"];
    let options = PLAIN_PATHS.into_iter().chain(show).chain(FORMAT);
    Ok(parse(&git(
        root,
        options.chain(["--end-of-options", id, "--"]),
    )?))
}

/// All changes around `root` since the last commit, new files included.
pub fn changes(root: &Path) -> io::Result<Vec<FileDiff>> {
    let has_commit = git(root, ["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok();
    // Without a commit yet, everything is compared with an empty folder.
    let base = match has_commit {
        true => "HEAD".to_owned(),
        false => git(root, ["hash-object", "-t", "tree", "--stdin"])?,
    };
    let options = PLAIN_PATHS.into_iter().chain(["diff"]).chain(FORMAT);
    let options = options.chain([base.trim(), "--"]);
    let mut files = parse(&git(root, options)?);
    let top = git(root, ["rev-parse", "--show-toplevel"])?;
    let top = Path::new(top.trim_end_matches(['\r', '\n']));
    let new = git(top, ["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut left = MAX_LINES.saturating_sub(files.iter().map(|file| file.lines.len()).sum());
    for path in new.split('\0').filter(|path| !path.is_empty()) {
        let lines = match left {
            0 => vec![note("Not shown, as there are too many changes")],
            _ => new_file(&top.join(path), left),
        };
        left = left.saturating_sub(lines.len());
        files.push(FileDiff {
            path: path.into(),
            lines,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// The diff of one file as git writes it: what the commit changed, or else what changed since the
/// last one. `path` is from the root of the repository. Empty if nothing changed.
pub fn patch(root: &Path, commit: Option<&str>, path: &str) -> io::Result<String> {
    let file = format!(":(top,literal){path}");
    let options = PLAIN_PATHS.into_iter();
    if let Some(id) = commit {
        let show = ["show", "--format=", "-m", "--first-parent"];
        let options = options.chain(show).chain(FORMAT);
        return git(root, options.chain(["--end-of-options", id, "--", &file]));
    }
    let is_known = !git(root, ["ls-files", "--cached", "-z", "--", &file])?.is_empty();
    let has_commit = git(root, ["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok();
    let base = match has_commit {
        true => "HEAD".to_owned(),
        false => git(root, ["hash-object", "-t", "tree", "--stdin"])?,
    };
    let options = options.chain(["diff"]).chain(FORMAT);
    let diff = git(root, options.chain([base.trim(), "--", &file]))?;
    if is_known || !diff.is_empty() {
        return Ok(diff);
    }
    // Git leaves out files that it does not know yet.
    let top = git(root, ["rev-parse", "--show-toplevel"])?;
    let top = Path::new(top.trim_end_matches(['\r', '\n']));
    let lines = new_file(&top.join(path), MAX_LINES);
    let added: Vec<_> = lines
        .iter()
        .filter(|line| line.kind == LineKind::Added)
        .collect();
    if added.is_empty() {
        let reason = lines.iter().map(|line| line.text.as_str()).next_back();
        return Err(io::Error::other(reason.unwrap_or_default().to_owned()));
    }
    let mut diff = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n\
         @@ -0,0 +1,{} @@\n",
        added.len()
    );
    for line in added {
        diff.push('+');
        diff.push_str(&line.text);
        diff.push('\n');
    }
    Ok(diff)
}

fn new_file(path: &Path, limit: usize) -> Vec<Line> {
    // Follows no links, and reading a pipe may never end.
    let bytes = match fs::symlink_metadata(path) {
        Ok(data) if !data.is_file() => return vec![note("New, but not a file")],
        Ok(data) if data.len() > MAX_NEW_FILE_BYTES => return vec![note("New and too large")],
        Ok(_) => fs::read(path),
        Err(error) => Err(error),
    };
    let text = match bytes.map(String::from_utf8) {
        Ok(Ok(text)) if !text.contains('\0') => text,
        Ok(_) => return vec![note("New binary file")],
        Err(error) => return vec![note(format!("New, but cannot be read: {error}"))],
    };
    let added = text.lines().zip(1..).map(|(text, number)| Line {
        kind: LineKind::Added,
        number: Some(number),
        text: text.into(),
    });
    let mut lines = vec![note("New file")];
    lines.extend(added.take(limit));
    if text.lines().nth(limit).is_some() {
        lines.push(note("The rest is not shown"));
    }
    lines
}

/// The first line and the count of `-1,2` in the head of a hunk.
fn range(text: &str) -> Option<(u32, u32)> {
    let (start, count) = text[1..].split_once(',').unwrap_or((&text[1..], "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}

fn parse(diff: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    // The next line and how many are left, in the old and the new file. Content can look like the
    // head of a file, so only the counts tell where a hunk ends.
    let (mut old, mut new) = ((0, 0), (0, 0));
    let mut total = 0;
    for line in diff.split_terminator('\n') {
        if let Some(paths) = line.strip_prefix("diff --git ")
            && (old.1, new.1) == (0, 0)
        {
            // Both are the same without renames: `a/path b/path`.
            let path = paths.get(paths.len() / 2 + 1..).unwrap_or(paths);
            let path = path.strip_prefix("b/").unwrap_or(path);
            files.push(FileDiff {
                path: path.into(),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        let next = |(at, left): &mut (u32, u32)| {
            let number = *at;
            (*at, *left) = (*at + 1, left.saturating_sub(1));
            Some(number)
        };
        let line = if (old.1, new.1) == (0, 0) {
            if let Some(head) = line.strip_prefix("@@ ") {
                let mut parts = head.split(' ');
                let mut part = || parts.next().filter(|part| part.len() > 1).and_then(range);
                if let (Some(before), Some(after)) = (part(), part()) {
                    (old, new) = (before, after);
                }
                note(line)
            } else if [
                "new file",
                "deleted file",
                "Binary files",
                "old mode",
                "new mode",
                "\\",
            ]
            .iter()
            .any(|start| line.starts_with(start))
            {
                note(line)
            } else {
                continue;
            }
        } else {
            let (kind, number) = match line.as_bytes().first() {
                Some(b'+') => (LineKind::Added, next(&mut new)),
                Some(b'-') => (LineKind::Removed, next(&mut old)),
                Some(b'\\') => (LineKind::Note, None),
                _ => {
                    next(&mut old);
                    (LineKind::Same, next(&mut new))
                }
            };
            let text = match kind {
                LineKind::Note => line,
                _ => line.get(1..).unwrap_or_default(),
            };
            Line {
                kind,
                number,
                text: text.trim_end_matches('\r').into(),
            }
        };
        total += 1;
        if total < MAX_LINES {
            file.lines.push(line);
        } else if total == MAX_LINES {
            file.lines.push(note("The rest is not shown"));
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: LineKind, number: u32, text: &str) -> Line {
        Line {
            kind,
            number: Some(number),
            text: text.into(),
        }
    }

    #[test]
    fn lines_get_their_numbers_and_content_is_not_taken_for_a_head() {
        let diff = "diff --git a/a b b/a b\nindex 1..2 100644\n--- a/a b\n+++ b/a b\n\
                    @@ -4,3 +4,3 @@ fn main\n same\n--- old\n+diff --git a/x b/x\n last\n\
                    \\ No newline at end of file\n\
                    diff --git a/gone b/gone\ndeleted file mode 100644\n@@ -1 +0,0 @@\n-bye\n";
        let files = parse(diff);
        assert_eq!(files.len(), 2);
        assert_eq!((&*files[0].path, &*files[1].path), ("a b", "gone"));
        assert_eq!(
            files[0].lines[1..5],
            [
                line(LineKind::Same, 4, "same"),
                line(LineKind::Removed, 5, "-- old"),
                line(LineKind::Added, 5, "diff --git a/x b/x"),
                line(LineKind::Same, 6, "last"),
            ]
        );
        assert_eq!(files[1].lines[2], line(LineKind::Removed, 1, "bye"));
        assert_eq!(files[1].count(LineKind::Removed), 1);
    }

    #[test]
    fn changes_include_new_files_but_no_ignored_ones() {
        let dir = std::env::temp_dir().join(format!("nt-diff-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        git(&dir, ["init", "-q"]).unwrap();
        fs::write(dir.join(".gitignore"), "ignored\n").unwrap();
        fs::write(dir.join("old"), "one\ntwo\n").unwrap();
        git(&dir, ["add", "."]).unwrap();
        let paths = |files: &[FileDiff]| {
            let paths = files.iter().map(|file| file.path.clone());
            paths.collect::<Vec<_>>()
        };
        // Before the first commit, everything is new.
        assert_eq!(paths(&changes(&dir).unwrap()), [".gitignore", "old"]);

        let user = ["-c", "user.name=a", "-c", "user.email=a@b"];
        let commit = ["-c", "commit.gpgsign=false", "commit", "-qm", "a"];
        git(&dir, user.into_iter().chain(commit)).unwrap();
        assert!(changes(&dir).unwrap().is_empty());

        fs::write(dir.join("old"), "one\n2\n").unwrap();
        fs::write(dir.join("ignored"), "x").unwrap();
        fs::write(dir.join("sub/new"), "a\nb\n").unwrap();
        fs::write(dir.join("sub/raw"), [0, 159]).unwrap();
        let files = changes(&dir.join("sub")).unwrap();
        assert_eq!(paths(&files), ["old", "sub/new", "sub/raw"]);
        assert!(files[0].lines.contains(&line(LineKind::Removed, 2, "two")));
        assert!(files[0].lines.contains(&line(LineKind::Added, 2, "2")));
        assert_eq!(files[1].count(LineKind::Added), 2);
        assert_eq!(files[2].lines, [note("New binary file")]);

        // One at a time, from any directory of the repository.
        let one = |path: &str| patch(&dir.join("sub"), None, path);
        let old = parse(&one("old").unwrap());
        assert_eq!(old, files[..1]);
        let new = parse(&one("sub/new").unwrap());
        assert_eq!(paths(&new), ["sub/new"]);
        assert_eq!(new[0].count(LineKind::Added), 2);
        assert_eq!(one("sub/raw").unwrap_err().to_string(), "New binary file");
        assert_eq!(one(".gitignore").unwrap(), "");
        let first = patch(&dir, Some("HEAD"), "old").unwrap();
        assert_eq!(paths(&parse(&first)), ["old"]);
        assert_eq!(parse(&first)[0].count(LineKind::Added), 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
