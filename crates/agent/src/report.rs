//! The Program Status Protocol, OSC 7501, with which programs tell what they are doing:
//! <https://www.superlogical.com/rex/docs/build/program-status>

use base64::{
    Engine,
    alphabet::STANDARD,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use serde::{Deserialize, Serialize};

/// Answers a program that asks whether the protocol is supported.
pub const QUERY_REPLY: &str = "\x1b]7501;?:states=idle,working,done,blocked,error\
    :kinds=permission,question,auth\x1b\\";

const PREFIX: &[u8] = b"7501;";
const MAX_REPORT: usize = 4096;
const MAX_KEY: usize = 16;
const MAX_APP: usize = 32;
const MAX_ID: usize = 128;
const MAX_ID_SEGMENT: usize = 32;
const MAX_ID_DEPTH: usize = 8;
/// Encoded and decoded.
const MAX_MESSAGE: (usize, usize) = (2732, 2048);
const MAX_TITLE: (usize, usize) = (256, 192);
const MAX_RECORDS: usize = 256;

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Empty for the program itself, or the path of one of its parts.
    pub id: String,
    /// `None` removes the record and all beneath it.
    pub status: Option<Status>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub state: State,
    /// Identifies the program, such as `claude-code`.
    pub app: Option<String>,
    /// One line for people. Empty if the program gives none.
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Idle,
    Working,
    Done,
    /// Goes on only once the user does something, which the program may tell.
    Blocked(Option<Blocked>),
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Blocked {
    Permission,
    Question,
    Auth,
}

pub fn is_query(osc: &[u8]) -> bool {
    osc.strip_prefix(PREFIX)
        .is_some_and(|body| body.trim_ascii() == b"?")
}

/// `None` if the sequence is something else, or a report that must be ignored.
pub fn parse(osc: &[u8]) -> Option<Report> {
    let body = osc.strip_prefix(PREFIX)?;
    if osc.len() > MAX_REPORT {
        return None;
    }
    let body = String::from_utf8_lossy(body);
    let (mut state, mut kind, mut app) = ("", "", "");
    let (mut id, mut title, mut message) = (None, "", "");
    for pair in body.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let is_key = !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_lowercase());
        if !is_key || !has_only(value, b"_.,+/=-") {
            continue;
        }
        if key.len() > MAX_KEY {
            return None;
        }
        match key {
            "state" => state = value,
            "kind" => kind = value,
            "app" => app = value,
            "id" => id = Some(value),
            "title" => title = value,
            "msg" => message = value,
            _ => {}
        }
    }
    if app.len() > MAX_APP || !id.is_none_or(is_id) {
        return None;
    }
    // Only checked: nothing shows the parts of a program one by one yet.
    decode(title, MAX_TITLE)?;
    let message = decode(message, MAX_MESSAGE)?;
    let state = match state {
        "idle" => Some(State::Idle),
        "working" => Some(State::Working),
        "done" => Some(State::Done),
        "error" => Some(State::Error),
        "blocked" => Some(State::Blocked(match kind {
            "permission" => Some(Blocked::Permission),
            "question" => Some(Blocked::Question),
            "auth" => Some(Blocked::Auth),
            _ => None,
        })),
        "clear" => None,
        _ => return None,
    };
    let app = (!app.is_empty() && has_only(app, b"_.+-")).then(|| app.to_owned());
    Some(Report {
        id: id.unwrap_or_default().to_owned(),
        status: state.map(|state| Status {
            state,
            app,
            message,
        }),
    })
}

/// Whether there is nothing but letters, digits and `others`.
fn has_only(text: &str, others: &[u8]) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || others.contains(&byte))
}

fn is_id(id: &str) -> bool {
    let is_segment =
        |segment: &str| (1..=MAX_ID_SEGMENT).contains(&segment.len()) && has_only(segment, b"_.+-");
    id.len() <= MAX_ID && id.split('/').count() <= MAX_ID_DEPTH && id.split('/').all(is_segment)
}

fn decode(text: &str, (max_encoded, max_decoded): (usize, usize)) -> Option<String> {
    if text.len() > max_encoded {
        return None;
    }
    let decoded = BASE64.decode(text).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    if text.len() > max_decoded || text.contains(char::is_control) {
        return None;
    }
    Some(visible(&text))
}

/// Leaves out what could disguise the text around it when shown outside of the terminal.
pub fn visible(text: &str) -> String {
    let hides = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    text.chars().filter(|c| !hides(*c)).collect()
}

/// What is known from the reports in a pane, one status for each id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Records(
    /// The one that was updated last comes last.
    Vec<(String, Status)>,
);

impl Records {
    pub fn apply(&mut self, report: Report) {
        let Report { id, status } = report;
        let Some(status) = status else {
            let is_beneath = |other: &str| {
                let rest = other.strip_prefix(&*id);
                id.is_empty() || rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            };
            self.0.retain(|(other, _)| !is_beneath(other));
            return;
        };
        self.0.retain(|(other, _)| *other != id);
        if self.0.len() >= MAX_RECORDS {
            self.0.remove(0);
        }
        self.0.push((id, status));
    }

    /// The program ended or the shell shows a prompt again. Only results stay.
    pub fn program_ended(&mut self) {
        self.0
            .retain(|(_, status)| matches!(status.state, State::Done | State::Error));
    }

    /// The user came back to the pane, so results are no news any more.
    pub fn seen(&mut self) {
        for (_, status) in &mut self.0 {
            if matches!(status.state, State::Done | State::Error) {
                status.state = State::Idle;
            }
        }
    }

    /// The status that needs the user most. The latest wins among equals.
    pub fn most_urgent(&self) -> Option<Status> {
        let urgency = |state| match state {
            State::Idle => 0,
            State::Done => 1,
            State::Working => 2,
            State::Error => 3,
            State::Blocked(Some(Blocked::Permission)) => 5,
            State::Blocked(_) => 4,
        };
        let mut records = self.0.iter();
        let (id, status) = records
            .by_ref()
            .max_by_key(|(_, status)| urgency(status.state))?;
        let mut status = status.clone();
        // The parts of a program need not repeat which one it is.
        let mut id = id.as_str();
        while status.app.is_none() && !id.is_empty() {
            id = id.rsplit_once('/').map_or("", |(parent, _)| parent);
            let parent = self.0.iter().find(|(other, _)| other == id);
            status.app = parent.and_then(|(_, parent)| parent.app.clone());
        }
        Some(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(body: &str) -> Option<Report> {
        parse(format!("7501;{body}").as_bytes())
    }

    fn state(body: &str) -> Option<State> {
        Some(report(body)?.status?.state)
    }

    #[test]
    fn reports_are_read() {
        let found = report(
            "state=blocked:kind=permission:app=terraform:id=eu/west:new=1:\
             msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/",
        );
        let status = Status {
            state: State::Blocked(Some(Blocked::Permission)),
            app: Some("terraform".into()),
            message: "Apply 3 to add, 1 to change, 0 to destroy?".into(),
        };
        let expected = Report {
            id: "eu/west".into(),
            status: Some(status),
        };
        assert_eq!(found, Some(expected));

        for (body, expected) in [
            ("state=idle", State::Idle),
            ("state=working:progress=40", State::Working),
            ("state=done", State::Done),
            ("state=error:kind=auth", State::Error),
            ("state=blocked", State::Blocked(None)),
            ("state=blocked:kind=new", State::Blocked(None)),
            (
                "state=blocked:kind=auth",
                State::Blocked(Some(Blocked::Auth)),
            ),
            // The last value wins, and malformed pairs do not count.
            (
                "state=idle: state = done :x:=1:state=a b:Key=1",
                State::Done,
            ),
            // Padding is optional.
            ("state=done:msg=YQ", State::Done),
            ("state=done:msg=YQ==", State::Done),
        ] {
            assert_eq!(state(body), Some(expected), "{body}");
        }
        assert_eq!(report("state=clear").unwrap().status, None);
        let app = |body| report(body).unwrap().status.unwrap().app;
        assert_eq!(app("state=idle:app=a/b"), None);
        // "a", a text direction override, "b"
        let hidden = report("state=idle:msg=YeKArmI=").unwrap().status.unwrap();
        assert_eq!(hidden.message, "ab");
    }

    #[test]
    fn bad_reports_are_ignored() {
        let long = |key: &str, len| format!("state=idle:{key}={}", "a".repeat(len));
        for body in [
            "",
            "?",
            "app=a",
            "state=later",
            "state=idle:id=",
            "state=idle:id=a//b",
            "state=idle:id=a,b",
            "state=idle:id=1/2/3/4/5/6/7/8/9",
            "state=idle:msg=a",
            // A line break, a control character of two bytes, and no UTF-8.
            "state=idle:msg=YQpi",
            "state=idle:title=woU=",
            "state=idle:msg=/w==",
            "state=idle:averyverylongkeyx=1",
            &long("id", 33),
            &long("app", 33),
            &long("title", 260),
            &long("msg", 2736),
        ] {
            assert_eq!(report(body), None, "{body}");
        }
        assert_eq!(parse(b"133;A"), None);
        assert!(is_query(b"7501;?"));
        assert!(!is_query(b"7501;state=idle"));
    }

    #[test]
    fn records_follow_the_program() {
        let mut records = Records::default();
        let apply = |records: &mut Records, body: &str| records.apply(report(body).unwrap());
        let urgent = |records: &Records| records.most_urgent().map(|status| status.state);
        assert_eq!(urgent(&records), None);
        for (body, expected) in [
            ("state=idle", Some(State::Idle)),
            ("state=working:id=a", Some(State::Working)),
            ("state=blocked:id=a/b", Some(State::Blocked(None))),
            ("state=working:id=ab", Some(State::Blocked(None))),
            ("state=clear:id=a", Some(State::Working)),
            ("state=done:id=ab", Some(State::Done)),
            ("state=working", Some(State::Working)),
        ] {
            apply(&mut records, body);
            assert_eq!(urgent(&records), expected, "{body}");
        }
        records.program_ended();
        assert_eq!(urgent(&records), Some(State::Done));
        records.seen();
        assert_eq!(urgent(&records), Some(State::Idle));
        apply(&mut records, "state=clear");
        assert_eq!(records, Records::default());

        apply(&mut records, "state=idle:app=deploy");
        apply(&mut records, "state=working:id=eu/west");
        let app = records.most_urgent().unwrap().app;
        assert_eq!(app.as_deref(), Some("deploy"));
        apply(&mut records, "state=clear");

        for id in 0..=MAX_RECORDS {
            apply(&mut records, &format!("state=idle:id={id}"));
        }
        assert_eq!(records.0.len(), MAX_RECORDS);
        assert_eq!(records.0[0].0, "1");
    }
}
