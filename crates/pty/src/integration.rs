//! Makes shells report their directory and prompts, without touching the user's startup files.

use portable_pty::CommandBuilder;
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::Path,
};

const POWERSHELL: &str = include_str!("../../../assets/shell/powershell.ps1");
const FILES: [(&str, &str); 3] = [
    ("zsh/.zshenv", include_str!("../../../assets/shell/zshenv")),
    ("bash.sh", include_str!("../../../assets/shell/bash.sh")),
    (
        "fish/vendor_conf.d/null-term.fish",
        include_str!("../../../assets/shell/fish.fish"),
    ),
];

/// Writes the scripts that shells load into `dir`, which must be an absolute path.
pub fn install(dir: &Path) -> io::Result<()> {
    for (name, text) in FILES {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().expect("the path has a directory"))?;
        fs::write(path, text)?;
    }
    Ok(())
}

/// The name of the program at a path, in lower case and without `.exe`.
pub(crate) fn shell_name(path: &str) -> String {
    let name = Path::new(path).file_stem().and_then(OsStr::to_str);
    name.unwrap_or_default().to_ascii_lowercase()
}

/// Has `shell` load its script from `dir`. Other shells run as they are.
pub(crate) fn inject(command: &mut CommandBuilder, shell: &str, dir: &Path) {
    let args: Vec<OsString> = match &*shell_name(shell) {
        "pwsh" | "powershell" => {
            // Has to come first.
            let login = cfg!(unix).then_some("-Login");
            let rest = ["-NoExit", "-Command", POWERSHELL];
            login.into_iter().chain(rest).map(Into::into).collect()
        }
        // Ports of the others report paths that Windows does not know.
        _ if cfg!(windows) => return,
        "bash" => vec!["--rcfile".into(), dir.join("bash.sh").into()],
        "zsh" => {
            if let Some(old) = command.get_env("ZDOTDIR").map(OsStr::to_owned) {
                command.env("NULL_TERM_ZDOTDIR", old);
            }
            command.env("ZDOTDIR", dir.join("zsh"));
            return;
        }
        "fish" => {
            let old = command.get_env("XDG_DATA_DIRS").map(OsStr::to_owned);
            if let Some(old) = &old {
                command.env("NULL_TERM_XDG_DATA_DIRS", old);
            }
            let mut dirs = dir.as_os_str().to_owned();
            dirs.push(":");
            // The default of the XDG specification.
            dirs.push(old.unwrap_or_else(|| "/usr/local/share:/usr/share".into()));
            command.env("XDG_DATA_DIRS", dirs);
            return;
        }
        _ => return,
    };
    let argv = command.get_argv_mut();
    if argv.is_empty() {
        argv.push(shell.into());
    }
    argv.extend(args);
}
