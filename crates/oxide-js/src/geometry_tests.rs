//! Hit testing, scroll positions and visibility as scripts see them, over real layouts.

use std::time::{Duration, Instant};

use oxide_css::{StyleContext, compute_styles, parse_stylesheet};
use oxide_html::{Document, NodeId};
use oxide_layout::{FixedMeasurer, layout_document};
use url::Url;

use crate::{HostRequest, Runtime};

/// A page of 400 x 300 px with `body`, laid out.
fn page(css: &str, body: &str) -> Runtime {
    let html = format!("<!doctype html><style>body {{ margin: 0 }} {css}</style>{body}");
    let mut r = Runtime::new(oxide_html::parse(&html), Url::parse("https://example.com/").unwrap(), (400.0, 300.0));
    r.eval("window.$ = (id) => document.getElementById(id); window.names = (l) => l.map((e) => e.id || e.tagName).join()").unwrap();
    lay(&mut r);
    r
}

/// What the browser does after a change: lays the page out and tells it.
fn lay(r: &mut Runtime) {
    r.take_dirty();
    let doc = r.with_document(Clone::clone);
    let css: Vec<_> = doc
        .descendants(Document::ROOT)
        .filter(|&n| doc.element(n).is_some_and(|e| &*e.name == "style"))
        .map(|n| parse_stylesheet(&doc.text_content(n)))
        .collect();
    let styles = compute_styles(&doc, &css.iter().collect::<Vec<_>>(), &StyleContext::default());
    let list = layout_document(&doc, &styles, 400.0, 300.0, &mut FixedMeasurer, &|_| None).0;
    r.set_geometry(list.revision, 0, list.geometry, (list.width, list.height));
}

fn wait(r: &mut Runtime, ms: u64) {
    r.run_timers(Instant::now() + Duration::from_millis(ms));
}

fn id(r: &Runtime, id: &str) -> NodeId {
    r.with_document(|d| d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap())
}

#[track_caller]
fn expect(r: &mut Runtime, code: &str, want: &str) {
    assert_eq!(r.eval(code).unwrap(), want, "{code}");
}

#[test]
fn element_from_point_sees_what_is_painted() {
    let mut r = page(
        "div { height: 50px } #over { position: absolute; top: 0; left: 0; width: 50px; z-index: 1 }
         #ghost { position: absolute; top: 0; left: 0; width: 80px; z-index: 2; pointer-events: none }
         #big { width: 20px; height: 20px; transform: translate(200px, 100px) scale(2); transform-origin: 0 0 }
         #clip { overflow: hidden } #tall { height: 500px }",
        "<div id=under></div><div id=over></div><div id=ghost></div><div id=big></div><div id=clip><div id=tall></div></div>",
    );
    expect(&mut r, "names(document.elementsFromPoint(10, 10))", "over,under,BODY,HTML");
    expect(&mut r, "document.elementFromPoint(70, 10).id", "under");
    expect(&mut r, "document.elementFromPoint(235, 185).id", "big");
    expect(&mut r, "document.elementFromPoint(5, 80).id", "tall");
    expect(&mut r, "document.elementFromPoint(5, 200).tagName", "HTML");
    expect(
        &mut r,
        "document.elementFromPoint(-1, 5) + ' ' + document.elementFromPoint(5, 301) + ' ' + document.elementsFromPoint(500, 0).length",
        "null null 0",
    );
    expect(&mut r, "(() => { try { document.elementFromPoint(NaN, 1) } catch (e) { return e.name } })()", "TypeError");
}

#[test]
fn hiding_an_element_shows_what_is_under_it() {
    // Drag libraries hide the dragged element to find what it is over.
    let mut r =
        page("div { height: 50px } #drag { position: fixed; top: 0; left: 0; width: 50px }", "<div id=under></div><div id=drag></div>");
    expect(&mut r, "document.elementFromPoint(5, 5).id", "drag");
    for style in ["display = 'none'", "pointerEvents = 'none'", "visibility = 'hidden'"] {
        expect(&mut r, &format!("$('drag').style.cssText = ''; $('drag').style.{style}; document.elementFromPoint(5, 5).id"), "under");
    }
    expect(&mut r, "$('drag').remove(); document.elementFromPoint(5, 5).id", "under");
}

#[test]
fn shadow_trees_show_as_their_host() {
    let mut r = page("", "<div id=host></div>");
    r.eval("$('host').attachShadow({ mode: 'open' }).innerHTML = '<p id=in style=\"margin:0;height:40px\"></p>'").unwrap();
    lay(&mut r);
    expect(&mut r, "document.elementFromPoint(5, 5).id + ' ' + $('host').shadowRoot.elementFromPoint(5, 5).id", "host in");
}

#[test]
fn elements_scroll_and_say_how_far() {
    let mut r = page(
        "#s { overflow: auto; width: 100px; height: 50px; border: 2px solid; padding: 5px } #a { height: 100px } #b { height: 200px; width: 150px }",
        "<div id=s><div id=a></div><div id=b></div></div><div id=plain><div style='height:20px'></div></div>",
    );
    expect(
        &mut r,
        "const s = $('s'); [s.offsetWidth, s.clientWidth, s.clientHeight, s.clientTop, s.scrollWidth, s.scrollHeight].join()",
        "114,110,60,2,160,310",
    );
    r.eval("window.log = []; for (const t of ['scroll', 'scrollend']) { $('s').addEventListener(t, (e) => log.push(e.type + $('s').scrollTop)); document.addEventListener(t, () => log.push('page')); }").unwrap();
    expect(
        &mut r,
        "$('s').scrollTop = 120; [$('s').scrollTop, $('b').getBoundingClientRect().top, document.elementFromPoint(20, 20).id].join()",
        "120,-13,b",
    );
    let asked = r.take_requests();
    let node = id(&r, "s");
    assert!(asked.iter().any(|q| matches!(q, HostRequest::ScrollElement { node: n, y, .. } if *n == node && *y == 120.0)), "{asked:?}");
    wait(&mut r, 20);
    expect(&mut r, "log.join()", "scroll120");
    // No further than its content, and not at all without any.
    expect(&mut r, "$('s').scrollBy({ top: 1e9 }); $('plain').scrollTop = 10; [$('s').scrollTop, $('plain').scrollTop].join()", "250,0");
    // The user scrolls it back.
    r.set_element_scroll(node, 0.0, 30.0);
    expect(&mut r, "log.at(-1)", "scroll30");
    wait(&mut r, 1000);
    wait(&mut r, 2000);
    expect(&mut r, "log.at(-1) + log.includes('page')", "scrollend30false");
}

#[test]
fn a_chat_scrolls_to_the_line_it_just_added() {
    let mut r = page("#s { overflow: auto; height: 50px } p { margin: 0; height: 30px }", "<div id=s><p></p></div>");
    expect(
        &mut r,
        "const s = $('s'); for (let i = 0; i < 3; i++) s.append(document.createElement('p')); s.scrollTop = s.scrollHeight; s.scrollHeight + ' ' + s.scrollTop",
        "120 70",
    );
    expect(&mut r, "$('s').lastChild.getBoundingClientRect().bottom + ' ' + $('s').lastChild.offsetTop", "50 90");
    lay(&mut r);
    expect(&mut r, "$('s').scrollTop", "70");
    // Its content shrinks: so does the position.
    expect(&mut r, "$('s').textContent = ''; $('s').scrollTop", "0");
}

#[test]
fn textareas_grow_with_their_text() {
    let mut r = page("textarea { height: 20px; padding: 0; border: 0; font: 10px/20px x }", "<textarea id=t></textarea>");
    expect(&mut r, "$('t').scrollHeight", "20");
    expect(&mut r, "$('t').value = 'a\\nb\\nc'; $('t').scrollHeight", "60");
}

#[test]
fn offsets_are_from_the_positioned_parent() {
    let mut r = page(
        "#rel { position: relative; margin: 10px; border: 3px solid } #in { margin: 7px } #fix { position: fixed; top: 1px }",
        "<div id=rel><div><div id=in>x</div></div></div><table id=t><tr><td id=td><b id=cell>x</b></table><div id=fix>x</div>",
    );
    expect(&mut r, "const e = $('in'); [e.offsetParent.id, e.offsetTop, e.offsetLeft].join()", "rel,7,7");
    expect(
        &mut r,
        "[$('cell').offsetParent.id, $('rel').offsetParent.tagName, $('rel').offsetLeft, $('fix').offsetParent, document.body.offsetParent].join()",
        "td,BODY,10,,",
    );
}

/// Where a turned box is, is the rectangle around it; its own size stays.
#[test]
fn turned_boxes_say_where_they_are() {
    let mut r = page(
        "#a { position: absolute; left: 100px; top: 100px; width: 100px; height: 40px; rotate: 90deg } #b { height: 10px; width: 20px }",
        "<div id=a><div id=b></div></div>",
    );
    let of =
        "const at = (id) => { const r = $(id).getBoundingClientRect(); return [r.x, r.y, r.width, r.height].map(Math.round).join(); };";
    r.eval(&format!("window.at = null; {of} window.at = at;")).unwrap();
    expect(&mut r, "at('a')", "130,70,40,100");
    // Its first place is the corner at the top right now.
    expect(&mut r, "at('b')", "160,70,10,20");
    expect(
        &mut r,
        "[$('a').offsetWidth, $('a').offsetHeight, $('a').clientWidth, $('a').offsetLeft, $('b').offsetTop].join()",
        "100,40,100,100,0",
    );
    expect(&mut r, "[document.elementFromPoint(165, 75).id, document.elementFromPoint(135, 165).id].join()", "b,a");
    expect(&mut r, "$('a').style.rotate = '0deg'; at('b')", "100,100,20,10");
    expect(&mut r, "$('a').style.transform = 'skewX(45deg)'; at('a')", "80,100,140,40");
}

#[test]
fn scroll_into_view_scrolls_every_container() {
    let mut r = page(
        "#s { overflow: auto; height: 100px; margin-top: 1000px } #gap { height: 500px } #x { height: 20px }",
        "<div id=s><div id=gap></div><div id=x></div><div id=gap style='height:500px'></div></div><div style='height:1000px'></div>",
    );
    expect(&mut r, "$('x').scrollIntoView(); [$('s').scrollTop, scrollY, $('x').getBoundingClientRect().top].join()", "500,1000,0");
    expect(&mut r, "$('x').scrollIntoView({ block: 'nearest' }); [$('s').scrollTop, scrollY].join()", "500,1000");
    expect(&mut r, "$('x').scrollIntoView(false); [$('s').scrollTop, scrollY].join()", "420,800");
    // Smoothly, the outer ones go where it will be once the inner ones have moved.
    expect(
        &mut r,
        "$('s').scrollTop = 0; scrollTo(0, 0); $('x').scrollIntoView({ behavior: 'smooth' }); [$('s').scrollTop, scrollY].join()",
        "0,0",
    );
    let to = r.take_requests().into_iter().filter_map(|q| match q {
        crate::HostRequest::Scroll { y, .. } | crate::HostRequest::ScrollElement { y, .. } => Some(y),
        _ => None,
    });
    assert_eq!(to.collect::<Vec<_>>(), [500.0, 1000.0]);
}

#[test]
fn fixed_and_sticky_boxes_stay_in_the_viewport() {
    let mut r = page(
        "#f { position: fixed; top: 10px; height: 20px; width: 50px } #k { position: sticky; top: 5px; height: 20px }",
        "<div id=f></div><div style='height:100px'></div><div style='height:2000px'><div id=k></div></div>",
    );
    r.set_scroll(0.0, 400.0);
    expect(
        &mut r,
        "[$('f').getBoundingClientRect().top, $('k').getBoundingClientRect().top, document.elementFromPoint(5, 12).id].join()",
        "10,5,k",
    );
}

#[test]
fn intersection_observers_watch_scroll_containers() {
    let mut r = page(
        "#s { overflow: auto; height: 100px } #gap { height: 300px } #x { height: 100px }",
        "<div id=s><div id=gap></div><div id=x></div></div>",
    );
    r.eval(
        "window.log = []; const see = (k, o) => new IntersectionObserver((es) => es.forEach((e) => log.push(k + e.isIntersecting + e.intersectionRatio)), o).observe($('x'));
         see('page:', {}); see('root:', { root: $('s'), rootMargin: '50px 0px', threshold: [0, 0.5, 1] });",
    )
    .unwrap();
    wait(&mut r, 5);
    expect(&mut r, "log.join()", "page:false0,root:false0");
    let s = id(&r, "s");
    // Lists that load more watch a margin around what shows.
    r.set_element_scroll(s, 0.0, 170.0);
    expect(&mut r, "log.slice(2).join()", "root:true0.2");
    r.set_element_scroll(s, 0.0, 210.0);
    expect(&mut r, "log.slice(3).join()", "page:true0.1,root:true0.6");
    r.set_element_scroll(s, 0.0, 300.0);
    expect(&mut r, "log.slice(5).join()", "root:true1");
}

#[test]
fn window_scrolling_stays_on_the_page_and_fires_scroll() {
    let mut r = page("", "<div style='height:1000px'></div>");
    r.eval("window.n = 0; addEventListener('scroll', (e) => { n++; window.t = e.target === document; });").unwrap();
    expect(&mut r, "scrollTo(0, 5000); scrollY", "700");
    wait(&mut r, 20);
    r.set_scroll(0.0, 700.0);
    expect(&mut r, "n + ' ' + t", "1 true");
    expect(
        &mut r,
        "scrollBy({ top: -100, behavior: 'instant' }); scrollTo({ left: 0 }); [scrollY, document.scrollingElement.scrollTop].join()",
        "600,600",
    );
}

fn press(r: &mut Runtime, node: NodeId, x: f32, y: f32) {
    r.pointer_move(Some(node));
    r.pointer_pos(x, y);
    r.pointer_down(Some(node), 0);
}

#[test]
fn double_clicks_and_the_right_button_have_their_events() {
    let mut r = page("div { height: 50px }", "<div id=a></div>");
    r.eval("window.log = []; for (const t of ['mousedown', 'click', 'dblclick', 'contextmenu', 'auxclick', 'mouseup']) $('a').addEventListener(t, (e) => log.push(t + e.detail + e.button))").unwrap();
    let a = id(&r, "a");
    for _ in 0..2 {
        press(&mut r, a, 5.0, 5.0);
        r.pointer_up(Some(a), 0);
        r.click(a);
    }
    expect(&mut r, "log.splice(0).join()", "mousedown10,mouseup10,click10,mousedown20,mouseup20,click20,dblclick20");
    r.pointer_down(Some(a), 2);
    r.pointer_up(Some(a), 2);
    expect(&mut r, "log.join()", "mousedown12,mouseup12,auxclick12,contextmenu12");
}

#[test]
fn a_captured_pointer_keeps_reporting_to_its_element() {
    // Sliders and maps: the drag goes on outside the element, and outside the page.
    let mut r = page("div { height: 50px }", "<div id=a></div><div id=b></div>");
    r.eval("window.log = []; const a = $('a'); a.onpointerdown = (e) => a.setPointerCapture(e.pointerId); for (const t of ['pointermove', 'mousemove', 'pointerup', 'gotpointercapture', 'lostpointercapture']) document.addEventListener(t, (e) => log.push(t + ':' + (e.target.id || e.target.tagName) + e.buttons))").unwrap();
    let (a, b) = (id(&r, "a"), id(&r, "b"));
    press(&mut r, a, 5.0, 5.0);
    r.eval("log.length = 0").unwrap();
    r.pointer_move(Some(b));
    r.pointer_pos(5.0, 70.0);
    r.pointer_move(None);
    r.pointer_pos(-50.0, 70.0);
    r.pointer_up(None, 0);
    expect(
        &mut r,
        "log.join()",
        "gotpointercapture:a1,pointermove:a1,mousemove:a1,pointermove:a1,mousemove:a1,pointerup:a0,lostpointercapture:a0",
    );
    r.pointer_pos(5.0, 70.0);
    expect(&mut r, "log.length", "7");
}

#[test]
fn dragging_moves_data_to_a_drop_target() {
    let mut r = page("div { height: 50px }", "<div id=a draggable=true></div><div id=b></div><div id=c></div>");
    r.eval(
        "window.log = []; for (const t of ['dragstart', 'dragenter', 'dragleave', 'drop', 'dragend', 'mousemove', 'mouseup', 'click'])
           document.addEventListener(t, (e) => log.push(t + ':' + e.target.id));
         $('a').addEventListener('dragstart', (e) => { e.dataTransfer.setData('text/plain', 'card 1'); e.dataTransfer.effectAllowed = 'move'; });
         $('c').addEventListener('dragover', (e) => { e.preventDefault(); log.push('over' + e.dataTransfer.types + '[' + e.dataTransfer.getData('text') + ']'); });
         $('c').addEventListener('drop', (e) => log.push(e.dataTransfer.getData('text')));
         $('a').addEventListener('dragend', (e) => log.push(e.dataTransfer.dropEffect));",
    )
    .unwrap();
    let (a, b, c) = (id(&r, "a"), id(&r, "b"), id(&r, "c"));
    press(&mut r, a, 5.0, 5.0);
    r.eval("log.length = 0").unwrap();
    for (n, y) in [(a, 6.0), (b, 60.0), (c, 110.0)] {
        r.pointer_move(Some(n));
        r.pointer_pos(5.0, y);
    }
    r.pointer_up(Some(c), 0);
    r.click(c);
    expect(
        &mut r,
        "log.join()",
        "mousemove:a,dragstart:a,dragenter:b,dragenter:c,dragleave:b,overtext/plain[],card 1,drop:c,move,dragend:a",
    );
    assert!(r.take_requests().contains(&HostRequest::PressTaken), "no text is selected meanwhile");
    // A page that cancels `dragstart` does its own dragging.
    r.eval("log.length = 0; $('a').addEventListener('dragstart', (e) => e.preventDefault())").unwrap();
    press(&mut r, a, 5.0, 5.0);
    r.pointer_pos(5.0, 30.0);
    expect(&mut r, "log.slice(-2).join()", "dragstart:a,mousemove:a");
}

#[test]
fn wheel_listeners_can_keep_the_page_from_scrolling() {
    let mut r = page("div { height: 50px }", "<div id=map></div><div id=b></div>");
    let (map, b) = (id(&r, "map"), id(&r, "b"));
    let none = crate::Modifiers::default();
    r.eval("addEventListener('wheel', (e) => { window.d = e.deltaY; e.preventDefault(); }); $('b').addEventListener('wheel', () => {}, { passive: true });").unwrap();
    wait(&mut r, 5);
    let listeners =
        |r: &mut Runtime| r.take_requests().into_iter().find_map(|q| if let HostRequest::WheelListeners(l) = q { Some(l) } else { None });
    assert_eq!(listeners(&mut r), None, "nobody has to wait for passive listeners");
    assert!(r.wheel(Some(b), (0.0, 48.0), none, true));
    expect(&mut r, "d", "48");
    r.eval("window.zoom = (e) => e.preventDefault(); $('map').addEventListener('wheel', zoom)").unwrap();
    wait(&mut r, 5);
    assert_eq!(listeners(&mut r), Some(vec![map]));
    assert!(!r.wheel(Some(map), (0.0, 48.0), none, true));
    assert!(r.wheel(Some(b), (0.0, 48.0), none, true));
    r.eval("$('map').removeEventListener('wheel', zoom)").unwrap();
    wait(&mut r, 5);
    assert_eq!(listeners(&mut r), Some(vec![]));
}

#[test]
fn computed_styles_say_what_layout_made_of_them() {
    let mut r = page(
        "body { margin: 0; width: 400px } #g { display: grid; grid-template-columns: [a] 1fr repeat(2, [b] 50px) [end]; grid-auto-rows: 20px; height: 60px }
         #rel { position: relative; width: 200px; height: 100px; border: 5px solid; padding: 10px } #abs { position: absolute; right: 10%; top: 8px; width: 50px; height: 20px }
         #by { position: relative; left: 7px } #mid { width: 100px; margin: 0 auto; padding-left: 10% } #flex { display: flex }",
        "<div id=g><i>x</i><i>x</i><i>x</i><i>x</i></div><div id=rel><div id=abs></div><div id=by></div></div><div id=mid></div><div id=flex><b id=item>x</b></div><div id=no style='display: none; left: 5%; width: 5%'></div>",
    );
    expect(&mut r, "window.css = (id, ...p) => p.map((p) => getComputedStyle($(id)).getPropertyValue(p)).join(' | '); 1", "1");
    expect(
        &mut r,
        "css('g', 'grid-template-columns', 'grid-template-rows', 'grid-auto-rows')",
        "[a] 300px [b] 50px [b] 50px [end] | 20px 20px | 20px",
    );
    expect(&mut r, "css('abs', 'top', 'right', 'bottom', 'left')", "8px | 22px | 92px | 148px");
    expect(&mut r, "css('by', 'left', 'right', 'top')", "7px | -7px | 0px");
    expect(&mut r, "css('mid', 'margin', 'padding-left', 'inset-inline-start')", "0px 130px | 40px | auto");
    expect(&mut r, "css('item', 'min-width') + css('mid', 'min-width') + css('no', 'left', 'width')", "auto0px5% | 5%");
    expect(&mut r, "getComputedStyle($('mid'), '::before').content + ('gridArea' in getComputedStyle($('g')))", "nonetrue");
    // As it is after what a script has just changed.
    expect(
        &mut r,
        "$('g').style.gridTemplateColumns = '100px 1fr'; $('mid').style.width = '50%'; css('g', 'grid-template-columns') + css('mid', 'width')",
        "100px 300px200px",
    );
}

/// On a page that has used up its time for layouts of its own.
#[test]
fn new_elements_are_as_large_as_they_say_until_they_are_laid_out() {
    let mut r = page("", "<p id=p>x</p><div id=none style='display:none'></div>");
    crate::natives::with(|st| st.measuring.spend(Duration::from_secs(100_000)));
    r.eval("window.add = (to, css) => { const e = document.createElement('div'); e.style.cssText = css; to.append(e); return e; }")
        .unwrap();
    expect(
        &mut r,
        "var e = add(document.body, 'position: absolute; left: -100px; width: 1px; height: 2px; padding: 3px'); [e.offsetWidth, e.offsetHeight].join()",
        "7,8",
    );
    expect(&mut r, "e.getBoundingClientRect().x", "-100");
    expect(&mut r, "add(document.body, 'height: 2px; width: 2px; display: none').offsetHeight", "0");
    expect(&mut r, "add($('none'), 'height: 2px; width: 2px').offsetHeight", "0");
}

/// How scripts find out that a font has come: the text in a hidden box is narrower then.
#[test]
fn boxes_that_shrink_move_what_was_scrolled_to_their_end() {
    let mut r = page(
        "#box { width: 100px; height: 50px; overflow: scroll } #in { width: 300px; height: 10px }",
        "<div id=box><div id=in></div></div>",
    );
    r.eval("window.got = []; $('box').addEventListener('scroll', () => got.push($('box').scrollLeft)); $('box').scrollLeft = 1000; $('box').scrollLeft").unwrap();
    wait(&mut r, 50);
    r.eval("got.length = 0; $('in').style.width = '250px'").unwrap();
    lay(&mut r);
    wait(&mut r, 100);
    expect(&mut r, "got.join()", "150");
}
