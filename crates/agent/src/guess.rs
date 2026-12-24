//! What an agent that does not report its state seems to do, judged by its screen.

use std::time::{Duration, Instant};

use crate::{Blocked, State};

/// Without output for this long, an agent seems to wait for the user.
const SILENCE: Duration = Duration::from_secs(3);
/// Output this soon after a key only shows what the user types.
const ECHO: Duration = Duration::from_secs(1);
/// A state that does not last this long never was.
const SETTLE: Duration = Duration::from_secs(1);

/// What the rules for an agent find on its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sign {
    Working,
    Input,
    Approval,
}

#[derive(Debug, Clone)]
pub struct Guess {
    state: State,
    /// What the state seems to become, and since when.
    next: Option<(State, Instant)>,
    last_output: Instant,
    last_key: Option<Instant>,
}

impl Guess {
    /// The agent has just started.
    pub fn new(now: Instant) -> Self {
        Self {
            state: State::Working,
            next: None,
            last_output: now,
            last_key: None,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn output(&mut self, now: Instant) {
        let is_echo = |key| now.duration_since(key) < ECHO;
        if !self.last_key.is_some_and(is_echo) {
            self.last_output = now;
        }
    }

    /// Only a line that was entered answers what the agent waits for.
    pub fn input(&mut self, data: &[u8], now: Instant) {
        if !data.ends_with(b"\r") {
            self.last_key = Some(now);
            return;
        }
        *self = Self::new(now);
    }

    /// Call after output, and when `check_at` has come.
    pub fn check(&mut self, sign: Option<Sign>, now: Instant) {
        let is_silent = now.duration_since(self.last_output) >= SILENCE;
        let state = match sign {
            Some(Sign::Working) => State::Working,
            Some(Sign::Input) => State::Blocked(None),
            Some(Sign::Approval) => State::Blocked(Some(Blocked::Permission)),
            // Silence only ends work. It tells nothing about what the agent waits for.
            None if is_silent && self.state == State::Working => State::Blocked(None),
            None if is_silent => self.state,
            None => State::Working,
        };
        if state == self.state {
            self.next = None;
            return;
        }
        let since = match self.next {
            Some((next, since)) if next == state => since,
            _ => now,
        };
        // Silence has already lasted.
        if now.duration_since(since) >= SETTLE || (sign.is_none() && is_silent) {
            self.state = state;
            self.next = None;
        } else {
            self.next = Some((state, since));
        }
    }

    /// When to check again although there is no output. `None` if only output can change the state.
    pub fn check_at(&self) -> Option<Instant> {
        let settled = self.next.map(|(_, since)| since + SETTLE);
        let silent = (self.state == State::Working).then(|| self.last_output + SILENCE);
        settled.into_iter().chain(silent).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAITS: State = State::Blocked(None);
    const ASKS: State = State::Blocked(Some(Blocked::Permission));

    /// Each step has its time in ms, whether there is output, the sign, and the state after it.
    fn check(steps: &[(u64, bool, Option<Sign>, State)]) {
        let start = Instant::now();
        let mut guess = Guess::new(start);
        for (at, has_output, sign, expected) in steps {
            let now = start + Duration::from_millis(*at);
            if *has_output {
                guess.output(now);
            }
            guess.check(*sign, now);
            assert_eq!(guess.state(), *expected, "at {at} ms in {steps:?}");
        }
    }

    #[test]
    fn signs_count_once_they_last() {
        use Sign::*;
        check(&[
            (0, true, Some(Approval), State::Working),
            (900, false, Some(Approval), State::Working),
            (1000, false, Some(Approval), ASKS),
            // Silence does not turn a question into something else.
            (9000, false, Some(Approval), ASKS),
            (9100, true, Some(Working), ASKS),
            (10100, true, Some(Working), State::Working),
        ]);
        // What flickers starts over.
        check(&[
            (0, true, Some(Input), State::Working),
            (900, true, Some(Working), State::Working),
            (1000, true, Some(Input), State::Working),
            (1900, true, Some(Input), State::Working),
            (2000, true, Some(Input), WAITS),
        ]);
    }

    #[test]
    fn silence_only_ends_work() {
        check(&[
            (0, true, None, State::Working),
            (2999, false, None, State::Working),
            (3000, false, None, WAITS),
            (9000, false, None, WAITS),
        ]);
        // A sign of work wins, as some work prints nothing for long.
        check(&[(9000, false, Some(Sign::Working), State::Working)]);
        check(&[
            (0, true, Some(Sign::Approval), State::Working),
            (1000, false, Some(Sign::Approval), ASKS),
            (9000, false, None, ASKS),
        ]);
    }

    #[test]
    fn input_goes_on_with_the_work() {
        let start = Instant::now();
        let mut guess = Guess::new(start);
        assert_eq!(guess.check_at(), Some(start + SILENCE));
        guess.check(None, start + SILENCE);
        assert_eq!((guess.state(), guess.check_at()), (WAITS, None));

        let later = start + 2 * SILENCE;
        // Typing alone is no answer, and its echo is no work.
        guess.input(b"y", later);
        guess.output(later);
        guess.check(None, later);
        assert_eq!((guess.state(), guess.check_at()), (WAITS, None));
        guess.input(b"\r", later);
        assert_eq!(guess.state(), State::Working);
        guess.check(Some(Sign::Input), later);
        assert_eq!(guess.check_at(), Some(later + SETTLE));
    }
}
