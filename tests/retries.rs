//! Which calls go out again, and what the error says about a write that may
//! have gone through.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use support::{client, closed_uri, Server, Step, MARKED, UNCLEAR, UNCLEAR_KEYED};
use truto::{Client, Error, Record, Request};

const OK: Step = Step::Answer(200, r#"{"id":"1"}"#);

fn create(client: &Client) -> Request<Record> {
    client
        .unified_api()
        .create("crm", "contacts", "ia", json!({ "name": "Ada" }))
}

fn get(client: &Client) -> Request<Record> {
    client.unified_api().get("crm", "contacts", "1", "ia")
}

/// A hook that counts, and its counter.
fn counter() -> (
    Arc<AtomicUsize>,
    impl Fn(u32, Option<u16>) + Send + Sync + 'static,
) {
    let count = Arc::new(AtomicUsize::new(0));
    let hook = count.clone();
    (count, move |_, _| {
        hook.fetch_add(1, Ordering::SeqCst);
    })
}

fn assert_warns(e: &Error, text: &str) {
    assert!(e.to_string().ends_with(&format!(". {text}")), "{e}");
}

fn assert_no_warning(e: &Error) {
    assert!(!e.to_string().contains("may have gone through"), "{e}");
}

#[tokio::test]
async fn a_create_goes_out_once_after_an_unclear_status() {
    for status in [408, 502, 503, 504, 500, 520, 522, 524] {
        let server = Server::start(&[Step::Answer(status, "{}")]).await;
        let e = create(&server.client()).await.unwrap_err();
        assert_eq!(server.requests(), 1, "{status}");
        assert_eq!(e.status(), Some(status));
        assert_warns(&e, UNCLEAR);
    }
}

#[tokio::test]
async fn a_create_goes_out_once_after_an_added_5xx() {
    let server = Server::start(&[Step::Answer(500, "{}")]).await;
    let e = create(&server.client())
        .retry_status_codes([500])
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_warns(&e, UNCLEAR);
}

#[tokio::test]
async fn a_create_goes_out_once_after_a_broken_connection() {
    for step in [Step::HangUp, Step::BreakOff(200)] {
        let server = Server::start(&[step]).await;
        let e = create(&server.client()).await.unwrap_err();
        assert_eq!(server.requests(), 1, "{step:?}");
        assert_warns(&e, UNCLEAR);
    }
}

#[tokio::test]
async fn every_kind_of_write_goes_out_once() {
    let batch = serde_json::from_value(json!({
        "integrated_account_id": "ia", "resources": [],
    }))
    .unwrap();
    let mcp = serde_json::from_value(json!({ "name": "s" })).unwrap();
    type Send = dyn Fn(&Client) -> Request<Value>;
    let writes: Vec<(&str, Box<Send>)> = vec![
        (
            "unified update",
            Box::new(|c| {
                c.unified_api()
                    .update("crm", "contacts", "1", "ia", json!({}))
                    .typed()
            }),
        ),
        (
            "unified delete",
            Box::new(|c| c.unified_api().delete("crm", "contacts", "1", "ia").typed()),
        ),
        (
            "unified custom method",
            Box::new(|c| {
                c.unified_api()
                    .custom_method("crm", "contacts", "merge", "ia")
                    .typed()
            }),
        ),
        (
            "proxy create",
            Box::new(|c| c.proxy_api().create("tickets", "ia", json!({})).typed()),
        ),
        (
            "custom API",
            Box::new(|c| c.custom_api().post("import", "ia", json!({})).typed()),
        ),
        (
            "tools/call",
            Box::new(|c| c.mcp().call_tool("t", "create", json!({})).typed()),
        ),
        (
            "any MCP payload",
            Box::new(|c| c.mcp().call("t", json!({ "method": "tools/list" })).typed()),
        ),
        (
            "admin create",
            Box::new(|c| c.unified_models().create(&Default::default()).typed()),
        ),
        (
            "batch request",
            Box::new(move |c| c.batch_requests().create(&batch).typed()),
        ),
        (
            "MCP server",
            Box::new(move |c| {
                c.integrated_accounts()
                    .create_mcp_server("ia", &mcp)
                    .typed()
            }),
        ),
    ];
    for (name, write) in writes {
        for step in [Step::Answer(503, "{}"), Step::HangUp] {
            let server = Server::start(&[step]).await;
            let e = write(&server.client()).await.unwrap_err();
            assert_eq!(server.requests(), 1, "{name} after {step:?}");
            assert_warns(&e, UNCLEAR);
        }
        // A 429 still repeats every one of them.
        let busy = Step::Header(429, "Retry-After: 0", "{}");
        let server = Server::start(&[busy, OK]).await;
        write(&server.client()).await.unwrap();
        assert_eq!(server.requests(), 2, "{name} after 429");
    }
}

#[tokio::test]
async fn a_read_goes_out_again() {
    for step in [
        Step::Answer(408, "{}"),
        Step::Answer(502, "{}"),
        Step::Answer(503, "{}"),
        Step::Answer(504, "{}"),
        Step::HangUp,
        Step::BreakOff(200),
    ] {
        let server = Server::start(&[step, OK]).await;
        get(&server.client()).await.unwrap();
        assert_eq!(server.requests(), 2, "{step:?}");
    }
}

#[tokio::test]
async fn a_read_that_runs_out_of_retries_has_no_warning() {
    for step in [Step::Answer(503, "{}"), Step::HangUp] {
        let server = Server::start(&[step]).await;
        let e = get(&server.client()).max_retries(1).await.unwrap_err();
        assert_eq!(server.requests(), 2, "{step:?}");
        assert_no_warning(&e);
    }
}

#[tokio::test]
async fn a_list_page_goes_out_again_after_a_broken_connection() {
    let page = Step::Answer(200, r#"{"result":[{"id":"1"}]}"#);
    let server = Server::start(&[Step::HangUp, page]).await;
    let client = server.client();
    let all = client.unified_api().list("crm", "contacts", "ia");
    assert_eq!(all.collect_all().await.unwrap().len(), 1);
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn a_post_that_only_reads_goes_out_again() {
    type Send = fn(&Client) -> Request<Record>;
    let reads: [(&str, Send); 5] = [
        ("unified list", |c| {
            c.unified_api()
                .custom_method("crm", "contacts", "list", "ia")
        }),
        ("proxy get", |c| {
            c.proxy_api().custom_method("tickets", "get", "ia")
        }),
        ("proxy download", |c| {
            c.proxy_api().custom_method("files", "download", "ia")
        }),
        ("initialize", |c| c.mcp().initialize("t", "me", "1")),
        ("tools/list", |c| c.mcp().list_tools("t")),
    ];
    for (name, read) in reads {
        let server = Server::start(&[Step::Answer(503, "{}"), OK]).await;
        read(&server.client()).typed::<Value>().await.unwrap();
        assert_eq!(server.requests(), 2, "{name}");
    }
}

#[tokio::test]
async fn reads_and_writes_go_out_again_after_409_425_and_429() {
    for status in [409, 425, 429] {
        let busy = Step::Header(status, "Retry-After: 0", "{}");
        let server = Server::start(&[busy, OK]).await;
        create(&server.client()).await.unwrap();
        assert_eq!(server.requests(), 2, "create after {status}");

        let server = Server::start(&[busy, OK]).await;
        get(&server.client()).await.unwrap();
        assert_eq!(server.requests(), 2, "get after {status}");

        let server = Server::start(&[busy]).await;
        let e = create(&server.client()).max_retries(1).await.unwrap_err();
        assert_eq!(server.requests(), 2);
        assert_no_warning(&e);
    }
}

#[tokio::test]
async fn a_425_waits_for_retry_after() {
    let early = Step::Header(425, "Retry-After: 1", "{}");
    let server = Server::start(&[early, OK]).await;
    let start = Instant::now();
    create(&server.client()).await.unwrap();
    // The first backoff is at most half a second.
    assert!(start.elapsed() >= Duration::from_secs(1));
}

#[tokio::test]
async fn a_clear_error_has_no_warning() {
    for status in [400, 401, 404, 422] {
        let server = Server::start(&[Step::Answer(status, "{}")]).await;
        let e = create(&server.client()).await.unwrap_err();
        assert_eq!(server.requests(), 1);
        assert!(matches!(e, Error::Api(_)));
        assert_no_warning(&e);
    }
}

#[tokio::test]
async fn a_refused_connection_repeats_a_write_without_a_warning() {
    let client = client(&closed_uri().await);
    for request in [create(&client), get(&client)] {
        let (retries, hook) = counter();
        let e = request.max_retries(1).on_retry(hook).await.unwrap_err();
        assert_eq!(retries.load(Ordering::SeqCst), 1);
        assert!(matches!(e, Error::Transport(_)), "{e:?}");
        assert_no_warning(&e);
    }
}

#[tokio::test]
async fn a_refused_connection_after_a_redirect_is_unclear() {
    // The first server had the whole request, so the write may have gone through.
    let location = format!("Location: {}/next", closed_uri().await);
    let server = Server::start(&[Step::Header(307, location.leak(), "")]).await;
    let e = create(&server.client()).await.unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_warns(&e, UNCLEAR);

    let e = get(&server.client()).max_retries(1).await.unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_no_warning(&e);
}

#[tokio::test]
async fn redirects_still_work_and_stop_after_ten() {
    let server = Server::start(&[Step::Header(307, "Location: /next", ""), OK]).await;
    create(&server.client()).await.unwrap();
    assert_eq!(server.requests(), 2);

    let server = Server::start(&[Step::Header(307, "Location: /next", "")]).await;
    let e = create(&server.client()).await.unwrap_err();
    assert_eq!(server.requests(), 11);
    assert_warns(&e, UNCLEAR);
}

#[tokio::test]
async fn a_redirect_to_a_bad_address_is_unclear() {
    let server = Server::start(&[Step::Header(307, "Location: ftp://x/", "")]).await;
    let e = create(&server.client()).await.unwrap_err();
    assert_eq!(server.requests(), 1);
    assert_warns(&e, UNCLEAR);
}

#[tokio::test]
async fn a_timeout_is_not_repeated() {
    let server = Server::start(&[Step::Silent]).await;
    let short = Duration::from_millis(300);
    let e = create(&server.client()).timeout(short).await.unwrap_err();
    assert_eq!(server.requests(), 1);
    assert!(e.is_timeout());
    assert_warns(&e, UNCLEAR);

    let e = get(&server.client()).timeout(short).await.unwrap_err();
    assert_eq!(server.requests(), 2);
    assert!(matches!(e, Error::Timeout));
    assert_no_warning(&e);
}

#[tokio::test]
async fn a_timeout_of_the_callers_own_client_is_unclear() {
    let server = Server::start(&[Step::Silent]).await;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_millis(300))
        .build()
        .unwrap();
    let client = Client::builder()
        .token("t")
        .base_url(&server.uri)
        .http_client(http)
        .build()
        .unwrap();
    let e = create(&client).await.unwrap_err();
    assert_eq!(server.requests(), 1);
    assert!(e.is_timeout());
    assert_warns(&e, UNCLEAR);
}

/// A connect timeout is a timeout, so it is not repeated. Nothing was sent, so
/// there is no warning.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_connect_timeout_has_no_warning() {
    // A listener whose queue is full drops new connections without an answer.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(1).unwrap();
    let addr = listener.local_addr().unwrap();
    let mut queued = Vec::new();
    while let Ok(conn) = tokio::time::timeout(
        Duration::from_millis(300),
        tokio::net::TcpStream::connect(addr),
    )
    .await
    {
        queued.push(conn.unwrap());
    }

    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    let client = Client::builder()
        .token("t")
        .base_url(format!("http://{addr}"))
        .http_client(http)
        .build()
        .unwrap();
    for request in [create(&client), get(&client)] {
        let (retries, hook) = counter();
        let e = request.on_retry(hook).await.unwrap_err();
        assert_eq!(retries.load(Ordering::SeqCst), 0);
        assert!(matches!(e, Error::Timeout), "{e:?}");
        assert_no_warning(&e);
    }
}

#[tokio::test]
async fn a_request_that_cannot_be_built_fails_at_once() {
    let client = client("not a url");
    for request in [create(&client), get(&client)] {
        let (retries, hook) = counter();
        let e = request.on_retry(hook).await.unwrap_err();
        assert_eq!(retries.load(Ordering::SeqCst), 0);
        assert!(matches!(&e, Error::Transport(e) if e.is_builder()), "{e:?}");
        assert_no_warning(&e);
    }
}

#[tokio::test]
async fn an_unreadable_success_is_unclear_for_a_write_only() {
    for step in [
        Step::Html,
        Step::Answer(200, "{"),
        Step::Answer(200, r#""text""#),
    ] {
        let server = Server::start(&[step]).await;
        let e = create(&server.client()).await.unwrap_err();
        assert_eq!(server.requests(), 1);
        assert_warns(&e, UNCLEAR);

        let e = get(&server.client()).await.unwrap_err();
        assert_eq!(server.requests(), 2);
        assert!(matches!(e, Error::Decode { .. }));
    }
}

#[tokio::test]
async fn decoding_a_raw_response_has_no_warning() {
    let server = Server::start(&[Step::Html]).await;
    let raw = create(&server.client()).raw().await.unwrap();
    let e = raw.json::<Record>().unwrap_err();
    assert!(matches!(e, Error::Decode { .. }));
}

#[tokio::test]
async fn an_error_whose_body_breaks_off_keeps_its_status() {
    let server = Server::start(&[Step::BreakOff(404)]).await;
    let e = create(&server.client()).await.unwrap_err();
    assert!(e.is_not_found());
    assert_no_warning(&e);

    let server = Server::start(&[Step::BreakOff(503)]).await;
    let e = create(&server.client()).await.unwrap_err();
    assert_eq!((server.requests(), e.status()), (1, Some(503)));
    assert_warns(&e, UNCLEAR);
}

#[tokio::test]
async fn an_idempotency_key_does_not_repeat_a_write() {
    for step in [Step::Answer(503, "{}"), Step::HangUp] {
        let server = Server::start(&[step]).await;
        let e = create(&server.client())
            .header("idempotency-key", "k1")
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 1);
        assert_warns(&e, UNCLEAR_KEYED);

        // The Custom API ignores the header.
        let e = server
            .client()
            .custom_api()
            .post("import", "ia", json!({}))
            .header("Idempotency-Key", "k1")
            .await
            .unwrap_err();
        assert_eq!(server.requests(), 2);
        assert_warns(&e, UNCLEAR);
    }
}

#[tokio::test]
async fn a_marked_answer_is_unclear_whatever_its_status() {
    for status in [409, 429, 502] {
        let server = Server::start(&[Step::Header(status, "Retry-After: 0", MARKED)]).await;
        let e = create(&server.client()).await.unwrap_err();
        assert_eq!(server.requests(), 1, "create after {status}");
        assert_warns(&e, UNCLEAR);

        let e = get(&server.client()).await.unwrap_err();
        assert_eq!(server.requests(), 2, "get after {status}");
        assert_warns(&e, UNCLEAR);
    }
}

#[tokio::test]
async fn a_write_without_retries_still_warns() {
    let server = Server::start(&[Step::Answer(502, "{}")]).await;
    let e = create(&server.client()).no_retry().await.unwrap_err();
    assert_warns(&e, UNCLEAR);
    let e = create(&server.client()).max_retries(0).await.unwrap_err();
    assert_warns(&e, UNCLEAR);
}

#[tokio::test]
async fn a_test_event_goes_out_once_and_has_no_warning() {
    let webhook = serde_json::from_value(json!({ "id": "w" })).unwrap();
    let destination = serde_json::from_value(json!({})).unwrap();
    for step in [Step::Answer(503, "{}"), Step::HangUp, Step::Html] {
        let server = Server::start(&[step]).await;
        let client = server.client();
        let e = client.webhooks().test(&webhook).await.unwrap_err();
        assert_eq!(server.requests(), 1);
        assert_no_warning(&e);

        let destinations = client.observability_destinations();
        let e = destinations.test("d", &destination).await.unwrap_err();
        assert_eq!(server.requests(), 2);
        assert_no_warning(&e);
    }
}

#[tokio::test]
async fn an_uninstall_repeats_its_list_and_not_its_delete() {
    let page = Step::Answer(200, r#"{"result":[{"id":"1"}]}"#);
    let busy = Step::Answer(503, "{}");
    let server = Server::start(&[busy, page, busy]).await;
    let e = server
        .client()
        .integrations()
        .uninstall("i")
        .await
        .unwrap_err();
    assert_eq!(server.requests(), 3);
    assert_warns(&e, UNCLEAR);
}
