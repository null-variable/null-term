//! Passwords and passphrases for SSH, kept in the keychain of the system, and given to `ssh` when it asks.
//!
//! `ssh` runs this program for each question, as its `SSH_ASKPASS`.

use anyhow::{Context, Result, bail};
use config::Host;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

/// Names the host that `ssh` connects to. This program answers a question if it is set.
pub const HOST_ENV: &str = "NULL_TERM_ASKPASS_HOST";
/// A file that is there until the saved password was used, as a wrong one would fail again.
const UNUSED_ENV: &str = "NULL_TERM_ASKPASS_UNUSED";

/// What `ssh` needs in its environment to get the saved password.
pub fn environment(host: &Host) -> Result<Vec<(String, String)>> {
    let program = std::env::current_exe()?;
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let unused =
        std::env::temp_dir().join(format!("null-term-askpass-{}-{time}", std::process::id()));
    File::create_new(&unused)?;
    let text = |path: &Path| path.to_str().map(str::to_owned).context("not UTF-8");
    Ok(vec![
        ("SSH_ASKPASS".into(), text(&program)?),
        // Otherwise `ssh` asks in the terminal by itself.
        ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
        (HOST_ENV.into(), host.name.clone()),
        (UNUSED_ENV.into(), text(&unused)?),
    ])
}

/// Prints the answer for `ssh`. All but the password of the host comes from the user.
pub fn answer(name: &str, question: &str) -> Result<()> {
    let hint = std::env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
    // Only tells something, like to touch a security key.
    if hint == "none" {
        eprintln!("{question}");
        return Ok(());
    }
    let saved = match saved_answer(name, question) {
        Ok(saved) => saved,
        Err(error) => {
            eprintln!("null-term: no saved password: {error:#}");
            None
        }
    };
    let answer = match saved {
        Some(password) => password,
        None if hint == "confirm" || question.contains("(yes/no") => ask_visibly(question)?,
        None => rpassword::prompt_password(question)?,
    };
    println!("{answer}");
    Ok(())
}

fn saved_answer(name: &str, question: &str) -> Result<Option<String>> {
    // Spares the rest for most other questions.
    let lower = question.to_lowercase();
    if !lower.contains("password") && !lower.contains("passphrase") {
        return Ok(None);
    }
    let dir = config::dir().context("found no directory for the settings")?;
    let config = config::load(&dir).map_err(anyhow::Error::msg)?;
    let host = config.hosts.iter().find(|host| host.name == name);
    let Some(host) = host.filter(|host| host.uses_saved_password()) else {
        return Ok(None);
    };
    // The server must never get the passphrase of a key.
    let is_asked = if let Some(file) = &host.identity_file {
        let home = std::env::home_dir().context("found no home directory")?;
        asks_for_passphrase(question, file, &home.to_string_lossy())
    } else {
        let (user, address) = login(host)?;
        asks_for_password(question, &user, &address)
    };
    if !is_asked {
        return Ok(None);
    }
    let Some(unused) = std::env::var_os(UNUSED_ENV) else {
        return Ok(None);
    };
    if fs::remove_file(unused).is_err() {
        return Ok(None);
    }
    load(host).map(Some)
}

/// The user and the host that `ssh` shows in its questions.
fn login(host: &Host) -> Result<(String, String)> {
    let argv = host.query_argv();
    let output = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() {
        bail!("ssh -G failed");
    }
    let output = String::from_utf8(output.stdout)?;
    let value = |key| {
        let mut lines = output.lines().filter_map(|line| line.split_once(' '));
        lines.find(|(name, _)| *name == key).map(|(_, value)| value)
    };
    let user = value("user").context("ssh named no user")?;
    let address = value("hostkeyalias").or_else(|| value("hostname"));
    Ok((user.into(), address.context("ssh named no host")?.into()))
}

/// Not for a jump host, a key's passphrase or a one-time code, which look different.
fn asks_for_password(question: &str, user: &str, host: &str) -> bool {
    let question = question.trim().to_lowercase();
    let login = format!("{user}@{host}").to_lowercase();
    question == format!("{login}'s password:")
        // From the server, like those that use PAM.
        || question == format!("({login}) password:")
        || question == format!("({login}) password for {login}:")
}

/// Only for the key in `file`, whose path `ssh` shows in full, but not more than 100 bytes of it.
fn asks_for_passphrase(question: &str, file: &str, home: &str) -> bool {
    let path = match file.strip_prefix("~/") {
        Some(rest) => format!("{home}/{rest}"),
        None => file.to_owned(),
    };
    let shown = &path.as_bytes()[..path.len().min(100)];
    let shown = String::from_utf8_lossy(shown);
    question.trim() == format!("Enter passphrase for key '{shown}':")
}

fn ask_visibly(question: &str) -> Result<String> {
    let (input, output) = if cfg!(windows) {
        ("CONIN$", "CONOUT$")
    } else {
        ("/dev/tty", "/dev/tty")
    };
    let open = |path| OpenOptions::new().read(true).write(true).open(path);
    write!(open(output)?, "{question}")?;
    let mut line = String::new();
    BufReader::new(open(input)?).read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).into())
}

/// These wait for the system, which may ask the user first.
#[cfg(not(test))]
mod store {
    use anyhow::Result;
    use config::Host;
    use keyring::v1::Entry;

    /// By the address, so a host that now leads elsewhere does not get the password.
    fn entry(host: &Host) -> Result<Entry> {
        Ok(Entry::new("null-term", &host.address())?)
    }

    pub fn load(host: &Host) -> Result<String> {
        Ok(entry(host)?.get_password()?)
    }

    pub fn save(host: &Host, password: &str) -> Result<()> {
        Ok(entry(host)?.set_password(password)?)
    }

    pub fn delete(host: &Host) -> Result<()> {
        Ok(entry(host)?.delete_credential()?)
    }
}

/// Keeps tests out of the user's keychain.
#[cfg(test)]
mod store {
    use anyhow::{Context, Result};
    use config::Host;
    use std::{collections::HashMap, sync::Mutex};

    static SAVED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    pub fn load(host: &Host) -> Result<String> {
        let saved = SAVED.lock().unwrap();
        let password = saved.as_ref().and_then(|saved| saved.get(&host.address()));
        password.cloned().context("not saved")
    }

    pub fn save(host: &Host, password: &str) -> Result<()> {
        let mut saved = SAVED.lock().unwrap();
        let saved = saved.get_or_insert_default();
        saved.insert(host.address(), password.into());
        Ok(())
    }

    pub fn delete(host: &Host) -> Result<()> {
        let mut saved = SAVED.lock().unwrap();
        let removed = saved.get_or_insert_default().remove(&host.address());
        removed.map(drop).context("not saved")
    }
}

pub use store::{delete, load, save};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_password_of_the_host_is_given() {
        let asks = |question| asks_for_password(question, "me", "Web-1");
        assert!(asks("me@web-1's password: "));
        assert!(asks("(me@web-1) Password: "));
        assert!(asks("(me@web-1) Password for me@web-1:"));
        for other in [
            "me@jump's password: ",
            "root@web-1's password: ",
            "(me@web-1) Verification code: ",
            "(me@web-1) One-time password: ",
            "Enter me@web-1's new password: ",
            "Enter passphrase for key '/me/password': ",
            "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
        ] {
            assert!(!asks(other), "{other}");
        }
    }

    #[test]
    fn only_the_passphrase_of_the_key_is_given() {
        let asks = |question| asks_for_passphrase(question, "~/.ssh/web", "/me");
        assert!(asks("Enter passphrase for key '/me/.ssh/web': "));
        for other in [
            "Enter passphrase for key '/me/.ssh/other': ",
            "me@web-1's password: ",
            "(me@web-1) Enter passphrase for key '/me/.ssh/web': ",
        ] {
            assert!(!asks(other), "{other}");
        }
        let long = format!("/{}", "k".repeat(120));
        let question = format!("Enter passphrase for key '{}': ", &long[..100]);
        assert!(asks_for_passphrase(&question, &long, "/me"));
    }
}
