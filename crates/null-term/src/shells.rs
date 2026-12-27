//! Finds the shells of this computer, with the Linux distributions of WSL.

/// As in `Request::SpawnPane`.
#[derive(Clone, Debug, PartialEq)]
pub struct Shell {
    pub title: String,
    pub cmd: Option<Vec<String>>,
    pub env: Vec<(String, String)>,
}

impl Shell {
    /// Runs in place of the user's own shell, so with the same integration.
    pub fn local(title: String, path: &str) -> Self {
        Self {
            title,
            cmd: None,
            env: vec![("SHELL".into(), path.into())],
        }
    }
}

/// Can take a while, as Windows may have to start WSL for it.
#[cfg(not(windows))]
pub fn find() -> Vec<Shell> {
    let list = std::fs::read_to_string("/etc/shells").unwrap_or_default();
    let mut shells = listed(&list);
    shells.retain(|shell| std::path::Path::new(&shell.env[0].1).exists());
    shells
}

#[cfg(windows)]
pub fn find() -> Vec<Shell> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    // Without it, a console window flashes up.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let shell = |title: &str, program| Shell::local(title.into(), program);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let has_pwsh = std::env::split_paths(&path).any(|dir| dir.join("pwsh.exe").exists());
    let mut shells = Vec::new();
    if has_pwsh {
        shells.push(shell("PowerShell 7", "pwsh.exe"));
    }
    shells.push(shell("Windows PowerShell", "powershell.exe"));
    shells.push(shell("Command Prompt", "cmd.exe"));
    let output = Command::new("wsl.exe")
        .args(["--list", "--quiet"])
        // Would change the encoding of the list.
        .env_remove("WSL_UTF8")
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    // Fails without WSL or without a distribution.
    if let Ok(output) = output
        && output.status.success()
    {
        shells.extend(distributions(&output.stdout));
    }
    shells
}

/// Reads the format of `/etc/shells`, which can have a shell in several directories.
#[cfg(any(not(windows), test))]
fn listed(text: &str) -> Vec<Shell> {
    let mut shells: Vec<Shell> = Vec::new();
    for path in text.lines().map(str::trim) {
        let Some((_, name)) = path.rsplit_once('/').filter(|_| path.starts_with('/')) else {
            continue;
        };
        let shell = Shell::local(format!("{name} ({path})"), path);
        if !shells.contains(&shell) {
            shells.push(shell);
        }
    }
    shells
}

/// Reads what `wsl.exe --list --quiet` prints, which is UTF-16.
#[cfg(any(windows, test))]
fn distributions(output: &[u8]) -> Vec<Shell> {
    let (units, _) = output.as_chunks();
    let units: Vec<_> = units.iter().copied().map(u16::from_le_bytes).collect();
    let text = String::from_utf16_lossy(&units);
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        // Docker keeps its own there, which have no shell for the user.
        .filter(|name| !name.is_empty() && !name.starts_with("docker-desktop"))
        .map(|name| Shell {
            title: format!("WSL: {name}"),
            cmd: Some(
                ["wsl.exe", "--distribution", name, "--cd", "~"]
                    .map(String::from)
                    .into(),
            ),
            env: Vec::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shells_are_listed_once() {
        let shells = listed("# comment\n\n/bin/zsh\n/usr/local/bin/zsh\n/bin/zsh\nzsh\n");
        let titles: Vec<_> = shells.iter().map(|shell| &*shell.title).collect();
        assert_eq!(titles, ["zsh (/bin/zsh)", "zsh (/usr/local/bin/zsh)"]);
        assert_eq!(shells[0].env, [("SHELL".into(), "/bin/zsh".into())]);
    }

    #[test]
    fn distributions_come_without_those_of_docker() {
        let text = "Ubuntu-24.04\r\ndocker-desktop\r\n\r\nMy Linux\r\n";
        let output: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let shells = distributions(&output);
        let titles: Vec<_> = shells.iter().map(|shell| &*shell.title).collect();
        assert_eq!(titles, ["WSL: Ubuntu-24.04", "WSL: My Linux"]);
        assert_eq!(shells[1].cmd.as_ref().unwrap()[2], "My Linux");
        assert!(distributions(b"").is_empty());
    }
}
