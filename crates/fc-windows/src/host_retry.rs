//! Bounded pacing shared by initial Shell readiness and taskbar recovery.
use std::time::{Duration, Instant};

pub(crate) const LOGON_TIMEOUT: Duration = Duration::from_secs(600);
pub(crate) const SHELL_TIMEOUT: Duration = Duration::from_secs(60);
const INTERVAL: Duration = Duration::from_secs(1);

pub(crate) enum RetryDecision {
    Attempt,
    Wait,
    Expired,
}

pub(crate) struct HostRetry {
    started: Instant,
    next: Instant,
    pub(crate) timeout: Duration,
    pub(crate) attempts: u32,
}

impl HostRetry {
    pub(crate) fn new(now: Instant, timeout: Duration) -> Self {
        Self {
            started: now,
            next: now,
            timeout,
            attempts: 0,
        }
    }

    pub(crate) fn decide(&mut self, now: Instant) -> RetryDecision {
        if now.duration_since(self.started) >= self.timeout {
            RetryDecision::Expired
        } else if now < self.next {
            RetryDecision::Wait
        } else {
            self.next = now + INTERVAL;
            self.attempts += 1;
            RetryDecision::Attempt
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_do_not_bypass_pacing_or_extend_deadline() {
        let start = Instant::now();
        let mut retry = HostRetry::new(start, LOGON_TIMEOUT);
        assert!(matches!(retry.decide(start), RetryDecision::Attempt));
        for millis in 1..1000 {
            assert!(matches!(
                retry.decide(start + Duration::from_millis(millis)),
                RetryDecision::Wait
            ));
        }
        assert!(matches!(
            retry.decide(start + INTERVAL),
            RetryDecision::Attempt
        ));
        assert_eq!(retry.attempts, 2);
        assert!(matches!(
            retry.decide(start + LOGON_TIMEOUT),
            RetryDecision::Expired
        ));
        assert_eq!(retry.attempts, 2);
    }

    #[test]
    fn logon_waits_ten_minutes_and_taskbar_recovery_gets_one_minute() {
        let start = Instant::now();
        let mut startup = HostRetry::new(start, LOGON_TIMEOUT);
        assert!(matches!(
            startup.decide(start + Duration::from_secs(60)),
            RetryDecision::Attempt
        ));
        assert!(matches!(
            startup.decide(start + Duration::from_secs(599)),
            RetryDecision::Attempt
        ));
        assert!(matches!(
            startup.decide(start + Duration::from_secs(600)),
            RetryDecision::Expired
        ));
        let restart = start + Duration::from_secs(700);
        let mut recovery = HostRetry::new(restart, SHELL_TIMEOUT);
        assert!(matches!(recovery.decide(restart), RetryDecision::Attempt));
        assert!(matches!(
            recovery.decide(restart + Duration::from_secs(60)),
            RetryDecision::Expired
        ));
    }
}
