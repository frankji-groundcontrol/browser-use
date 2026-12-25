//! Whether a failed model request goes out again, and after how long.

use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    time::{Duration, SystemTime},
};

use reqwest::header::HeaderMap;

/// Requests one inference may cost once a rate limit is involved. Token-per-minute
/// limits have 60 s windows, and ten waits outlast two of them.
pub(crate) const MAX_ATTEMPTS: u32 = 11;
/// Requests a run of server or connection errors alone may cost.
const TRANSIENT_ATTEMPTS: u32 = 6;
/// A provider that asks for a longer wait gets its error reported instead.
const MAX_DELAY_S: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Retry {
    Never,
    RateLimit,
    /// A server error or a connection that never carried a response.
    Transient,
    /// A failure after the response started, or may have. The provider may have billed
    /// it, so it is repeated once and without a wait.
    Once,
}

/// The requests one inference has used.
#[derive(Default)]
pub(crate) struct Budget {
    pub(crate) attempts: u32,
    transient: u32,
    repeated: bool,
}

impl Budget {
    /// Counts a failed request and returns the wait before the next, or `None` to
    /// give up. `jitter` is in 0.75..=1.0.
    pub(crate) fn after_failure(
        &mut self,
        retry: Retry,
        headers: &HeaderMap,
        now: SystemTime,
        jitter: f64,
    ) -> Option<Duration> {
        self.attempts += 1;
        let allowed = match retry {
            Retry::Never => false,
            Retry::RateLimit => true,
            Retry::Transient => {
                self.transient += 1;
                self.transient < TRANSIENT_ATTEMPTS
            }
            Retry::Once => !std::mem::replace(&mut self.repeated, true),
        };
        let refused = header(headers, "x-should-retry")
            .is_some_and(|value| value.eq_ignore_ascii_case("false"));
        if !allowed || refused || self.attempts >= MAX_ATTEMPTS {
            return None;
        }
        if retry == Retry::Once {
            return Some(Duration::ZERO);
        }
        let backoff = 0.5 * f64::from(1u32 << (self.attempts - 1));
        let delay = requested_delay(headers, now).unwrap_or(jitter * backoff.min(30.0));
        (delay <= MAX_DELAY_S).then(|| Duration::from_secs_f64(delay))
    }
}

/// The wait in seconds the provider asked for, if it asked for one.
fn requested_delay(headers: &HeaderMap, now: SystemTime) -> Option<f64> {
    let seconds = |name| {
        let value: f64 = header(headers, name)?.parse().ok()?;
        (value > 0.0).then_some(value)
    };
    // Spelled-out infinity is ignored in the milliseconds header but not in the
    // seconds one, and an overflowing number counts in both, as in OpenAI's SDK.
    let spelled_out =
        header(headers, "retry-after-ms").is_some_and(|value| value.contains(['n', 'N']));
    let date = || {
        let date = httpdate::parse_http_date(header(headers, "retry-after")?).ok()?;
        Some(date.duration_since(now).ok()?.as_secs_f64())
    };
    seconds("retry-after-ms")
        .filter(|_| !spelled_out)
        .map(|ms| ms / 1000.0)
        .or_else(|| seconds("retry-after"))
        .or_else(date)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    Some(headers.get(name)?.to_str().ok()?.trim())
}

/// A random factor in 0.75..=1.0, so clients limited together do not return together.
pub(crate) fn jitter() -> f64 {
    let random = RandomState::new().build_hasher().finish();
    0.75 + 0.25 * (random as f64 / u64::MAX as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delay(headers: &[(&'static str, &str)], attempt: u32) -> Option<f64> {
        let headers = headers
            .iter()
            .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
            .collect();
        let mut budget = Budget {
            attempts: attempt - 1,
            ..Default::default()
        };
        // 1994-11-06 08:49:37 GMT
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777);
        budget
            .after_failure(Retry::RateLimit, &headers, now, 1.0)
            .map(|delay| delay.as_secs_f64())
    }

    #[test]
    fn the_providers_wait_is_used_exactly_and_a_long_one_gives_up() {
        for (headers, expected) in [
            (vec![("retry-after", "4")], Some(4.0)),
            (vec![("retry-after", "2.5")], Some(2.5)),
            (vec![("retry-after-ms", "20")], Some(0.02)),
            (
                vec![("retry-after-ms", "20"), ("retry-after", "4")],
                Some(0.02),
            ),
            (
                vec![("retry-after", "Sun, 06 Nov 1994 08:50:07 GMT")],
                Some(30.0),
            ),
            (vec![("retry-after", "60")], Some(60.0)),
            (vec![("retry-after", "180")], None),
            (vec![("retry-after", "Sun, 06 Nov 1994 09:50:07 GMT")], None),
            (vec![("retry-after", "inf")], None),
            (vec![("retry-after-ms", "1e400")], None),
            (
                vec![("x-should-retry", "false"), ("retry-after", "1")],
                None,
            ),
            // Not a usable wait: the client's own backoff applies.
            (vec![("retry-after-ms", "Infinity")], Some(0.5)),
            (vec![("retry-after", "0")], Some(0.5)),
            (vec![("retry-after", "-3")], Some(0.5)),
            (vec![("retry-after", "nan")], Some(0.5)),
            (vec![("retry-after", "soon")], Some(0.5)),
            (
                vec![("retry-after", "Sun, 06 Nov 1994 08:49:07 GMT")],
                Some(0.5),
            ),
        ] {
            assert_eq!(delay(&headers, 1), expected, "{headers:?}");
        }
    }

    #[test]
    fn backoff_doubles_to_thirty_seconds_and_outlasts_a_minute_window() {
        let waits: Vec<f64> = (1..=10).map(|n| delay(&[], n).unwrap()).collect();
        assert_eq!(
            waits,
            [0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0, 30.0, 30.0]
        );
        assert_eq!(delay(&[], 11), None);
        for _ in 0..100 {
            assert!((0.75..=1.0).contains(&jitter()));
        }
    }
}
