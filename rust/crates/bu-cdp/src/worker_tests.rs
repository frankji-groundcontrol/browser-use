//! Chrome holds whatever a page starts until this client lets it run.

use serde_json::json;

use crate::{
    test_help::{serve, told, Served, SomebodysChrome},
    BrowserPage, BrowserSession,
};

const PAGES: &[Served] = &[
    (
        "/",
        "text/html",
        "<title>-</title><body>\
         <script>if (top === window) document.write(`<iframe src='http://localhost:${location.port}/'></iframe>`);\
         const heard = {};\
         const tell = (who, what) => {\
             heard[who] = what;\
             if (top !== window && Object.keys(heard).length === 5) top.postMessage(heard, '*');\
         };\
         onmessage = event => tell('frame', event.data);\
         navigator.serviceWorker.onmessage = event => tell('service', event.data);\
         navigator.serviceWorker.register('/service.js');\
         navigator.serviceWorker.ready.then(ready => ready.active.postMessage('hello'));\
         new SharedWorker('/shared.js').port.onmessage = event => tell('shared', event.data);\
         new Worker('/nested.js').onmessage = event => tell('nested', event.data);\
         new OfflineAudioContext(1, 1, 44100).audioWorklet.addModule('/empty.js').then(() => tell('audio', 'runs'));\
         CSS.paintWorklet.addModule('/empty.js').then(() => tell('paint', 'runs'));\
         </script>",
    ),
    (
        "/service.js",
        "text/javascript",
        "onmessage = event => event.source.postMessage(event.data + ' back');\
         onfetch = event => {\
             if (!event.request.url.endsWith('/controlled')) return;\
             const page = `<title>from the worker</title><body style='margin:0;font:20px/20px monospace'>\
                 <a href='ftp://nobody.invalid/' style='display:block'>Go</a>\
                 <div onclick=\"document.title='hit'\">Check</div>`;\
             event.respondWith(new Response(page, { headers: { 'Content-Type': 'text/html' } }));\
         }",
    ),
    ("/shared.js", "text/javascript", "onconnect = event => event.ports[0].postMessage('runs')"),
    ("/nested.js", "text/javascript", "new Worker('/dedicated.js').onmessage = event => postMessage(event.data)"),
    ("/dedicated.js", "text/javascript", "postMessage('runs')"),
    ("/empty.js", "text/javascript", ""),
];

async fn hear_from_all_workers(
    session: &BrowserSession,
    base: &str,
) -> anyhow::Result<BrowserPage> {
    let page = session.primary_page().await?;
    page.navigate(base).await?;
    let own = json!({
        "service": "hello back", "shared": "runs", "nested": "runs", "audio": "runs", "paint": "runs",
    });
    let mut all = own.clone();
    all["frame"] = own;
    let mut heard = json!(null);
    for _ in 0..50 {
        heard = page.evaluate_json("heard").await?;
        if heard == all {
            return Ok(page);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    anyhow::bail!("not all of them run: {heard}")
}

#[tokio::test]
async fn workers_of_a_page_run_and_a_page_from_one_still_stops_app_links() -> anyhow::Result<()> {
    let base = format!("http://127.0.0.1:{}", serve(PAGES).await?);
    let session = BrowserSession::launch_headless().await?;
    let page = hear_from_all_workers(&session, &base).await?;
    page.navigate(&format!("{base}/controlled")).await?;
    assert_eq!(page.state().await?.title, "from the worker");
    page.click_coordinates(10.0, 10.0).await?;
    assert_eq!(
        told(&session).await,
        "[The page tried to open ftp://nobody.invalid/ in another app; browser-use stopped it]"
    );
    page.click_coordinates(10.0, 30.0).await?;
    assert_eq!(page.state().await?.title, "hit");
    session.close().await?;
    Ok(())
}

#[tokio::test]
async fn workers_run_in_a_browser_somebody_else_started() -> anyhow::Result<()> {
    let base = format!("http://127.0.0.1:{}", serve(PAGES).await?);
    let owner = SomebodysChrome::start().await?;
    let guest = owner.attach().await?;
    hear_from_all_workers(&guest, &base).await?;
    owner.end(guest).await
}
