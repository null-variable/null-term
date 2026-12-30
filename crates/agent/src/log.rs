//! The commits of the branch that is checked out.

use crate::worktree::git;
use std::{io, path::Path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    pub author: String,
    /// In seconds since 1970.
    pub time: u64,
    /// The branches and tags that are at it.
    pub refs: String,
    pub subject: String,
}

/// The newest ones first.
pub fn commits(root: &Path, most: usize) -> io::Result<Vec<Commit>> {
    if git(root, ["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() {
        return Ok(Vec::new());
    }
    let most = format!("--max-count={most}");
    let format = "--format=%H%x00%an%x00%ct%x00%D%x00%s";
    let options = [
        "log",
        "-z",
        "--no-color",
        "--no-show-signature",
        &most,
        format,
    ];
    let text = git(root, options)?;
    let fields: Vec<_> = text.split('\0').collect();
    let (commits, _) = fields.as_chunks::<5>();
    let commits = commits
        .iter()
        .map(|[id, author, time, refs, subject]| Commit {
            id: (*id).into(),
            author: (*author).into(),
            time: time.parse().unwrap_or_default(),
            refs: (*refs).into(),
            subject: (*subject).into(),
        });
    Ok(commits.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::of_commit;
    use std::fs;

    #[test]
    fn commits_come_with_their_changes() {
        let dir = std::env::temp_dir().join(format!("nt-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, ["init", "-q", "-b", "main"]).unwrap();
        assert_eq!(commits(&dir, 9).unwrap(), []);
        let run = |arguments: &[&str]| {
            let user = ["-c", "user.name=An Na", "-c", "user.email=a@b"];
            let user = user.iter().chain(&["-c", "commit.gpgsign=false"]);
            git(&dir, user.chain(arguments)).unwrap();
        };
        let commit = |file: &str, subject: &str| {
            fs::write(dir.join(file), "one\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-qm", subject]);
        };
        commit("a", "first");
        run(&["checkout", "-qb", "side"]);
        commit("b", "on the side");
        run(&["checkout", "-q", "main"]);
        commit("c", "second");
        run(&["merge", "-q", "--no-ff", "-m", "merge it", "side"]);

        let found = commits(&dir, 9).unwrap();
        assert_eq!(found.len(), 4);
        assert_eq!(
            (&*found[0].subject, &*found[0].author),
            ("merge it", "An Na")
        );
        assert!(found[0].refs.contains("main") && found[0].time > 0);
        assert_eq!(found[3].subject, "first");
        assert_eq!(commits(&dir, 1).unwrap(), found[..1]);
        let paths = |commit: &Commit| {
            let files = of_commit(&dir, &commit.id).unwrap().into_iter();
            files.map(|file| file.path).collect::<Vec<_>>()
        };
        assert_eq!(paths(&found[0]), ["b"]);
        assert_eq!(paths(&found[3]), ["a"]);
        assert!(of_commit(&dir, "--output=x").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
