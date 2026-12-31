//! Same-origin frames: documents in one runtime that reach into each other.

use std::time::{Duration, Instant};

use super::*;

const PAGE: &str = "https://example.test/dir/page.html";

fn page(html: &str) -> Runtime {
    let mut rt = Runtime::new(oxide_html::parse(html), Url::parse(PAGE).unwrap(), (800.0, 600.0));
    eval(&mut rt, "window.f = document.getElementById('f')");
    rt
}

fn eval(rt: &mut Runtime, src: &str) -> String {
    rt.eval(src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

/// Runs the timers that are due within a second.
fn settle(rt: &mut Runtime) {
    for _ in 0..5 {
        rt.run_timers(Instant::now() + Duration::from_secs(1));
    }
}

fn node(rt: &Runtime, id: &str) -> NodeId {
    rt.with_document(|d| d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap())
}

fn document(url: &str, html: &str) -> FrameDocument {
    let url = Url::parse(url).unwrap();
    FrameDocument {
        document: oxide_html::parse(html),
        principal: Some(Url::parse(PAGE).unwrap()),
        base: url.clone(),
        scripts: true,
        url,
        media: oxide_css::media::MediaContext { width: 300.0, height: 150.0, ..Default::default() },
        wants: Default::default(),
    }
}

#[test]
fn a_new_iframe_has_a_document_at_once() {
    let mut rt = page("<body><iframe id=f></iframe>");
    let src = "const w = f.contentWindow, d = f.contentDocument;
        d.body.innerHTML = '<p id=p>hi</p>';
        [w.document === d, w === f.contentWindow, d.body !== document.body, w.location.href, d.getElementById('p').textContent,
         document.getElementById('p'), w.parent === window, w.top === window, w.frameElement === f, frames[0] === w, frames.length,
         w.origin, w.Array !== Array, d.defaultView === w, w.window === w].join()";
    assert_eq!(eval(&mut rt, src), "true,true,true,about:blank,hi,,true,true,true,true,1,https://example.test,true,true,true");
    // Its relative URLs are the page's.
    assert_eq!(eval(&mut rt, "const a = f.contentDocument.createElement('a'); a.href = 'x'; a.href"), "https://example.test/dir/x");
}

#[test]
fn every_document_has_its_own_scripts_timers_and_events() {
    let mut rt = page("<body><iframe id=f></iframe>");
    eval(
        &mut rt,
        "window.log = []; window.who = 'page'; const w = f.contentWindow, d = w.document; w.who = 'frame';
         const s = d.createElement('script'); s.textContent = 'who += \"!\"; setTimeout(() => parent.log.push(who), 0); Promise.resolve().then(() => parent.log.push(\"job\"))';
         d.body.append(s);
         new MutationObserver((r) => log.push('mutation ' + r[0].addedNodes[0].nodeName)).observe(d.body, { childList: true });
         d.body.append(d.createElement('b'));
         d.addEventListener('click', (e) => log.push(e.target.nodeName + (e.view === w)));",
    );
    settle(&mut rt);
    eval(&mut rt, "f.contentDocument.body.lastChild.click()");
    assert_eq!(eval(&mut rt, "[...log.slice(0, 2).sort(), ...log.slice(2), who].join()"), "job,mutation B,frame!,Btrue,page");
}

#[test]
fn nodes_move_between_documents() {
    let mut rt = page("<body><iframe id=f></iframe><div id=d><b>x</b></div>");
    let src = "const doc = f.contentDocument, d = document.getElementById('d'), b = d.firstChild; let clicks = 0;
        b.addEventListener('click', () => clicks++); b.mine = 1;
        const same = doc.body.appendChild(d) === d; b.click();
        const there = [same, d.ownerDocument === doc, document.getElementById('d'), doc.getElementById('d') === d, d.firstChild === b, b.mine, clicks];
        const copy = document.importNode(d, true);
        document.body.append(copy, ...doc.body.childNodes);
        [...there, copy.outerHTML, doc.body.innerHTML, d.parentNode === document.body, document.body.contains(b), f.contentDocument.body.contains(b)].join()";
    assert_eq!(eval(&mut rt, src), "true,true,,true,true,1,1,<div id=\"d\"><b>x</b></div>,,true,true,false");
}

#[test]
fn history_functions_work_on_the_window_they_are_used_on() {
    // YouTube changes its address with the `pushState` of a frame's window.
    let mut rt = page("<body><iframe id=f></iframe>");
    eval(&mut rt, "f.contentWindow.history.pushState.call(history, { n: 1 }, '', '/found')");
    assert_eq!(eval(&mut rt, "[location.pathname, history.state.n, f.contentWindow.location.href].join()"), "/found,1,about:blank");
}

#[test]
fn the_window_stays_when_the_frame_navigates() {
    let mut rt = page("<body><iframe id=f src=/next.html></iframe>");
    let f = node(&rt, "f");
    assert_eq!(eval(&mut rt, "window.w = f.contentWindow; w.old = 1; w.location.href"), "about:blank");
    let html = "<title>next</title><script>1</script>";
    let (realm, was_there) = rt.open_frame(0, f, document("https://example.test/next.html", html)).unwrap();
    assert!(!was_there);
    let src = "[w === f.contentWindow, w.old, w.document.title, w.location.pathname, w.parent === window].join()";
    assert_eq!(eval(&mut rt, src), "true,,next,/next.html,true");
    rt.select(realm);
    assert_eq!(eval(&mut rt, "[window === parent.w, frameElement.id, document.title].join()"), "true,f,next");
    rt.select(0);
    // Another origin's document: only what other origins may use is left.
    rt.frame_is_remote(f);
    let src = "const no = (g) => { try { g(); return 'got it'; } catch (e) { return e.name; } };
        w.postMessage('hello', '*');
        [w === f.contentWindow, no(() => w.document), no(() => w.location.href), f.contentDocument, w.old, w.closed, w.window === w].join()";
    assert_eq!(eval(&mut rt, src), "true,SecurityError,SecurityError,,,false,true");
    assert!(rt.take_requests().iter().any(|r| matches!(r, HostRequest::PostMessage { target: MessageTarget::Child(n), .. } if *n == f)));
    // And back.
    rt.open_frame(0, f, document("https://example.test/again.html", "<title>again</title>")).unwrap();
    assert_eq!(eval(&mut rt, "[w === f.contentWindow, w.document.title].join()"), "true,again");
}

#[test]
fn the_browser_takes_over_the_document_scripts_made() {
    let mut rt = page("<body><iframe id=f></iframe>");
    let f = node(&rt, "f");
    eval(&mut rt, "f.contentDocument.body.textContent = 'mine'");
    let (realm, was_there) = rt.open_frame(0, f, document("about:blank", "")).unwrap();
    assert!(was_there);
    rt.select(realm);
    assert!(rt.take_dirty(), "the browser gets to see it");
    assert_eq!(rt.with_document(|d| d.text_content(Document::ROOT)), "mine");
}

#[test]
fn frames_that_are_closed_to_scripts() {
    let mut rt = page(
        "<body><iframe src='https://other.test/'></iframe><iframe sandbox='allow-scripts'></iframe>
         <iframe sandbox srcdoc=x></iframe><iframe src='data:text/html,x'></iframe>",
    );
    let src = "[...document.querySelectorAll('iframe')].map((f) => {
        let r; try { r = f.contentWindow.document; } catch (e) { r = e.name; } return r + String(f.contentDocument); }).join()";
    assert_eq!(eval(&mut rt, src), ["SecurityErrornull"; 4].join(","));
}

#[test]
fn messages_between_windows_say_who_sent_them() {
    let mut rt = page("<body><iframe id=f></iframe>");
    let src = "window.log = []; const w = f.contentWindow;
        w.onmessage = (e) => { log.push([e.data.a, e.origin, e.source === window, e.data instanceof w.Object]); e.source.postMessage('back', '*'); e.ports[0].postMessage('port'); };
        onmessage = (e) => log.push([e.data, e.source === w]);
        const c = new MessageChannel(); c.port1.onmessage = (e) => log.push(e.data);
        w.postMessage({ a: 1 }, 'https://example.test', [c.port2]);
        w.postMessage({ a: 2 }, 'https://other.test');";
    eval(&mut rt, src);
    // The frame's own code answers, so `source` is the frame.
    settle(&mut rt);
    let log = eval(&mut rt, "JSON.stringify(log)");
    assert!(log.contains("[1,\"https://example.test\",true,true]") && log.contains("\"port\"") && log.contains("\"back\""), "{log}");
    assert!(!log.contains("[2"), "{log}");
}

#[test]
fn removed_frames_end() {
    let mut rt = page("<body><iframe id=f></iframe>");
    eval(&mut rt, "window.n = 0; window.w = f.contentWindow; w.setInterval(() => { n++; }, 5); w.F = w.Object; f.remove()");
    rt.sweep_frames();
    settle(&mut rt);
    assert_eq!(
        eval(&mut rt, "[n, f.contentWindow, w.closed, new w.F() instanceof w.F, w.document.body.nodeName].join()"),
        "0,,true,true,BODY"
    );
}

#[test]
fn documents_can_be_written() {
    let mut rt = page("<body><iframe id=f></iframe>");
    let src = "window.log = []; f.onload = () => log.push('load'); const d = f.contentDocument; d.open();
        d.write('<title>t</ti'); d.write('tle><ul id=u><li>one'); d.write(' two<li>three</ul><script>document.F = Object; parent.log.push(document.querySelectorAll(\"li\").length)</scr' + 'ipt><p>end');
        const now = [d.title, d.querySelector('li').textContent, d.F === f.contentWindow.Object, d.readyState, d.body.lastChild.textContent];
        d.write(' more'); d.close(); [...now, d.body.lastChild.textContent].join()";
    assert_eq!(eval(&mut rt, src), "t,one two,true,loading,end,end more");
    settle(&mut rt);
    assert_eq!(eval(&mut rt, "log.join() + f.contentDocument.readyState"), "2,loadcomplete");
}

#[test]
fn a_script_writes_after_itself_while_the_page_loads() {
    let mut rt = page("<body><script id=s></script><i>after</i>");
    let s = node(&rt, "s");
    rt.run_script(Some(s), "document.write('<b>one'); document.write(' two</b><script>window.ran = document.currentScript.parentNode.nodeName</scr' + 'ipt>');", "inline");
    assert_eq!(
        eval(&mut rt, "ran + [...document.body.children].map((e) => e.nodeName + (e.nodeName === 'B' ? e.textContent : '')).join()"),
        "BODYSCRIPT,Bone two,SCRIPT,I"
    );
}

/// Consent scripts climb from `parent` to `parent` until they are at `top`.
#[test]
fn windows_above_a_frame_are_one_object_each() {
    for depth in 1..=3 {
        let mut rt = page("<body>");
        rt.set_framed(depth);
        let src = "let n = 0; for (let w = window; w !== top && n < 9; w = w.parent) n++;
            [n, parent.top === top, top.parent === top, top.top === top, parent === parent.self, parent === top].join()";
        assert_eq!(eval(&mut rt, src), format!("{depth},true,true,true,true,{}", depth == 1));
        eval(&mut rt, "let w = parent; while (w !== top) { w.postMessage(1, '*'); w = w.parent; } top.postMessage(1, '*')");
        let to: Vec<_> = rt
            .take_requests()
            .into_iter()
            .filter_map(|r| if let HostRequest::PostMessage { target, .. } = r { Some(target) } else { None })
            .collect();
        let mut want = vec![MessageTarget::Parent, MessageTarget::Above(2), MessageTarget::Top];
        // (Nothing is between the two, or they are the same.)
        want.drain(1..4 - usize::from(depth));
        assert_eq!(to, want);
    }
}
