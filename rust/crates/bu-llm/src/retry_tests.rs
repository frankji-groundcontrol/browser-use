//! Retry, failure and error-text contracts, driven over real sockets.
use std::time::{Duration, Instant};

use serde_json::json;

use crate::test_server::{
    client_with, drain_request, json_ok, reply, sent_bodies, serve, sse, Reply,
};
use crate::{message, ChatMessage, LlmApi, LlmError, LlmErrorKind};

const HTTP_APIS: [LlmApi; 3] = [
    LlmApi::OpenAiResponses,
    LlmApi::OpenAiChat,
    LlmApi::AnthropicMessages,
];

fn hi() -> Vec<ChatMessage> {
    vec![message("user", "hi")]
}

fn answer(api: LlmApi) -> Reply {
    json_ok(match api {
        LlmApi::OpenAiChat => {
            r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#
        }
        LlmApi::AnthropicMessages => {
            r#"{"content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}"#
        }
        _ => {
            r#"{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}"#
        }
    })
}

/// A failure that asks for a 1 ms wait, so a test never sleeps for real.
fn busy(status: &'static str) -> Reply {
    reply(status, r#"{"error":{"message":"busy"}}"#).header("retry-after-ms", "1")
}

/// Sends one request and returns its outcome and the number of HTTP requests it took.
async fn outcome(api: LlmApi, replies: Vec<Reply>) -> (Result<String, String>, usize) {
    let (base, requests) = serve(replies);
    let result = client_with(&base, api, &[]).chat(hi()).await;
    (
        result.map_err(|error| format!("{error:#}")),
        requests.try_iter().count(),
    )
}

#[tokio::test]
async fn a_429_is_retried_ten_times_and_then_reported() {
    for (failures, requests, ok) in [(3, 4, true), (10, 11, true), (11, 11, false)] {
        let mut replies = vec![busy("429 Too Many Requests"); failures];
        replies.push(answer(LlmApi::OpenAiChat));
        let (result, sent) = outcome(LlmApi::OpenAiChat, replies).await;
        assert_eq!(
            (result.is_ok(), sent),
            (ok, requests),
            "{failures}: {result:?}"
        );
    }
}

#[tokio::test]
async fn a_429_that_waiting_cannot_lift_is_reported_at_once() {
    let error = |error: serde_json::Value| {
        reply("429 Too Many Requests", json!({"error": error}).to_string())
    };
    let nested = |code: &str| {
        reply(
            "429 Too Many Requests",
            json!([{"error": {"code": code, "message": "busy"}}]).to_string(),
        )
    };
    let cases = [
        busy("429 Too Many Requests").header("x-should-retry", "false"),
        reply("429 Too Many Requests", r#"{"error":{"message":"busy"}}"#)
            .header("retry-after", "180"),
        reply("429 Too Many Requests", r#"{"error":{"message":"busy"}}"#)
            .header("retry-after-ms", "1e400"),
        error(json!({"code": "insufficient_quota", "message": "busy"})),
        error(json!({"type": "billing_hard_limit_reached", "message": "busy"})),
        nested("insufficient_quota"),
        nested("billing_hard_limit_reached"),
        error(
            json!({"message": "Provider returned error", "metadata": {"raw": "{\"error\":{\"code\": \"insufficient_quota\"}}"}}),
        ),
        error(
            json!({"message": "You exceeded your current quota, please check your plan and billing details."}),
        ),
        error(json!({"message": "Rate limit reached for test on requests per day (RPD)"})),
        error(json!({"message": "Request too large for test on tokens per min (TPM)"})),
    ];
    for case in cases {
        let (result, sent) = outcome(
            LlmApi::OpenAiChat,
            vec![case.clone(), answer(LlmApi::OpenAiChat)],
        )
        .await;
        assert!(
            result.is_err() && sent == 1,
            "{:?} {}: {sent} {result:?}",
            case.headers,
            case.body
        );
    }
}

#[tokio::test]
async fn other_failures_after_a_429_share_its_budget() {
    let embedded =
        || json_ok(r#"{"error":{"code":429,"message":"busy"}}"#).header("retry-after-ms", "1");
    let limited = |n: usize| vec![busy("429 Too Many Requests"); n];
    let cases = [
        (vec![embedded(); 10], true, 11),
        ([limited(2), vec![embedded(); 9]].concat(), false, 11),
        (
            [limited(3), vec![busy("408 Request Timeout")]].concat(),
            true,
            5,
        ),
        ([limited(3), vec![busy("409 Conflict")]].concat(), true, 5),
        (
            [limited(3), vec![busy("503 Unavailable")]].concat(),
            true,
            5,
        ),
        (
            [limited(10), vec![busy("503 Unavailable")]].concat(),
            false,
            11,
        ),
        (
            [
                limited(9),
                vec![busy("503 Unavailable"), busy("429 Too Many Requests")],
            ]
            .concat(),
            false,
            11,
        ),
        (
            [limited(3), vec![busy("400 Bad Request")]].concat(),
            false,
            4,
        ),
    ];
    for (index, (mut replies, ok, requests)) in cases.into_iter().enumerate() {
        replies.push(answer(LlmApi::OpenAiChat));
        let (result, sent) = outcome(LlmApi::OpenAiChat, replies).await;
        assert_eq!(
            (result.is_ok(), sent),
            (ok, requests),
            "case {index}: {result:?}"
        );
    }
}

#[tokio::test]
async fn a_server_error_keeps_its_six_attempts() {
    let mut replies = vec![busy("503 Unavailable"); 6];
    replies.push(answer(LlmApi::OpenAiChat));
    let (result, sent) = outcome(LlmApi::OpenAiChat, replies).await;
    assert_eq!((result.is_err(), sent), (true, 6), "{result:?}");
}

#[tokio::test]
async fn a_failure_inside_http_200_is_an_error_and_a_transient_one_is_retried_once() {
    let failed = |code: &str| {
        json_ok(json!({"status": "failed", "error": {"code": code, "message": "Retry the request"}, "output": []}).to_string())
    };
    let api = LlmApi::OpenAiResponses;
    for code in [
        "server_error",
        "overloaded",
        "request_timeout",
        "upstream_stream_failed",
        "model_request_failed",
    ] {
        let (result, sent) = outcome(api, vec![failed(code), answer(api)]).await;
        assert_eq!((result, sent), (Ok("ok".to_owned()), 2), "{code}");
        let (result, sent) = outcome(api, vec![failed(code), failed(code), answer(api)]).await;
        let error = result.unwrap_err();
        assert!(
            sent == 2 && error.contains(code) && error.contains("Retry the request"),
            "{error}"
        );
    }
    let (result, sent) = outcome(api, vec![failed("invalid_prompt"), answer(api)]).await;
    assert!(sent == 1 && result.unwrap_err().contains("invalid_prompt"));
    // The gateway's frames for the same failures in a stream.
    for frame in [
        r#"{"type":"response.failed","response":{"status":"failed","error":{"code":"server_error","message":"x"}}}"#,
        r#"{"type":"error","error":{"type":"upstream_error","code":"upstream_stream_failed","message":"x"}}"#,
        r#"{"type":"error","code":"server_error","message":"x","param":null}"#,
    ] {
        let (result, sent) =
            outcome(api, vec![sse(format!("data: {frame}\n\n")), answer(api)]).await;
        assert_eq!((result, sent), (Ok("ok".to_owned()), 2), "{frame}");
    }
}

#[tokio::test]
async fn a_response_cut_off_while_it_is_read_is_retried_once() {
    for api in HTTP_APIS {
        let cut = || Reply {
            cut: true,
            ..answer(api)
        };
        let (result, sent) = outcome(api, vec![cut(), answer(api)]).await;
        assert_eq!((result, sent), (Ok("ok".to_owned()), 2), "{api:?}");
        let (result, sent) = outcome(api, vec![cut(), cut(), answer(api)]).await;
        assert!(result.is_err() && sent == 2, "{api:?}: {sent} {result:?}");
    }
}

#[tokio::test]
async fn a_responses_turn_streams_and_a_stream_without_its_end_is_never_an_answer() {
    let api = LlmApi::OpenAiResponses;
    let half =
        || sse("data: {\"type\":\"response.output_text.delta\",\"delta\":\"The answer is 4\"}\n\n");
    let whole = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"The answer is 42\"}\n\n\
        data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"The answer is 42\"}]}}\n\n\
        data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"error\":null,\"output\":[]}}\n\n";
    let (base, requests) = serve(vec![sse(whole)]);
    let text = client_with(&base, api, &[]).chat(hi()).await.unwrap();
    assert_eq!(text, "The answer is 42");
    assert_eq!(sent_bodies(&requests)[0]["stream"], true);

    // The repeat does not stream, for a gateway whose streaming never ends well.
    let (base, requests) = serve(vec![half(), answer(api)]);
    client_with(&base, api, &[]).chat(hi()).await.unwrap();
    let streamed: Vec<_> = sent_bodies(&requests)
        .iter()
        .map(|body| body["stream"].clone())
        .collect();
    assert_eq!(streamed, [true, false]);
    let (result, sent) = outcome(api, vec![half(), sse(whole)]).await;
    assert_eq!((result, sent), (Ok("The answer is 42".to_owned()), 2));
    let (result, sent) = outcome(api, vec![half(), half(), sse(whole)]).await;
    let error = result.unwrap_err();
    assert!(
        sent == 2 && error.contains("stream ended before"),
        "{error}"
    );
}

#[tokio::test]
async fn a_request_with_a_key_never_follows_a_redirect() {
    for api in HTTP_APIS {
        for status in ["302 Found", "307 Temporary Redirect"] {
            let (second, reached) = serve(vec![answer(api)]);
            let redirect = || reply(status, "").header("location", format!("{second}/v1/x"));
            let (result, sent) = outcome(api, vec![redirect(), redirect()]).await;
            let error = result.unwrap_err();
            assert!(
                sent == 1 && error.contains(&format!("HTTP {}", &status[..3])),
                "{error}"
            );
            assert!(
                reached.try_recv().is_err(),
                "{api:?}: the second origin was contacted"
            );
        }
    }
}

#[tokio::test]
async fn a_connection_failure_names_its_cause_and_not_the_host() {
    // Bound and dropped: nothing listens there any more.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let client = client_with(&format!("http://127.0.0.1:{port}"), LlmApi::OpenAiChat, &[]);
    let mut request: crate::CompletionRequest = hi().into();
    // Room for one attempt and no wait.
    request.deadline = Some(Instant::now() + Duration::from_secs(1));
    let error = client.complete(request).await.unwrap_err();
    for shown in [format!("{error}"), format!("{error:#}")] {
        assert!(
            shown.contains("LLM request failed") && shown.contains("refused"),
            "{shown}"
        );
        assert!(!shown.contains(&port.to_string()), "{shown}");
    }
}

#[tokio::test]
async fn an_error_page_does_not_name_the_gateway() {
    // As Cloudflare titles it: with the host the request went to.
    let page = |status| Reply {
        content_type: "text/html; charset=UTF-8",
        ..reply(
            status,
            "<!DOCTYPE html><title>127.0.0.1 | 524: A timeout occurred</title>",
        )
    };
    let json = reply(
        "400 Bad Request",
        format!(
            r#"{{"error":{{"message":"{}http://127.0.0.1/v1 refused it"}}}}"#,
            "x".repeat(200)
        ),
    );
    for (replies, shown) in [
        (vec![page("524 X").header("retry-after", "61")], "HTTP 524"),
        (vec![page("404 Not Found"); 2], "HTTP 404"),
        (vec![json], "refused it"),
    ] {
        let (result, _) = outcome(LlmApi::OpenAiResponses, replies).await;
        let error = result.unwrap_err();
        assert!(error.contains(shown), "{error}");
        assert!(!error.contains("127.0.0.1"), "{error}");
    }
}

/// Without streaming the head comes once the answer is complete, and that may be what was cut.
#[tokio::test]
async fn a_request_that_may_have_been_answered_is_repeated_once() {
    for (api, repeats) in [
        (LlmApi::OpenAiChat, 2..=2),
        (LlmApi::AnthropicMessages, 2..=2),
        (LlmApi::OpenAiResponses, 3..=6),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen, requests) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drain_request(&mut stream.unwrap());
                let _ = seen.send(());
            }
        });
        let mut request: crate::CompletionRequest = hi().into();
        // Room for the first waits.
        request.deadline = Some(Instant::now() + Duration::from_millis(3200));
        let error = client_with(&base, api, &[])
            .complete(request)
            .await
            .unwrap_err();
        assert_eq!(kind_of(&error), LlmErrorKind::Transport, "{error}");
        let sent = requests.try_iter().count();
        assert!(repeats.contains(&sent), "{api:?}: {sent}");
    }
}

#[tokio::test]
async fn a_wrong_model_name_is_not_reported_as_a_wrong_base_url() {
    for (api, status, body) in [
        (
            LlmApi::OpenAiChat,
            "404 Not Found",
            r#"{"error":{"code":"model_not_found","message":"The model does not exist"}}"#,
        ),
        (
            LlmApi::OpenAiResponses,
            "400 Bad Request",
            r#"{"error":{"code":"model_not_found","message":"The model does not exist"}}"#,
        ),
        (
            LlmApi::AnthropicMessages,
            "404 Not Found",
            r#"{"type":"error","error":{"type":"not_found_error","message":"model: test-model"}}"#,
        ),
    ] {
        let (result, sent) = outcome(api, vec![reply(status, body), answer(api)]).await;
        let error = result.unwrap_err();
        assert!(
            sent == 1 && error.contains("BROWSER_USE_LLM_MODEL") && error.contains("test-model"),
            "{sent} {error}"
        );
        assert!(!error.contains("BASE_URL"), "{error}");
    }
}

#[tokio::test]
async fn a_404_that_is_not_about_the_route_keeps_its_meaning() {
    // OpenRouter's answer for a text-only model.
    let body = r#"{"error":{"code":404,"message":"No endpoints found that support image input"}}"#;
    let (base, requests) = serve(vec![reply("404 Not Found", body)]);
    let picture = vec![crate::message_with_image("user", "look", &[1, 2, 3])];
    let client = client_with(&base, LlmApi::OpenAiChat, &[]);
    let error = client.chat(picture).await.unwrap_err();
    assert_eq!(kind_of(&error), LlmErrorKind::ImageRejected, "{error}");
    assert_eq!(requests.try_iter().count(), 1);

    let gone = reply(
        "404 Not Found",
        r#"{"detail":"this deployment was retired"}"#,
    );
    let (result, sent) = outcome(LlmApi::OpenAiChat, vec![gone.clone(), gone]).await;
    let error = result.unwrap_err();
    assert!(
        sent == 2 && error.contains("BASE_URL") && error.contains("was retired"),
        "{error}"
    );
}

#[tokio::test]
async fn a_rejected_key_is_named_and_never_shown() {
    for (api, status, body) in [
        (
            LlmApi::OpenAiChat,
            "401 Unauthorized",
            r#"{"error":{"code":"invalid_api_key","message":"Incorrect API key provided: secret-key."}}"#,
        ),
        (
            LlmApi::AnthropicMessages,
            "401 Unauthorized",
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key secret-key"}}"#,
        ),
        (
            LlmApi::OpenAiChat,
            "400 Bad Request",
            r#"{"error":{"message":"API key not valid","details":[{"reason":"API_KEY_INVALID"}]}}"#,
        ),
    ] {
        let (result, sent) = outcome(api, vec![reply(status, body)]).await;
        let error = result.unwrap_err();
        assert!(
            sent == 1 && error.contains("BROWSER_USE_LLM_API_KEY"),
            "{error}"
        );
        assert!(!error.contains("secret-key"), "{error}");
    }
    let (result, _) = outcome(
        LlmApi::OpenAiChat,
        vec![reply(
            "400 Bad Request",
            format!("secret-key {}", "x".repeat(9000)),
        )],
    )
    .await;
    let error = result.unwrap_err();
    assert!(
        !error.contains("secret-key") && error.len() < 2000,
        "{}",
        error.len()
    );
}

fn kind_of(error: &anyhow::Error) -> LlmErrorKind {
    error
        .downcast_ref::<LlmError>()
        .expect("a typed error")
        .kind
}

#[tokio::test]
async fn a_failure_downcasts_to_what_the_caller_can_do_about_it() {
    let quota = r#"{"error":{"code":"insufficient_quota","message":"x"}}"#;
    for (replies, expected, status) in [
        (
            vec![reply("429 Too Many Requests", "{}").header("retry-after", "61")],
            LlmErrorKind::RateLimited,
            Some(429),
        ),
        (
            vec![reply("429 Too Many Requests", quota)],
            LlmErrorKind::Quota,
            Some(429),
        ),
        (
            vec![reply("401 Unauthorized", "{}")],
            LlmErrorKind::Auth,
            Some(401),
        ),
        (
            vec![reply(
                "400 Bad Request",
                r#"{"error":{"code":"context_length_exceeded"}}"#,
            )],
            LlmErrorKind::ContextWindow,
            Some(400),
        ),
        (
            vec![json_ok(
                r#"{"choices":[{"message":{},"finish_reason":"length"}]}"#,
            )],
            LlmErrorKind::OutputCap,
            None,
        ),
        (
            vec![
                Reply {
                    cut: true,
                    ..json_ok("{}")
                };
                2
            ],
            LlmErrorKind::Transport,
            None,
        ),
        (
            vec![reply("404 Not Found", "{}"); 2],
            LlmErrorKind::Other,
            None,
        ),
    ] {
        let (base, _requests) = serve(replies);
        let error = client_with(&base, LlmApi::OpenAiChat, &[])
            .chat(hi())
            .await
            .unwrap_err();
        let typed = error.downcast_ref::<LlmError>().unwrap();
        assert_eq!((typed.kind, typed.status), (expected, status), "{error}");
    }
}

#[tokio::test]
async fn a_caller_deadline_bounds_the_wait_and_the_answer() {
    let limited = reply("429 Too Many Requests", r#"{"error":{"message":"busy"}}"#)
        .header("retry-after", "10");
    let slow = Reply {
        pace: (Duration::from_secs(2), Duration::ZERO),
        ..answer(LlmApi::OpenAiChat)
    };
    for (first, kind, limit) in [
        (limited, LlmErrorKind::RateLimited, Duration::from_secs(8)),
        (slow, LlmErrorKind::Timeout, Duration::from_millis(300)),
    ] {
        let (base, requests) = serve(vec![first, answer(LlmApi::OpenAiChat)]);
        let client = client_with(&base, LlmApi::OpenAiChat, &[]);
        let mut request: crate::CompletionRequest = hi().into();
        let started = Instant::now();
        request.deadline = Some(started + limit);
        let error = client.complete(request).await.unwrap_err();
        assert_eq!(kind_of(&error), kind, "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(requests.try_iter().count(), 1);
    }
}

#[tokio::test]
async fn a_streamed_turn_runs_past_the_answer_limit_while_events_flow() {
    let api = LlmApi::OpenAiResponses;
    let event =
        "data: {\"type\":\"response.in_progress\",\"response\":{\"status\":\"in_progress\"}}\n\n";
    let end = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"42\"}]}]}}\n\n";
    let flowing = |head| Reply {
        pace: (head, Duration::from_millis(150)),
        ..sse(format!("{}{end}", event.repeat(5)))
    };
    let ask = |reply: Reply| {
        let (base, requests) = serve(vec![reply, answer(api)]);
        let mut client = client_with(&base, api, &[]);
        client.set_timeouts(Duration::from_millis(400), Duration::from_secs(5));
        async move { (client.chat(hi()).await, requests.try_iter().count()) }
    };
    let started = Instant::now();
    let (result, sent) = ask(flowing(Duration::ZERO)).await;
    assert_eq!((result.unwrap().as_str(), sent), ("42", 1));
    assert!(started.elapsed() > Duration::from_millis(400));

    // One that sends nothing is cut at the limit and not silently asked again.
    let (result, sent) = ask(flowing(Duration::from_secs(2))).await;
    let error = result.unwrap_err();
    assert_eq!((kind_of(&error), sent), (LlmErrorKind::Timeout, 1));
    assert_eq!(
        error.to_string(),
        "The model request got no answer within 0.4 s."
    );
}
