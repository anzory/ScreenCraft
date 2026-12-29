use crate::recorder::Phase;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum State {
    Idle,
    Recording,
    Streaming,
    Both,
    Warning,
}

pub(super) fn state(phase: Phase, active: bool, only: bool, warning: bool) -> State {
    match (active, phase != Phase::Idle && !only) {
        (true, true) => State::Both,
        (true, false) => State::Streaming,
        (false, true) => State::Recording,
        _ if warning => State::Warning,
        _ => State::Idle,
    }
}

pub(super) fn may_hide(phase: Phase, agent: bool, streaming: bool) -> bool {
    !agent && !streaming && matches!(phase, Phase::Idle | Phase::Recording)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tray_active_capture_has_priority_over_warnings() {
        assert_eq!(state(Phase::Idle, false, false, false), State::Idle);
        assert_eq!(state(Phase::Idle, false, false, true), State::Warning);
        assert_eq!(
            state(Phase::Recording, false, false, true),
            State::Recording
        );
        assert_eq!(state(Phase::Recording, true, true, true), State::Streaming);
        assert_eq!(state(Phase::Recording, true, false, false), State::Both);
    }
    #[test]
    fn tray_never_hides_agent_stream_or_pending_countdown() {
        for phase in [
            Phase::Idle,
            Phase::Countdown,
            Phase::Starting,
            Phase::Recording,
            Phase::Confirm,
            Phase::Finishing,
        ] {
            assert!(!may_hide(phase, true, false));
            assert!(!may_hide(phase, false, true));
            assert_eq!(
                may_hide(phase, false, false),
                matches!(phase, Phase::Idle | Phase::Recording)
            );
        }
    }
}
