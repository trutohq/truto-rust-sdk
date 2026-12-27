//! When a failed call is sent again.
//!
//! A read is safe to send twice. A write is not: after a 502 or a broken
//! connection nobody knows whether the app made the record, and a second send
//! can make it twice. So after such an answer a write goes out again only when
//! the caller says that a second send does no harm (`safe_to_retry`). An
//! `Idempotency-Key` alone is not enough: a repeat can arrive while the first
//! call still runs, and then it runs too.
//!
//! A 429 or 425 usually turns a call away at the start, so a write is repeated
//! after one. The limit: a call that makes several requests to the app can get
//! a 429 for a later request, after an earlier one already wrote. Truto's
//! answer does not say so yet, so the whole call is repeated. `no_retry`
//! avoids that. An answer that does say so (`truto_write_result: "unclear"`)
//! counts as unclear, whatever its status.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use reqwest::header::HeaderMap;
use reqwest::{redirect, Method};
use serde_json::Value;

use crate::client::{RequestOptions, RETRY_STATUS_CODES};
use crate::error::Error;

/// What a resource knows about its call that the HTTP method does not say.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CallTraits {
    /// The call only reads, although it is a POST.
    pub read: bool,
    /// The call makes no record, so its error never gets the warning.
    pub no_record: bool,
}

/// How one call may be repeated.
#[derive(Debug)]
pub(crate) struct CallRules {
    /// The call changes nothing, or the caller said that a repeat is safe.
    read: bool,
    /// The caller said that a second send does no harm.
    safe_to_retry: bool,
    /// A write whose answer Truto keeps under its `Idempotency-Key`.
    keyed: bool,
    no_record: bool,
    no_retry: bool,
    extra_codes: Vec<u16>,
}

/// How one attempt failed.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Failure {
    /// `None` when no whole answer came back.
    pub status: Option<u16>,
    /// Truto's answer itself says that the write is unclear.
    pub marked: bool,
    /// Nothing left this computer: no connection was made, or the request
    /// could not be built.
    pub never_sent: bool,
    /// Never sent again: it ran past its time limit, its success answer could
    /// not be decoded, or the request could not be built.
    pub last: bool,
}

impl Failure {
    /// Whether the failure leaves open what the call did.
    fn unclear(self) -> bool {
        !self.never_sent && (self.marked || self.status.is_none_or(|s| s == 408 || s >= 500))
    }
}

impl CallRules {
    pub(crate) fn new(
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        traits: CallTraits,
        opts: &RequestOptions,
    ) -> Self {
        let read = traits.read || [Method::GET, Method::HEAD, Method::OPTIONS].contains(method);
        Self {
            read: opts.safe_to_retry.unwrap_or(read),
            safe_to_retry: opts.safe_to_retry == Some(true),
            keyed: !traits.read && has_key(headers) && honours_key(method, path),
            no_record: traits.no_record,
            no_retry: opts.no_retry,
            extra_codes: opts.retry_status_codes.clone(),
        }
    }

    /// Whether the failed attempt may have made or changed a record.
    pub(crate) fn may_have_written(&self, failure: Failure) -> bool {
        // `safe_to_retry(true)` makes a write repeat like a read. One with a
        // key is still a write, and its next send needs a new key.
        let write = !self.read || (self.safe_to_retry && self.keyed);
        failure.unclear() && (write || failure.marked)
    }

    /// Whether the call may be sent again after the failure.
    pub(crate) fn repeats(&self, failure: Failure) -> bool {
        if self.no_retry || failure.last {
            return false;
        }
        if let Some(status) = failure.status {
            if !RETRY_STATUS_CODES.contains(&status) && !self.extra_codes.contains(&status) {
                return false;
            }
        }
        !failure.unclear() || self.safe_to_retry || (self.read && !failure.marked)
    }

    /// The warning for the final error of a call, given whether any attempt
    /// may have written.
    pub(crate) fn warning(&self, may_have_written: bool) -> Warning {
        if !may_have_written || self.no_record {
            Warning::None
        } else if self.keyed {
            Warning::Keyed
        } else {
            Warning::Plain
        }
    }
}

/// What the error of a call says about a write that may have gone through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Warning {
    None,
    Plain,
    Keyed,
}

impl Warning {
    /// Add the warning to the call's error.
    pub(crate) fn on(self, cause: Error) -> Error {
        match self {
            Warning::None => cause,
            _ => Error::UnclearWrite {
                cause: Box::new(cause),
                with_idempotency_key: self == Warning::Keyed,
            },
        }
    }
}

/// Whether a unified or Proxy API method only reads, although it is a POST.
pub(crate) fn is_read_method(method: &str) -> bool {
    ["list", "get", "download"].contains(&method)
}

/// Whether an error body says that the write is unclear.
pub(crate) fn is_marked(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .is_ok_and(|v| v.get("truto_write_result").and_then(Value::as_str) == Some("unclear"))
}

fn has_key(headers: &HeaderMap) -> bool {
    headers
        .get("idempotency-key")
        .is_some_and(|v| !v.as_bytes().trim_ascii().is_empty())
}

/// Whether Truto reads the `Idempotency-Key` of a call. It ignores the header
/// on every other call.
fn honours_key(method: &Method, path: &str) -> bool {
    let path = path.trim_start_matches('/');
    let data_call = path.starts_with("unified/") || path.starts_with("proxy/");
    match *method {
        Method::POST => data_call || path == "batch-request",
        Method::PATCH => data_call,
        _ => false,
    }
}

tokio::task_local! {
    /// Set when the attempt that runs in this task was redirected.
    static REDIRECTED: Arc<AtomicBool>;
}

/// Run one attempt and note whether it was redirected.
///
/// reqwest speaks of the last hop only: a connection that is refused after a
/// redirect looks like one that was never made, although the first server got
/// the whole request.
pub(crate) async fn noting_redirects<F: Future>(attempt: F) -> (F::Output, bool) {
    let redirected = Arc::new(AtomicBool::new(false));
    let output = REDIRECTED.scope(redirected.clone(), attempt).await;
    (output, redirected.load(Ordering::Relaxed))
}

/// reqwest's default redirect policy, which also notes each redirect.
pub(crate) fn redirect_policy() -> redirect::Policy {
    let default = redirect::Policy::default();
    redirect::Policy::custom(move |attempt| {
        let _ = REDIRECTED.try_with(|r| r.store(true, Ordering::Relaxed));
        default.redirect(attempt)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyed(method: Method, path: &str, key: &'static str, read: bool) -> bool {
        let mut headers = HeaderMap::new();
        headers.insert("Idempotency-Key", key.parse().unwrap());
        let traits = CallTraits {
            read,
            ..Default::default()
        };
        CallRules::new(&method, path, &headers, traits, &RequestOptions::new()).keyed
    }

    #[test]
    fn a_key_counts_only_where_truto_reads_it() {
        assert!(keyed(Method::POST, "unified/crm/contacts", "k", false));
        assert!(keyed(Method::PATCH, "unified/crm/contacts/1", "k", false));
        assert!(keyed(Method::POST, "/proxy/tickets", "k", false));
        assert!(keyed(Method::PATCH, "proxy/tickets/1", "k", false));
        assert!(keyed(Method::POST, "batch-request", "k", false));

        assert!(!keyed(Method::POST, "unified/crm/contacts", " ", false));
        assert!(!keyed(Method::POST, "proxy/tickets/list", "k", true));
        assert!(!keyed(Method::DELETE, "unified/crm/contacts/1", "k", false));
        assert!(!keyed(Method::POST, "custom/import", "k", false));
        assert!(!keyed(Method::POST, "tenant", "k", false));
        assert!(!keyed(Method::PATCH, "batch-request", "k", false));
    }
}
