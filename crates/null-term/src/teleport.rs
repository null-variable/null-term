//! Asks `tsh` about the user's Teleport login and the nodes it leads to. Logging in and connecting
//! happen in panes, where the user sees what `tsh` asks.

use crate::{notifications, settings};
use anyhow::{Context, Result, bail};
use config::Host;
use futures::{
    StreamExt,
    channel::mpsc,
    future::{Either, select},
};
use gpui::{App, Global, SharedString};
use jiff::Timestamp;
use mux_protocol::TELEPORT_HOST;
use serde_json::Value;
use std::{
    env, fs,
    num::NonZeroU16,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const STATUS_INTERVAL: Duration = Duration::from_secs(30);
/// The nodes come over the network, so they are asked for only every so many times.
const NODES_ROUNDS: u32 = 10;
/// How long before its end a login is worth a warning, in seconds.
const SOON: i64 = 30 * 60;

const PROGRAM: &str = if cfg!(windows) { "tsh.exe" } else { "tsh" };
/// Apps that the desktop starts do not get the `PATH` of the user's shell.
const PLACES: [&str; 3] = ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"];

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    LoggedOut,
    /// What it has is for logging in again.
    Expired {
        proxy: String,
        user: Option<String>,
    },
    LoggedIn(Login),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    pub proxy: String,
    /// The Teleport user, whose name may differ from the one on this computer.
    pub user: Option<String>,
    pub cluster: String,
    /// The names that the user may log in to nodes with.
    pub logins: Vec<String>,
    /// `None` if it does not end.
    pub until: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub name: String,
    /// Like `env=prod`, sorted.
    pub labels: Vec<String>,
    /// `None` if the node does not tell, as when it reaches the cluster through a tunnel.
    pub port: Option<NonZeroU16>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ServiceKind {
    Database,
    /// A port on this computer that leads to the database.
    DatabasePort,
    Kubernetes,
}

/// Something other than a node that `tsh` leads to.
#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    pub kind: ServiceKind,
    pub name: String,
}

impl Service {
    pub fn title(&self) -> String {
        match self.kind {
            ServiceKind::Database => format!("Database: {}", self.name),
            ServiceKind::DatabasePort => format!("Database: {} on a local port", self.name),
            ServiceKind::Kubernetes => format!("Kubernetes: {}", self.name),
        }
    }
}

impl Login {
    /// The names to choose from. Before a request, there may be none, and `tsh` takes the name on
    /// this computer then.
    pub fn names(&self) -> Vec<String> {
        if !self.logins.is_empty() {
            return self.logins.clone();
        }
        let name = env::var(if cfg!(windows) { "USERNAME" } else { "USER" });
        name.into_iter().filter(|name| is_word(name)).collect()
    }
}

/// What `tsh` last told.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Teleport {
    /// At the start and after a login, until `tsh` has answered. The rest may be out of date.
    pub checking: bool,
    /// `None` if Teleport is not installed.
    pub program: Option<PathBuf>,
    pub status: Option<Status>,
    pub nodes: Vec<Node>,
    /// The names of those that the login leads to, the root first.
    pub clusters: Vec<String>,
    /// The settings with which `ssh` gets to the nodes.
    pub ssh_config: Option<PathBuf>,
    pub problem: Option<SharedString>,
    pub ends_soon: bool,
}

impl Global for Teleport {}

impl Teleport {
    /// What `ssh` connects to for the files of a pane with this host name.
    pub fn host(&self, name: &str) -> Option<Host> {
        let (cluster, login, node) = split_host_name(name)?;
        let Some(Status::LoggedIn(current)) = &self.status else {
            return None;
        };
        let config = self.ssh_config.as_ref()?.to_str()?;
        // The nodes are those of the current cluster.
        let mut nodes = self.nodes.iter().filter(|_| current.cluster == cluster);
        let known = nodes.find(|known| known.name == node);
        Some(Host {
            target: Some(format!("{login}@{node}.{cluster}")),
            port: known.and_then(|node| node.port),
            ssh_options: vec!["-F".into(), config.into()],
            ..Host::named(name.into())
        })
    }
}

/// What `Teleport::host` returns, for an app that does not call `init`.
pub fn find_host(name: &str, chosen: Option<PathBuf>) -> Result<Host> {
    let teleport = ask(find(chosen), Teleport::default(), true);
    let host = teleport.host(name);
    let problem = teleport.problem.unwrap_or("not logged in".into());
    host.with_context(|| format!("found no way to the files of the node: {problem}"))
}

/// The host name of a pane on the node.
pub fn host_name(cluster: &str, login: &str, node: &str) -> String {
    format!("{TELEPORT_HOST}{cluster}/{login}@{node}")
}

/// The cluster, the login and the node in what `host_name` returns.
pub fn split_host_name(name: &str) -> Option<(&str, &str, &str)> {
    let (cluster, place) = name.strip_prefix(TELEPORT_HOST)?.split_once('/')?;
    let (login, node) = place.split_once('@')?;
    Some((cluster, login, node))
}

struct Refresh(mpsc::UnboundedSender<()>);

impl Global for Refresh {}

/// Call when `tsh` may have changed the login.
pub fn refresh(cx: &App) {
    if let Some(refresh) = cx.try_global::<Refresh>() {
        let _ = refresh.0.unbounded_send(());
    }
}

pub fn get(cx: &App) -> Teleport {
    cx.try_global::<Teleport>().cloned().unwrap_or_default()
}

/// Call once, after the settings are there.
pub fn init(cx: &mut App) {
    let (sender, mut wanted) = mpsc::unbounded();
    cx.set_global(Refresh(sender));
    cx.set_global(AskSignOn(sign_on));
    cx.set_global(Teleport {
        checking: true,
        ..Teleport::default()
    });
    cx.spawn(async move |cx| {
        let mut round = 0u32;
        // The end of the login that the user was told about.
        let mut told = None;
        loop {
            let (chosen, old) = cx.update(|cx| (settings::teleport(cx).tsh_path, get(cx)));
            let is_due = round.is_multiple_of(NODES_ROUNDS);
            round = round.wrapping_add(1);
            let asking = async move { ask(find(chosen), old, is_due) };
            let new = cx.background_executor().spawn(asking).await;
            cx.update(|cx| {
                if let Some(Status::LoggedIn(login)) = &new.status
                    && new.ends_soon
                    && told != login.until
                {
                    told = login.until;
                    notifications::show_login_ends(&login.cluster, cx);
                }
                if get(cx) != new {
                    cx.set_global(new);
                }
            });
            let timer = cx.background_executor().timer(STATUS_INTERVAL);
            if let Either::Right(_) = select(timer, wanted.next()).await {
                cx.update(|cx| cx.global_mut::<Teleport>().checking = true);
            }
        }
    })
    .detach();
}

fn ask(program: Option<PathBuf>, old: Teleport, is_due: bool) -> Teleport {
    let mut new = Teleport {
        program,
        ..Teleport::default()
    };
    let Some(program) = &new.program else {
        return new;
    };
    let status = match status(program) {
        Ok(status) => status,
        Err(error) => {
            new.problem = Some(format!("{error:#}").into());
            return new;
        }
    };
    if matches!(status, Status::LoggedIn(_)) {
        let is_same = old.status.as_ref() == Some(&status);
        // It stays right for as long as the login does.
        new.ssh_config = old.ssh_config.filter(|_| is_same);
        if is_same && !is_due {
            (new.nodes, new.problem) = (old.nodes, old.problem);
            new.clusters = old.clusters;
        } else {
            match clusters(program) {
                Ok(clusters) => new.clusters = clusters,
                Err(error) => {
                    new.problem = Some(format!("{error:#}").into());
                    if is_same {
                        new.clusters = old.clusters;
                    }
                }
            }
            if new.ssh_config.is_none() {
                match ssh_config_path().and_then(|file| write_ssh_config(program, file)) {
                    Ok(file) => new.ssh_config = Some(file),
                    Err(error) => new.problem = Some(format!("{error:#}").into()),
                }
            }
            match nodes(program) {
                Ok(nodes) => new.nodes = nodes,
                Err(error) => {
                    new.problem = Some(format!("{error:#}").into());
                    // Those of another login would be wrong.
                    if is_same {
                        new.nodes = old.nodes;
                    }
                }
            }
        }
    }
    if let Status::LoggedIn(Login {
        until: Some(until), ..
    }) = &status
    {
        new.ends_soon = until.as_second() - Timestamp::now().as_second() < SOON;
    }
    new.status = Some(status);
    new
}

/// `None` if Teleport is not installed. `chosen` is the one in the settings.
pub fn find(chosen: Option<PathBuf>) -> Option<PathBuf> {
    if chosen.is_some() {
        return chosen;
    }
    let path = env::var_os("PATH").unwrap_or_default();
    let dirs = env::split_paths(&path).chain(PLACES.iter().map(PathBuf::from));
    dirs.map(|dir| dir.join(PROGRAM))
        .find(|file| file.is_file())
}

/// Only reads files of this computer.
pub fn status(program: &PathBuf) -> Result<Status> {
    let (output, problem) = run(program, &["status", "--client", "--format=json"])?;
    // It fails for a login that has ended, but tells about it first.
    if output.trim().is_empty() {
        if problem.contains("Not logged in") {
            return Ok(Status::LoggedOut);
        }
        bail!("tsh status: {}", problem.trim());
    }
    parse_status(&output, Timestamp::now())
}

/// Call only while logged in, as `tsh` would open the browser otherwise.
pub fn nodes(program: &PathBuf) -> Result<Vec<Node>> {
    let (output, problem) = run(program, &["ls", "--format=json"])?;
    if output.trim().is_empty() {
        bail!("tsh ls: {}", problem.trim());
    }
    parse_nodes(&output)
}

/// The nodes that the user can ask for access to. Call only while logged in, like `nodes`.
pub fn requestable(program: &PathBuf, known: &[Node]) -> Result<Vec<Node>> {
    let args = ["request", "search", "--kind=node", "--format=json"];
    let (output, problem) = run(program, &args)?;
    if output.trim().is_empty() {
        bail!("tsh request search: {}", problem.trim());
    }
    parse_requestable(&output, known)
}

/// The databases and Kubernetes clusters. Call only while logged in, like `nodes`.
pub fn services(program: &PathBuf) -> Result<Vec<Service>> {
    let list = |kind: &str| {
        let (output, problem) = run(program, &[kind, "ls", "--format=json"])?;
        if output.trim().is_empty() {
            bail!("tsh {kind} ls: {}", problem.trim());
        }
        parse_services(&output, kind)
    };
    match (list("db"), list("kube")) {
        (Ok(mut databases), Ok(clusters)) => {
            databases.extend(clusters);
            Ok(databases)
        }
        // A cluster may offer only one of them.
        (Ok(found), Err(error)) | (Err(error), Ok(found)) if !found.is_empty() => {
            eprintln!("could not list everything on Teleport: {error:#}");
            Ok(found)
        }
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

/// Call only while logged in, like `nodes`.
fn clusters(program: &PathBuf) -> Result<Vec<String>> {
    let (output, problem) = run(program, &["clusters", "--format=json"])?;
    if output.trim().is_empty() {
        bail!("tsh clusters: {}", problem.trim());
    }
    parse_clusters(&output)
}

fn ssh_config_path() -> Result<PathBuf> {
    let socket = ipc::socket_path().context("no place for the SSH settings of Teleport")?;
    Ok(socket.with_extension("teleport.ssh_config"))
}

/// Call only while logged in. Returns `file`.
fn write_ssh_config(program: &PathBuf, file: PathBuf) -> Result<PathBuf> {
    let (output, problem) = run(program, &["config"])?;
    if !output.lines().any(|line| line.starts_with("Host ")) {
        bail!("tsh config: {}", problem.trim());
    }
    let dir = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)
        .and_then(|()| fs::write(&file, output))
        .context("could not save the SSH settings of Teleport")?;
    Ok(file)
}

/// What it printed, and what it complained about.
fn run(program: &PathBuf, args: &[&str]) -> Result<(String, String)> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null());
    #[cfg(windows)]
    {
        // Without it, a console window flashes up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    let output = command.output().context("could not run tsh")?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Ok((text(&output.stdout), text(&output.stderr)))
}

fn parse_status(json: &str, now: Timestamp) -> Result<Status> {
    const UNKNOWN: &str = "tsh status printed something unknown";
    let status: Value = serde_json::from_str(json).context(UNKNOWN)?;
    let Some(active) = status.get("active") else {
        // Every version prints the list.
        status.get("profiles").context(UNKNOWN)?;
        return Ok(Status::LoggedOut);
    };
    let text = |key: &str| active[key].as_str().map(str::to_owned).context(UNKNOWN);
    let url = text("profile_url")?;
    let proxy = url.strip_prefix("https://").unwrap_or(&url).to_owned();
    let user = active["username"].as_str().map(str::to_owned);
    let until: Timestamp = text("valid_until")?.parse().context(UNKNOWN)?;
    // Go writes a time that is not set as the year 1.
    let until = (until.as_second() > 0).then_some(until);
    if until.is_some_and(|until| until <= now) {
        return Ok(Status::Expired { proxy, user });
    }
    let logins = active["logins"].as_array().into_iter().flatten();
    let logins = logins
        .filter_map(Value::as_str)
        .filter(|name| is_word(name));
    Ok(Status::LoggedIn(Login {
        proxy,
        user,
        cluster: text("cluster")?,
        logins: logins.map(str::to_owned).collect(),
        until,
    }))
}

fn parse_clusters(json: &str) -> Result<Vec<String>> {
    const UNKNOWN: &str = "tsh clusters printed something unknown";
    let clusters: Vec<Value> = serde_json::from_str(json).context(UNKNOWN)?;
    let mut found = Vec::new();
    for cluster in clusters {
        let name = cluster["cluster_name"].as_str().context(UNKNOWN)?;
        if is_word(name) {
            found.push(name.to_owned());
        }
    }
    Ok(found)
}

fn parse_nodes(json: &str) -> Result<Vec<Node>> {
    const UNKNOWN: &str = "tsh ls printed something unknown";
    let nodes: Vec<Value> = serde_json::from_str(json).context(UNKNOWN)?;
    let mut found = Vec::new();
    for node in nodes {
        let name = node["spec"]["hostname"].as_str().context(UNKNOWN)?;
        if !is_word(name) {
            continue;
        }
        let labels = node["metadata"]["labels"].as_object();
        let labels = labels.into_iter().flatten();
        // Those of Teleport itself say little about the node.
        let labels = labels.filter(|(key, _)| !key.starts_with("teleport."));
        let mut labels: Vec<_> = labels
            .filter_map(|(key, value)| Some(format!("{key}={}", value.as_str()?)))
            .collect();
        labels.sort();
        let addr = node["spec"]["addr"].as_str().unwrap_or_default();
        let port = addr
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok());
        let name = name.to_owned();
        found.push(Node { name, labels, port });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// `kind` is the command of `tsh` that printed it.
fn parse_services(json: &str, kind: &str) -> Result<Vec<Service>> {
    let unknown = || format!("tsh {kind} ls printed something unknown");
    // Go writes a list without anything as `null`.
    let list: Option<Vec<Value>> = serde_json::from_str(json).with_context(unknown)?;
    let (key, kinds) = if kind == "db" {
        let kinds = &[ServiceKind::Database, ServiceKind::DatabasePort][..];
        ("/metadata/name", kinds)
    } else {
        ("/kube_cluster_name", &[ServiceKind::Kubernetes][..])
    };
    let mut names = Vec::new();
    for service in list.unwrap_or_default() {
        let name = service.pointer(key).and_then(Value::as_str);
        let name = name.with_context(unknown)?;
        if is_word(name) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    let services = names.into_iter().flat_map(|name| {
        kinds.iter().map(move |kind| Service {
            kind: *kind,
            name: name.clone(),
        })
    });
    Ok(services.collect())
}

/// Leaves out those in `known`, as `tsh` lists the nodes that need no request too.
fn parse_requestable(json: &str, known: &[Node]) -> Result<Vec<Node>> {
    const UNKNOWN: &str = "tsh request search printed something unknown";
    let nodes: Vec<Value> = serde_json::from_str(json).context(UNKNOWN)?;
    let mut found = Vec::new();
    for node in nodes {
        let name = node["Hostname"].as_str().context(UNKNOWN)?;
        if !is_word(name) || known.iter().any(|known| known.name == name) {
            continue;
        }
        let labels = node["Labels"].as_str().unwrap_or_default().split(',');
        let labels = labels.filter(|label| !label.is_empty());
        found.push(Node {
            name: name.to_owned(),
            labels: labels.map(str::to_owned).collect(),
            port: None,
        });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// Whether `tsh` takes it for a name. Nodes choose theirs, and a dash would start an option.
fn is_word(name: &str) -> bool {
    let is_part = |char: char| char.is_alphanumeric() || "-_.".contains(char);
    !name.is_empty() && !name.starts_with('-') && name.chars().all(is_part)
}

/// How to log in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoginOptions {
    pub proxy: String,
    /// The Teleport user. `tsh` takes the name on this computer without one.
    pub user: Option<String>,
    /// The name of a single sign-on, or `local` for a password. Without one, the cluster chooses.
    pub auth: Option<String>,
    /// A login that has not ended only changes to this one.
    pub cluster: Option<String>,
}

/// What a cluster offers for logging in with the browser.
#[derive(Clone, Debug, PartialEq)]
pub enum SignOn {
    /// `tsh` opens the browser unasked.
    Preferred,
    /// `tsh` only opens the browser if it gets this name.
    Named(String),
    /// Only accounts of Teleport itself, for which `tsh` never opens the browser.
    Missing,
}

/// Asks a cluster. Not set in tests, which must not use the network.
#[derive(Clone, Copy)]
pub struct AskSignOn(pub fn(&str) -> Result<SignOn>);

impl Global for AskSignOn {}

/// Reads what the login page of the cluster reads.
fn sign_on(proxy: &str) -> Result<SignOn> {
    const LIMIT: Duration = Duration::from_secs(10);
    const MAX_BYTES: u64 = 1024 * 1024;
    // A port for SSH may follow.
    let address = proxy.split(',').next().unwrap_or_default();
    let config = ureq::Agent::config_builder().timeout_global(Some(LIMIT));
    let agent: ureq::Agent = config.build().into();
    let mut response = agent
        .get(format!("https://{address}/web/config.js"))
        .call()
        .context("could not reach the cluster")?;
    let body = response.body_mut().with_config().limit(MAX_BYTES);
    parse_sign_on(&body.read_to_string()?)
}

/// The script sets a variable to an object.
fn parse_sign_on(script: &str) -> Result<SignOn> {
    const UNKNOWN: &str = "the cluster told something unknown about its login";
    let object = script.find('{').zip(script.rfind('}'));
    let object = object.and_then(|(start, end)| script.get(start..=end));
    let config: Value = serde_json::from_str(object.context(UNKNOWN)?).context(UNKNOWN)?;
    let auth = &config["auth"];
    if auth["authType"].as_str().context(UNKNOWN)? != "local" {
        return Ok(SignOn::Preferred);
    }
    let mut providers = auth["providers"].as_array().into_iter().flatten();
    let name = providers.find_map(|provider| provider["name"].as_str());
    Ok(name.map_or(SignOn::Missing, |name| SignOn::Named(name.into())))
}

/// `Ok(None)` if the user typed nothing, and an error if it cannot be a name.
pub fn clean_user(typed: &str) -> Result<Option<String>> {
    let user = typed.trim();
    let is_part = |char: char| char.is_alphanumeric() || "-_.@+".contains(char);
    if user.starts_with('-') || !user.chars().all(is_part) {
        bail!("not a name of a Teleport user");
    }
    Ok((!user.is_empty()).then(|| user.to_owned()))
}

/// The proxy in what the user typed, which may be the address of the website.
pub fn clean_proxy(typed: &str) -> Option<String> {
    let typed = typed.trim();
    let proxy = typed.strip_prefix("https://").unwrap_or(typed);
    let proxy = proxy.split('/').next().unwrap_or_default();
    let is_part = |char: char| char.is_alphanumeric() || "-_.:,[]".contains(char);
    (!proxy.is_empty() && proxy.chars().all(is_part)).then(|| proxy.to_owned())
}

/// What to type into a shell.
pub fn login_input(program: &str, options: &LoginOptions) -> String {
    // Only fails for zeros, which none has.
    let quote = |text| shlex::try_quote(text).unwrap_or_default().into_owned();
    // PowerShell takes a quoted path for text otherwise.
    let call = if cfg!(windows) { "& " } else { "" };
    let LoginOptions {
        proxy,
        user,
        auth,
        cluster,
    } = options;
    let mut input = format!("{call}{} login --proxy={}", quote(program), quote(proxy));
    for (name, value) in [(" --user=", user), (" --auth=", auth), (" ", cluster)] {
        if let Some(value) = value {
            input.push_str(name);
            input.push_str(&quote(value));
        }
    }
    input + "\r"
}

/// What to type into a shell. The user completes it, as only they know the name to log in to the
/// database with.
pub fn database_input(program: &str, cluster: &str, name: &str, on_port: bool) -> String {
    // Only fails for zeros, which none has.
    let quote = |text| shlex::try_quote(text).unwrap_or_default().into_owned();
    // PowerShell takes a quoted path for text otherwise.
    let call = if cfg!(windows) { "& " } else { "" };
    let command = if on_port {
        "proxy db --tunnel"
    } else {
        "db connect"
    };
    let (program, cluster, name) = (quote(program), quote(cluster), quote(name));
    format!("{call}{program} {command} --cluster={cluster} {name} --db-user=")
}

/// Runs a shell in which `kubectl` reaches the cluster. `tsh kube login` would change the settings
/// of `kubectl` everywhere.
pub fn kubernetes_argv(program: &str, cluster: &str, name: &str) -> Vec<String> {
    let mut argv = vec![
        program.to_owned(),
        "proxy".into(),
        "kube".into(),
        format!("--cluster={cluster}"),
        "--exec".into(),
    ];
    if cfg!(windows) {
        // `tsh` would look for `bash`.
        argv.push("--exec-cmd=powershell.exe".into());
    }
    argv.push(name.to_owned());
    argv
}

/// The host name of a pane for the Kubernetes cluster. It is not one of a node.
pub fn kubernetes_host_name(cluster: &str, name: &str) -> String {
    format!("{TELEPORT_HOST}{cluster}/{name}")
}

pub fn connect_argv(program: &str, cluster: &str, login: &str, node: &str) -> Vec<String> {
    vec![
        program.to_owned(),
        "ssh".into(),
        format!("--cluster={cluster}"),
        format!("{login}@{node}"),
    ]
}

/// The program that runs `command` on the node, with its arguments.
pub fn command_argv(
    program: &str,
    cluster: &str,
    login: &str,
    node: &str,
    command: &str,
) -> Vec<String> {
    let mut argv = connect_argv(program, cluster, login, node);
    // It would read the reason for a request from what is meant for the command.
    argv.insert(2, "--disable-access-request".into());
    argv.push(command.into());
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mux_on_a_teleport_node_is_reached_without_questions() {
        let expected = [
            "/bin/tsh",
            "ssh",
            "--disable-access-request",
            "--cluster=main",
            "me@web-1",
            "null-term mux --stdio",
        ];
        let command = "null-term mux --stdio";
        let argv = command_argv("/bin/tsh", "main", "me", "web-1", command);
        assert_eq!(argv, expected);
    }

    #[test]
    fn databases_and_kubernetes_clusters_are_read() {
        let service = |kind, name: &str| Service {
            kind,
            name: name.into(),
        };
        let json = r#"[{"metadata": {"name": "orders"}}, {"metadata": {"name": "-x"}},
            {"metadata": {"name": "bills"}}]"#;
        let expected = [
            service(ServiceKind::Database, "bills"),
            service(ServiceKind::DatabasePort, "bills"),
            service(ServiceKind::Database, "orders"),
            service(ServiceKind::DatabasePort, "orders"),
        ];
        assert_eq!(parse_services(json, "db").unwrap(), expected);
        let json = r#"[{"kube_cluster_name": "prod", "labels": null}]"#;
        let expected = [service(ServiceKind::Kubernetes, "prod")];
        assert_eq!(parse_services(json, "kube").unwrap(), expected);
        assert_eq!(parse_services("null", "kube").unwrap(), []);
        assert!(parse_services(json, "db").is_err());
        assert!(parse_services("ERROR", "db").is_err());
        assert_eq!(split_host_name(&kubernetes_host_name("main", "prod")), None);
    }

    #[cfg(unix)]
    #[test]
    fn one_kind_of_service_is_enough() {
        use std::os::unix::fs::PermissionsExt;

        let dir = env::temp_dir().join(format!("nt-tsh-services-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let program = dir.join("tsh");
        let list = |script: &str| {
            fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
            services(&program)
        };
        let kube = r#"[ $1 = kube ] && echo '[{"kube_cluster_name": "prod"}]' && exit"#;
        let found = list(&format!("{kube}\necho denied >&2; exit 1")).unwrap();
        assert_eq!(found.len(), 1);
        let error = list("[ $1 = kube ] && echo '[]' && exit\necho denied >&2; exit 1");
        assert_eq!(error.unwrap_err().to_string(), "tsh db ls: denied");
        assert_eq!(list("echo '[]'").unwrap(), []);
        fs::remove_dir_all(&dir).unwrap();
    }

    const STATUS: &str = r#"{
        "active": {
            "profile_url": "https://tp.example.com:443",
            "username": "me",
            "cluster": "main",
            "roles": ["access"],
            "logins": ["root", "me", "-x"],
            "kubernetes_enabled": false,
            "valid_until": "2026-01-02T03:04:05+09:00"
        },
        "profiles": []
    }"#;

    #[test]
    fn the_login_is_read() {
        let at = |time: &str| parse_status(STATUS, time.parse().unwrap()).unwrap();
        let Status::LoggedIn(login) = at("2026-01-01T00:00:00Z") else {
            panic!("not logged in");
        };
        assert_eq!(login.proxy, "tp.example.com:443");
        assert_eq!(login.cluster, "main");
        assert_eq!(login.logins, ["root", "me"]);
        assert_eq!(login.user.as_deref(), Some("me"));
        let expired = Status::Expired {
            proxy: login.proxy,
            user: login.user,
        };
        assert_eq!(at("2026-01-02T00:00:00Z"), expired);

        let now = Timestamp::now();
        let endless = STATUS.replace("2026-01-02T03:04:05+09:00", "0001-01-01T00:00:00Z");
        let Status::LoggedIn(login) = parse_status(&endless, now).unwrap() else {
            panic!("not logged in");
        };
        assert_eq!(login.until, None);
        let none = parse_status(r#"{"profiles": []}"#, now).unwrap();
        assert_eq!(none, Status::LoggedOut);
        for unknown in ["", "hello", "{}", r#"{"active": {}, "profiles": []}"#] {
            assert!(parse_status(unknown, now).is_err(), "{unknown}");
        }
    }

    #[test]
    fn files_of_teleport_nodes_come_over_ssh() {
        let mut teleport = Teleport {
            status: Some(parse_status(STATUS, "2026-01-01T00:00:00Z".parse().unwrap()).unwrap()),
            nodes: vec![Node {
                name: "web-1".into(),
                labels: Vec::new(),
                port: NonZeroU16::new(22),
            }],
            ssh_config: Some("/state/tsh config".into()),
            ..Teleport::default()
        };
        let name = host_name("main", "me", "web-1");
        assert_eq!(split_host_name(&name), Some(("main", "me", "web-1")));
        let host = teleport.host(&name).unwrap();
        assert_eq!(host.name, name);
        let expected = [
            "ssh",
            "-p",
            "22",
            "-F",
            "/state/tsh config",
            "-o",
            "BatchMode=yes",
        ];
        let argv = host.sftp_argv();
        assert_eq!(argv[..7], expected);
        assert_eq!(argv[7..], ["-s", "me@web-1.main", "sftp"]);
        let other = teleport.host(&host_name("main", "me", "web-2")).unwrap();
        assert_eq!(other.port, None);
        // A pane stays on its cluster when the user changes to another one.
        let other = teleport.host(&host_name("leaf", "me", "web-1")).unwrap();
        assert_eq!(other.target.as_deref(), Some("me@web-1.leaf"));
        assert_eq!(other.port, None);
        assert_eq!(teleport.host("web-1"), None);
        teleport.status = Some(Status::LoggedOut);
        assert_eq!(teleport.host(&name), None);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_settings_of_teleport_are_saved() {
        use std::os::unix::fs::PermissionsExt;

        let dir = env::temp_dir().join(format!("nt-tsh-config-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let program = dir.join("tsh");
        let file = dir.join("state").join("ssh_config");
        let write = |script: &str| {
            fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
        };
        write("echo 'not logged in' >&2; exit 1");
        let error = write_ssh_config(&program, file.clone()).unwrap_err();
        assert_eq!(error.to_string(), "tsh config: not logged in");
        assert!(!file.exists());
        write("[ \"$*\" = config ] && echo 'Host *.main'");
        assert_eq!(write_ssh_config(&program, file.clone()).unwrap(), file);
        assert_eq!(fs::read_to_string(&file).unwrap(), "Host *.main\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn logging_in_names_the_user_and_the_way() {
        let call = if cfg!(windows) { "& " } else { "" };
        let start = format!("{call}/bin/tsh login --proxy=tp.example.com:443");
        let mut options = LoginOptions {
            proxy: "tp.example.com:443".into(),
            ..LoginOptions::default()
        };
        let input = |options: &LoginOptions| login_input("/bin/tsh", options);
        assert_eq!(input(&options), format!("{start}\r"));
        options.user = Some("alice".into());
        options.auth = Some("local".into());
        assert_eq!(
            input(&options),
            format!("{start} --user=alice --auth=local\r")
        );
        options.auth = None;
        options.cluster = Some("leaf".into());
        assert_eq!(input(&options), format!("{start} --user=alice leaf\r"));
    }

    #[test]
    fn teleport_users_may_be_addresses() {
        assert_eq!(clean_user("  ").unwrap(), None);
        for user in ["alice", "a.b+c@example.com"] {
            let typed = format!(" {user} ");
            assert_eq!(clean_user(&typed).unwrap().as_deref(), Some(user));
        }
        for wrong in ["-x", "a b", "a;b", "$(a)", "a\nb"] {
            assert!(clean_user(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn the_cluster_tells_whether_the_browser_can_log_in() {
        let read = |auth: &str| parse_sign_on(&format!("var GRV_CONFIG = {{\"auth\":{auth}}};"));
        let local = r#"{"authType":"local","localAuthEnabled":true}"#;
        assert_eq!(read(local).unwrap(), SignOn::Missing);
        let both = r#"{"authType":"local","providers":[{"name":"okta","type":"saml"}]}"#;
        assert_eq!(read(both).unwrap(), SignOn::Named("okta".into()));
        let github = r#"{"authType":"github","providers":[{"name":"gh"}]}"#;
        assert_eq!(read(github).unwrap(), SignOn::Preferred);
        assert!(read("{}").is_err());
        for unknown in ["", "}{", "<html>"] {
            assert!(parse_sign_on(unknown).is_err(), "{unknown:?}");
        }
    }

    #[test]
    fn the_address_of_the_website_is_a_proxy_too() {
        for typed in [
            "tp.example.com:443",
            " https://tp.example.com:443/web/login?x=1 ",
        ] {
            assert_eq!(clean_proxy(typed).as_deref(), Some("tp.example.com:443"));
        }
        for wrong in ["", "  ", "https://", "a b", "a\nb", "a;b", "$(a)"] {
            assert_eq!(clean_proxy(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn teleport_clusters_are_listed() {
        let json = r#"[
            {"cluster_name": "main", "status": "online", "cluster_type": "root", "labels": null, "selected": true},
            {"cluster_name": "-x", "status": "online", "cluster_type": "leaf", "labels": null, "selected": false},
            {"cluster_name": "leaf", "status": "offline", "cluster_type": "leaf", "labels": {}, "selected": false}
        ]"#;
        assert_eq!(parse_clusters(json).unwrap(), ["main", "leaf"]);
        assert!(parse_clusters(r#"[{"name": "x"}]"#).is_err());
        assert!(parse_clusters("ERROR").is_err());
    }

    #[test]
    fn requestable_teleport_nodes_leave_out_the_known_ones() {
        let json = r#"[
            {"Name": "id-2", "Hostname": "web-2", "Labels": "app=web,env=prod", "ResourceID": "/main/node/id-2"},
            {"Name": "id-1", "Hostname": "web-1", "Labels": "", "ResourceID": "/main/node/id-1"},
            {"Name": "id-3", "Hostname": "-oX=y", "Labels": "", "ResourceID": "/main/node/id-3"},
            {"Name": "id-4", "Hostname": "db-1", "Labels": "", "ResourceID": "/main/node/id-4"}
        ]"#;
        let node = |name: &str, labels: &[&str]| Node {
            name: name.into(),
            labels: labels.iter().map(|label| label.to_string()).collect(),
            port: None,
        };
        let found = parse_requestable(json, &[node("web-1", &[])]).unwrap();
        let expected = [node("db-1", &[]), node("web-2", &["app=web", "env=prod"])];
        assert_eq!(found, expected);
        assert!(parse_requestable("[]", &[]).unwrap().is_empty());
        assert!(parse_requestable(r#"[{"Name": "x"}]"#, &[]).is_err());
        assert!(parse_requestable("ERROR", &[]).is_err());
    }

    #[test]
    fn nodes_are_listed_by_name() {
        let json = r#"[
            {"kind": "node", "metadata": {"name": "id-2"}, "spec": {"addr": "", "hostname": "web-2"}},
            {"kind": "node", "metadata": {"name": "id-3"}, "spec": {"addr": "", "hostname": "-oX=y"}},
            {"kind": "node",
             "metadata": {"name": "id-1", "labels": {"env": "prod", "app": "db", "teleport.internal/x": "1"}},
             "spec": {"addr": "10.0.0.1:3022", "hostname": "db-1"}}
        ]"#;
        let nodes = parse_nodes(json).unwrap();
        let names: Vec<_> = nodes.iter().map(|node| node.name.as_str()).collect();
        assert_eq!(names, ["db-1", "web-2"]);
        assert_eq!(nodes[0].labels, ["app=db", "env=prod"]);
        assert_eq!(nodes[0].port, NonZeroU16::new(3022));
        assert_eq!(nodes[1].port, None);
        assert_eq!(parse_nodes("[]").unwrap(), []);
        assert!(parse_nodes(r#"[{"name": "x"}]"#).is_err());
        assert!(parse_nodes("ERROR").is_err());
    }
}
