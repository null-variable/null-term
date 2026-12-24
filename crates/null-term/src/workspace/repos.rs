//! The repositories and worktrees that the panes of a window are in.

use agent::worktree;
use mux_protocol::PaneId;
use std::path::PathBuf;

#[derive(Debug, PartialEq)]
pub(super) struct Repo {
    pub root: PathBuf,
    pub branch: Option<String>,
    /// Whether it is a worktree that can be removed.
    pub is_linked: bool,
    pub panes: Vec<PaneId>,
}

/// In the order of the panes, leaving out those that are in none. Reads files.
pub(super) fn find(dirs: Vec<(PaneId, PathBuf)>) -> Vec<Repo> {
    let mut repos: Vec<Repo> = Vec::new();
    for (pane, dir) in dirs {
        let Some(root) = worktree::root(&dir) else {
            continue;
        };
        match repos.iter_mut().find(|repo| repo.root == root) {
            Some(repo) => repo.panes.push(pane),
            None => repos.push(Repo {
                root: root.into(),
                branch: worktree::branch(root),
                is_linked: worktree::is_linked(root),
                panes: vec![pane],
            }),
        }
    }
    repos
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn panes_are_grouped_by_their_repository() {
        let dir = std::env::temp_dir().join(format!("nt-repos-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (one, two) = (dir.join("one"), dir.join("two"));
        for (repo, branch) in [(&one, "main"), (&two, "feat/x")] {
            fs::create_dir_all(repo.join(".git")).unwrap();
            fs::create_dir_all(repo.join("src")).unwrap();
            fs::write(
                repo.join(".git/HEAD"),
                format!("ref: refs/heads/{branch}\n"),
            )
            .unwrap();
        }
        let dirs = vec![(1, two.join("src")), (2, one.clone()), (3, two.clone())];
        let repo = |root, branch: &str, panes| Repo {
            root,
            branch: Some(branch.into()),
            is_linked: false,
            panes,
        };
        let expected = [repo(two, "feat/x", vec![1, 3]), repo(one, "main", vec![2])];
        assert_eq!(find(dirs), expected);
        fs::remove_dir_all(&dir).unwrap();
    }
}
