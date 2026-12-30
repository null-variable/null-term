//! Git worktrees, which let agents work on one repository side by side.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The folder around `dir` that is a repository or one of its worktrees.
pub fn root(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|dir| dir.join(".git").exists())
}

/// Whether `root` is a worktree next to a repository, and not a repository or a submodule.
pub fn is_linked(root: &Path) -> bool {
    let Ok(text) = fs::read_to_string(root.join(".git")) else {
        return false;
    };
    let git = text
        .strip_prefix("gitdir:")
        .map(|dir| Path::new(dir.trim()));
    git.and_then(Path::parent)
        .is_some_and(|dir| dir.ends_with("worktrees"))
}

/// The branch that is checked out around `dir`, or the start of the commit.
pub fn branch(dir: &Path) -> Option<String> {
    let root = root(dir)?;
    let git = root.join(".git");
    // A worktree has a file that tells where its directory is.
    let git = match fs::read_to_string(&git) {
        Ok(text) => root.join(text.strip_prefix("gitdir:")?.trim()),
        Err(_) => git,
    };
    let head = fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => Some(branch.to_owned()),
        None => head.get(..7).map(str::to_owned),
    }
}

/// Where `add` puts the worktree of a new branch: next to the repository, also when `dir` is in
/// another worktree of it.
pub fn place(dir: &Path, branch: &str) -> io::Result<PathBuf> {
    // It would take names like `@{-1}` for other branches.
    let full = format!("refs/heads/{branch}");
    if branch.starts_with('-') || git(dir, ["check-ref-format", &full]).is_err() {
        let reason = format!("\"{branch}\" cannot be the name of a branch");
        return Err(io::Error::new(io::ErrorKind::InvalidInput, reason));
    }
    let main = repository(dir)?;
    let mut name = main.file_name().unwrap_or_default().to_owned();
    name.push("-worktrees");
    Ok(main.with_file_name(name).join(branch.replace('/', "-")))
}

/// The repository itself, also when `dir` is in another worktree of it.
fn repository(dir: &Path) -> io::Result<PathBuf> {
    let list = git(dir, ["worktree", "list", "--porcelain"])?;
    // It is the first.
    let main = list.lines().find_map(|line| line.strip_prefix("worktree "));
    main.map(PathBuf::from)
        .ok_or_else(|| io::Error::other("git lists no worktrees"))
}

/// Checks out a new branch at `path`, starting from the commit that `dir` is at.
pub fn add(dir: &Path, branch: &str, path: &Path) -> io::Result<()> {
    let options = ["worktree", "add", "-b", branch, "--"].map(OsStr::new);
    git(dir, options.into_iter().chain([path.as_os_str()])).map(drop)
}

/// Whether files differ from the last commit, new ones included.
pub fn has_changes(path: &Path) -> io::Result<bool> {
    Ok(!git(path, ["status", "--porcelain"])?.is_empty())
}

/// Removes the folder but not the branch. Without `force`, fails if there are changes.
pub fn remove(path: &Path, force: bool) -> io::Result<()> {
    let options = ["worktree", "remove"].into_iter();
    let options = options.chain(force.then_some("--force")).chain(["--"]);
    // Windows cannot delete the folder that git itself runs in.
    let main = repository(path)?;
    git(&main, options.map(OsStr::new).chain([path.as_os_str()])).map(drop)
}

/// Returns what git prints. The user's own git runs, for its settings and hooks to apply.
pub(crate) fn git(
    dir: &Path,
    arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> io::Result<String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(arguments)
        .stdin(Stdio::null())
        // Reading must not get in the way of what the user or an agent does with git.
        .env("GIT_OPTIONAL_LOCKS", "0")
        // They would lead to another repository than that of `dir`.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output()?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let reason = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(reason.trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nt-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_branch_is_found_from_folders_and_worktrees() {
        let dir = folder("branch");
        let (inner, tree) = (dir.join("repo/src"), dir.join("tree"));
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir_all(dir.join("repo/.git/worktrees/tree")).unwrap();
        fs::create_dir_all(&tree).unwrap();
        fs::write(dir.join("repo/.git/HEAD"), "ref: refs/heads/feat/ui\n").unwrap();
        assert_eq!(root(&inner), Some(&*dir.join("repo")));
        assert_eq!(branch(&inner).as_deref(), Some("feat/ui"));

        fs::write(tree.join(".git"), "gitdir: ../repo/.git/worktrees/tree\n").unwrap();
        let head = dir.join("repo/.git/worktrees/tree/HEAD");
        fs::write(head, "0123456789abcdef\n").unwrap();
        assert_eq!(root(&tree), Some(&*tree));
        assert!(is_linked(&tree));
        assert!(!is_linked(&dir.join("repo")));
        assert_eq!(branch(&tree).as_deref(), Some("0123456"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn worktrees_come_and_go() {
        let dir = folder("worktree");
        let repo = dir.join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, ["init", "-q"]).unwrap();
        let commit = "-c user.name=a -c user.email=a@b -c commit.gpgsign=false \
                      commit -q --allow-empty -m first";
        git(&repo, commit.split_whitespace()).unwrap();

        for wrong in ["", "-f", "a b", "a..b", "@{-1}", "x.lock"] {
            assert!(place(&repo, wrong).is_err(), "{wrong}");
        }
        let path = place(&repo, "feat/one").unwrap();
        assert!(path.ends_with("repo-worktrees/feat-one"), "{path:?}");
        add(&repo, "feat/one", &path).unwrap();
        assert_eq!(branch(&path).as_deref(), Some("feat/one"));
        assert!(add(&repo, "feat/one", &path).is_err());
        // From a worktree, others go to the same place.
        let other = place(&path, "two").unwrap();
        assert_eq!(other.parent(), path.parent());

        assert!(!has_changes(&path).unwrap());
        fs::write(path.join("new"), "text").unwrap();
        assert!(has_changes(&path).unwrap());
        assert!(remove(&path, false).is_err());
        assert!(path.join("new").exists());
        remove(&path, true).unwrap();
        assert!(!path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
