//! Where the mouse has to go to click an element.
//!
//! Chrome gives a click to whatever is at that point and reports success. So the point must be on
//! screen, inside every frame and scroll box around the element, and not covered.

use chromiumoxide::cdp::{
    browser_protocol::dom::{
        BackendNodeId, GetContentQuadsParams, GetFrameOwnerParams, GetNodeForLocationParams,
        GetNodeForLocationReturns, ScrollIntoViewIfNeededParams,
    },
    js_protocol::runtime::{CallArgument, RemoteObjectId},
};

use crate::{geometry::Rect, BrowserPage};

pub(crate) enum Aim {
    /// A point of the viewport, and what takes the click there when the element does not.
    At {
        x: f64,
        y: f64,
        taker: Option<String>,
    },
    /// The mouse cannot reach the element; its own `click()` can.
    Script,
}

/// Where in its box to look for the element, as shares of a side. The middle comes first.
const SPOTS: [f64; 5] = [0.5, 0.25, 0.75, 0.05, 0.95];

/// What `hit`, the node at a point, is to `this`, the element to click. Its parts and its label
/// click it. What it lies in gets the click when it takes no mouse itself, as an icon in a button,
/// but the bare page does not count as such. What comes later in the page and spans its whole box
/// covers it, even if a round corner is free: the page may handle the click up there.
const RELATION: &str = r#"function(hit) {
    hit = hit.nodeName ? hit : hit.element; // of a ::before
    const holds = (outer, node) => {
        while (node && node !== outer) node = node.parentNode || node.host;
        return !!node;
    };
    const slotted = [...this.querySelectorAll('slot')].flatMap(slot => slot.assignedNodes({ flatten: true }));
    if ([this, this.control, ...this.labels || [], ...slotted].some(own => own && holds(own, hit))) {
        const control = hit.closest('a, button, input, select, textarea, label, summary, [role], [onclick], [tabindex]');
        return control && control !== this && holds(this, control) ? 'control' : 'element';
    }
    if (holds(hit, this) && !/^(html|body)$/i.test(hit.nodeName) && getComputedStyle(this).pointerEvents === 'none')
        return 'around';
    const [box, over] = [this, hit].map(node => node.getBoundingClientRect());
    return this.compareDocumentPosition(hit) === 4 && over.left <= box.left && over.top <= box.top
        && over.right >= box.right && over.bottom >= box.bottom ? 'cover' : 'other';
}"#;

/// Chrome takes a page set in columns for one long column when it tells the quads of an element.
/// These rects are right, but in a frame they count from its corner.
const RECTS: &str = r#"function() {
    const rects = Array.from(this.getClientRects()).slice(0, 3);
    const view = this.ownerDocument.defaultView;
    return view === view.top
        ? rects.map(r => [r.left, r.top, r.right, r.top, r.right, r.bottom, r.left, r.bottom]) : [];
}"#;

const NAME: &str = r#"function() {
    const node = this.nodeName ? this : this.element;
    const quoted = text => JSON.stringify(text.replace(/\s+/g, ' ').trim().slice(0, 60));
    const attributes = ['id', 'class'].filter(name => node.getAttribute(name))
        .map(name => ` ${name}=${quoted(node.getAttribute(name))}`);
    const text = !/^(html|body)$/i.test(node.nodeName) && (node.getAttribute('aria-label') || node.innerText);
    return `<${node.localName}${attributes.join('')}>` + (text ? ' ' + quoted(text) : '');
}"#;

/// Away from the bars that stick to an edge.
const TO_THE_MIDDLE: &str =
    "function() { this.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' }) }";

/// A page that moves things when it scrolls does so by then. A hidden tab draws no frames.
const SETTLED: &str = "new Promise(settled => { \
    requestAnimationFrame(() => requestAnimationFrame(settled)); setTimeout(settled, 200) })";

/// The four corners of a box, `x` and `y` of each, clockwise from the top left. Text that wraps has
/// a box for each line.
type Corners = Vec<f64>;

enum Met {
    Element,
    /// A control inside the element, which does something of its own.
    Control,
    Around,
    Cover,
    Other,
}

struct Spot {
    x: f64,
    y: f64,
    /// The box of the element that it is in.
    corners: Corners,
    /// The node there. If it is in a frame that the element is not in, that frame.
    hit: Option<(Met, BackendNodeId)>,
}

impl Spot {
    fn is_free(&self) -> bool {
        matches!(self.hit, Some((Met::Element | Met::Control, _)))
    }
}

impl BrowserPage {
    /// `None` when the element has no box, because it is hidden or gone.
    pub(crate) async fn aim(&self, backend_node_id: i64) -> Option<Aim> {
        // What the last click held. Freeing it at the end would delay the press.
        self.release_objects().await;
        let node = &self.node_object(backend_node_id).await.ok()?;
        let id = BackendNodeId::new(backend_node_id);
        let boxes = self.boxes(id, node).await?;
        let bounds = Rect::from_quad_points(boxes.first()?)?;
        if bounds.is_tiny() {
            return Some(Aim::Script);
        }
        let on_screen = !bounds.prefers_dom_click(self.viewport_size().await);
        let spot = async {
            let spot = self.free_spot(id, node, &boxes).await?;
            // A page that loads more when it scrolls may have moved the element by now.
            let boxes = self.boxes(id, node).await?;
            if boxes.contains(&spot.corners) {
                return Some(spot);
            }
            self.free_spot(id, node, &boxes).await
        };
        let Some(Spot { x, y, hit, .. }) = spot.await else {
            // A menu below the fold that closes when the page scrolls: `click()` still reaches it.
            let attached = "function() { return this.isConnected }";
            let attached = self.call_on(node, attached, &[]).await.ok()? == true;
            return (attached && !on_screen).then_some(Aim::Script);
        };
        Some(match hit {
            Some((Met::Element, _)) => Aim::At { x, y, taker: None },
            // Off the screen `click()` works, whatever covers the page or lies in the element.
            _ if !on_screen => Aim::Script,
            Some((Met::Other | Met::Cover, hit)) => Aim::At {
                x,
                y,
                taker: Some(self.name(hit).await),
            },
            _ => Aim::At { x, y, taker: None },
        })
    }

    /// The first spot where the mouse reaches the element, or else its middle. Scrolls only when
    /// there is none yet.
    async fn free_spot(
        &self,
        id: BackendNodeId,
        node: &RemoteObjectId,
        boxes: &[Corners],
    ) -> Option<Spot> {
        let middle = self.look(node, boxes, &SPOTS[..1]).await;
        if middle.as_ref().is_some_and(Spot::is_free) {
            return middle;
        }
        let scroll = ScrollIntoViewIfNeededParams::builder().backend_node_id(id);
        let _ = self.page.execute(scroll.build()).await;
        if self.boxes(id, node).await.as_deref() == Some(boxes) {
            return self.look(node, boxes, &SPOTS).await;
        }
        let spot = self.look_again(id, node).await;
        if spot.as_ref().is_some_and(Spot::is_free) {
            return spot;
        }
        let _ = self.call_on(node, TO_THE_MIDDLE, &[]).await;
        self.look_again(id, node).await
    }

    async fn look_again(&self, id: BackendNodeId, node: &RemoteObjectId) -> Option<Spot> {
        let _ = self.eval(SETTLED).await;
        let boxes = self.boxes(id, node).await?;
        self.look(node, &boxes, &SPOTS).await
    }

    /// The first of these spots where the mouse reaches the element, or else the first of all.
    async fn look(&self, node: &RemoteObjectId, boxes: &[Corners], spots: &[f64]) -> Option<Spot> {
        // Not `scrollX` and `scrollY`: a phone can show a part of a page wider than its screen.
        let [left, top] = self
            .eval("[window.visualViewport.pageLeft, window.visualViewport.pageTop]")
            .await
            .ok()
            .and_then(|result| result.into_value().ok())
            .unwrap_or([0.0, 0.0]);
        let mut middle = None;
        let mut covers = Vec::new();
        for (corners, x, y) in points(boxes, spots) {
            // Unlike the mouse this command counts from the top of the document, in whole pixels.
            // Half a pixel is rounded down, or it could leave a box that is one pixel wide.
            let (x, y) = ((x + left - 0.5).ceil(), (y + top - 0.5).ceil());
            let at = GetNodeForLocationParams::new(x as i64, y as i64);
            let (x, y) = (x - left, y - top);
            let hit = match self.page.execute(at).await {
                Ok(hit) if covers.contains(&hit.backend_node_id) => continue,
                Ok(hit) => {
                    covers.push(hit.backend_node_id);
                    Some(self.met(node, &hit).await)
                }
                Err(_) => None,
            };
            let corners = corners.clone();
            let spot = Spot { x, y, corners, hit };
            match spot.hit {
                Some((Met::Element, _)) => return Some(spot),
                // Off the middle it would do something nobody asked for.
                Some((Met::Control | Met::Cover, _)) if middle.is_none() => return Some(spot),
                _ => {
                    middle.get_or_insert(spot);
                }
            }
        }
        middle
    }

    async fn met(
        &self,
        node: &RemoteObjectId,
        hit: &GetNodeForLocationReturns,
    ) -> (Met, BackendNodeId) {
        if let Some(met) = self.relation(node, hit.backend_node_id).await {
            return (met, hit.backend_node_id);
        }
        let frame = GetFrameOwnerParams::new(hit.frame_id.clone());
        if let Ok(frame) = self.page.execute(frame).await {
            if let Some(met) = self.relation(node, frame.backend_node_id).await {
                return (met, frame.backend_node_id);
            }
        }
        (Met::Other, hit.backend_node_id)
    }

    /// `None` when the two are in different documents.
    async fn relation(&self, node: &RemoteObjectId, hit: BackendNodeId) -> Option<Met> {
        // A ::before is no object in older versions of Chrome.
        let Ok(hit) = self.node_object(*hit.inner()).await else {
            return Some(Met::Around);
        };
        let hit = CallArgument::builder().object_id(hit).build();
        let relation = self.call(node, RELATION, vec![hit], true).await.ok()?;
        Some(match relation.value?.as_str()? {
            "element" => Met::Element,
            "control" => Met::Control,
            "around" => Met::Around,
            "cover" => Met::Cover,
            _ => Met::Other,
        })
    }

    async fn name(&self, node: BackendNodeId) -> String {
        let name = async {
            let node = self.node_object(*node.inner()).await?;
            self.call_on(&node, NAME, &[]).await
        };
        let name = name.await.unwrap_or_default();
        name.as_str().unwrap_or("another element").to_owned()
    }

    /// The element's first boxes in the viewport of the page, whichever frame it is in. (The bounds
    /// in a `DOMSnapshot` count from the corner of the element's own frame.)
    async fn boxes(&self, id: BackendNodeId, node: &RemoteObjectId) -> Option<Vec<Corners>> {
        // Asked first, because straight after a change of the page the quads are the old ones until
        // something needs the new layout.
        let rects = self.call_on(node, RECTS, &[]).await.unwrap_or_default();
        let rects: Vec<Corners> = serde_json::from_value(rects).unwrap_or_default();
        let quads = GetContentQuadsParams::builder().backend_node_id(id).build();
        let quads = self.page.execute(quads).await.ok()?.result.quads;
        let mut boxes: Vec<Corners> = quads.iter().take(3).map(|q| q.inner().clone()).collect();
        for rect in rects {
            let is_rect =
                |known: &Corners| known.iter().zip(&rect).all(|(a, b)| (a - b).abs() < 1.0);
            if !boxes.iter().any(is_rect) {
                boxes.push(rect);
            }
        }
        Some(boxes)
    }

    /// Infinite when it cannot be read, which leaves only negative places off the screen.
    async fn viewport_size(&self) -> (f64, f64) {
        self.eval("[window.innerWidth, window.innerHeight]")
            .await
            .ok()
            .and_then(|result| result.into_value::<[f64; 2]>().ok())
            .map_or((f64::INFINITY, f64::INFINITY), |[w, h]| (w, h))
    }
}

/// `spots` across and down each box.
fn points<'a>(boxes: &'a [Corners], spots: &[f64]) -> Vec<(&'a Corners, f64, f64)> {
    let mut points = Vec::new();
    for corners in boxes {
        for down in spots {
            points.extend(spots.iter().map(|along| {
                let (x, y) = point_in(corners, *along, *down);
                (corners, x, y)
            }));
        }
    }
    points
}

/// The point at these shares of the way along and down a box, which may be turned or slanted.
fn point_in(corners: &Corners, along: f64, down: f64) -> (f64, f64) {
    let at = |axis: usize| {
        let corner = |n: usize| corners.get(2 * n + axis).copied().unwrap_or_default();
        let top = corner(0) + (corner(1) - corner(0)) * along;
        let bottom = corner(3) + (corner(2) - corner(3)) * along;
        top + (bottom - top) * down
    };
    (at(0), at(1))
}

#[cfg(test)]
mod tests {
    use super::point_in;

    #[test]
    fn a_spot_stays_inside_a_box_that_is_turned() {
        let straight = vec![10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0];
        assert_eq!(point_in(&straight, 0.5, 0.5), (60.0, 40.0));
        assert_eq!(point_in(&straight, 0.25, 0.75), (35.0, 50.0));
        let diamond = vec![50.0, 0.0, 100.0, 50.0, 50.0, 100.0, 0.0, 50.0];
        assert_eq!(point_in(&diamond, 0.5, 0.5), (50.0, 50.0));
        assert_eq!(point_in(&diamond, 1.0, 0.0), (100.0, 50.0));
    }
}
