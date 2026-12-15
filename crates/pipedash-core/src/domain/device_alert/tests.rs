use super::*;

#[test]
fn kinds_round_trip_through_their_wire_names() {
    for kind in [
        AlertKind::Failed,
        AlertKind::Degraded,
        AlertKind::LongRun,
        AlertKind::Outage,
        AlertKind::Recovered,
        AlertKind::Finished,
        AlertKind::Test,
    ] {
        assert_eq!(AlertKind::parse(kind.as_str()), Some(kind));
        assert_eq!(
            serde_json::to_value(kind).unwrap(),
            serde_json::json!(kind.as_str())
        );
    }
    assert_eq!(AlertKind::parse("nope"), None);
}

#[test]
fn tones_group_kinds_by_severity() {
    assert_eq!(AlertKind::Failed.tone(), "danger");
    assert_eq!(AlertKind::Degraded.tone(), "danger");
    assert_eq!(AlertKind::LongRun.tone(), "warning");
    assert_eq!(AlertKind::Outage.tone(), "warning");
    assert_eq!(AlertKind::Recovered.tone(), "success");
    assert_eq!(AlertKind::Test.tone(), "success");
}

#[test]
fn preferences_filter_by_kind_provider_and_pipeline() {
    let preferences = NotificationPreferences {
        long_run: false,
        muted_providers: vec![2],
        muted_pipelines: vec!["stub__1__api".into()],
        ..NotificationPreferences::default()
    };

    assert!(preferences.allows(AlertKind::Failed, &[1], Some("stub__1__web"), None, None));
    assert!(!preferences.allows(AlertKind::LongRun, &[1], Some("stub__1__web"), None, None));
    assert!(!preferences.allows(AlertKind::Failed, &[1], Some("stub__1__api"), None, None));
    assert!(!preferences.allows(AlertKind::Outage, &[2], None, None, None));
    assert!(preferences.allows(AlertKind::Outage, &[2, 3], None, None, None));
    assert!(preferences.allows(AlertKind::Outage, &[3], None, None, None));
    assert!(preferences.allows(AlertKind::Outage, &[], None, None, None));
    assert!(preferences.allows(AlertKind::Test, &[2], Some("stub__1__api"), None, None));
    assert!(preferences.kinds_only().allows(
        AlertKind::Failed,
        &[2],
        Some("stub__1__api"),
        None,
        None
    ));
}

#[test]
fn a_watched_pipeline_beats_provider_mutes_and_switches_but_not_its_own_mute() {
    let preferences = NotificationPreferences {
        failed: false,
        long_run: false,
        muted_providers: vec![2],
        muted_pipelines: vec!["stub__2__muted".into()],
        watched_pipelines: vec!["stub__2__api".into(), "stub__2__muted".into()],
        ..NotificationPreferences::default()
    };
    let watched = Some("stub__2__api");

    for kind in [AlertKind::Failed, AlertKind::LongRun, AlertKind::Finished] {
        assert!(
            preferences.allows(kind, &[2], watched, None, None),
            "{kind:?}"
        );
    }
    assert!(!preferences.allows(AlertKind::Finished, &[1], Some("stub__1__web"), None, None));
    assert!(!preferences.allows(AlertKind::Finished, &[], None, None, None));
    assert!(!preferences.allows(
        AlertKind::Finished,
        &[2],
        Some("stub__2__muted"),
        None,
        None
    ));
    assert!(!preferences
        .kinds_only()
        .allows(AlertKind::Finished, &[2], watched, None, None));
}

#[test]
fn a_one_time_watch_lets_only_the_first_finish_after_it_through() {
    let since = DateTime::parse_from_rfc3339("2026-11-04T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let minutes = |m: i64| since + chrono::Duration::minutes(m);
    let preferences = NotificationPreferences {
        failed: false,
        muted_providers: vec![1],
        watch_once: vec![OnceWatch {
            pipeline_id: "stub__1__deploy".into(),
            since,
            fired_at: None,
        }],
        ..NotificationPreferences::default()
    };
    let allows = |kind, finish: RunFinish| {
        preferences.allows(kind, &[1], Some("stub__1__deploy"), None, Some(&finish))
    };

    assert!(allows(
        AlertKind::Finished,
        RunFinish::new(minutes(5), Some(minutes(-30)))
    ));
    assert!(allows(AlertKind::Failed, RunFinish::new(minutes(5), None)));
    assert!(!allows(
        AlertKind::Finished,
        RunFinish::new(minutes(9), Some(minutes(5)))
    ));
    assert!(!allows(
        AlertKind::Finished,
        RunFinish::new(minutes(-1), None)
    ));
    assert!(!preferences.allows(
        AlertKind::Finished,
        &[1],
        Some("stub__1__deploy"),
        None,
        None
    ));
    assert!(!preferences.allows(
        AlertKind::Finished,
        &[1],
        Some("stub__1__other"),
        None,
        Some(&RunFinish::new(minutes(5), None))
    ));
}

#[test]
fn a_used_one_time_watch_only_lets_its_own_finish_through_even_after_a_restart() {
    let since = DateTime::parse_from_rfc3339("2026-11-04T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let minutes = |m: i64| since + chrono::Duration::minutes(m);
    let request = OnceWatch {
        pipeline_id: "stub__1__deploy".into(),
        since,
        fired_at: None,
    };
    let mut stored = NotificationPreferences {
        watch_once: vec![request.clone()],
        ..NotificationPreferences::default()
    };
    let first = RunFinish::new(minutes(5), None);
    let after_restart = RunFinish::new(minutes(40), None);

    assert_eq!(stored.fire_once("stub__1__deploy", &first).len(), 1);
    assert!(stored
        .fire_once("stub__1__deploy", &after_restart)
        .is_empty());

    let mut resent = NotificationPreferences {
        watch_once: vec![
            request,
            OnceWatch {
                pipeline_id: "stub__1__deploy".into(),
                since: minutes(50),
                fired_at: None,
            },
        ],
        ..NotificationPreferences::default()
    };
    resent.keep_fired(&stored);
    let allows = |finish: &RunFinish| {
        resent.watch_once[..1]
            .iter()
            .any(|once| once.matches("stub__1__deploy", finish, &resent.branches))
    };

    assert!(allows(&first));
    assert!(!allows(&after_restart));
    assert_eq!(resent.watch_once[1].fired_at, None);
}

#[test]
fn missing_preference_fields_keep_their_defaults() {
    let preferences: NotificationPreferences =
        serde_json::from_value(serde_json::json!({ "outage": false, "future": true })).unwrap();

    assert_eq!(
        preferences,
        NotificationPreferences {
            outage: false,
            ..NotificationPreferences::default()
        }
    );
}

#[test]
fn alert_ids_are_32_hex_characters() {
    let id = new_alert_id();
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(id, new_alert_id());
}

#[test]
fn branch_selection_limits_known_pipeline_failures_and_recoveries_even_when_watched() {
    let preferences = NotificationPreferences {
        branches: vec!["main".into(), "release".into()],
        watched_pipelines: vec!["api".into()],
        quiet_pipelines: vec!["api".into()],
        muted_pipelines: vec!["other".into()],
        ..Default::default()
    };
    let api = Some("api");
    for kind in [AlertKind::Failed, AlertKind::Degraded, AlertKind::Recovered] {
        for branch in [Some("main"), Some("release"), None, Some(" ")] {
            assert!(preferences.allows(kind, &[1], api, branch, None));
        }
        assert!(!preferences.allows(kind, &[1], api, Some("Main"), None));
        assert!(!preferences.allows(kind, &[1], Some("other"), Some("main"), None));
        assert!(!preferences
            .kinds_only()
            .allows(kind, &[], None, Some("feature/x"), None));
        assert!(NotificationPreferences::default().allows(
            kind,
            &[1],
            api,
            Some("feature/x"),
            None
        ));
    }
    for kind in [
        AlertKind::Finished,
        AlertKind::LongRun,
        AlertKind::StuckQueue,
        AlertKind::Quiet,
    ] {
        assert!(preferences.allows(kind, &[1], api, Some("dev"), None));
    }
    assert!(preferences.allows(AlertKind::Recovered, &[1], None, None, None));
}

#[test]
fn a_one_time_watch_ignores_excluded_branch_finishes_while_respecting_allowed_and_unfiltered_ones()
{
    let since = DateTime::parse_from_rfc3339("2026-11-04T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let minutes = |m: i64| since + chrono::Duration::minutes(m);
    let main_only = NotificationPreferences {
        failed: false,
        recovered: false,
        branches: vec!["main".into()],
        watch_once: vec![OnceWatch {
            pipeline_id: "stub__1__api".into(),
            since,
            fired_at: None,
        }],
        ..NotificationPreferences::default()
    };
    let all_branches = NotificationPreferences {
        branches: Vec::new(),
        ..main_only.clone()
    };

    let after_excluded = RunFinish {
        at: minutes(5),
        previous: None,
        branch_previous: BTreeMap::from([("feature/x".into(), minutes(2))]),
    };
    assert!(main_only.allows(
        AlertKind::Recovered,
        &[1],
        Some("stub__1__api"),
        Some("main"),
        Some(&after_excluded),
    ));
    assert!(!all_branches.allows(
        AlertKind::Recovered,
        &[1],
        Some("stub__1__api"),
        Some("main"),
        Some(&after_excluded),
    ));

    let after_prior_main_and_excluded = RunFinish {
        at: minutes(5),
        previous: None,
        branch_previous: BTreeMap::from([
            ("main".into(), minutes(-10)),
            ("feature/x".into(), minutes(2)),
        ]),
    };
    assert!(main_only.allows(
        AlertKind::Recovered,
        &[1],
        Some("stub__1__api"),
        Some("main"),
        Some(&after_prior_main_and_excluded),
    ));

    let after_allowed_main = RunFinish {
        at: minutes(9),
        previous: None,
        branch_previous: BTreeMap::from([("main".into(), minutes(5))]),
    };
    assert!(!main_only.allows(
        AlertKind::Recovered,
        &[1],
        Some("stub__1__api"),
        Some("main"),
        Some(&after_allowed_main),
    ));

    let after_unfiltered = RunFinish {
        at: minutes(9),
        previous: Some(minutes(4)),
        branch_previous: BTreeMap::from([("feature/x".into(), minutes(6))]),
    };
    assert!(!main_only.allows(
        AlertKind::Failed,
        &[1],
        Some("stub__1__api"),
        Some("main"),
        Some(&after_unfiltered),
    ));
}
