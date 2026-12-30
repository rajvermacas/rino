//! The one place that says which step may follow which.

use anyhow::{Result, bail};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    ListeningForHex,
    Routing,
    Preview,
    Injecting,
    Cooldown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The start phrase alone: Hex takes the dictation.
    Wake,
    /// The start and stop phrases in one breath: the text is already here.
    WakeWithText,
    Transcript,
    TargetsReady,
    Approved,
    Sent,
    /// Aborted, refused, silent, timed out or failed. Nothing more is typed.
    Canceled,
    CooldownOver,
    /// The speaker went on, so the message wasn't finished.
    Resumed,
}

impl State {
    pub fn next(self, event: Event) -> Result<State> {
        use {Event as E, State as S};
        Ok(match (self, event) {
            (S::Idle, E::Wake) => S::ListeningForHex,
            (S::Idle, E::WakeWithText) => S::Routing,
            (S::ListeningForHex, E::Transcript) => S::Routing,
            (S::Routing, E::TargetsReady) => S::Preview,
            (S::Routing, E::Resumed) => S::Idle,
            (S::Preview, E::Approved) => S::Injecting,
            (S::Injecting, E::Sent) => S::Cooldown,
            (S::ListeningForHex | S::Routing | S::Preview | S::Injecting, E::Canceled) => {
                S::Cooldown
            }
            (S::Cooldown, E::CooldownOver) => S::Idle,
            _ => bail!("{event:?} is not valid in state {self:?}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(events: &[Event]) -> Result<State> {
        events.iter().try_fold(State::Idle, |s, &e| s.next(e))
    }

    #[test]
    fn full_dictation_returns_to_idle() {
        use Event::*;
        for start in [&[Wake, Transcript][..], &[WakeWithText]] {
            let rest = [TargetsReady, Approved, Sent, CooldownOver];
            assert_eq!(walk(&[start, &rest].concat()).unwrap(), State::Idle);
        }
    }

    #[test]
    fn every_active_state_can_cancel_back_to_idle() {
        use Event::*;
        let path = [Wake, Transcript, TargetsReady, Approved];
        for n in 1..=path.len() {
            let events = [&path[..n], &[Canceled, CooldownOver]].concat();
            assert_eq!(walk(&events).unwrap(), State::Idle);
        }
    }

    #[test]
    fn injecting_requires_approval() {
        for state in [
            State::Idle,
            State::ListeningForHex,
            State::Routing,
            State::Cooldown,
            State::Injecting,
        ] {
            assert!(state.next(Event::Approved).is_err());
        }
        assert!(State::Cooldown.next(Event::Wake).is_err());
    }
}
