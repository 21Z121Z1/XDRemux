use std::time::Instant;

pub(crate) struct StageProfile {
    group: &'static str,
    start: Option<Instant>,
}

impl StageProfile {
    pub(crate) fn new(group: &'static str, environment: &str) -> Self {
        Self {
            group,
            start: (std::env::var(environment).as_deref() == Ok("1")).then(Instant::now),
        }
    }

    pub(crate) fn disabled(group: &'static str) -> Self {
        Self { group, start: None }
    }

    pub(crate) fn mark(&mut self, stage: &str) {
        if let Some(start) = self.start {
            let end = Instant::now();
            eprintln!(
                "xdremux_{}_profile stage={stage} seconds={:.9}",
                self.group,
                (end - start).as_secs_f64()
            );
            self.start = Some(end);
        }
    }
}
