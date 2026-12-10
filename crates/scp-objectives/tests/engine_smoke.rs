#![cfg(feature = "engine")]
mod support;

use support::*;

#[tokio::test]
async fn unknown_methods_and_read_only_sessions_are_refused_before_any_work() {
    let w = World::new().await;
    assert_eq!(
        w.code(&human(), "obj_nope", serde_json::json!({})).await,
        "method_not_found"
    );
    let mut reader = human();
    reader.read_only = true;
    assert_eq!(
        w.code(&reader, "obj_create", serde_json::json!({})).await,
        "unauthorized"
    );
    assert_eq!(
        w.code(&human(), "obj_get", serde_json::json!([])).await,
        "invalid_params"
    );
}
