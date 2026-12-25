//! What agents want to do while the user has not answered yet.

use crate::{Mux, State};
use mux_protocol::{Decision, DecisionSource, Event, MuxError, PaneId, PermissionRequest, Subject};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

/// For each subject, so that agents cannot flood the user.
const MAX_PENDING: usize = 8;

type Answer = Result<(Decision, DecisionSource), MuxError>;

/// For the audit log.
pub fn source_name(source: DecisionSource) -> &'static str {
    match source {
        DecisionSource::App => "app",
        DecisionSource::Notification => "notification",
    }
}

#[derive(Default)]
pub struct Pending(BTreeMap<u64, Waiting>);

struct Waiting {
    request: PermissionRequest,
    deadline: Instant,
    /// Everyone who asked for the same.
    askers: BTreeMap<u64, oneshot::Sender<Answer>>,
}

impl Waiting {
    fn request(&self) -> PermissionRequest {
        let left = self.deadline.saturating_duration_since(Instant::now());
        PermissionRequest {
            remaining_ms: left.as_millis() as u64,
            ..self.request.clone()
        }
    }
}

pub struct Wanted {
    pub pane: Option<PaneId>,
    pub from: Subject,
    pub tool: &'static str,
    pub detail: String,
    pub can_remember: bool,
}

impl State {
    pub fn permissions(&self) -> Vec<PermissionRequest> {
        self.pending.0.values().map(Waiting::request).collect()
    }

    pub fn decide(
        &mut self,
        id: u64,
        decision: Decision,
        source: DecisionSource,
    ) -> Result<(), MuxError> {
        let invalid = |field: &str, reason: &str| MuxError::InvalidArgument {
            field: field.into(),
            reason: reason.into(),
        };
        let waiting = self.pending.0.get(&id);
        let waiting = waiting.ok_or_else(|| invalid("id", "the request no longer waits"))?;
        if decision == Decision::AllowSession && !waiting.request.can_remember {
            return Err(invalid("decision", "has to be made every time"));
        }
        self.resolve(id, Ok((decision, source)));
        Ok(())
    }

    /// Fails the requests that `over` picks.
    pub fn end_requests(&mut self, error: &MuxError, over: impl Fn(&PermissionRequest) -> bool) {
        let waiting = self.pending.0.iter();
        let ended: Vec<_> = waiting
            .filter(|(_, waiting)| over(&waiting.request))
            .map(|(id, _)| *id)
            .collect();
        for id in ended {
            self.resolve(id, Err(error.clone()));
        }
    }

    fn resolve(&mut self, id: u64, answer: Answer) {
        let Some(waiting) = self.pending.0.remove(&id) else {
            return;
        };
        for asker in waiting.askers.into_values() {
            let _ = asker.send(answer.clone());
        }
        let pane = waiting.request.pane;
        self.broadcast(Event::PermissionResolved { id, pane });
    }
}

impl Mux {
    /// Waits for the user. Dropping the future takes the request back.
    pub async fn ask(&self, wanted: Wanted) -> Answer {
        let (sender, answer) = oneshot::channel();
        let (asker, deadline) = self.add_request(wanted, sender)?;
        let answer = tokio::time::timeout_at(deadline.into(), answer).await;
        drop(asker);
        match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) | Err(_) => Err(MuxError::Timeout),
        }
    }

    fn add_request(
        &self,
        wanted: Wanted,
        sender: oneshot::Sender<Answer>,
    ) -> Result<(Asker<'_>, Instant), MuxError> {
        let mut state = self.state.lock().unwrap();
        let own = match wanted.from {
            Subject::Pane(pane) => Some(pane),
            Subject::Client(_) | Subject::Chat(_) => None,
        };
        for pane in wanted.pane.into_iter().chain(own) {
            if !state.panes.contains_key(&pane) {
                return Err(MuxError::NotFound { pane });
            }
        }
        let asker = state.next_id();
        let same = state.pending.0.values_mut().find(|waiting| {
            let request = &waiting.request;
            request.pane == wanted.pane
                && request.from == wanted.from
                && request.tool == wanted.tool
                && request.detail == wanted.detail
        });
        if let Some(waiting) = same {
            waiting.askers.insert(asker, sender);
            let (request, deadline) = (waiting.request.id, waiting.deadline);
            let mux = self;
            return Ok((
                Asker {
                    mux,
                    request,
                    asker,
                },
                deadline,
            ));
        }
        let waiting = state.pending.0.values();
        let from_there = waiting.filter(|waiting| waiting.request.from == wanted.from);
        if from_there.count() >= MAX_PENDING {
            return Err(MuxError::Busy {
                reason: "too many requests wait for the user".into(),
            });
        }
        let id = state.next_id();
        let timeout = Duration::from_secs(state.settings.mcp.approval_timeout_s.into());
        let waiting = Waiting {
            request: PermissionRequest {
                id,
                pane: wanted.pane,
                from: wanted.from,
                tool: wanted.tool.into(),
                detail: wanted.detail,
                can_remember: wanted.can_remember,
                remaining_ms: 0,
            },
            deadline: Instant::now() + timeout,
            askers: BTreeMap::from([(asker, sender)]),
        };
        let deadline = waiting.deadline;
        let request = waiting.request();
        state.pending.0.insert(id, waiting);
        state.broadcast(Event::PermissionRequested(request));
        let asker = Asker {
            mux: self,
            request: id,
            asker,
        };
        Ok((asker, deadline))
    }
}

/// Takes its request back when dropped, unless others wait for the same or it is resolved.
struct Asker<'a> {
    mux: &'a Mux,
    request: u64,
    asker: u64,
}

impl Drop for Asker<'_> {
    fn drop(&mut self) {
        let mut state = self.mux.state.lock().unwrap();
        let Some(waiting) = state.pending.0.get_mut(&self.request) else {
            return;
        };
        waiting.askers.remove(&self.asker);
        if waiting.askers.is_empty() {
            state.resolve(self.request, Err(MuxError::Timeout));
        }
    }
}
