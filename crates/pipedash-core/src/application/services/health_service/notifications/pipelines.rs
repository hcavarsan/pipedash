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
use crate::domain::pipeline::notice_title;
use crate::domain::{
    AlertKind,
    Pipeline,
    PipelineStatus,
    RunFinish,
};

pub(super) const STUCK_QUEUE_EVENT: &str = "is waiting in the queue too long";
const MAX_BRANCH_FINISHES: usize = 64;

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
            let mut finish_branch = None;
            if let Some(old) = old {
                let awaiting_success = old.awaiting_success || old.status == PipelineStatus::Failed;
                let recovered = awaiting_success && pipeline.status == PipelineStatus::Success;
                let needs_attention = pipeline.status.needs_attention()
                    && (old.status != pipeline.status || old.last_run != pipeline.last_run);
                if needs_attention {
                    let notice = LocalNotification {
                        finish: finish.clone(),
                        ..self.pipeline_notice(
                            pipeline,
                            attention_event(pipeline),
                            attention_kind(pipeline),
                        )
                    };
                    finish_branch = notice.branch.clone();
                    found.push(notice);
                } else if recovered {
                    let notice = LocalNotification {
                        finish: finish.clone(),
                        ..self.pipeline_notice(pipeline, "passed again", AlertKind::Recovered)
                    };
                    finish_branch = notice.branch.clone();
                    found.push(notice);
                } else if let Some(finish) = finish.clone() {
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
            let mark = next_mark(pipeline, old, finish.as_ref(), finish_branch.as_deref());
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
            let old = self
                .pipelines
                .get(&pipeline.provider_id)
                .and_then(|marks| marks.get(&pipeline.id));
            let handled = old.is_some_and(|old| {
                old.status == pipeline.status && old.last_run == pipeline.last_run
            });
            let finish = old.and_then(|old| old.finish_of(pipeline));
            let notice = (!handled).then(|| LocalNotification {
                finish: finish.clone(),
                ..self.pipeline_notice(
                    pipeline,
                    attention_event(pipeline),
                    attention_kind(pipeline),
                )
            });
            let finish_branch = notice.as_ref().and_then(|notice| notice.branch.clone());
            let mark = next_mark(pipeline, old, finish.as_ref(), finish_branch.as_deref());
            self.pipelines
                .entry(pipeline.provider_id)
                .or_default()
                .insert(pipeline.id.clone(), mark);
            if let Some(notice) = notice {
                found.push(notice);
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
            branch: if kind.filters_by_branch() {
                pipeline.branch.clone()
            } else {
                None
            },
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

fn next_mark(
    pipeline: &Pipeline, previous: Option<&PipelineMark>, finish: Option<&RunFinish>,
    finish_branch: Option<&str>,
) -> PipelineMark {
    let mut mark = PipelineMark::of(pipeline);
    let Some(old) = previous else {
        return mark;
    };
    mark.finished_at = old.finished_at;
    mark.branch_finished_at = old.branch_finished_at.clone();
    if let Some(finish) = finish {
        record_finish(&mut mark, finish.at, finish_branch);
    }
    if pipeline.status != PipelineStatus::Success {
        mark.awaiting_success |= old.awaiting_success || old.status == PipelineStatus::Failed;
    }
    if mark.overdue.is_none() {
        mark.overdue = old.overdue.clone();
    }
    if mark.stuck.is_none() {
        mark.stuck = old.stuck.clone();
    }
    mark.checked_at = old.checked_at;
    if pipeline.cadence.is_none() && pipeline.last_run == old.last_run {
        mark.quiet = old.quiet;
    }

    mark
}

fn record_finish(mark: &mut PipelineMark, at: DateTime<Utc>, branch: Option<&str>) {
    match branch.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => {
            if mark.finished_at.is_some_and(|unfiltered| at <= unfiltered) {
                return;
            }
            mark.branch_finished_at
                .entry(name.to_owned())
                .and_modify(|ts| *ts = (*ts).max(at))
                .or_insert(at);
            if mark.branch_finished_at.len() > MAX_BRANCH_FINISHES {
                if let Some(oldest) = mark
                    .branch_finished_at
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(branch, _)| branch.clone())
                {
                    mark.branch_finished_at.remove(&oldest);
                }
            }
        }
        None => {
            let latest = mark.finished_at.map_or(at, |prev| prev.max(at));
            mark.finished_at = Some(latest);
            mark.branch_finished_at.retain(|_, ts| *ts > latest);
        }
    }
}
