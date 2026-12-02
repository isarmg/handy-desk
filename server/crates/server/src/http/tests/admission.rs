use crate::{
    AppError,
    http::{
        DeviceAdmission,
        clients::result_completes_pending,
        tasks::{TaskListQuery, run_admitted_task_write, task_page_response},
    },
};
use http_body_util::BodyExt;
use std::time::Duration;

#[test]
fn old_result_cannot_release_a_newly_dispatched_inspection() {
    assert!(!result_completes_pending(Some("inspect"), true, "inspect"));
    assert!(!result_completes_pending(Some("inspect"), true, "other"));
    assert!(result_completes_pending(Some("inspect"), false, "inspect"));
    assert!(!result_completes_pending(Some("inspect"), false, "other"));
    assert!(!result_completes_pending(None, false, "inspect"));
}

#[test]
fn hello_adopted_execution_can_complete_without_a_new_inspection_start() {
    assert!(result_completes_pending(Some("adopted"), false, "adopted"));
}

#[test]
fn log_range_query_validates_before_history_admission() {
    use serde_json::json;
    for value in [
        json!({}),
        json!({"start_date":"2022-02-01"}),
        json!({"end_date":"2023-02-02"}),
        json!({"date":"2022-02-01","start_date":"2022-02-01","end_date":"2023-02-02"}),
        json!({"recent":50,"start_date":"2022-02-01","end_date":"2023-02-02"}),
        json!({"start_date":"2023-02-02","end_date":"2022-02-01"}),
        json!({"start_date":"2022-02-29","end_date":"2023-02-02"}),
        json!({"start_date":"0000-01-01","end_date":"2023-02-02"}),
    ] {
        let query: TaskListQuery = serde_json::from_value(value).unwrap();
        assert!(query.parse().is_err());
    }
    for value in [
        json!({"date":"2024-02-29"}),
        json!({"start_date":"2022-02-01","end_date":"2023-02-02"}),
        json!({"recent":50}),
    ] {
        let query: TaskListQuery = serde_json::from_value(value).unwrap();
        assert!(query.parse().is_ok());
    }
}

#[tokio::test]
async fn cancelled_http_write_retains_its_instance_slot_until_the_worker_finishes() {
    let writes = DeviceAdmission::new(4);
    let (started, running) = tokio::sync::oneshot::channel();
    let (complete, done) = tokio::sync::oneshot::channel();
    let caller = tokio::spawn(run_admitted_task_write(
        writes.acquire("cancelled-device").unwrap(),
        async move {
            started.send(()).unwrap();
            done.await.unwrap();
            Ok(())
        },
    ));
    running.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(matches!(
        writes.acquire("cancelled-device"),
        Err(AppError::TooManyRequests { .. })
    ));
    let unaffected = writes.acquire("unaffected-device").unwrap();
    complete.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if writes.acquire("cancelled-device").is_ok() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(unaffected);
}

#[tokio::test]
async fn historical_read_admission_is_per_device_global_and_held_by_the_response_body() {
    let reads = DeviceAdmission::new(4);
    let response = task_page_response(
        vec![b' '; 32 * 1024],
        reads.acquire("noisy-device").unwrap(),
    );
    assert!(matches!(
        reads.acquire("noisy-device"),
        Err(AppError::TooManyRequests { .. })
    ));
    let second = reads.acquire("second-device").unwrap();
    let third = reads.acquire("third-device").unwrap();
    let fourth = reads.acquire("fourth-device").unwrap();
    assert!(matches!(
        reads.acquire("fifth-device"),
        Err(AppError::TooManyRequests { .. })
    ));
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .len(),
        32 * 1024
    );
    let resumed = reads.acquire("noisy-device").unwrap();
    drop((second, third, fourth, resumed));
    let permit = reads.acquire("different-device").unwrap();
    let response = task_page_response(vec![0; 32 * 1024], permit);
    drop(response);
    assert!(reads.acquire("different-device").is_ok());
}

#[tokio::test]
async fn historical_read_permit_follows_a_retained_chunk_after_body_drop() {
    let reads = DeviceAdmission::new(4);
    let mut body =
        task_page_response(vec![0; 32 * 1024], reads.acquire("held-chunk").unwrap()).into_body();
    let chunk = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(chunk.len(), 16 * 1024);
    drop(body);
    assert!(matches!(
        reads.acquire("held-chunk"),
        Err(AppError::TooManyRequests { .. })
    ));
    drop(chunk);
    assert!(reads.acquire("held-chunk").is_ok());
}

#[test]
fn websocket_admission_rejects_duplicate_devices_without_using_another_instances_slot() {
    let slots = DeviceAdmission::new(2);
    let first = slots.acquire("first-device").unwrap();
    assert!(matches!(
        slots.acquire("first-device"),
        Err(AppError::TooManyRequests { .. })
    ));
    let other = slots.acquire("other-device").unwrap();
    assert!(matches!(
        slots.acquire("third-device"),
        Err(AppError::TooManyRequests { retry_after: 1 })
    ));
    drop(first);
    assert!(slots.acquire("first-device").is_ok());
    drop(other);
}
