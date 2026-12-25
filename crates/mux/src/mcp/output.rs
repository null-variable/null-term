//! Makes terminal text fit to hand to an agent.

use regex::{Captures, Regex};
use std::{ops::Range, sync::LazyLock};

const MAX_BYTES: usize = 64 * 1024;
const MASK: &str = "[masked]";

/// After the rules of gitleaks. What `keep` matches stays, to tell what was masked.
static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        -----BEGIN[\ A-Z0-9_-]{0,100}PRIVATE\ KEY(?:\ BLOCK)?-----
            (?s:.*?)(?:-----END[\ A-Z0-9_-]{0,100}PRIVATE\ KEY(?:\ BLOCK)?-----|\z)
        | \b(?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}\b
        | \bgh[pousr]_[A-Za-z0-9]{36,}
        | \bgithub_pat_[A-Za-z0-9_]{36,}
        | \bglpat-[A-Za-z0-9_-]{20,}
        | \bxox[abeoprs]-[A-Za-z0-9-]{10,}
        | \bsk-[A-Za-z0-9_-]{20,}
        | \b[sr]k_(?:live|test)_[A-Za-z0-9]{10,}
        | \bAIza[A-Za-z0-9_-]{35}
        | \beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]+
        | (?P<keep>\b(?i:[A-Z0-9_]*(?:SECRET|TOKEN|PASSWORD|PASSWD|API_?KEY|ACCESS_KEY|PRIVATE_KEY)
            [A-Z0-9_]*)["']?[\ \t]*[=:][\ \t]*)
            (?:"[^"\n]+"|'[^'\n]+'|[^\s"']+)
        "#,
    )
    .expect("the pattern is valid")
});

/// Where `mask` would change the text.
pub fn secrets(text: &str) -> impl Iterator<Item = Range<usize>> {
    SECRETS.captures_iter(text).map(|found| {
        let all = found.get_match();
        let start = found.name("keep").map_or(all.start(), |kept| kept.end());
        start..all.end()
    })
}

pub fn mask(text: &str) -> String {
    let masked = SECRETS.replace_all(text, |found: &Captures| {
        let kept = found.name("keep").map_or("", |kept| kept.as_str());
        format!("{kept}{MASK}")
    });
    masked.into_owned()
}

/// Leaves out the middle of text that is too long.
pub fn shorten(text: &str) -> String {
    if text.len() <= MAX_BYTES {
        return text.to_owned();
    }
    let head = text.floor_char_boundary(MAX_BYTES / 2);
    let tail = text.ceil_char_boundary(text.len() - MAX_BYTES / 2);
    let left_out = tail - head;
    format!(
        "{}\n[... {left_out} bytes left out ...]\n{}",
        &text[..head],
        &text[tail..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_masked() {
        let github = format!("ghp_{}", "a1".repeat(18));
        for (text, expected) in [
            ("id AKIAIOSFODNN7EXAMPLE.", "id [masked]."),
            (&*format!("push {github} now"), "push [masked] now"),
            ("APP_SECRET=hunter2 next", "APP_SECRET=[masked] next"),
            ("db_password: \"two words\"", "db_password: [masked]"),
            ("{\"api_key\": \"abc\"}", "{\"api_key\": [masked]}"),
            (
                "a\n-----BEGIN RSA PRIVATE KEY-----\nMII\n-----END RSA PRIVATE KEY-----\nb",
                "a\n[masked]\nb",
            ),
            ("-----BEGIN PRIVATE KEY-----\ncut off", "[masked]"),
        ] {
            assert_eq!(mask(text), expected);
        }
        for text in ["the token was refused", "cargo test --all", "secret santa"] {
            assert_eq!(mask(text), text);
        }
    }

    #[test]
    fn long_text_loses_its_middle() {
        let short = "가".repeat(100);
        assert_eq!(shorten(&short), short);

        let long = format!("start{}end", "가".repeat(MAX_BYTES));
        let shortened = shorten(&long);
        assert!(shortened.len() < MAX_BYTES + 100);
        assert!(shortened.starts_with("start") && shortened.ends_with("end"));
        assert!(shortened.contains("bytes left out"));
    }
}
