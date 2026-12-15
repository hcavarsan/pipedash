use super::LocalNotification;
use crate::domain::NotificationPreferences;

impl LocalNotification {
    pub(crate) fn allowed_by(&self, preferences: &NotificationPreferences) -> bool {
        preferences.allows(
            self.kind,
            &self.provider_ids,
            self.pipeline_id.as_deref(),
            self.branch.as_deref(),
            self.finish.as_ref(),
        )
    }
}

pub fn wanted_notifications(
    preferences: &NotificationPreferences, notices: Vec<LocalNotification>,
) -> Vec<LocalNotification> {
    notices
        .into_iter()
        .filter(|notice| notice.allowed_by(preferences))
        .collect()
}
