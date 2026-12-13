use std::collections::BTreeMap;

use chrono::{
    DateTime,
    Utc,
};

use super::{
    LocalNotification,
    NotificationState,
    PipelineMark,
};
use crate::application::services::pipeline_service::OVERDUE_RECENT_RUNS;
use crate::domain::pipeline::notice_title;
use crate::domain::{
    AlertKind,
    Pipeline,
    PipelineStatus,
    RunFinish,
};

pub(super) const STUCK_QUEUE_EVENT: &str = "is waiting in the queue too long";
pub(super) const AWAITING_REVIEW_EVENT: &str = "is waiting for deployment review";

impl NotificationState {
    pub(super) fn observe_pipelines(
        &mut self, provider_id: i64, pipelines: &[Pipeline],
    ) -> Vec<LocalNotification> {
        let previous = self.pipelines.remove(&provider_id).unwrap_or_default();
        let mut next = BTreeMap::new();
        let mut found = Vec::new();
        for pipeline in pipelines {
            let old = previous.get(&pipeline.id);
            let finish = old.and_then(|old| old.finish_of(pipeline));
            let (mark, review_alert) = next_mark(pipeline, old, finish);
            if let Some(old) = old {
                let awaiting_success = old.awaiting_success || old.status == PipelineStatus::Failed;
                let recovered = awaiting_success && pipeline.status == PipelineStatus::Success;
                let needs_attention = pipeline.status.needs_attention()
                    && (old.status != pipeline.status || old.last_run != pipeline.last_run);
                if needs_attention {
                    found.push(LocalNotification {
                        finish,
                        ..self.pipeline_notice(
                            pipeline,
                            attention_event(pipeline),
                            attention_kind(pipeline),
                        )
                    });
                } else if recovered {
                    found.push(LocalNotification {
                        finish,
                        ..self.pipeline_notice(pipeline, "passed again", AlertKind::Recovered)
                    });
                } else if let Some(finish) = finish {
                    found.push(LocalNotification {
                        finish: Some(finish),
                        ..self.pipeline_notice(
                            pipeline,
                            finished_event(pipeline),
                            AlertKind::Finished,
                        )
                    });
                }
                if pipeline.stuck_queue_run.is_some() && old.stuck != pipeline.stuck_queue_run {
                    found.push(self.pipeline_notice(
                        pipeline,
                        STUCK_QUEUE_EVENT,
                        AlertKind::StuckQueue,
                    ));
                }
                if review_alert {
                    found.push(self.pipeline_notice(
                        pipeline,
                        AWAITING_REVIEW_EVENT,
                        AlertKind::AwaitingReview,
                    ));
                }
                if pipeline.overdue_run.is_some() && old.overdue != pipeline.overdue_run {
                    found.push(self.pipeline_notice(
                        pipeline,
                        "is running longer than usual",
                        AlertKind::LongRun,
                    ));
                }
                if let Some(cadence) = pipeline
                    .cadence
                    .filter(|cadence| cadence.quiet && !old.quiet)
                {
                    found.push(self.quiet_notice(pipeline, cadence.usual_gap_seconds));
                }
            }
            next.insert(pipeline.id.clone(), mark);
        }
        if !next.is_empty() {
            self.pipelines.insert(provider_id, next);
        }

        found
    }

    pub(super) fn observe_failed(&mut self, pipelines: &[Pipeline]) -> Vec<LocalNotification> {
        let mut found = Vec::new();
        for pipeline in pipelines
            .iter()
            .filter(|pipeline| pipeline.status.needs_attention())
        {
            let marks = self.pipelines.entry(pipeline.provider_id).or_default();
            let old = marks.get(&pipeline.id);
            let handled = old.is_some_and(|old| {
                old.status == pipeline.status && old.last_run == pipeline.last_run
            });
            let finish = old.and_then(|old| old.finish_of(pipeline));
            let (mark, _) = next_mark(pipeline, old, finish);
            marks.insert(pipeline.id.clone(), mark);
            if !handled {
                found.push(LocalNotification {
                    finish,
                    ..self.pipeline_notice(
                        pipeline,
                        attention_event(pipeline),
                        attention_kind(pipeline),
                    )
                });
            }
        }

        found
    }

    pub(super) fn pipeline_notice(
        &self, pipeline: &Pipeline, event: &str, kind: AlertKind,
    ) -> LocalNotification {
        let provider = self
            .providers
            .get(&pipeline.provider_id)
            .map(|mark| mark.name.as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(&pipeline.provider_type);
        let message = pipeline
            .resource_state
            .as_ref()
            .and_then(|state| state.message.as_deref())
            .unwrap_or_default();
        let body = [provider, message]
            .iter()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" · ");

        LocalNotification {
            key: format!("pipeline:{}", pipeline.id),
            title: notice_title(&pipeline.name, event, &pipeline.repository),
            body,
            pipeline_id: Some(pipeline.id.clone()),
            provider_id: Some(pipeline.provider_id),
            provider_ids: vec![pipeline.provider_id],
            kind,
            finish: None,
            level: None,
            link: None,
        }
    }
}

fn attention_event(pipeline: &Pipeline) -> &'static str {
    match pipeline.status {
        PipelineStatus::Degraded => "is degraded",
        _ => "failed",
    }
}

fn finished_event(pipeline: &Pipeline) -> &'static str {
    match pipeline.status {
        PipelineStatus::Cancelled => "was cancelled",
        PipelineStatus::Skipped => "was skipped",
        _ => "succeeded",
    }
}

fn attention_kind(pipeline: &Pipeline) -> AlertKind {
    match pipeline.status {
        PipelineStatus::Degraded => AlertKind::Degraded,
        _ => AlertKind::Failed,
    }
}

impl NotificationState {
    fn quiet_notice(&self, pipeline: &Pipeline, usual_gap_seconds: i64) -> LocalNotification {
        let mut notice = self.pipeline_notice(pipeline, "stopped running", AlertKind::Quiet);
        let usual = format!("Usually runs {}", every(usual_gap_seconds));
        notice.body = if notice.body.is_empty() {
            usual
        } else {
            format!("{} · {usual}", notice.body)
        };

        notice
    }
}

fn every(seconds: i64) -> String {
    let (count, unit) = match seconds {
        s if s >= 86_400 => ((s + 43_200) / 86_400, "day"),
        s if s >= 3_600 => ((s + 1_800) / 3_600, "hour"),
        s => (((s + 30) / 60).max(1), "minute"),
    };
    if count == 1 {
        format!("every {unit}")
    } else {
        format!("every {count} {unit}s")
    }
}

pub(super) enum ReviewObservation<'a> {
    Unknown,
    Authoritative(&'a [String]),
    Single(&'a str),
}

pub(super) fn initial_reviews(pipeline: &Pipeline) -> Option<Vec<String>> {
    match review_observation(pipeline) {
        ReviewObservation::Authoritative(runs) => {
            let mut history = Vec::new();
            record_reviews(&mut history, runs);
            Some(history)
        }
        ReviewObservation::Single(run) => Some(vec![run.to_owned()]),
        ReviewObservation::Unknown => {
            (!tracks_review_status(&pipeline.status, pipeline.last_run)).then(Vec::new)
        }
    }
}

fn review_observation(pipeline: &Pipeline) -> ReviewObservation<'_> {
    if let Some(runs) = pipeline.awaiting_review_runs.as_deref() {
        return ReviewObservation::Authoritative(runs);
    }
    if let Some(run) = pipeline.awaiting_review_run.as_deref() {
        return ReviewObservation::Single(run);
    }

    ReviewObservation::Unknown
}

fn tracks_review_status(status: &PipelineStatus, last_run: Option<DateTime<Utc>>) -> bool {
    *status == PipelineStatus::Running || (*status == PipelineStatus::Pending && last_run.is_some())
}

fn bound_runs<S: AsRef<str>>(runs: &[S]) -> Vec<&str> {
    let mut bounded = Vec::with_capacity(runs.len().min(OVERDUE_RECENT_RUNS));
    for run in runs {
        if bounded.len() == OVERDUE_RECENT_RUNS {
            break;
        }
        let run = run.as_ref();
        if !bounded.contains(&run) {
            bounded.push(run);
        }
    }

    bounded
}

fn record_reviews<S: AsRef<str>>(history: &mut Vec<String>, runs: &[S]) -> bool {
    let mut has_new = false;
    for run in bound_runs(runs).into_iter().rev() {
        if let Some(pos) = history.iter().position(|seen| seen == run) {
            let existing = history.remove(pos);
            history.push(existing);
        } else {
            has_new = true;
            history.push(run.to_owned());
        }
    }
    if history.len() > OVERDUE_RECENT_RUNS {
        let overflow = history.len() - OVERDUE_RECENT_RUNS;
        history.drain(..overflow);
    }

    has_new
}

impl PipelineMark {
    pub(super) fn review_baselined(&self) -> bool {
        self.reviews.is_some() || !tracks_review_status(&self.status, self.last_run)
    }

    pub(super) fn observe_reviews(
        &mut self, observation: ReviewObservation<'_>, previous_baselined: bool,
    ) -> bool {
        let baselined = previous_baselined || self.reviews.is_some();
        match observation {
            ReviewObservation::Unknown => {
                if self.reviews.is_none()
                    && (baselined || !tracks_review_status(&self.status, self.last_run))
                {
                    self.reviews = Some(Vec::new());
                }
                false
            }
            ReviewObservation::Authoritative(runs) => {
                let mut history = self.reviews.take().unwrap_or_default();
                let has_new = record_reviews(&mut history, runs);
                self.reviews = Some(history);
                baselined && has_new
            }
            ReviewObservation::Single(run) => {
                let mut history = self.reviews.take().unwrap_or_default();
                let has_new = record_reviews(&mut history, std::slice::from_ref(&run));
                self.reviews = Some(history);
                baselined && has_new
            }
        }
    }
}

fn next_mark(
    pipeline: &Pipeline, previous: Option<&PipelineMark>, finish: Option<RunFinish>,
) -> (PipelineMark, bool) {
    let mut mark = PipelineMark::of(pipeline);
    let Some(old) = previous else {
        return (mark, false);
    };
    mark.finished_at = finish.map(|finish| finish.at).or(old.finished_at);
    if pipeline.status != PipelineStatus::Success {
        mark.awaiting_success |= old.awaiting_success || old.status == PipelineStatus::Failed;
    }
    if mark.overdue.is_none() {
        mark.overdue = old.overdue.clone();
    }
    if mark.stuck.is_none() {
        mark.stuck = old.stuck.clone();
    }
    mark.reviews = old.reviews.clone();
    let review_alert = mark.observe_reviews(review_observation(pipeline), old.review_baselined());
    mark.checked_at = old.checked_at;
    if pipeline.cadence.is_none() && pipeline.last_run == old.last_run {
        mark.quiet = old.quiet;
    }

    (mark, review_alert)
}
