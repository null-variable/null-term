//! Hosts to connect to: those in the settings and those that `ssh` knows.

use crate::FILE;
use schemars::JsonSchema;
use serde::Deserialize;
use ssh2_config::{ParseRule, SshConfig};
use std::{
    collections::HashSet, env, fs::File, io::BufReader, io::ErrorKind, num::NonZeroU16, path::Path,
};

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
    /// Whether the password is in the keychain of the system. With an `identity_file`, it is the
    /// passphrase of that key. Not for dangerous hosts.
    #[serde(default)]
    pub save_password: bool,
    /// Connects over FTP without encryption, so everybody on the way can read the password and the
    /// files. Only for `kind = "ftp"`.
    #[serde(default)]
    pub allow_plain_ftp: bool,
    /// Whether every pane on the host is recorded from the start.
    #[serde(default)]
    pub record: bool,
    /// For the rules for the appearance, and to search for.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Ports that the sidebar forwards over `ssh`, written as for its options: `L 8080:localhost:80`
    /// for a port here that leads to the host, `R 9000:localhost:3000` for one there that leads
    /// here, and `D 1080` for a SOCKS proxy.
    #[serde(default)]
    pub forwards: Vec<String>,
    /// More arguments for `ssh`, from one that the user typed.
    #[serde(skip)]
    pub ssh_options: Vec<String>,
    /// What to run on the host to speak SFTP with another one, which `ssh` there leads to.
    #[serde(skip)]
    pub sftp_command: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    #[default]
    Ssh,
    /// Only has files. Encrypted with TLS, unless `allow_plain_ftp` is set.
    Ftp,
}

/// Lets `ssh` on the host use the keys of this computer.
const FORWARD_AGENT: &str = "-A";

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
            allow_plain_ftp: false,
            record: false,
            tags: Vec::new(),
            forwards: Vec::new(),
            ssh_options: Vec::new(),
            sftp_command: None,
        }
    }

    /// Where an `ssh` with these arguments, started in `cwd`, has a session. `None` if it only
    /// runs a command there or does something else.
    pub fn of_ssh(argv: &[String], cwd: Option<&Path>) -> Option<Self> {
        let mut args = argv.iter().skip(1).map(String::as_str);
        let (mut target, mut options) = (None, Vec::new());
        let (mut has_terminal, mut has_command) = (false, false);
        while let Some(arg) = args.next() {
            let Some(flags) = arg.strip_prefix('-') else {
                if target.is_some() {
                    has_command = true;
                    break;
                }
                target = Some(arg);
                continue;
            };
            if flags == "-" {
                target = target.or_else(|| args.next());
                has_command = args.next().is_some();
                break;
            }
            for (at, flag) in flags.char_indices() {
                match flag {
                    'G' | 'N' | 'O' | 'Q' | 'V' | 'W' | 's' => return None,
                    't' => has_terminal = true,
                    '4' | '6' | 'A' | 'C' | 'K' | 'k' => options.push(format!("-{flag}")),
                    _ => {}
                }
                if !"BDEFIJLPRSbceilmopw".contains(flag) {
                    continue;
                }
                let value = match &flags[at + flag.len_utf8()..] {
                    "" => args.next()?,
                    value => value,
                };
                let is_dropped = match flag {
                    // The ports are taken by the session, and the log and escape key are its own.
                    'D' | 'E' | 'L' | 'R' | 'e' | 'w' => true,
                    'o' => is_for_session(value),
                    _ => false,
                };
                if !is_dropped {
                    let is_file = matches!(flag, 'F' | 'S' | 'i') && value != "none";
                    let is_relative = is_file && !value.starts_with(['/', '~', '%']);
                    let full = cwd.filter(|_| is_relative).map(|cwd| cwd.join(value));
                    let full = full.and_then(|path| path.into_os_string().into_string().ok());
                    options.extend([format!("-{flag}"), full.unwrap_or_else(|| value.into())]);
                }
                break;
            }
        }
        if has_command && !has_terminal {
            return None;
        }
        let target = target?;
        let mut words = vec!["ssh"];
        words.extend(options.iter().map(String::as_str));
        words.push(target);
        let name = words.join(" ");
        let host = Self {
            target: Some(target.into()),
            ssh_options: options,
            ..Self::named(name)
        };
        check(std::slice::from_ref(&host)).ok()?;
        Some(host)
    }

    /// Whether `ssh` gets there in the same way.
    pub fn is_same_place(&self, other: &Self) -> bool {
        let options = |host: &Self| {
            let mut options = host.options();
            options.retain(|option| option != FORWARD_AGENT);
            options
        };
        self.kind == other.kind
            && self.target() == other.target()
            && options(self) == options(other)
    }

    /// The last of `hops`, each of which `ssh` reaches from the one before and the first from this
    /// host. That way the keys and settings on the hosts count, as they do in the terminal.
    pub fn through(mut self, typed: &Self, hops: &[Self]) -> Self {
        let forwards = |host: &Self| {
            host.ssh_options
                .iter()
                .any(|option| option == FORWARD_AGENT)
        };
        if forwards(typed) && !forwards(&self) {
            self.ssh_options.push(FORWARD_AGENT.into());
        }
        // The name may be what `ssh` connects to.
        self.target = Some(self.target().to_owned());
        for hop in hops {
            self.name = format!("{} → {}", self.name, hop.name);
        }
        self.directory = None;
        self.sftp_command = hops.iter().rev().fold(None, |sftp_command, hop| {
            let hop = Self {
                sftp_command,
                ..hop.clone()
            };
            let argv = hop.sftp_argv();
            // Only fails for zeros, which no terminal shows.
            shlex::try_join(argv.iter().map(String::as_str)).ok()
        });
        self
    }

    fn target(&self) -> &str {
        self.target.as_deref().unwrap_or(&self.name)
    }

    /// The target without the user.
    pub fn server(&self) -> &str {
        let target = self.target();
        target.rsplit_once('@').map_or(target, |(_, server)| server)
    }

    pub fn uses_saved_password(&self) -> bool {
        self.save_password && !self.danger
    }

    /// What the saved password is for: the private key, or else where the host leads. Both are as
    /// written in the settings.
    pub fn address(&self) -> String {
        if let Some(file) = &self.identity_file {
            return format!("key:{file}");
        }
        // A password for an encrypted connection must not get into a plain one.
        let scheme = match self.kind {
            HostKind::Ssh => "ssh",
            HostKind::Ftp if self.allow_plain_ftp => "ftp",
            HostKind::Ftp => "ftps",
        };
        match self.port {
            Some(port) => format!("{scheme}://{}:{port}", self.target()),
            None => format!("{scheme}://{}", self.target()),
        }
    }

    /// The user and the host for FTP. Servers for everybody know the user `anonymous`.
    pub fn ftp_login(&self) -> (&str, &str) {
        let target = self.target();
        target.rsplit_once('@').unwrap_or(("anonymous", target))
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
        argv.extend(match &self.sftp_command {
            Some(command) => ["-T".into(), self.target().into(), command.clone()],
            None => ["-s".into(), self.target().into(), "sftp".into()],
        });
        argv
    }

    /// The program that runs `command` on the host, with its arguments. Like `sftp_argv`, it has no
    /// terminal to ask for a password in.
    pub fn command_argv(&self, command: &str) -> Vec<String> {
        let mut argv = self.options();
        if !self.uses_saved_password() {
            argv.extend(["-o".into(), "BatchMode=yes".into()]);
        }
        // Tells when the host is gone, as nothing else would.
        argv.extend(["-o".into(), "ServerAliveInterval=15".into(), "-T".into()]);
        argv.extend([self.target().into(), command.into()]);
        argv
    }

    /// The program that only forwards the port, with its arguments. `None` if `forward` is not
    /// written as in the settings.
    pub fn forward_argv(&self, forward: &str) -> Option<Vec<String>> {
        let (kind, ports) = split_forward(forward)?;
        let mut argv = self.options();
        // Ends when it cannot do its work, rather than look as if it did.
        for option in ["ExitOnForwardFailure=yes", "ServerAliveInterval=15"] {
            argv.extend(["-o".into(), option.into()]);
        }
        argv.extend(["-N".into(), format!("-{kind}"), ports.into()]);
        argv.push(self.target().into());
        Some(argv)
    }

    fn options(&self) -> Vec<String> {
        let mut argv = vec!["ssh".to_owned()];
        if let Some(port) = self.port {
            argv.extend(["-p".into(), port.to_string()]);
        }
        if let Some(file) = &self.identity_file {
            argv.extend(["-i".into(), file.clone()]);
        }
        argv.extend(self.ssh_options.iter().cloned());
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

/// The option of `ssh` and its value.
fn split_forward(forward: &str) -> Option<(&str, &str)> {
    let (kind, ports) = forward.split_once(' ')?;
    if ports.contains(|char: char| char.is_whitespace() || char.is_control()) {
        return None;
    }
    // The colons of an IPv6 address are in brackets.
    let mut is_address = false;
    let parts = ports.split(|char| {
        match char {
            '[' => is_address = true,
            ']' => is_address = false,
            _ => {}
        }
        char == ':' && !is_address
    });
    let parts: Vec<_> = parts.collect();
    let is_port = |port: &str| port.parse::<NonZeroU16>().is_ok();
    let is_valid = match (kind, &*parts) {
        ("D", [port] | [_, port]) => is_port(port),
        ("L" | "R", [from, host, to] | [_, from, host, to]) => {
            is_port(from) && !host.is_empty() && is_port(to)
        }
        _ => false,
    };
    is_valid.then_some((kind, ports))
}

/// Whether what `-o` sets would get in the way of another connection to the host.
fn is_for_session(option: &str) -> bool {
    let key = option.trim_start().split(['=', ' ', '\t']).next();
    let key = key.unwrap_or_default().to_ascii_lowercase();
    matches!(
        &*key,
        "batchmode"
            | "dynamicforward"
            | "forkafterauthentication"
            | "localcommand"
            | "localforward"
            | "remotecommand"
            | "remoteforward"
            | "requesttty"
            | "sessiontype"
            | "stdinnull"
            | "tunnel"
    )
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
        let mut forwards = HashSet::new();
        for forward in &host.forwards {
            if split_forward(forward).is_none() {
                return Err(format!(
                    "{FILE}: \"{forward}\" of the host \"{name}\" is not like \"L 8080:localhost:80\", \
                     \"R 9000:localhost:3000\" or \"D 1080\""
                ));
            }
            if !forwards.insert(forward) {
                return Err(format!(
                    "{FILE}: the host \"{name}\" has \"{forward}\" twice"
                ));
            }
        }
        match host.kind {
            HostKind::Ftp if !host.forwards.is_empty() => {
                return Err(format!(
                    "{FILE}: the host \"{name}\" is for FTP, which cannot forward ports"
                ));
            }
            HostKind::Ssh if host.allow_plain_ftp => {
                return Err(format!(
                    "{FILE}: the host \"{name}\" needs kind = \"ftp\" for allow_plain_ftp"
                ));
            }
            HostKind::Ftp if host.identity_file.is_some() || host.command.is_some() => {
                return Err(format!(
                    "{FILE}: the host \"{name}\" is for FTP, which has no private key or command"
                ));
            }
            HostKind::Ftp if <[&str; 2]>::from(host.ftp_login()).contains(&"") => {
                return Err(format!("{FILE}: \"{target}\" is not a host to connect to"));
            }
            _ => {}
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
    use std::path::MAIN_SEPARATOR;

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
        let mux = host("name = 'web'\nport = 2222\ncommand = 'top'")
            .command_argv("null-term mux --stdio");
        assert_eq!(
            mux.join(" "),
            "ssh -p 2222 -o BatchMode=yes -o ServerAliveInterval=15 -T web null-term mux --stdio"
        );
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

    fn typed(line: &str) -> Option<Host> {
        let argv: Vec<_> = line.split(' ').map(str::to_owned).collect();
        Host::of_ssh(&argv, Some(Path::new("/work")))
    }

    #[test]
    fn files_come_from_where_a_typed_ssh_leads() {
        for (line, options, target) in [
            ("ssh web", "", "web"),
            ("/usr/bin/ssh -p2222 me@web", "-p 2222 ", "me@web"),
            ("ssh web -vp 2222 -l me", "-p 2222 -l me ", "web"),
            (
                "ssh -i key.pem -F ~/conf web",
                "-i /work/key.pem -F ~/conf ",
                "web",
            ),
            ("ssh -4AL 80:localhost:80 -D 1080 web", "-4 -A ", "web"),
            (
                "ssh -J hop -o LocalForward=1 -oUser=me web",
                "-J hop -o User=me ",
                "web",
            ),
            ("ssh -t web tmux attach -s", "", "web"),
            ("ssh -- web", "", "web"),
        ] {
            let host = typed(line).expect(line);
            let options = options.replace("/work/", &format!("/work{MAIN_SEPARATOR}"));
            let argv = format!("ssh {options}-o BatchMode=yes -s {target} sftp");
            assert_eq!(host.sftp_argv().join(" "), argv, "{line}");
        }
        for line in [
            "ssh",
            "ssh -p",
            "ssh web ls -t",
            "ssh web -- ls",
            "ssh -N -L 80:localhost:80 web",
            "ssh -O exit web",
            "ssh -V",
            "ssh -s web sftp",
        ] {
            assert_eq!(typed(line), None, "{line}");
        }
    }

    #[test]
    fn files_come_through_the_hosts_in_between() {
        let web = host("name = 'web'\ntarget = 'me@web'\ndirectory = '/srv'");
        let first = typed("ssh -A me@web").unwrap();
        assert!(web.is_same_place(&first));
        let hop = |line: &str| {
            let argv: Vec<_> = line.split(' ').map(str::to_owned).collect();
            Host::of_ssh(&argv, None).unwrap()
        };
        let hops = [hop("ssh -i my'key db"), hop("ssh -p 22 deep")];
        // Without a target, the name is the address, and it changes.
        let plain = host("name = 'web'");
        let argv = plain.clone().through(&plain, &hops).sftp_argv();
        assert!(argv.contains(&"web".to_owned()), "{argv:?}");
        let last = web.through(&first, &hops);
        assert_eq!(last.name, "web → ssh -i my'key db → ssh -p 22 deep");
        assert_eq!(last.directory, None);

        let batch = ["-o", "BatchMode=yes"];
        let argv = last.sftp_argv();
        let (command, start) = argv.split_last().unwrap();
        assert_eq!(
            start,
            [&["ssh", "-A"], &batch[..], &["-T", "me@web"]].concat()
        );
        // Each host's shell takes off one layer of quotes.
        let argv = shlex::split(command).unwrap();
        let (command, start) = argv.split_last().unwrap();
        assert_eq!(
            start,
            [&["ssh", "-i", "my'key"], &batch[..], &["-T", "db"]].concat()
        );
        let argv = shlex::split(command).unwrap();
        assert_eq!(
            argv,
            [&["ssh", "-p", "22"], &batch[..], &["-s", "deep", "sftp"]].concat()
        );
    }

    #[test]
    fn a_typed_ssh_may_lead_to_a_known_host() {
        let web = host("name = 'my web'\ntarget = 'me@web'\nport = 2222");
        assert!(web.is_same_place(&typed("ssh -p 2222 me@web").unwrap()));
        assert!(!web.is_same_place(&typed("ssh me@web").unwrap()));
        assert!(!web.is_same_place(&typed("ssh -p 2222 web").unwrap()));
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
