//! What the vendored `chromiumoxide` makes of DevTools messages it cannot read. No browser needed.

use std::time::Duration;

use async_tungstenite::{tokio::accept_async, tungstenite::Message};
use chromiumoxide::{cdp::browser_protocol::browser::GetVersionParams, error::CdpError, Browser};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};

/// The product a browser names that answers `Browser.getVersion` with `messages`, and the errors
/// of the connection until then.
async fn product(
    messages: impl Fn(&Value) -> Vec<Value> + Send + 'static,
) -> (Result<String, CdpError>, Vec<CdpError>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let call: Value = serde_json::from_str(&text).unwrap();
            let messages = if call["method"] == "Browser.getVersion" {
                messages(&call["id"])
            } else {
                vec![json!({ "id": call["id"], "result": {} })]
            };
            for message in messages {
                let message = Message::Text(message.to_string());
                socket.send(message).await.unwrap();
            }
        }
    });
    let (browser, mut handler) = Browser::connect(url).await.unwrap();
    let mut errors = Vec::new();
    let version = browser.execute(GetVersionParams::default());
    tokio::pin!(version);
    let version = loop {
        tokio::select! {
            version = &mut version => break version,
            event = handler.next() => errors.extend(event.and_then(Result::err)),
        }
    };
    (version.map(|version| version.result.product), errors)
}

fn answer(id: &Value) -> Value {
    let result = json!({
        "protocolVersion": "1.3",
        "product": "Chrome/158",
        "revision": "",
        "userAgent": "",
        "jsVersion": "",
    });
    json!({ "id": id, "result": result })
}

#[tokio::test]
async fn an_event_newer_than_the_client_is_no_error() {
    let (product, errors) = product(|id| {
        vec![
            json!({"method": "Page.addedLater", "params": {"any": 1}}),
            json!({"method": "Page.frameRequestedNavigation", "params": {
                "frameId": "F", "reason": "initialFrameNavigation", "url": "http://a.test/", "disposition": "currentTab",
            }, "sessionId": "S"}),
            answer(id),
        ]
    })
    .await;
    assert_eq!(product.unwrap(), "Chrome/158");
    assert!(errors.is_empty(), "{errors:?}");
}

#[tokio::test]
async fn a_command_whose_answer_cannot_be_read_fails_at_once() {
    // `DOM.getDocument` on a page nested 60 deep looks like the second one.
    let deep = (0..200).fold(json!({}), |inner, _| json!([inner]));
    for (broken, why) in [
        (json!({ "error": "not an object" }), "invalid type"),
        (json!({ "result": deep }), "recursion limit exceeded"),
    ] {
        let product = product(move |id| {
            let mut broken = broken.clone();
            broken["id"] = id.clone();
            vec![broken]
        });
        let (product, _) = tokio::time::timeout(Duration::from_secs(5), product)
            .await
            .expect("the command waited for its time limit");
        let error = product.unwrap_err().to_string();
        assert!(
            error.contains("unreadable answer: ") && error.contains(why),
            "{error}"
        );
    }
}
