use super::*;

#[test]
fn only_manual_tokens_in_the_next_fourteen_days_warn() {
    let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let end = now + Duration::days(14);
    let warning = token_expiry_warning(Some(end), now, false).unwrap();
    assert_eq!(warning.expires_at, end);
    assert_eq!(warning.action_label, "Replace token");
    assert!(token_expiry_warning(Some(end + Duration::seconds(1)), now, false).is_none());
    assert!(token_expiry_warning(Some(now), now, false).is_none());
    assert!(token_expiry_warning(Some(now - Duration::days(1)), now, false).is_none());
    assert!(token_expiry_warning(Some(end), now, true).is_none());
    assert!(token_expiry_warning(None, now, false).is_none());
}

#[tokio::test]
async fn summaries_for_providers_without_expiry_do_not_probe_or_warn() {
    use crate::application::test_support::{
        Harness,
        StubProvider,
    };

    let harness = Harness::new().await;
    harness.start().await;
    let (id, stub) = harness.add_stub(StubProvider::new).await;
    harness
        .pipeline_service
        .fetch_now(&[id], std::time::Duration::from_secs(5))
        .await;
    let checks = stub.rate_limit_check_count();
    let summary = harness.provider_service.summary_of(id).await.unwrap();
    assert!(summary.token_expiry_warning.is_none());
    assert_eq!(stub.rate_limit_check_count(), checks);
    assert_eq!(stub.fetch_count(), 1);
}
