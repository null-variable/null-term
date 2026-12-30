//! What agents ran in a folder before, from the records that they keep themselves.

use serde_json::Value;
use std::{
    collections::HashMap,
    env,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Reading the records takes time.
const MOST_SESSIONS: usize = 50;
/// Codex does not sort its records by folder, so this many are opened to find those.
const MOST_OPENED: usize = 1000;
const MAX_TITLE: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub agent: &'static str,
    pub title: String,
    pub model: Option<String>,
    pub dir: PathBuf,
    pub time: SystemTime,
    pub tokens: Tokens,
    /// Goes on with it, in a shell in `dir`.
    pub resume: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tokens {
    /// What the agent sent, with `cached`.
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

impl Tokens {
    pub fn add(&mut self, other: Self) {
        self.input += other.input;
        self.cached += other.cached;
        self.output += other.output;
    }
}

/// The newest sessions of Claude Code, Codex and Gajae Code in `root` and the folders below. Reads files.
pub fn sessions(root: &Path) -> Vec<Session> {
    let home = |variable, name| {
        let chosen = env::var_os(variable).map(PathBuf::from);
        chosen.or_else(|| Some(env::home_dir()?.join(name)))
    };
    let homes = Homes {
        claude: home("CLAUDE_CONFIG_DIR", ".claude"),
        codex: home("CODEX_HOME", ".codex"),
        gajae: home("GJC_CODING_AGENT_DIR", ".gjc/agent"),
    };
    sessions_in(homes, root)
}

/// Where the agents keep their files.
#[derive(Default)]
struct Homes {
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
    gajae: Option<PathBuf>,
}

fn sessions_in(homes: Homes, root: &Path) -> Vec<Session> {
    // Agents write down where links lead. Windows would add a prefix to the path.
    let real = fs::canonicalize(root).ok().filter(|_| cfg!(unix));
    let root = real.as_deref().unwrap_or(root);
    let mut files = Vec::new();
    if let Some(claude) = homes.claude {
        let name = claude_folder(root);
        let folders = entries(&claude.join("projects")).into_iter();
        let folders = folders.filter(|folder| {
            let folder = folder.file_name().unwrap_or_default();
            folder.to_string_lossy().starts_with(&name)
        });
        files.extend(records(folders.flat_map(|folder| entries(&folder))));
    }
    let mut found = newest(files, MOST_SESSIONS, |file, time| {
        claude_session(file, time, root)
    });
    if let Some(codex) = homes.codex {
        let mut folders = vec![codex.join("sessions")];
        // By year, month and day.
        for _ in 0..3 {
            folders = folders.iter().flat_map(|folder| entries(folder)).collect();
        }
        let mut files = records(folders.iter().flat_map(|folder| entries(folder)));
        files.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        files.truncate(MOST_OPENED);
        found.extend(newest(files, MOST_SESSIONS, |file, time| {
            codex_session(file, time, root)
        }));
    }
    if let Some(gajae) = homes.gajae {
        let folders = entries(&gajae.join("sessions"));
        let files = records(folders.iter().flat_map(|folder| entries(folder)));
        found.extend(newest(files, MOST_SESSIONS, |file, time| {
            gajae_session(file, time, root)
        }));
    }
    found.sort_by_key(|session| std::cmp::Reverse(session.time));
    found.truncate(MOST_SESSIONS);
    found
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).collect()
}

fn records(files: impl Iterator<Item = PathBuf>) -> Vec<(SystemTime, PathBuf)> {
    let files = files.filter(|file| file.extension().is_some_and(|end| end == "jsonl"));
    let dated = files.filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file)));
    dated.collect()
}

fn newest(
    mut files: Vec<(SystemTime, PathBuf)>,
    most: usize,
    read: impl Fn(&Path, SystemTime) -> Option<Session>,
) -> Vec<Session> {
    files.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    let sessions = files.iter().filter_map(|(time, file)| read(file, *time));
    sessions.take(most).collect()
}

/// The lines that are JSON. One that is still being written is not.
fn lines(file: &Path) -> impl Iterator<Item = Value> + use<> {
    let file = File::open(file).ok().map(BufReader::new);
    let lines = file.into_iter().flat_map(|file| file.split(b'\n'));
    lines
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice(&line).ok())
}

/// How Claude Code names the folder for the sessions of a directory.
fn claude_folder(dir: &Path) -> String {
    let dir = dir.to_string_lossy();
    let units = dir.encode_utf16().map(|unit| match u8::try_from(unit) {
        Ok(byte) if byte.is_ascii_alphanumeric() => byte.into(),
        _ => '-',
    });
    units.collect()
}

/// Adds up what the messages used. Each of their parts repeats the same numbers.
fn claude_tokens(line: &Value, messages: &mut HashMap<String, Tokens>) {
    let message = &line["message"];
    let (Some(id), Some(usage)) = (message["id"].as_str(), message["usage"].as_object()) else {
        return;
    };
    let count = |name| usage.get(name).and_then(Value::as_u64).unwrap_or(0);
    let cached = count("cache_read_input_tokens");
    let tokens = Tokens {
        input: count("input_tokens") + count("cache_creation_input_tokens") + cached,
        cached,
        output: count("output_tokens"),
    };
    messages.insert(id.into(), tokens);
}

// shortcut: a session that was forked from another counts the messages of both.
fn claude_session(file: &Path, time: SystemTime, root: &Path) -> Option<Session> {
    let id = id(file.file_stem()?.to_str()?)?;
    let (mut dir, mut model) = (None, None);
    let (mut named, mut first) = (None, None);
    let mut messages = HashMap::new();
    for line in lines(file) {
        if dir.is_none()
            && let Some(cwd) = line["cwd"].as_str()
        {
            let cwd = PathBuf::from(cwd);
            if !cwd.starts_with(root) {
                return None;
            }
            dir = Some(cwd);
        }
        match line["type"].as_str() {
            Some("assistant") => {
                // Claude Code itself wrote those in angle brackets.
                let name = line["message"]["model"].as_str();
                let name = name.filter(|name| !name.starts_with('<'));
                model = name.map(str::to_owned).or(model);
                claude_tokens(&line, &mut messages);
            }
            Some("user") if first.is_none() && line["isMeta"] != true => {
                first = prompt(&line["message"]["content"]);
            }
            Some("ai-title") => named = title(line["aiTitle"].as_str()).or(named),
            Some("custom-title") => named = title(line["customTitle"].as_str()).or(named),
            _ => {}
        }
    }
    for (_, file) in records(entries(&file.with_extension("").join("subagents")).into_iter()) {
        lines(&file).for_each(|line| claude_tokens(&line, &mut messages));
    }
    let mut tokens = Tokens::default();
    messages.into_values().for_each(|other| tokens.add(other));
    Some(Session {
        agent: "Claude Code",
        // Without a message, there is nothing to go on with.
        title: named.or(first)?,
        model,
        dir: dir?,
        time,
        tokens,
        resume: format!("claude --resume {id}"),
    })
}

fn codex_session(file: &Path, time: SystemTime, root: &Path) -> Option<Session> {
    let mut lines = lines(file);
    let start = lines.next().filter(|line| line["type"] == "session_meta")?;
    let start = &start["payload"];
    let dir = PathBuf::from(start["cwd"].as_str()?);
    if !dir.starts_with(root) {
        return None;
    }
    let id = id(start["id"].as_str()?)?;
    let (mut model, mut first) = (None, None);
    let mut tokens = Tokens::default();
    for line in lines {
        let payload = &line["payload"];
        match (line["type"].as_str(), payload["type"].as_str()) {
            (Some("turn_context"), _) => {
                model = payload["model"].as_str().map(str::to_owned).or(model);
            }
            // Of the whole session so far.
            (_, Some("token_count")) => {
                let total = &payload["info"]["total_token_usage"];
                let count = |name| total[name].as_u64();
                if let Some(input) = count("input_tokens") {
                    tokens = Tokens {
                        input,
                        cached: count("cached_input_tokens").unwrap_or(0),
                        output: count("output_tokens").unwrap_or(0),
                    };
                }
            }
            (Some("response_item"), Some("message"))
                if first.is_none() && payload["role"] == "user" =>
            {
                first = prompt(&payload["content"]);
            }
            _ => {}
        }
    }
    Some(Session {
        agent: "Codex",
        title: first?,
        model,
        dir,
        time,
        tokens,
        resume: format!("codex resume {id}"),
    })
}

fn gajae_tokens(line: &Value) -> Tokens {
    let count = |name| line["message"]["usage"][name].as_u64().unwrap_or(0);
    let cached = count("cacheRead");
    Tokens {
        input: count("input") + count("cacheWrite") + cached,
        cached,
        output: count("output"),
    }
}

fn gajae_session(file: &Path, time: SystemTime, root: &Path) -> Option<Session> {
    let mut lines = lines(file);
    let start = lines.next().filter(|line| line["type"] == "session")?;
    let dir = PathBuf::from(start["cwd"].as_str()?);
    if !dir.starts_with(root) {
        return None;
    }
    let id = id(start["id"].as_str()?)?;
    let (mut model, mut first) = (None, None);
    let mut tokens = Tokens::default();
    for line in lines {
        let message = &line["message"];
        match message["role"].as_str() {
            Some("assistant") => {
                model = message["model"].as_str().map(str::to_owned).or(model);
                tokens.add(gajae_tokens(&line));
            }
            Some("user") if first.is_none() => first = prompt(&message["content"]),
            _ => {}
        }
    }
    // Those of its subagents.
    for (_, file) in records(entries(&file.with_extension("")).into_iter()) {
        self::lines(&file).for_each(|line| tokens.add(gajae_tokens(&line)));
    }
    Some(Session {
        agent: "Gajae Code",
        title: title(start["title"].as_str()).or(first)?,
        model,
        dir,
        time,
        tokens,
        resume: format!("gjc --resume={id}"),
    })
}

/// It goes into a command.
fn id(id: &str) -> Option<&str> {
    let is_plain = |char: char| char.is_ascii_alphanumeric() || char == '-';
    (id.starts_with(|char: char| char.is_ascii_alphanumeric()) && id.chars().all(is_plain))
        .then_some(id)
}

/// What the user typed. Agents add texts of their own, which start with a tag or a heading.
fn prompt(content: &Value) -> Option<String> {
    let parts = content.as_array().into_iter().flatten();
    let texts = parts.map(|part| &part["text"]).chain([content]);
    let typed = texts.filter_map(Value::as_str).filter(|text| {
        let text = text.trim_start();
        !text.starts_with('<') && !text.starts_with("# AGENTS.md")
    });
    typed.into_iter().find_map(|text| title(Some(text)))
}

fn title(text: Option<&str>) -> Option<String> {
    let line = text?.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.chars().take(MAX_TITLE).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_of_a_folder_tell_what_they_used() {
        let dir = env::temp_dir().join(format!("nt-history-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("my_repo");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(dir.join("my_repo-2")).unwrap();
        let real = |path: PathBuf| match cfg!(unix) {
            true => fs::canonicalize(path).unwrap(),
            false => path,
        };
        let (sub, other) = (real(root.join("sub")), real(dir.join("my_repo-2")));
        let (claude, codex) = (dir.join("claude"), dir.join("codex"));
        let write = |file: PathBuf, lines: &[Value]| {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let lines: Vec<_> = lines.iter().map(Value::to_string).collect();
            fs::write(file, lines.join("\n") + "\n{\"cut").unwrap();
        };
        let json = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        let user = |cwd: &Path, text: &str| {
            let mut line = json(r#"{"type":"user","message":{}}"#);
            line["cwd"] = cwd.to_str().unwrap().into();
            line["message"]["content"] = text.into();
            line
        };
        let answer = |id: &str| {
            let mut line = json(
                r#"{"type":"assistant","message":{"model":"opus","usage":{"input_tokens":1,
                "cache_creation_input_tokens":20,"cache_read_input_tokens":300,"output_tokens":4}}}"#,
            );
            line["message"]["id"] = id.into();
            line
        };
        let projects = claude.join("projects");
        let of_sub = projects.join(claude_folder(&sub));
        let talk = [
            user(&sub, "<command>x</command>"),
            user(&sub, "\n fix it \nplease"),
            answer("a"),
            answer("a"),
            answer("b"),
        ];
        write(of_sub.join("s-1.jsonl"), &talk);
        write(of_sub.join("s-1/subagents/x.jsonl"), &[answer("c")]);
        write(of_sub.join("empty.jsonl"), &[user(&sub, "<only>")]);
        write(of_sub.join("a;b.jsonl"), &talk);
        // Its name starts the same, but it is another folder.
        let talk = [user(&other, "no"), answer("a")];
        write(
            projects.join(claude_folder(&other)).join("s-2.jsonl"),
            &talk,
        );

        let meta = |cwd: &Path| {
            let mut line = json(r#"{"type":"session_meta","payload":{"id":"c-1"}}"#);
            line["payload"]["cwd"] = cwd.to_str().unwrap().into();
            line
        };
        let rest = [
            r#"{"type":"turn_context","payload":{"model":"gpt"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user",
                "content":[{"text":"<environment>"},{"text":"add tests"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":
                {"input_tokens":50,"cached_input_tokens":30,"output_tokens":6}}}}"#,
        ];
        let rest = rest.map(json);
        let day = codex.join("sessions/2026/12/30");
        write(day.join("one.jsonl"), &[&[meta(&sub)], &rest[..]].concat());
        write(
            day.join("two.jsonl"),
            &[&[meta(&other)], &rest[..]].concat(),
        );

        let gajae = dir.join("gajae");
        let meta = |cwd: &Path| {
            let mut line = json(r#"{"type":"session","id":"g-1","title":"Name it"}"#);
            line["cwd"] = cwd.to_str().unwrap().into();
            line
        };
        let answer = json(
            r#"{"type":"message","message":{"role":"assistant","model":"m",
            "usage":{"input":1,"cacheWrite":2,"cacheRead":30,"output":4}}}"#,
        );
        let talk = |cwd: &Path| [meta(cwd), answer.clone(), answer.clone()];
        let folder = gajae.join("sessions/v2-x");
        write(folder.join("one.jsonl"), &talk(&sub));
        write(folder.join("one/sub.jsonl"), &talk(&sub)[..2]);
        write(folder.join("two.jsonl"), &talk(&other));

        let homes = Homes {
            claude: Some(claude),
            codex: Some(codex),
            gajae: Some(gajae),
        };
        let mut found = sessions_in(homes, &root);
        found.sort_by_key(|session| session.agent);
        let [first, second, third] = &found[..] else {
            panic!("{found:?}");
        };
        assert_eq!(
            (&*first.title, &*first.resume),
            ("fix it", "claude --resume s-1")
        );
        assert_eq!((first.model.as_deref(), &first.dir), (Some("opus"), &sub));
        let tokens = |input, cached, output| Tokens {
            input,
            cached,
            output,
        };
        assert_eq!(first.tokens, tokens(963, 900, 12));
        assert_eq!(
            (&*second.title, &*second.resume),
            ("add tests", "codex resume c-1")
        );
        assert_eq!(second.model.as_deref(), Some("gpt"));
        assert_eq!(second.tokens, tokens(50, 30, 6));
        assert_eq!(
            (&*third.title, &*third.resume),
            ("Name it", "gjc --resume=g-1")
        );
        assert_eq!(third.tokens, tokens(99, 90, 12));
        assert_eq!(sessions_in(Homes::default(), &root), []);
        fs::remove_dir_all(dir).unwrap();
    }
}
