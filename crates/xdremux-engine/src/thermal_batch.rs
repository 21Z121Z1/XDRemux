use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const NOMINAL_RECOVERY: Duration = Duration::from_secs(10);

/// System thermal pressure observed by the host, independent of photo quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalState {
    Nominal,
    Fair,
    Serious,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalAdmission {
    StartPhoto,
    Wait(Duration),
    StopBatch,
}

#[derive(Debug, Clone, Copy, Default)]
enum Recovery {
    #[default]
    Ready,
    AwaitingNominal,
    ConfirmingNominal(Duration),
    Stopped,
}

/// Admission policy for one photo in flight. The host passes monotonic time
/// and retains ownership of signals, sleeping, cancellation and publication.
#[derive(Debug, Default)]
pub struct ThermalBatchPolicy {
    recovery: Recovery,
    idle_until: Duration,
}

impl ThermalBatchPolicy {
    pub fn photo_finished(&mut self, now: Duration, active: Duration) {
        self.idle_until = now.saturating_add(active);
    }

    pub fn next_photo(
        &mut self,
        now: Duration,
        state: ThermalState,
        low_power: bool,
    ) -> ThermalAdmission {
        use ThermalAdmission::{StartPhoto, StopBatch, Wait};
        use ThermalState::{Critical, Fair, Nominal, Serious};

        self.recovery = match (self.recovery, state) {
            (Recovery::Stopped, _) | (_, Critical) => Recovery::Stopped,
            (_, Serious) | (Recovery::ConfirmingNominal(_), Fair) => Recovery::AwaitingNominal,
            (Recovery::AwaitingNominal, Nominal) => Recovery::ConfirmingNominal(now),
            (Recovery::ConfirmingNominal(since), Nominal)
                if now.saturating_sub(since) >= NOMINAL_RECOVERY =>
            {
                Recovery::Ready
            }
            (recovery, _) => recovery,
        };
        match self.recovery {
            Recovery::Stopped => return StopBatch,
            Recovery::AwaitingNominal | Recovery::ConfirmingNominal(_) => {
                return Wait(POLL_INTERVAL)
            }
            Recovery::Ready => {}
        }

        let idle = self.idle_until.saturating_sub(now);
        if (state == Fair || low_power) && !idle.is_zero() {
            Wait(idle.min(POLL_INTERVAL))
        } else {
            StartPhoto
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ThermalAdmission::{StartPhoto, StopBatch, Wait};
    use ThermalState::{Critical, Fair, Nominal, Serious};

    #[test]
    fn nominal_has_no_delay_and_fair_or_low_power_rests_for_the_previous_job() {
        let mut policy = ThermalBatchPolicy::default();
        let finished = Duration::from_secs(5);
        let active = Duration::from_secs(3);
        policy.photo_finished(finished, active);
        assert_eq!(policy.next_photo(finished, Nominal, false), StartPhoto);
        assert_eq!(
            policy.next_photo(finished, Fair, false),
            Wait(POLL_INTERVAL)
        );
        assert_eq!(
            policy.next_photo(finished, Nominal, true),
            Wait(POLL_INTERVAL)
        );
        let half_second_left = finished + active - Duration::from_millis(500);
        assert_eq!(
            policy.next_photo(half_second_left, Fair, false),
            Wait(Duration::from_millis(500)),
        );
        assert_eq!(
            policy.next_photo(finished + active, Fair, false),
            StartPhoto
        );
    }

    #[test]
    fn serious_pressure_pauses_and_a_return_to_fair_restarts_recovery() {
        let mut policy = ThermalBatchPolicy::default();
        let mut observe =
            |seconds, state| policy.next_photo(Duration::from_secs(seconds), state, false);
        assert_eq!(observe(0, Serious), Wait(POLL_INTERVAL));
        assert_eq!(observe(1, Nominal), Wait(POLL_INTERVAL));
        assert_eq!(observe(9, Fair), Wait(POLL_INTERVAL));
        assert_eq!(observe(10, Nominal), Wait(POLL_INTERVAL));
        assert_eq!(observe(19, Nominal), Wait(POLL_INTERVAL));
        assert_eq!(observe(20, Nominal), StartPhoto);
    }

    #[test]
    fn critical_pressure_stops_admission_for_the_rest_of_the_batch() {
        let mut policy = ThermalBatchPolicy::default();
        assert_eq!(policy.next_photo(Duration::ZERO, Critical, true), StopBatch);
        assert_eq!(
            policy.next_photo(Duration::from_secs(300), Nominal, false),
            StopBatch
        );
    }
}
