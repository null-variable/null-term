//! Asks the user about host keys that `ssh` does not know, where it has no terminal to ask in.
//!
//! `ssh` runs this program for its question, as its `SSH_ASKPASS`, and keeps the keys itself.

use anyhow::{Context, Result, ensure};
use std::process::{Command, Stdio};

/// The fingerprint that the user trusts. This program answers a question if it is set.
pub const TRUSTED_ENV: &str = "NULL_TERM_TRUSTED_KEY";
/// Stands for no fingerprint, as Windows has no empty variables.
const NOTHING: &str = "none";

#[derive(Debug, Clone, PartialEq)]
pub struct HostKey {
    /// As `ssh` names it, which can be a host on the way.
    pub server: String,
    pub fingerprint: String,
    /// Whether `ssh` knows another key for the host. It refuses to connect then.
    pub is_changed: bool,
}

/// Whether `ssh` failed because of the key of a host.
pub fn is_refused(problem: &str) -> bool {
    problem.contains("Host key verification failed")
}

/// Has `ssh` tell which key it does not accept. It adds the key to the known ones if that has the
/// `trusted` fingerprint. `argv` is what failed to connect. Waits for the host.
pub fn check(argv: &[String], trusted: Option<&str>) -> Result<Option<HostKey>> {
    let (program, args) = argv.split_first().context("no program to connect with")?;
    let mut command = Command::new(program);
    // The first value of an option counts. Nothing but the key matters, so it does not log in.
    for option in [
        "BatchMode=no",
        "PreferredAuthentications=none",
        "ConnectTimeout=15",
        "LogLevel=ERROR",
    ] {
        command.args(["-o", option]);
    }
    command
        .args(args)
        .env("SSH_ASKPASS", std::env::current_exe()?)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env(TRUSTED_ENV, trusted.unwrap_or(NOTHING))
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    #[cfg(windows)]
    {
        // Without it, a console window flashes up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    let output = command.output().context("could not run ssh")?;
    Ok(find(&String::from_utf8_lossy(&output.stderr)))
}

/// Prints the answer for `ssh`, and passes its question on to `check`.
pub fn answer(trusted: &str, question: &str) -> Result<()> {
    ensure!(question.contains("(yes/no"), "only answers about host keys");
    eprintln!("{question}");
    let is_trusted = fingerprint(question) == Some(trusted);
    println!("{}", if is_trusted { "yes" } else { "no" });
    Ok(())
}

fn fingerprint(said: &str) -> Option<&str> {
    let mut words = said.split_whitespace();
    let word = words.find(|word| word.starts_with("SHA256:") || word.starts_with("MD5:"))?;
    Some(word.trim_end_matches('.'))
}

fn find(said: &str) -> Option<HostKey> {
    let between = |start, end| Some(said.split_once(start)?.1.split_once(end)?.0);
    let changed = between("Host key for ", " has changed");
    let server = changed.or_else(|| between("authenticity of host '", "' can't be"))?;
    Some(HostKey {
        server: server.into(),
        fingerprint: fingerprint(said)?.into(),
        is_changed: changed.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_found_in_what_ssh_says() {
        let key = |server: &str, is_changed| HostKey {
            server: server.into(),
            fingerprint: "SHA256:bE+h/x".into(),
            is_changed,
        };
        for fingerprint in ["is: SHA256:bE+h/x", "is SHA256:bE+h/x."] {
            let new = format!(
                "The authenticity of host '[web]:22 ([::1]:22)' can't be established.\r\n\
                 ED25519 key fingerprint {fingerprint}\r\n\
                 Are you sure you want to continue connecting (yes/no/[fingerprint])? "
            );
            assert_eq!(find(&new), Some(key("[web]:22 ([::1]:22)", false)));
        }
        let changed = "The fingerprint for the ED25519 key sent by the remote host is\r\n\
                       SHA256:bE+h/x.\r\n\
                       Host key for web has changed and you have requested strict checking.\r\n\
                       Host key verification failed.\r\n";
        assert_eq!(find(changed), Some(key("web", true)));
        assert_eq!(find("Permission denied (publickey)."), None);
    }
}
