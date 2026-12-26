//! `browser_click` by index: the element has to be on screen, and nothing else in its place.

use super::{call, data_url, indexed_element, text_content, BrowserUseMcpServer};
use anyhow::{ensure, Context};
use serde_json::json;

/// `got` adds the name of what was clicked to the title, and tells a real mouse from a script.
const PAGE: &str = "<!doctype html><title>Got:</title><style>body{margin:0}</style><script>\
    got = event => { event.stopPropagation(); \
        top.document.title += ' ' + event.currentTarget.id + (event.isTrusted ? '' : ' by script') }\
    </script>";
const GO: &str = "<button id=go onclick=got(event)>Go</button>";

struct Clicked {
    reply: String,
    title: String,
    scrolled: f64,
}

/// Opens a page and clicks the element with `tag` and `text`.
async fn click(
    server: &BrowserUseMcpServer,
    page: &str,
    element: (&str, &str),
) -> anyhow::Result<Clicked> {
    open(server, page).await?;
    click_here(server, element)
        .await
        .with_context(|| page.to_owned())
}

async fn open(server: &BrowserUseMcpServer, page: &str) -> anyhow::Result<()> {
    let url = data_url(&format!("{PAGE}{page}"));
    server
        .call_browser_tool(call("browser_navigate", json!({ "url": url })))
        .await?;
    Ok(())
}

async fn click_here(
    server: &BrowserUseMcpServer,
    (tag, text): (&str, &str),
) -> anyhow::Result<Clicked> {
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?;
    let state = state.structured_content.expect("structured state");
    let elements = state["interactive_elements"].as_array().expect("elements");
    let index = indexed_element(elements, tag, text);
    let clicked = server
        .call_browser_tool(call("browser_click", json!({ "index": index })))
        .await?;
    ensure!(clicked.is_error != Some(true), "{clicked:?}");
    let reply = text_content(&clicked).replace(&format!("element {index}"), "element N");
    let title = server.actor().evaluate("document.title").await?;
    let scrolled = server.actor().evaluate("window.scrollY").await?;
    Ok(Clicked {
        reply,
        title: title.as_str().unwrap_or_default().to_owned(),
        scrolled: scrolled.as_f64().unwrap_or_default(),
    })
}

/// Each of these clicks used to be reported as done while something else, or nothing, got it.
#[tokio::test]
async fn a_click_reaches_an_element_that_was_scrolled_away() -> anyhow::Result<()> {
    let away =
        format!("<div style=height:400px>Above</div>{GO}<div style=height:400px>Below</div>");
    let framed = format!(
        "<iframe width=500 height=200 srcdoc='{}'></iframe>",
        away.replace("got(", "parent.got(")
    );
    let boxed = |inner: &str, how: &str| {
        format!("<div style='height:200px;{how}' onclick=got(event) id=box>{inner}</div>")
    };
    let server = BrowserUseMcpServer::new();
    for (name, page) in [
        ("in a frame", framed.clone()),
        ("in a box", boxed(&away, "overflow:auto")),
        ("in a box without bars", boxed(&away, "overflow:hidden")),
        (
            "sideways",
            format!(
                "<div style='width:200px;overflow:auto;white-space:nowrap' onclick=got(event) id=box>\
                 <span style='display:inline-block;width:900px'>Wide</span>{GO}</div>"
            ),
        ),
        (
            "in a frame in a box below the end of the page, which scrolls smoothly",
            format!(
                "<style>* {{ scroll-behavior: smooth }}</style><div style=height:300vh></div>{}",
                boxed(&format!("<div style=height:400px></div>{framed}"), "overflow:auto")
            ),
        ),
        (
            "below the end, on a page that moves when it scrolls",
            format!(
                "<style>* {{ overflow-anchor: none }}</style>\
                 <div id=bar style='height:300px;position:sticky;top:0'>Bar</div>\
                 <div style=height:300vh></div>{GO}<div style=height:300vh></div>\
                 <script>onscroll = () => bar.style.height = '20px'</script>"
            ),
        ),
        (
            "partly behind a bar at the bottom",
            format!(
                "<style>#go {{ position: absolute; top: calc(100vh - 30px); height: 40px }}</style>\
                 {GO}<div style=height:300vh></div>\
                 <div id=bar onclick=got(event) style='position:fixed;bottom:0;height:80px;width:100%'>Bar</div>"
            ),
        ),
    ] {
        let clicked = click(&server, &page, ("button", "Go")).await?;
        assert_eq!(
            (clicked.reply.as_str(), clicked.title.as_str()),
            ("Clicked element N", "Got: go"),
            "{name}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_click_on_what_is_on_screen_moves_nothing() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    for top in ["200px", "calc(100vh - 30px)"] {
        let page = format!(
            "<style>#go {{ position: absolute; top: {top}; height: 40px }}</style>{GO}\
             <div style=height:300vh></div>"
        );
        let clicked = click(&server, &page, ("button", "Go")).await?;
        assert_eq!(clicked.title, "Got: go", "{top}");
        assert_eq!(clicked.scrolled, 0.0, "{top}");
    }
    Ok(())
}

/// Such a page can be moved within the screen, and the mouse counts from the screen.
#[tokio::test]
async fn a_click_lands_on_a_phone_whose_screen_is_narrower_than_the_page() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let phone = json!({ "width": 390, "height": 844, "mobile": true });
    server
        .call_browser_tool(call("browser_set_viewport", phone))
        .await?;
    let page = "<meta name=viewport content='width=device-width,initial-scale=1'>\
        <style>a { display: block; height: 30px }</style>";
    let links: String = (0..40)
        .map(|n| format!("<a href=#x id=r{n} onclick=got(event)>Row {n}</a>"))
        .collect();
    open(
        &server,
        &format!("{page}<div style=width:480px>Wide</div>{links}"),
    )
    .await?;
    let mut title = "Got:".to_owned();
    for row in [20, 22, 30, 39, 0, 1] {
        let clicked = click_here(&server, ("a", &format!("Row {row}"))).await?;
        title += &format!(" r{row}");
        assert_eq!(
            (clicked.reply.as_str(), clicked.title.as_str()),
            ("Clicked element N", title.as_str())
        );
    }

    let slides: String = (0..3)
        .map(|n| {
            format!(
                "<div style='flex:none;width:300px' onclick=got(event) id=slide{n}>\
                 <button id=b{n} onclick=got(event)>Buy {n}</button></div>"
            )
        })
        .collect();
    let carousel =
        format!("{page}<div style=height:2000px>Text</div><div style=display:flex>{slides}</div>");
    for n in 0..3 {
        let clicked = click(&server, &carousel, ("button", &format!("Buy {n}"))).await?;
        assert_eq!(
            (clicked.reply.as_str(), clicked.title),
            ("Clicked element N", format!("Got: b{n}"))
        );
    }
    Ok(())
}

/// The page moves the button once it was looked at, as one does that loads more when it scrolls.
#[tokio::test]
async fn a_click_follows_an_element_that_moves_while_it_is_aimed_at() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    for above in ["0", "300vh"] {
        let page = format!(
            "<div style=height:{above}></div><div id=list onclick=got(event)></div>{GO}\
             <script>go.querySelectorAll = () => {{\
                 delete go.querySelectorAll;\
                 list.style.height = '100px';\
                 return [];\
             }}</script>"
        );
        let clicked = click(&server, &page, ("button", "Go")).await?;
        assert_eq!(
            (clicked.reply.as_str(), clicked.title.as_str()),
            ("Clicked element N", "Got: go"),
            "{above}"
        );
    }
    Ok(())
}

/// Its last items are below the fold, and it closes when the page scrolls to them.
#[tokio::test]
async fn an_item_of_a_menu_that_closes_when_the_page_scrolls_is_clicked() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let page = format!(
        "<div id=menu style='position:absolute;top:60vh'><div style=height:80vh>Items</div>{GO}</div>\
         <div style=height:300vh></div>\
         <script>addEventListener('scroll', () => menu.style.display = 'none', true)</script>"
    );
    let clicked = click(&server, &page, ("button", "Go")).await?;
    assert_eq!(
        (clicked.reply.as_str(), clicked.title.as_str()),
        ("Clicked element N", "Got: go by script")
    );
    Ok(())
}

/// Chrome tells the place that such a link would have if there were only one column.
#[tokio::test]
async fn a_click_reaches_a_link_in_the_second_column() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let link = |id: &str| format!("<a href=#x id={id} onclick=got(event)>{id}</a><br>");
    let page = format!(
        "<div style='columns:2;height:40px;font:20px/20px monospace'>{}{}{}</div>",
        link("one"),
        link("two"),
        link("three")
    );
    let clicked = click(&server, &page, ("a", "three")).await?;
    assert_eq!(
        (clicked.reply.as_str(), clicked.title.as_str()),
        ("Clicked element N", "Got: three")
    );
    Ok(())
}

/// A hint hides the middle. The other half holds a control of its own, which must not get the click.
#[tokio::test]
async fn a_click_goes_around_what_covers_the_middle() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let page = "<style>div, button { position: absolute; top: 0; height: 40px }</style>\
        <div id=go role=option tabindex=0 onclick=got(event) style=width:400px>Row\
        <button id=delete onclick=got(event) style=left:0;width:180px>Delete</button></div>\
        <div id=hint onclick=got(event) style=left:180px;width:40px></div>";
    let clicked = click(&server, page, ("div", "Row Delete")).await?;
    assert_eq!(
        (clicked.reply.as_str(), clicked.title.as_str()),
        ("Clicked element N", "Got: go")
    );
    Ok(())
}

#[tokio::test]
async fn a_click_that_something_else_took_says_what_took_it() -> anyhow::Result<()> {
    let cover = "<div id=cover onclick=got(event) style='position:absolute;inset:0'>We use\n<b>cookies</b></div>";
    let took = |what: &str| {
        format!(
            "Clicked element N, but {what} took the click there. If the page did not react, close what \
             is in the way (browser_screenshot shows it) and click again"
        )
    };
    let server = BrowserUseMcpServer::new();
    for (page, reply, title) in [
        (
            format!("{GO}{cover}"),
            took(r#"<div id="cover"> "We use cookies""#),
            "Got: cover",
        ),
        (
            format!(
                "<iframe srcdoc='{}'></iframe>{cover}",
                GO.replace("got(", "parent.got(")
            ),
            took(r#"<div id="cover"> "We use cookies""#),
            "Got: cover",
        ),
        (
            format!("{GO}<iframe class=ad style='position:absolute;inset:0' srcdoc='<button>Buy'></iframe>"),
            took(r#"<iframe class="ad">"#),
            "Got:",
        ),
        // The corners are free, but the page meant the click for what lies over the button.
        (
            format!("<style>#go {{ position: absolute; left: 0; top: 0; width: 200px; height: 40px }}</style>{GO}\
                     <div id=round onclick=got(event) style='position:absolute;left:0;top:0;width:200px;height:40px;\
                     border-radius:20px'></div>"),
            took(r#"<div id="round">"#),
            "Got: round",
        ),
        // A slide to the left of the one shown, where no scrolling leads.
        (
            format!(
                "<div id=app><div style='margin-left:600px;width:600px;overflow:hidden'>\
                 <div style='display:flex;transform:translateX(-600px)'><div style='flex:none;width:600px'>{GO}</div>\
                 <div style='flex:none;width:600px'>Two</div></div></div></div>"
            ),
            took(r#"<div id="app"> "Go Two""#),
            "Got:",
        ),
        (
            format!("<style>#go {{ pointer-events: none }}</style>{GO}"),
            took("<body>"),
            "Got:",
        ),
    ] {
        let clicked = click(&server, &page, ("button", "Go")).await?;
        assert_eq!(
            (clicked.reply.as_str(), clicked.title.as_str()),
            (reply.as_str(), title),
            "{page}"
        );
    }
    Ok(())
}

/// None of these is in the way, so none is worth a word.
#[tokio::test]
async fn what_belongs_to_an_element_may_take_its_click() -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    let over = "position:absolute;inset:0";
    for (page, tag, text, title) in [
        (
            "<button id=go onclick=got(event)><b style=padding:20px>Go</b></button>".to_owned(),
            "button",
            "Go",
            "Got: go",
        ),
        (
            format!("<style>#go::after {{ content: ''; {over} }}</style>{GO}"),
            "button",
            "Go",
            "Got: go",
        ),
        (
            format!("<input type=checkbox id=go onclick=got(event)><label for=go style='{over}'><i>Agree</i></label>"),
            "input",
            "Agree",
            "Got: go",
        ),
        (
            "<label id=go onclick=got(event)>Name <input style=width:90%></label>".to_owned(),
            "label",
            "Name",
            // The second one comes from the field that the label clicks.
            "Got: go go",
        ),
        (
            "<x-button><b style=padding:20px>Go</b></x-button><script>\
             const root = document.querySelector('x-button').attachShadow({ mode: 'closed' });\
             root.innerHTML = '<button id=go aria-label=Buy><slot></slot></button>';\
             root.firstChild.onclick = got</script>"
                .to_owned(),
            "button",
            "Buy",
            "Got: go",
        ),
        (
            "<div id=card onclick=got(event)><button id=go style=pointer-events:none>Go</button></div>".to_owned(),
            "button",
            "Go",
            "Got: card",
        ),
    ] {
        let clicked = click(&server, &page, (tag, text)).await?;
        assert_eq!(
            (clicked.reply.as_str(), clicked.title.as_str()),
            ("Clicked element N", title),
            "{page}"
        );
    }
    Ok(())
}

/// `click()` has always reached an element off the screen: below a cover, and around a control that
/// lies in its middle.
#[tokio::test]
async fn an_element_off_the_screen_is_clicked_where_the_mouse_would_hit_another(
) -> anyhow::Result<()> {
    let server = BrowserUseMcpServer::new();
    for (page, tag, text) in [
        (
            format!("{GO}<div id=cover onclick=got(event) style='position:fixed;inset:0'></div>"),
            "button",
            "Go",
        ),
        (
            "<div id=go role=option tabindex=0 onclick=got(event) style=width:300px>\
             <button id=delete onclick=got(event) style=width:300px>Delete</button></div>"
                .to_owned(),
            "div",
            "Delete",
        ),
    ] {
        let page = format!("<div style=height:300vh></div>{page}");
        let clicked = click(&server, &page, (tag, text)).await?;
        assert_eq!(
            (clicked.reply.as_str(), clicked.title.as_str()),
            ("Clicked element N", "Got: go by script"),
            "{page}"
        );
    }
    Ok(())
}

/// The rows scrolled out of the list lie, unseen, where the buttons are.
#[tokio::test]
async fn what_is_above_a_scrolled_list_is_still_listed() -> anyhow::Result<()> {
    let page = "<div style='height:90px'><button>Archive</button></div>\
        <div id=list style='height:200px;overflow:auto'></div>\
        <script>list.innerHTML = '<div style=\"height:50px;background:white\">row</div>'.repeat(40); list.scrollTop = 900</script>";
    let server = BrowserUseMcpServer::new();
    server
        .call_browser_tool(call("browser_navigate", json!({ "url": data_url(page) })))
        .await?;
    let state = server
        .call_browser_tool(call("browser_get_state", json!({})))
        .await?;
    assert!(text_content(&state).contains("Archive"), "{state:?}");
    Ok(())
}
