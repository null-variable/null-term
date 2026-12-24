//! Which programs are agents, and what their screens look like in each state.

use std::sync::LazyLock;

use regex::RegexSet;
use serde::Deserialize;

use crate::Sign;

/// How many of the last lines with text count.
const LINES: usize = 15;

static BUILT_IN: LazyLock<Vec<Rules>> = LazyLock::new(|| {
    [
        include_str!("../../../assets/agents/claude.toml"),
        include_str!("../../../assets/agents/codex.toml"),
        include_str!("../../../assets/agents/gemini.toml"),
        include_str!("../../../assets/agents/opencode.toml"),
        include_str!("../../../assets/agents/aider.toml"),
    ]
    .map(|text| toml::from_str(text).expect("the built-in rules are valid"))
    .into()
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    /// The name of the program.
    pub name: String,
    #[serde(default, deserialize_with = "patterns")]
    working: RegexSet,
    #[serde(default, deserialize_with = "patterns")]
    input: RegexSet,
    #[serde(default, deserialize_with = "patterns")]
    approval: RegexSet,
}

fn patterns<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<RegexSet, D::Error> {
    let patterns = Vec::<String>::deserialize(deserializer)?;
    RegexSet::new(patterns).map_err(serde::de::Error::custom)
}

impl Rules {
    /// The rules for the program with these arguments, its name included.
    pub fn find(args: &[String]) -> Option<&'static Self> {
        let name = |arg: &String| {
            let file = arg.rsplit(['/', '\\']).next().unwrap_or_default();
            let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
            stem.to_ascii_lowercase()
        };
        let program = name(args.first()?);
        let runs_scripts =
            ["node", "bun", "deno"].contains(&&*program) || program.starts_with("python");
        // Many agents are scripts.
        let script = args[1..].iter().find(|arg| !arg.starts_with('-'));
        let script = script.filter(|_| runs_scripts).map(name);
        BUILT_IN
            .iter()
            .find(|rules| rules.name == program || Some(&rules.name) == script.as_ref())
    }

    /// The programs that are known to be agents.
    pub fn names() -> impl Iterator<Item = &'static str> {
        BUILT_IN.iter().map(|rules| &*rules.name)
    }

    pub fn sign(&self, screen: &str) -> Option<Sign> {
        let lines = screen.lines().rev().filter(|line| !line.trim().is_empty());
        let lines: Vec<_> = lines.take(LINES).collect();
        let shows = |patterns: &RegexSet| lines.iter().any(|line| patterns.is_match(line));
        // Questions may show below a sign of work.
        [
            (&self.approval, Sign::Approval),
            (&self.working, Sign::Working),
            (&self.input, Sign::Input),
        ]
        .into_iter()
        .find_map(|(patterns, sign)| shows(patterns).then_some(sign))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_are_found_by_their_arguments() {
        let find = |line: &str| {
            let args: Vec<_> = line.split(' ').map(String::from).collect();
            Rules::find(&args).map(|rules| &*rules.name)
        };
        for (line, expected) in [
            ("claude", Some("claude")),
            ("/opt/bin/codex --model a", Some("codex")),
            (r"C:\bin\opencode.exe", Some("opencode")),
            ("node --no-warnings /usr/bin/gemini -p a", Some("gemini")),
            (
                "/usr/bin/python3.12 /home/me/.local/bin/aider",
                Some("aider"),
            ),
            ("vim claude", None),
            ("node server.js claude", None),
            ("python3", None),
        ] {
            assert_eq!(find(line), expected, "{line}");
        }
        assert!(Rules::find(&[]).is_none());
    }

    #[test]
    fn screens_show_what_agents_do() {
        let sign = |agent: &str, screen: &str| Rules::find(&[agent.into()]).unwrap().sign(screen);
        for (agent, screen, expected) in [
            (
                "claude",
                "✻ Thinking… (3s · esc to interrupt)\n\n> \n",
                Some(Sign::Working),
            ),
            (
                "claude",
                "Do you want to proceed?\n❯ 1. Yes\n  2. No\n",
                Some(Sign::Approval),
            ),
            ("claude", "The build passes.\n", None),
            (
                "aider",
                "Run shell command? (Y)es/(N)o [Yes]: \n",
                Some(Sign::Approval),
            ),
            ("aider", "main.py\n> \n", Some(Sign::Input)),
        ] {
            assert_eq!(sign(agent, screen), expected, "{agent}: {screen}");
        }
        // What has scrolled up is over.
        let old = format!("Do you want to proceed?\n{}", "text\n".repeat(LINES));
        assert_eq!(sign("claude", &old), None);
    }
}
