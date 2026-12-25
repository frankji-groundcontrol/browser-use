//! `http_get`: plain HTTP from this machine, with the URL policy checked on every redirect hop.
//! Done here rather than in Python so there is one policy implementation, and because Python's own
//! TLS on a Mac may have no certificates.

use std::{fmt, time::Duration};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bu_actor::ActorHandle;
use serde_json::{json, Value};

use crate::{policy::blocked, Failure};

/// This process holds the body several times over on its way to the cell.
const MAX_BODY: usize = 100_000_000;

#[derive(Debug)]
struct Refused(String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

pub(crate) async fn get(actor: &ActorHandle, request: &Value) -> Result<Value, Failure> {
    let url = request["url"].as_str().unwrap_or_default();
    if let Some(why) = blocked(&actor.policy(), url) {
        return Err(Failure::Blocked(why));
    }
    let hops = actor.clone();
    let redirects = reqwest::redirect::Policy::custom(move |attempt| {
        if let Some(why) = blocked(&hops.policy(), attempt.url().as_str()) {
            attempt.error(Refused(why))
        } else if attempt.previous().len() > 10 {
            attempt.error("more than 10 redirects")
        } else {
            attempt.follow()
        }
    });
    // Per read, as Python's urllib counts it: a large file on a slow line is not a timeout.
    let timeout = Duration::try_from_secs_f64(request["timeout"].as_f64().unwrap_or(20.0))
        .map_err(|_| Failure::Runtime("http_get: timeout must be a positive number".into()))?;
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in request["headers"].as_object().into_iter().flatten() {
        let header = reqwest::header::HeaderName::try_from(name)
            .ok()
            .zip(value.as_str().and_then(|value| value.parse().ok()));
        let Some((name, value)) = header else {
            return Err(Failure::Runtime(format!(
                "http_get: header {name:?} is not a valid HTTP header"
            )));
        };
        headers.insert(name, value);
    }
    let sent = async {
        let mut response = reqwest::Client::builder()
            .redirect(redirects)
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .build()?
            .get(url)
            .headers(headers)
            .send()
            .await?;
        let status = response.status();
        let headers: Vec<_> = response
            .headers()
            .iter()
            .map(|(name, value)| json!([name.as_str(), String::from_utf8_lossy(value.as_bytes())]))
            .collect();
        let url = response.url().to_string();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > MAX_BODY {
                return Ok(None);
            }
            body.extend_from_slice(&chunk);
        }
        Ok::<_, reqwest::Error>(Some(json!({
            "status": status.as_u16(),
            "reason": status.canonical_reason().unwrap_or(""),
            "url": url,
            "headers": headers,
            "body": BASE64.encode(body),
        })))
    };
    let answer = sent.await.map_err(|error| {
        // The innermost cause says it: "connection refused", not "error sending request".
        let mut cause: &(dyn std::error::Error + 'static) = &error;
        while let Some(source) = cause.source() {
            cause = source;
        }
        match cause.downcast_ref::<Refused>() {
            Some(refused) => Failure::Blocked(refused.0.clone()),
            None if error.is_timeout() => Failure::Timeout("http_get timed out".into()),
            None => Failure::Url(cause.to_string()),
        }
    })?;
    answer.ok_or_else(|| {
        Failure::Url(
            "the body is more than 100 MB, too large for http_get. Save it to a file with urllib.request.urlretrieve(url, path)".into(),
        )
    })
}
