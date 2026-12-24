//! Hosts to connect to: those in the settings and those that `ssh` knows.

use crate::FILE;
use schemars::JsonSchema;
use serde::Deserialize;
use ssh2_config::{ParseRule, SshConfig};
use std::{collections::HashSet, env, fs::File, io::BufReader, io::ErrorKind, num::NonZeroU16};

/// A host that the command palette connects to. Hosts in `~/.ssh/config` need no entry, but one
/// with the same name can add to them.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub name: String,
    #[serde(default)]
    pub kind: HostKind,
    /// Like `user@host`, or a name in `~/.ssh/config`. The same as `name` if left out.
    pub target: Option<String>,
    pub port: Option<NonZeroU16>,
    /// The private key to log in with, besides the ones that `ssh` tries anyway.
    pub identity_file: Option<String>,
    /// Where to start on the host.
    pub directory: Option<String>,
    /// What the host runs instead of the login shell.
    pub command: Option<String>,
    /// Asks before the first input, and refuses to paste.
    #[serde(default)]
    pub danger: bool,
    /// Whether the password is in the keychain of the system. Not for dangerous hosts.
    #[serde(default)]
    pub save_password: bool,
    /// For the rules for the appearance, and to search for.
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    #[default]
    Ssh,
}

impl Host {
    /// One that `ssh` finds by its name.
    pub fn named(name: String) -> Self {
        Self {
            name,
            kind: HostKind::Ssh,
            target: None,
            port: None,
            identity_file: None,
            directory: None,
            command: None,
            danger: false,
            save_password: false,
            tags: Vec::new(),
        }
    }

    fn target(&self) -> &str {
        self.target.as_deref().unwrap_or(&self.name)
    }

    pub fn uses_saved_password(&self) -> bool {
        self.save_password && !self.danger
    }

    /// Where the host leads, as written in the settings.
    pub fn address(&self) -> String {
        match self.port {
            Some(port) => format!("ssh://{}:{port}", self.target()),
            None => format!("ssh://{}", self.target()),
        }
    }

    /// The program that tells what `ssh` would connect to, with its arguments.
    pub fn query_argv(&self) -> Vec<String> {
        let mut argv = self.options();
        argv.extend(["-G".into(), self.target().into()]);
        argv
    }

    /// The program that speaks SFTP with the host, with its arguments. It has no terminal to ask
    /// for a password in, so it only logs in with a saved one or without.
    pub fn sftp_argv(&self) -> Vec<String> {
        let mut argv = self.options();
        if !self.uses_saved_password() {
            argv.extend(["-o".into(), "BatchMode=yes".into()]);
        }
        argv.extend(["-s".into(), self.target().into(), "sftp".into()]);
        argv
    }

    fn options(&self) -> Vec<String> {
        let mut argv = vec!["ssh".to_owned()];
        if let Some(port) = self.port {
            argv.extend(["-p".into(), port.to_string()]);
        }
        if let Some(file) = &self.identity_file {
            argv.extend(["-i".into(), file.clone()]);
        }
        argv
    }

    /// The program that connects, with its arguments.
    pub fn argv(&self) -> Vec<String> {
        let mut argv = self.options();
        let directory = self.directory.as_deref().map(quote);
        let command = match (directory, &self.command) {
            (None, None) => None,
            (None, Some(command)) => Some(command.clone()),
            // Without the directory, a shell is still of use.
            (Some(directory), None) => Some(format!("cd {directory}; exec \"$SHELL\" -l")),
            (Some(directory), Some(command)) => Some(format!("cd {directory} && {command}")),
        };
        if command.is_some() {
            argv.push("-t".into());
        }
        argv.push(self.target().into());
        argv.extend(command);
        argv
    }
}

/// Makes a path one word for the host's shell, which still finds the home directory.
fn quote(path: &str) -> String {
    let (home, rest) = match path.strip_prefix("~/") {
        Some(rest) => ("~/", rest),
        None if path == "~" => return path.into(),
        None => ("", path),
    };
    format!("{home}'{}'", rest.replace('\'', r"'\''"))
}

pub(crate) fn check(hosts: &[Host]) -> Result<(), String> {
    let mut names = HashSet::new();
    for host in hosts {
        let name = &host.name;
        if !names.insert(name) {
            return Err(format!("{FILE}: there are two hosts \"{name}\""));
        }
        let target = host.target();
        // `ssh` would take a dash for an option.
        if target.is_empty()
            || target.starts_with('-')
            || target.contains(|char: char| char.is_whitespace() || char.is_control())
        {
            return Err(format!("{FILE}: \"{target}\" is not a host to connect to"));
        }
        let has_blank_command = (host.command.as_deref())
            .is_some_and(|command| command.trim().is_empty() || command.starts_with('-'));
        if has_blank_command {
            return Err(format!("{FILE}: the host \"{name}\" has no valid command"));
        }
    }
    Ok(())
}

/// Adds the hosts in `~/.ssh/config` to those in the settings, which win.
pub fn all_hosts(settings: &[Host]) -> Vec<Host> {
    let mut hosts = settings.to_vec();
    let Some(home) = env::home_dir() else {
        return hosts;
    };
    let file = match File::open(home.join(".ssh").join("config")) {
        Ok(file) => file,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                eprintln!("could not read ~/.ssh/config: {error}");
            }
            return hosts;
        }
    };
    let rules = ParseRule::ALLOW_UNKNOWN_FIELDS;
    let parsed = SshConfig::default()
        .home_dir(home)
        .parse(&mut BufReader::new(file), rules);
    match parsed {
        Ok(config) => add(&mut hosts, &config),
        Err(error) => eprintln!("could not read ~/.ssh/config: {error}"),
    }
    hosts
}

fn add(hosts: &mut Vec<Host>, config: &SshConfig) {
    for clause in config.get_hosts().iter().flat_map(|host| &host.pattern) {
        let name = &clause.pattern;
        let is_pattern = clause.negated || name.contains(['*', '?']);
        if !is_pattern && hosts.iter().all(|host| host.name != *name) {
            let host = Host::named(name.clone());
            if check(std::slice::from_ref(&host)).is_ok() {
                hosts.push(host);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(text: &str) -> Host {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn ssh_gets_what_the_host_sets() {
        assert_eq!(host("name = 'web'").argv(), ["ssh", "web"]);
        let files = host("name = 'web'\nport = 2222\ndirectory = '/srv'").sftp_argv();
        let batch = [
            "ssh",
            "-p",
            "2222",
            "-o",
            "BatchMode=yes",
            "-s",
            "web",
            "sftp",
        ];
        assert_eq!(files, batch);
        let files = host("name = 'web'\nsave_password = true").sftp_argv();
        assert_eq!(files, ["ssh", "-s", "web", "sftp"]);
        let full = host(
            "name = 'web'\ntarget = 'me@web-1'\nport = 2222\nidentity_file = '~/.ssh/web'\n\
             directory = \"~/it's here\"\ncommand = 'tmux attach'",
        );
        assert_eq!(
            full.argv(),
            [
                "ssh",
                "-p",
                "2222",
                "-i",
                "~/.ssh/web",
                "-t",
                "me@web-1",
                r"cd ~/'it'\''s here' && tmux attach"
            ]
        );
        let started = host("name = 'web'\ndirectory = '~'").argv();
        assert_eq!(started, ["ssh", "-t", "web", "cd ~; exec \"$SHELL\" -l"]);
    }

    #[test]
    fn hosts_that_ssh_would_misread_are_refused() {
        for text in [
            "name = '-oProxyCommand=true'",
            "name = 'web'\ntarget = '-l'",
            "name = 'my web'",
            "name = ''",
            "name = 'web'\ncommand = ' '",
        ] {
            assert!(check(&[host(text)]).is_err(), "{text}");
        }
        let web = host("name = 'web'");
        assert!(check(&[web.clone(), web]).is_err());
        assert!(check(&[host("name = 'my web'\ntarget = 'web'")]).is_ok());
    }

    #[test]
    fn hosts_of_ssh_are_added_without_patterns() {
        let text = "Host web db\n  User me\nHost * !old 10.0.0.?\n  Port 22\nHost web extra\n";
        let config = SshConfig::default()
            .parse(&mut text.as_bytes(), ParseRule::STRICT)
            .unwrap();
        let mut hosts = vec![host("name = 'db'\ndanger = true")];
        add(&mut hosts, &config);
        let names: Vec<_> = hosts.iter().map(|host| host.name.as_str()).collect();
        assert_eq!(names, ["db", "web", "extra"]);
        assert!(hosts[0].danger);
    }
}
