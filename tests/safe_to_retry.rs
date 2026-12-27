//! `safe_to_retry` and the `UnclearWrite` error.

mod support;

use std::error::Error as _;
use std::time::Duration;

use serde_json::json;
use support::{Server, Step, MARKED, UNCLEAR, UNCLEAR_KEYED};
use truto::{Client, Error, Record, Request, RequestOptions};

const OK: Step = Step::Answer(200, r#"{"id":"1"}"#);
const DOWN: Step = Step::Answer(503, "{}");
const NOT_FOUND: Step = Step::Answer(404, "{}");

fn create(client: &Client) -> Request<Record> {
    client
        .unified_api()
        .create("crm", "contacts", "ia", json!({}))
}

fn get(client: &Client) -> Request<Record> {
    client.unified_api().get("crm", "contacts", "1", "ia")
}

#[tokio::test]
async fn a_safe_write_counts_as_a_read() {
    for step in [DOWN, Step::HangUp] {
        let server = Server::start(&[step, OK]).await;
        create(&server.client()).safe_to_retry(true).await.unwrap();
        assert_eq!(server.requests(), 2, "{step:?}");

        let server = Server::start(&[step]).await;
        let e = create(&server.client())
            .safe_to_retry(true)
            .max_retries(1)
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2, "{step:?}");
        assert!(!e.is_unclear_write());
    }
}

#[tokio::test]
async fn a_safe_write_repeats_an_added_5xx() {
    let server = Server::start(&[Step::Answer(500, "{}"), OK]).await;
    create(&server.client())
        .safe_to_retry(true)
        .retry_status_codes([500])
        .await
        .unwrap();
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn a_safe_write_with_a_key_that_truto_reads_still_warns() {
    let server = Server::start(&[DOWN]).await;
    let e = create(&server.client())
        .header("Idempotency-Key", "k1")
        .safe_to_retry(true)
        .max_retries(1)
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert!(e.to_string().ends_with(UNCLEAR_KEYED), "{e}");

    // The Custom API ignores the key, so the call counts as a read.
    let e = server
        .client()
        .custom_api()
        .post("search", "ia", json!({}))
        .header("Idempotency-Key", "k1")
        .safe_to_retry(true)
        .max_retries(1)
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 4);
    assert!(!e.is_unclear_write());
}

#[tokio::test]
async fn a_safe_write_repeats_a_marked_answer_and_keeps_the_warning() {
    let marked = Step::Answer(502, MARKED);
    let server = Server::start(&[marked]).await;
    let e = create(&server.client())
        .safe_to_retry(true)
        .max_retries(1)
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert!(e.to_string().ends_with(UNCLEAR), "{e}");
}

#[tokio::test]
async fn an_unclear_attempt_counts_when_a_later_one_gets_a_clear_error() {
    let server = Server::start(&[DOWN, NOT_FOUND]).await;
    let e = create(&server.client())
        .header("Idempotency-Key", "k1")
        .safe_to_retry(true)
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 2);
    assert!(e.is_not_found());
    assert!(e.to_string().ends_with(UNCLEAR_KEYED), "{e}");

    let server = Server::start(&[Step::Answer(502, MARKED), NOT_FOUND]).await;
    let e = create(&server.client())
        .safe_to_retry(true)
        .await
        .unwrap_err();
    assert!(e.is_not_found() && e.is_unclear_write());

    let server = Server::start(&[DOWN, NOT_FOUND]).await;
    let e = create(&server.client())
        .safe_to_retry(true)
        .await
        .unwrap_err();
    assert!(e.is_not_found() && !e.is_unclear_write());
}

#[tokio::test]
async fn a_read_that_is_not_safe_goes_out_once() {
    let server = Server::start(&[DOWN]).await;
    let client = server.client();
    let e = get(&client).safe_to_retry(false).await.unwrap_err();
    assert_eq!(server.requests(), 1);
    assert!(e.is_unclear_write());

    let mut pager = client
        .unified_api()
        .list("crm", "contacts", "ia")
        .safe_to_retry(false);
    assert!(pager.next_page().await.unwrap_err().is_unclear_write());
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn it_can_be_set_in_the_options_and_on_an_uninstall() {
    let server = Server::start(&[DOWN, OK]).await;
    let options = RequestOptions {
        safe_to_retry: Some(true),
        ..Default::default()
    };
    create(&server.client()).options(options).await.unwrap();
    assert_eq!(server.requests(), 2);

    let page = Step::Answer(200, r#"{"result":[{"id":"1"}]}"#);
    let server = Server::start(&[page, DOWN, OK]).await;
    let client = server.client();
    client
        .integrations()
        .uninstall("i")
        .safe_to_retry(true)
        .await
        .unwrap();
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn a_timeout_and_no_retry_win() {
    let server = Server::start(&[Step::Silent]).await;
    let e = create(&server.client())
        .safe_to_retry(true)
        .timeout(Duration::from_millis(300))
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert!(matches!(e, Error::Timeout));

    let server = Server::start(&[DOWN]).await;
    let write = create(&server.client()).safe_to_retry(true).no_retry();
    write.await.unwrap_err();
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn the_error_methods_look_through_to_the_cause() {
    let server = Server::start(&[Step::Answer(500, r#"{"message":"x"}"#)]).await;
    let e = create(&server.client()).await.unwrap_err();
    assert_eq!(e.status(), Some(500));
    assert_eq!(e.api_error().unwrap().status, 500);
    let body = e.body().unwrap().as_json().unwrap();
    assert_eq!(body["message"], "x");
    assert!(e.source().unwrap().to_string().contains("500"));
    match e {
        Error::UnclearWrite {
            cause,
            with_idempotency_key,
            ..
        } => {
            assert!(matches!(*cause, Error::Api(_)));
            assert!(!with_idempotency_key);
        }
        other => panic!("{other:?}"),
    }
}
