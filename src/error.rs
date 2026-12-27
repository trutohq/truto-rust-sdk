//! The SDK's error type.

use reqwest::header::HeaderMap;
use serde_json::Value;

const UNCLEAR_WRITE: &str = "This write may have gone through, so the record may already \
     exist. Check before you send it again.";
const UNCLEAR_WRITE_WITH_KEY: &str = "This write may have gone through, so the record may \
     already exist. Check before you send it again. Then use a new Idempotency-Key: the old \
     one can return this error again for 24 hours.";

/// The body of an error response: parsed JSON when the server sent JSON,
/// otherwise the text as received.
#[derive(Debug, Clone, PartialEq)]
pub enum ErrorBody {
    /// The body was JSON.
    Json(Value),
    /// The body was not JSON (or was empty).
    Text(String),
}

impl ErrorBody {
    /// The JSON body, if the response was JSON.
    pub fn as_json(&self) -> Option<&Value> {
        match self {
            ErrorBody::Json(v) => Some(v),
            ErrorBody::Text(_) => None,
        }
    }

    /// The body as text (JSON bodies are re-serialised).
    pub fn to_text(&self) -> String {
        match self {
            ErrorBody::Json(v) => v.to_string(),
            ErrorBody::Text(s) => s.clone(),
        }
    }
}

/// A non-2xx response from the Truto API.
#[derive(Debug, Clone)]
pub struct ApiError {
    /// HTTP status code.
    pub status: u16,
    /// HTTP reason phrase, e.g. `Not Found`.
    pub status_text: String,
    /// The parsed response body.
    pub body: ErrorBody,
    /// The response headers.
    pub headers: HeaderMap,
}

/// Every error the SDK returns.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The API answered with a non-2xx status (after any retries).
    #[error("truto API error: {} {}", .0.status, .0.status_text)]
    Api(Box<ApiError>),

    /// The request did not complete within its timeout.
    #[error("truto request timed out")]
    Timeout,

    /// The request could not be sent or the response could not be read
    /// (DNS, connection refused, TLS, broken connection, ...).
    #[error("truto transport error: {0}")]
    Transport(#[source] reqwest::Error),

    /// A 2xx response body could not be decoded into the requested type.
    #[error("failed to decode truto response: {message}")]
    Decode {
        /// What went wrong.
        message: String,
        /// The underlying JSON error, when there is one.
        #[source]
        source: Option<serde_json::Error>,
    },

    /// The request could not be built (invalid body, query or configuration).
    #[error("invalid truto request: {0}")]
    InvalidRequest(String),

    /// A write failed and nobody knows whether it went through: a 408, any
    /// 5xx, a timeout, a broken connection, or a success response that can't
    /// be read. The record may exist, so check before you send the write again.
    ///
    /// Reads get this error only when the response itself says that a write is
    /// unclear (`truto_write_result: "unclear"` in its body).
    #[error("{cause}. {}", if *.with_idempotency_key { UNCLEAR_WRITE_WITH_KEY } else { UNCLEAR_WRITE })]
    #[non_exhaustive]
    UnclearWrite {
        /// The error of the last attempt.
        #[source]
        cause: Box<Error>,
        /// The call sent an `Idempotency-Key` that Truto reads. Truto can
        /// return the stored error under that key for 24 hours, so use a new
        /// key for the next send.
        with_idempotency_key: bool,
    },
}

// The methods look through an `UnclearWrite` to its cause.
impl Error {
    /// The error without the warning about an unclear write.
    fn cause(&self) -> &Error {
        match self {
            Error::UnclearWrite { cause, .. } => cause,
            other => other,
        }
    }

    /// `true` when the call was a write that may have gone through: the record
    /// may exist, so check before you send it again.
    pub fn is_unclear_write(&self) -> bool {
        matches!(self, Error::UnclearWrite { .. })
    }

    /// The HTTP status of the API's error response (`408` for a timeout).
    pub fn status(&self) -> Option<u16> {
        match self.cause() {
            Error::Api(e) => Some(e.status),
            Error::Timeout => Some(408),
            _ => None,
        }
    }

    /// The API error details, if the API answered with an error.
    pub fn api_error(&self) -> Option<&ApiError> {
        match self.cause() {
            Error::Api(e) => Some(e),
            _ => None,
        }
    }

    /// The parsed error body, if the API answered with an error.
    pub fn body(&self) -> Option<&ErrorBody> {
        self.api_error().map(|e| &e.body)
    }

    /// `true` for a 404 response.
    pub fn is_not_found(&self) -> bool {
        self.api_error().is_some_and(|e| e.status == 404)
    }

    /// `true` for a 429 response.
    pub fn is_rate_limited(&self) -> bool {
        self.api_error().is_some_and(|e| e.status == 429)
    }

    /// `true` for a 401 response.
    pub fn is_unauthorized(&self) -> bool {
        self.api_error().is_some_and(|e| e.status == 401)
    }

    /// `true` when the request timed out.
    pub fn is_timeout(&self) -> bool {
        matches!(self.cause(), Error::Timeout)
    }

    pub(crate) fn decode(message: impl Into<String>, source: Option<serde_json::Error>) -> Self {
        Error::Decode {
            message: message.into(),
            source,
        }
    }
}

/// Shorthand for `Result<T, truto::Error>`.
pub type Result<T, E = Error> = std::result::Result<T, E>;
