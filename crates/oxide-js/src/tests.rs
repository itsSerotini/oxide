use std::time::{Duration, Instant};

use oxide_html::{Document, NodeId};
use url::Url;

use crate::{BodyPart, FetchResponse, HostAnswer, HostRequest, LogLevel, Runtime};

pub(crate) fn rt(html: &str) -> Runtime {
    Runtime::new(oxide_html::parse(html), Url::parse("https://example.test/dir/page.html").unwrap(), (1024.0, 768.0))
}

/// A body without files.
fn bytes(parts: &[BodyPart]) -> Vec<u8> {
    let piece = |p: &BodyPart| match p {
        BodyPart::Bytes(b) => b.clone(),
        BodyPart::File { .. } => panic!("a file"),
    };
    parts.iter().flat_map(piece).collect()
}

fn body_html(r: &Runtime) -> String {
    r.with_document(|d| {
        let b = d.find_element("body").unwrap();
        d.serialize(b, false)
    })
}

fn find(r: &Runtime, id: &str) -> NodeId {
    r.with_document(|d: &Document| {
        d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
    })
}

pub(crate) fn errors(r: &mut Runtime) -> Vec<String> {
    r.take_console().into_iter().filter(|(l, _)| *l == LogLevel::Error).map(|(_, m)| m).collect()
}

#[test]
fn dom_building_and_queries() {
    let mut r = rt("<body><ul id=list><li class=a>one</li></ul></body>");
    r.run_script(
        None,
        r#"
        const ul = document.getElementById('list');
        const li = document.createElement('LI');
        li.textContent = 'two';
        li.classList.add('b', 'c');
        li.classList.remove('c');
        ul.appendChild(li);
        ul.insertBefore(document.createTextNode('!'), ul.firstChild);
        document.querySelector('li.a').setAttribute('data-x', '1');
        document.title = 'Changed';
        window.__count = document.querySelectorAll('li').length;
        "#,
        "test",
    );
    assert_eq!(errors(&mut r), Vec::<String>::new());
    assert!(r.take_dirty());
    assert_eq!(body_html(&r), r#"<ul id="list">!<li class="a" data-x="1">one</li><li class="b">two</li></ul>"#);
    assert_eq!(r.eval("String(__count) + document.title").unwrap(), "2Changed");
    assert_eq!(r.eval("document.querySelector('li') === document.querySelectorAll('li')[0]").unwrap(), "true");
}

#[test]
fn inner_html_style_and_dataset() {
    let mut r = rt("<body><div id=d></div></body>");
    r.run_script(
        None,
        "const d = document.getElementById('d');
         d.innerHTML = '<p>a</p><p>b</p>';
         d.style.backgroundColor = 'red';
         d.dataset.fooBar = 'baz';",
        "t",
    );
    assert_eq!(body_html(&r), r#"<div id="d" style="background-color: red;" data-foo-bar="baz"><p>a</p><p>b</p></div>"#);
    assert_eq!(r.eval("d.children.length + ':' + d.style.backgroundColor + ':' + d.dataset.fooBar").unwrap(), "2:red:baz");
}

#[test]
fn events_bubble_and_inline_handlers_cancel_navigation() {
    let mut r = rt(r#"<body><div id=outer><a id=l href="/next">go</a><a id=n href="/x" onclick="return false">no</a></div></body>"#);
    r.run_script(
        None,
        "window.log = [];
         document.getElementById('outer').addEventListener('click', e => log.push('bubble:' + e.target.id));
         document.addEventListener('click', e => log.push('capture'), true);",
        "t",
    );
    let link = find(&r, "l");
    r.dispatch_click(link);
    assert_eq!(r.eval("log.join(',')").unwrap(), "capture,bubble:l");
    assert_eq!(r.take_requests(), vec![HostRequest::Navigate("https://example.test/next".into())]);
    // An inline handler returning false prevents the default action.
    let no = find(&r, "n");
    r.dispatch_click(no);
    assert!(r.take_requests().is_empty());
}

/// No delay is too much for the clock. (Those of `setTimeout` are 32-bit numbers.)
#[test]
fn timers_take_any_delay() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "window.out = [];
         for (const d of [1e30, Number.MAX_VALUE, Infinity, NaN, -5, 2 ** 32, 'x', undefined]) setTimeout(() => out.push('now'), d);
         setTimeout(() => out.push('late'), 2 ** 31 - 1);
         const iv = setInterval(() => { clearInterval(iv); out.push('again'); }, 1e300);
         AbortSignal.timeout(Number.MAX_SAFE_INTEGER).onabort = () => out.push('aborted');",
        "t",
    );
    r.run_timers(Instant::now() + Duration::from_millis(50));
    r.run_timers(Instant::now() + Duration::from_millis(60));
    assert_eq!(r.eval("out.sort().join()").unwrap(), format!("again{}", ",now".repeat(8)));
    for ms in [f64::MAX, 1e22, 1e16, f64::INFINITY, f64::NAN, -1.0] {
        assert!(Instant::now().checked_add(crate::natives::timer_delay(ms)).is_some(), "{ms}");
    }
}

#[test]
fn timers_run_in_order_and_can_be_cleared() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "window.out = [];
         setTimeout(() => out.push('b'), 20);
         setTimeout(() => out.push('a'), 10);
         const c = setTimeout(() => out.push('never'), 5);
         clearTimeout(c);
         let n = 0; const iv = setInterval(() => { if (++n === 2) clearInterval(iv); out.push('i' + n); }, 1);",
        "t",
    );
    assert!(r.next_deadline().is_some());
    let mut t = Instant::now();
    for _ in 0..5 {
        t += Duration::from_millis(30);
        r.run_timers(t);
    }
    assert_eq!(r.eval("out.join(',')").unwrap(), "i1,a,b,i2");
}

#[test]
fn promises_and_fetch_round_trip() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "Promise.resolve().then(() => document.title = 'micro');
         fetch('/api').then(r => r.json()).then(j => { document.title = j.msg + r_status; });
         var r_status = '';",
        "t",
    );
    assert_eq!(r.eval("document.title").unwrap(), "micro");
    let reqs = r.take_requests();
    let HostRequest::Fetch { id, url, method, .. } = &reqs[0] else { panic!("{reqs:?}") };
    assert_eq!((url.as_str(), method.as_str()), ("https://example.test/api", "GET"));
    r.complete_fetch(*id, Ok(FetchResponse { status: 200, body: br#"{"msg":"hi"}"#.to_vec(), ..Default::default() }));
    assert_eq!(r.eval("document.title").unwrap(), "hi");
}

#[test]
fn scratch_documents_never_touch_the_page() {
    let mut r = rt("<body><main id=m>content</main></body>");
    r.run_script(
        None,
        "const d = document.implementation.createHTMLDocument('');
         d.body.innerHTML = '<form></form><form></form>';
         window.n = d.body.children.length + ':' + d.querySelectorAll('form').length;
         const p = new DOMParser().parseFromString('<p id=x>hi</p>', 'text/html');
         window.t = p.getElementById('x').textContent;",
        "t",
    );
    assert_eq!(errors(&mut r), Vec::<String>::new());
    assert_eq!(r.eval("n + '|' + t").unwrap(), "2:2|hi");
    assert_eq!(body_html(&r), r#"<main id="m">content</main>"#);
}

#[test]
fn errors_are_isolated_per_script() {
    let mut r = rt("<body></body>");
    r.run_script(None, "throw new Error('boom')", "a.js");
    r.run_script(None, "document.title = 'still runs'", "b.js");
    let errs = errors(&mut r);
    assert_eq!(errs.len(), 1);
    assert!(errs[0].contains("boom") && errs[0].contains("a.js"), "{errs:?}");
    assert_eq!(r.eval("document.title").unwrap(), "still runs");
}

#[test]
fn dynamic_scripts_are_requested_once_and_fire_load() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "const s = document.createElement('script');
         s.src = 'lib.js';
         s.onload = () => { document.title = 'loaded ' + window.LIB; };
         document.head.appendChild(s);
         document.body.appendChild(s);",
        "t",
    );
    let reqs = r.take_requests();
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    let HostRequest::LoadScript { node, url } = &reqs[0] else { panic!() };
    assert_eq!(url, "https://example.test/dir/lib.js");
    r.run_loaded_script(*node, Ok("window.LIB = 42".into()), url);
    assert_eq!(r.eval("document.title").unwrap(), "loaded 42");
}

#[test]
fn xml_and_svg_have_documents_of_their_own() {
    let mut r = rt("<body></body>");
    let parse = |text: &str, ty: &str, show: &str| {
        format!("(() => {{ const d = new DOMParser().parseFromString({text:?}, {ty:?}), e = d.documentElement; return String({show}) }})()")
    };
    let sign = "<?xml version='1.0'?><!DOCTYPE svg PUBLIC 'a' 'b'><!-- made by hand --><svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 9 9'><linearGradient id='g'/><path d='M0 0'/><path/></svg>";
    for (show, want) in [
        (
            "[e.tagName, e instanceof SVGElement, d.contentType, d.body, e.getAttribute('viewBox'), e.attributes[1].name]",
            "svg,true,image/svg+xml,,0 0 9 9,viewBox",
        ),
        (
            "[d.querySelectorAll('path').length, d.querySelector('svg') === e, e.firstChild.nextSibling.tagName, e.firstElementChild.tagName]",
            "2,true,path,linearGradient",
        ),
        (
            "(document.body.append(document.importNode(e, true)), document.body.innerHTML)",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 9 9\"><linearGradient id=\"g\"></linearGradient><path d=\"M0 0\"></path><path></path></svg>",
        ),
    ] {
        assert_eq!(r.eval(&parse(sign, "image/svg+xml", show)).unwrap(), want, "{show}");
    }
    let feed = "<rss xmlns:media='urn:m' version='2.0'><item><pubDate>1 &lt; 2 &#65;</pubDate><link>x</link><media:content url='u'/><b><![CDATA[<i>&]]></b></item></rss>";
    for (show, want) in [
        (
            "[e.tagName, d.querySelector('pubDate').textContent, d.querySelector('link').textContent, d.querySelector('b').textContent]",
            "rss,1 < 2 A,x,<i>&",
        ),
        (
            "[...d.getElementsByTagName('media:content')].map((m) => [m.localName, m.prefix, m.namespaceURI, m.getAttribute('url')])",
            "content,media,urn:m,u",
        ),
        ("d.getElementsByTagName('content').length + ' ' + d.getElementsByTagNameNS('*', 'content').length", "0 1"),
        (
            "d.querySelector('pubDate').outerHTML + e.cloneNode(true).querySelector('pubDate').tagName",
            "<pubDate>1 &lt; 2 A</pubDate>pubDate",
        ),
    ] {
        assert_eq!(r.eval(&parse(feed, "text/xml", show)).unwrap(), want, "{show}");
    }
    for wrong in [
        "",
        "x",
        "<a>",
        "<a></b>",
        "<a b></a>",
        "<a b=c/>",
        "<a>&nbsp;</a>",
        "<a/><b/>",
        "<x:a/>",
        "<a b='1' b='2'/>",
        "<a>&</a>",
        "<!-- <a/>",
    ] {
        assert_eq!(r.eval(&parse(wrong, "application/xml", "d.getElementsByTagName('parsererror').length")).unwrap(), "1", "{wrong}");
    }
    assert_eq!(r.eval(&parse("<p>a", "text/html", "[d.contentType, d.body.innerHTML]")).unwrap(), "text/html,<p>a</p>");
    assert_eq!(r.eval("try { new DOMParser().parseFromString('', 'text/plain') } catch (e) { e.name }").unwrap(), "TypeError");
}

#[test]
fn functions_of_the_browser_do_not_show_how_they_are_made() {
    let mut r = rt("");
    let native = "/^function \\w*\\(\\) \\{ \\[native code\\] \\}$/";
    for f in ["setTimeout", "fetch", "document.querySelector", "HTMLElement", "Function.prototype.toString", "Array.prototype.map"] {
        assert_eq!(r.eval(&format!("{native}.test(Function.prototype.toString.call({f}))")).unwrap(), "true", "{f}");
    }
    assert_eq!(r.eval("(function own(a) { return a })+''").unwrap(), "function own(a) { return a }");
    assert_eq!(r.eval("try { Function.prototype.toString.call({}) } catch (e) { e.name }").unwrap(), "TypeError");
}

#[test]
fn scripts_told_to_run_in_their_order() {
    let mut r = rt("<body><script async src=own.js></script></body>");
    r.start_async_scripts();
    r.start_async_scripts();
    r.run_script(
        None,
        "window.ran = ''; window.asyncs = [];
         for (const n of ['a', 'b', 'c']) {
           const s = document.createElement('script');
           asyncs.push(s.async);
           s.src = n;
           if (n !== 'c') s.async = false;
           asyncs.push(s.async);
           document.body.appendChild(s);
         }",
        "t",
    );
    assert_eq!(r.eval("asyncs.join()").unwrap(), "true,false,true,false,true,true");
    let asked: Vec<_> = r
        .take_requests()
        .into_iter()
        .filter_map(|q| if let HostRequest::LoadScript { node, url } = q { Some((node, url)) } else { None })
        .collect();
    assert_eq!(asked.len(), 4);
    for i in [2, 3, 1, 0] {
        assert!(r.scripts_pending());
        let name = asked[i].1.rsplit('/').next().unwrap();
        r.run_loaded_script(asked[i].0, Ok(format!("ran += '{name} '").into()), &asked[i].1);
    }
    assert_eq!(r.eval("ran").unwrap(), "c a b own.js ");
    assert!(!r.scripts_pending());
}

#[test]
fn lifecycle_events_and_location() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "window.seen = [];
         document.addEventListener('DOMContentLoaded', () => seen.push(document.readyState));
         window.addEventListener('load', () => seen.push('load'));
         window.onload = () => seen.push('onload');",
        "t",
    );
    r.lifecycle("interactive");
    r.lifecycle("complete");
    assert_eq!(r.eval("seen.join(',')").unwrap(), "interactive,load,onload");
    assert_eq!(r.eval("location.hostname + location.pathname").unwrap(), "example.test/dir/page.html");
    r.eval("history.pushState({}, '', '/other?q=1')").unwrap();
    assert_eq!(r.url().as_str(), "https://example.test/other?q=1");
    r.eval("location.href = 'https://elsewhere.test/'").unwrap();
    assert_eq!(r.take_requests().last(), Some(&HostRequest::Navigate("https://elsewhere.test/".into())));
}

#[test]
fn history_entries_of_the_page() {
    use crate::HistoryChange::{At, Go, Push, Replace};
    let url = |u: &str| format!("https://example.test/dir/{u}");
    let changes = |r: &mut Runtime| {
        let of = |q| if let HostRequest::History(c) = q { Some(c) } else { None };
        r.take_requests().into_iter().filter_map(of).collect::<Vec<_>>()
    };
    let mut r = rt("<body><a id=l href='#b'>b</a><p id=b>b</p></body>");
    r.lifecycle("complete");
    r.run_script(
        None,
        "window.seen = [];
         addEventListener('popstate', (e) => seen.push('pop ' + JSON.stringify(e.state) + location.hash));
         addEventListener('hashchange', (e) => seen.push('hash ' + e.oldURL.split('#')[1] + ' ' + e.newURL.split('#')[1]));
         history.pushState({ a: 1 }, '', 'one'); history.replaceState({ a: 2 }, '', 'two');",
        "t",
    );
    let made = changes(&mut r);
    assert!(
        matches!(&made[..], [Push { url: a, entry: 1, state: Some(_) }, Replace { url: b, entry: 1, state: Some(_) }] if *a == url("one") && *b == url("two")),
        "{made:?}"
    );
    assert_eq!(r.eval("[history.length, history.state.a, location.pathname, seen.length].join()").unwrap(), "2,2,/dir/two,0");
    // A link to a place in the page is an entry too, and says so.
    let link = find(&r, "l");
    r.click(link);
    settle(&mut r);
    assert_eq!(changes(&mut r), [Push { url: url("two#b"), entry: 2, state: None }]);
    assert_eq!(r.eval("seen.splice(0).join()").unwrap(), "pop null#b,hash undefined b");
    // Back by script to its own entries, then past them.
    r.eval("history.back()").unwrap();
    settle(&mut r);
    assert_eq!(changes(&mut r), [At(1)]);
    assert_eq!(r.eval("seen.splice(0).join()").unwrap(), "pop {\"a\":2},hash b undefined");
    r.eval("history.go(-2)").unwrap();
    settle(&mut r);
    assert_eq!(changes(&mut r), [Go(-2)]);
    // Back by the user; a new entry then takes the place of those after.
    r.traverse_history(0);
    assert_eq!(r.eval("seen.splice(0).join() + location.pathname").unwrap(), "pop null/dir/page.html");
    r.eval("location.hash = 'c'").unwrap();
    assert_eq!(changes(&mut r), [Push { url: url("page.html#c"), entry: 3, state: None }]);
    assert_eq!(
        r.eval("history.length + (() => { try { history.pushState(null, '', 'https://other.test/') } catch (e) { return e.name } })()")
            .unwrap(),
        "2SecurityError"
    );
}

/// A new tab that the page has no hold on.
fn tab(url: String) -> HostRequest {
    HostRequest::OpenTab(crate::OpenTab { url, target: String::new(), window: 0, post: None })
}

#[test]
fn addresses_that_navigate() {
    let mut r = rt("<body><a id=n href=/new target=_blank>n</a></body>");
    r.eval("location.href = '/early'").unwrap();
    r.lifecycle("complete");
    r.eval("location = '/a'; document.location = '/b'; location.search = '?q'; location.replace('/c'); open('/d'); document.getElementById('n').click()").unwrap();
    let at = |p: &str| format!("https://example.test{p}");
    assert_eq!(
        r.take_requests(),
        [
            HostRequest::Replace(at("/early")),
            HostRequest::Navigate(at("/a")),
            HostRequest::Navigate(at("/b")),
            HostRequest::Navigate(at("/dir/page.html?q")),
            HostRequest::Replace(at("/c")),
            tab(at("/d")),
            tab(at("/new")),
        ]
    );
}

/// Runs the timers that are due within a second.
fn settle(r: &mut Runtime) {
    for _ in 0..4 {
        r.run_timers(Instant::now() + Duration::from_secs(1));
    }
}

fn key(k: &str) -> crate::KeyInput {
    let printable = k.chars().count() == 1;
    crate::KeyInput { key: k.into(), code: String::new(), text: printable.then(|| k.to_string()), ..Default::default() }
}

fn type_text(r: &mut Runtime, s: &str) {
    for c in s.chars() {
        let k = key(&c.to_string());
        r.key_down(&k);
        r.key_up(&k);
    }
}

#[test]
fn typing_edits_the_focused_field_and_fires_events() {
    let mut r = rt("<body><input id=q value=ab maxlength=6><input id=other></body>");
    r.run_script(
        None,
        "window.log = [];
         const q = document.getElementById('q');
         for (const t of ['focus', 'blur', 'input', 'change', 'keydown'])
           q.addEventListener(t, (e) => log.push(t + (e.data ? ':' + e.data : '')));",
        "t",
    );
    let q = find(&r, "q");
    r.dispatch_click(q);
    assert_eq!(r.form_state().focus, Some(q));
    assert_eq!(r.form_state().caret, 2, "focus puts the caret at the end");
    type_text(&mut r, "cd");
    r.key_down(&key("ArrowLeft"));
    r.key_down(&key("Backspace"));
    type_text(&mut r, "XYZW"); // maxlength 6 drops the W
    assert_eq!(r.eval("document.getElementById('q').value").unwrap(), "abXYZd");
    assert_eq!(r.form_state().caret, 5);
    // Tab moves focus; leaving an edited field fires change.
    r.key_down(&crate::KeyInput { key: "Tab".into(), ..Default::default() });
    assert_eq!(r.form_state().focus, Some(find(&r, "other")));
    assert!(r.element_state().focus_visible, "keyboard focus is visible");
    let log = r.eval("log.join(',')").unwrap();
    assert!(log.starts_with("focus,keydown,input:c,keydown,input:d,keydown,keydown,input,"), "{log}");
    assert!(log.ends_with("keydown,change,blur"), "{log}");
    assert_eq!(r.eval("document.activeElement.id").unwrap(), "other");
    assert_eq!(errors(&mut r), Vec::<String>::new());
}

#[test]
fn cancelled_keydown_inserts_nothing() {
    let mut r = rt("<body><input id=q></body>");
    r.run_script(None, "document.getElementById('q').onkeydown = (e) => e.key !== 'x';", "t");
    let q = find(&r, "q");
    r.dispatch_click(q);
    type_text(&mut r, "axb");
    assert_eq!(r.eval("document.getElementById('q').value").unwrap(), "ab");
}

#[test]
fn checkboxes_radios_and_labels() {
    let mut r = rt("<body><input type=checkbox id=c><label id=l for=c>check</label>
         <input type=radio name=g id=r1 checked><input type=radio name=g id=r2>
         <input type=checkbox id=locked onclick='return false'></body>");
    r.dispatch_click(find(&r, "c"));
    assert_eq!(r.eval("document.getElementById('c').checked").unwrap(), "true");
    r.dispatch_click(find(&r, "l"));
    assert_eq!(r.eval("document.getElementById('c').checked").unwrap(), "false", "a label click toggles its control");
    r.dispatch_click(find(&r, "r2"));
    assert_eq!(r.eval("['r1', 'r2'].map((i) => document.getElementById(i).checked).join()").unwrap(), "false,true");
    r.dispatch_click(find(&r, "locked"));
    assert_eq!(r.eval("document.getElementById('locked').checked").unwrap(), "false", "a cancelled click reverts the toggle");
}

#[test]
fn dialogs_open_close_and_keep_the_focus() {
    let mut r = rt(
        "<body><button id=b>open</button><dialog id=d><form method=dialog><input id=i><button id=ok value=yes>OK</button></form></dialog><dialog id=e>x</dialog></body>",
    );
    r.run_script(
        None,
        "window.log = []; const $ = (i) => document.getElementById(i);
         for (const id of ['d', 'e']) for (const t of ['beforetoggle', 'toggle', 'cancel', 'close'])
           $(id).addEventListener(t, (e) => log.push(id + ':' + t + (e.newState ? '>' + e.newState : '')));
         $('b').focus(); $('d').showModal(); log.push(document.activeElement.id + $('d').open + $('d').matches(':modal') + $('e').matches(':modal'));
         try { $('d').show(); } catch (e) { log.push(e.name); }",
        "t",
    );
    let (d, i, ok) = (find(&r, "d"), find(&r, "i"), find(&r, "ok"));
    assert_eq!(r.element_state().modals[0], Some(d));
    r.key_down(&key("Tab"));
    assert_eq!(r.form_state().focus, Some(ok));
    r.key_down(&key("Tab"));
    assert_eq!(r.form_state().focus, Some(i), "Tab stays in the dialog");
    r.dispatch_click(ok);
    settle(&mut r);
    assert_eq!(r.element_state().modals[0], None);
    assert_eq!(
        r.eval("log.splice(0).join() + ' ' + document.activeElement.id + $('d').returnValue + $('d').open").unwrap(),
        "d:beforetoggle>open,itruetruefalse,InvalidStateError,d:beforetoggle>closed,d:toggle>open,d:toggle>closed,d:close byesfalse"
    );
    // Escape asks the one in front; the page can refuse.
    r.run_script(
        None,
        "$('d').showModal(); $('e').showModal(); $('e').addEventListener('cancel', (e) => e.preventDefault(), { once: true });",
        "t",
    );
    r.key_down(&key("Escape"));
    assert_eq!(r.eval("[$('d').open, $('e').open].join()").unwrap(), "true,true");
    r.key_down(&key("Escape"));
    assert_eq!(r.eval("[$('d').open, $('e').open].join()").unwrap(), "true,false");
}

#[test]
fn forms_submit_with_get_and_post() {
    let mut r = rt("<body><form id=f action=/search><input name=q id=q><input type=checkbox name=x value=1 checked>
         <select name=s><option value=a>A<option value=b selected>B</select><button id=go name=btn value=go>Go</button></form>
         <form id=p method=post action=/login><input name=user id=u><input type=password name=pw value='a&b c'></form>
         <form id=m method=post enctype=multipart/form-data action=/up><input name=note value=hi></form></body>");
    let q = find(&r, "q");
    r.dispatch_click(q);
    type_text(&mut r, "rust lang");
    r.key_down(&key("Enter"));
    assert_eq!(r.take_requests(), vec![HostRequest::Navigate("https://example.test/search?q=rust+lang&x=1&s=b&btn=go".into())]);
    // Vue sets `action` as a property (Wikipedia's search box).
    r.run_script(
        None,
        "const f = document.getElementById('f'); f.action = '/w/index.php'; f.submit(); f.target = '_blank'; f.submit()",
        "t",
    );
    assert_eq!(
        r.take_requests(),
        [
            HostRequest::Navigate("https://example.test/w/index.php?q=rust+lang&x=1&s=b".into()),
            tab("https://example.test/w/index.php?q=rust+lang&x=1&s=b".into())
        ]
    );
    assert_eq!(
        r.eval("[document.getElementById('f').action, document.createElement('form').action === location.href].join()").unwrap(),
        "https://example.test/w/index.php,true"
    );
    // POST forms submit a urlencoded body.
    let u = find(&r, "u");
    r.dispatch_click(u);
    type_text(&mut r, "me");
    r.key_down(&key("Enter"));
    assert_eq!(
        r.take_requests(),
        vec![HostRequest::Submit {
            url: "https://example.test/login".into(),
            content_type: "application/x-www-form-urlencoded".into(),
            body: vec![BodyPart::Bytes(b"user=me&pw=a%26b+c".to_vec())],
        }]
    );
    // multipart/form-data with a generated boundary.
    r.run_script(None, "document.getElementById('m').submit()", "t");
    let reqs = r.take_requests();
    let HostRequest::Submit { content_type, body, .. } = &reqs[0] else { panic!("{reqs:?}") };
    let boundary = content_type.strip_prefix("multipart/form-data; boundary=").expect("multipart type");
    let body = String::from_utf8(bytes(body)).unwrap();
    assert_eq!(body, format!("--{boundary}\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhi\r\n--{boundary}--\r\n"));
}

#[test]
fn hover_and_active_state_with_events() {
    let mut r = rt("<body><div id=outer><a id=a href=#x>link</a></div><p id=p>text</p></body>");
    r.run_script(
        None,
        "window.log = [];
         for (const id of ['outer', 'a', 'p'])
           for (const t of ['mouseover', 'mouseout', 'mouseenter', 'mouseleave'])
             document.getElementById(id).addEventListener(t, (e) => { if (e.currentTarget === e.target || !e.bubbles) log.push(id + ':' + t); });",
        "t",
    );
    let a = find(&r, "a");
    r.pointer_move(Some(a));
    assert_eq!(r.element_state().hover, Some(a));
    assert_eq!(r.eval("document.querySelector('#outer:hover') !== null").unwrap(), "true");
    r.pointer_move(Some(find(&r, "p")));
    assert_eq!(
        r.eval("log.join(',')").unwrap(),
        "a:mouseover,outer:mouseenter,a:mouseenter,a:mouseout,a:mouseleave,outer:mouseleave,p:mouseover,p:mouseenter"
    );
    r.pointer_down(Some(a), 0);
    assert_eq!(r.element_state().active, Some(a));
    assert_eq!(r.form_state().focus, Some(a), "links are focusable");
    r.pointer_up(Some(a), 0);
    assert_eq!(r.element_state().active, None);
    assert!(r.take_interaction_dirty());
}

#[test]
fn fetch_sends_bodies_headers_and_modes() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "const fd = new FormData(); fd.append('a', '1');
         fetch('/api', { method: 'post', body: JSON.stringify({ x: 1 }), headers: { 'Content-Type': 'application/json', 'X-Token': 't' } });
         fetch('https://cdn.other.test/p', { method: 'POST', body: new URLSearchParams({ q: 'a b' }), credentials: 'include', mode: 'cors' });
         fetch('/bin', { method: 'PUT', body: new Uint8Array([0, 255, 128]) });
         const c = new AbortController(); fetch('/slow', { signal: c.signal }).catch((e) => { window.aborted = e.name; }); c.abort();",
        "t",
    );
    let reqs = r.take_requests();
    let fetches: Vec<_> = reqs
        .iter()
        .filter_map(|q| match q {
            HostRequest::Fetch { url, method, body, headers, mode, credentials, .. } => {
                Some((url.clone(), method.clone(), body.clone(), headers.clone(), mode.clone(), credentials.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(fetches[0].1, "POST");
    assert_eq!(fetches[0].2.as_deref().map(bytes).as_deref(), Some(&br#"{"x":1}"#[..]));
    assert!(fetches[0].3.contains(&("content-type".into(), "application/json".into())));
    assert!(fetches[0].3.contains(&("x-token".into(), "t".into())));
    assert_eq!(fetches[1].2.as_deref().map(bytes).as_deref(), Some(&b"q=a+b"[..]));
    assert!(fetches[1].3.contains(&("content-type".into(), "application/x-www-form-urlencoded;charset=UTF-8".into())));
    assert_eq!((fetches[1].4.as_str(), fetches[1].5.as_str()), ("cors", "include"));
    assert_eq!(fetches[2].2.as_deref().map(bytes).as_deref(), Some(&[0u8, 255, 128][..]), "binary bodies are byte-exact");
    assert_eq!(r.eval("window.aborted").unwrap(), "AbortError");
}

struct TestJar(std::sync::Mutex<Vec<String>>);

impl crate::CookieStore for TestJar {
    fn get(&self, _: &Url) -> String {
        self.0.lock().unwrap().join("; ")
    }
    fn set(&self, _: &Url, v: &str) {
        self.0.lock().unwrap().push(v.split(';').next().unwrap().to_string());
    }
}

#[test]
fn document_cookie_uses_the_host_jar() {
    let mut r = rt("<body></body>");
    assert_eq!(r.eval("document.cookie").unwrap(), "", "no jar: empty");
    r.set_cookie_store(std::sync::Arc::new(TestJar(std::sync::Mutex::new(vec!["a=1".into()]))));
    r.run_script(None, "document.cookie = 'b=2; path=/; max-age=60';", "t");
    assert_eq!(r.eval("document.cookie").unwrap(), "a=1; b=2");
}

#[test]
fn mutation_observers_receive_records() {
    let mut r = rt("<body><div id=root><p id=p class=a>text</p></div></body>");
    r.run_script(
        None,
        "window.log = [];
         const mo = new MutationObserver((recs) => { for (const m of recs) log.push(m.type + ':' + (m.attributeName || '') + ':' + (m.oldValue ?? '') + ':' + m.addedNodes.length + '/' + m.removedNodes.length); });
         mo.observe(document.getElementById('root'), { childList: true, subtree: true, attributes: true, attributeOldValue: true, characterData: true });
         const p = document.getElementById('p');
         p.className = 'b';
         p.appendChild(document.createElement('span'));
         p.firstChild.data = 'changed';
         p.remove();
         window.sync = log.length;",
        "t",
    );
    assert_eq!(r.eval("sync").unwrap(), "0", "delivery is asynchronous");
    assert_eq!(r.eval("log.join(' ')").unwrap(), "attributes:class:a:0/0 childList:::1/0 characterData:::0/0 childList:::0/1");
    // Disconnected observers get nothing.
    r.run_script(None, "mo.disconnect(); document.body.appendChild(document.createElement('i'));", "t");
    assert_eq!(r.eval("log.length").unwrap(), "4");
}

#[test]
fn encoding_traversal_messaging_and_constructors() {
    let mut r = rt("<body><div id=a><p>x</p><!--c--><span>y</span></div></body>");
    r.run_script(
        None,
        "const bytes = new TextEncoder().encode('é€😀');
         window.enc = Array.from(bytes).join(',');
         window.dec = new TextDecoder().decode(bytes) + '|' + new TextDecoder().decode(new Uint8Array([0xff, 0x41]));
         const w = document.createTreeWalker(document.getElementById('a'), NodeFilter.SHOW_ELEMENT);
         const seen = []; while (w.nextNode()) seen.push(w.currentNode.tagName);
         window.walk = seen.join(',');
         const it = document.createNodeIterator(document.getElementById('a'), NodeFilter.SHOW_COMMENT);
         window.iter = it.nextNode().data;
         const ch = new MessageChannel();
         ch.port2.onmessage = (e) => { window.msg = e.data.n; };
         ch.port1.postMessage({ n: 42 });
         const img = new Image(10, 20);
         window.imgOut = img.tagName + img.getAttribute('width');
         window.blob = new Blob(['ab', new Uint8Array([99])]).size;",
        "t",
    );
    assert_eq!(r.eval("enc").unwrap(), "195,169,226,130,172,240,159,152,128");
    assert_eq!(r.eval("dec").unwrap(), "é€😀|\u{fffd}A");
    assert_eq!(r.eval("walk").unwrap(), "P,SPAN");
    assert_eq!(r.eval("iter").unwrap(), "c");
    assert_eq!(r.eval("imgOut").unwrap(), "IMG10");
    assert_eq!(r.eval("blob").unwrap(), "3");
    // MessageChannel delivers on a later task.
    r.run_timers(Instant::now() + Duration::from_millis(10));
    assert_eq!(r.eval("msg").unwrap(), "42");
    assert_eq!(errors(&mut r), Vec::<String>::new());
}

#[test]
fn runaway_loops_are_stopped_and_later_scripts_still_run() {
    let mut r = rt("<body><p id=p>before</p></body>");
    r.set_script_budget(std::time::Duration::from_millis(200));
    // `try` can't swallow the limit: the loop must end.
    r.run_script(None, "try { let i = 0; while (true) { i++; } } catch (e) { document.title = 'caught'; }", "loop.js");
    let errs = errors(&mut r);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("loop.js"), "{}", errs[0]);
    // Normal loops below the limit, and the next script, are unaffected.
    r.run_script(None, "let s = 0; for (let i = 0; i < 5000; i++) s += i; document.getElementById('p').textContent = String(s);", "ok.js");
    assert!(errors(&mut r).is_empty());
    assert!(body_html(&r).contains("12497500"), "{}", body_html(&r));
}

#[test]
fn geometry_comes_from_the_browsers_layout() {
    let mut r = rt("<body><div id=a>a</div><div id=far>far</div><span id=none></span></body>");
    let (a, far) = (find(&r, "a"), find(&r, "far"));
    // Before any layout, observers count everything as visible, and measuring makes one.
    r.run_script(
        None,
        "window.seen = []; new IntersectionObserver((es) => es.forEach(e => seen.push(e.target.id + ':' + e.isIntersecting))).observe(document.getElementById('far'));
         document.title = String(document.getElementById('a').getBoundingClientRect().width);",
        "t.js",
    );
    r.run_timers(Instant::now() + Duration::from_millis(5));
    assert_eq!(r.with_document(|d| d.title()), Some("1008".into()));

    r.set_layout([(a, [8.0, 10.0, 300.0, 20.0]), (far, [8.0, 2000.0, 300.0, 20.0])], (1024.0, 3000.0));
    r.run_script(
        None,
        "const a = document.getElementById('a'); const b = a.getBoundingClientRect();
         document.title = [b.x, b.y, b.width, b.height, a.offsetWidth, a.offsetTop, document.getElementById('none').offsetHeight,
           document.documentElement.scrollHeight, seen.join()].join(' ');",
        "t.js",
    );
    assert_eq!(r.with_document(|d| d.title()), Some("8 10 300 20 300 10 0 3000 far:true,far:false".into()));

    // Scrolling moves client rects and fires `scroll`; the far element comes into view.
    r.run_script(None, "window.scrolls = 0; addEventListener('scroll', () => scrolls++);", "t.js");
    r.set_scroll(0.0, 1500.0);
    r.run_script(
        None,
        "document.title = [document.getElementById('a').getBoundingClientRect().top, scrollY, scrolls, seen.join()].join(' ');",
        "t.js",
    );
    assert_eq!(r.with_document(|d| d.title()), Some("-1490 1500 1 far:true,far:false,far:true".into()));

    // scrollTo / scrollIntoView ask the browser to scroll.
    r.run_script(None, "document.getElementById('far').scrollIntoView()", "t.js");
    let scroll = r.take_requests().into_iter().find_map(|q| match q {
        HostRequest::Scroll { x, y, .. } => Some((x, y)),
        _ => None,
    });
    assert_eq!(scroll, Some((0.0, 2000.0)));
}

#[test]
fn smooth_scrolling_moves_as_the_browser_says() {
    let mut r = rt("<body><p style='height:3000px'>x</body>");
    r.set_layout(std::iter::empty(), (1024.0, 3000.0));
    let asked = |r: &mut Runtime| {
        let of = |q| if let HostRequest::Scroll { y, smooth, .. } = q { Some((y, smooth)) } else { None };
        r.take_requests().into_iter().filter_map(of).collect::<Vec<_>>()
    };
    r.eval("scrollTo({ top: 500, behavior: 'smooth' })").unwrap();
    assert_eq!((asked(&mut r), r.eval("scrollY").unwrap()), (vec![(500.0, true)], "0".into()));
    r.set_scroll(0.0, 120.0);
    assert_eq!(r.eval("scrollY").unwrap(), "120");
    r.eval("document.documentElement.style.scrollBehavior = 'smooth'; scrollBy(0, 100)").unwrap();
    assert_eq!(asked(&mut r), [(220.0, true)]);
    r.eval("scrollTo({ top: 10, behavior: 'instant' })").unwrap();
    assert_eq!((asked(&mut r), r.eval("scrollY").unwrap()), (vec![(10.0, false)], "10".into()));
    assert_eq!(r.eval("try { scrollTo({ top: 1, behavior: 'x' }) } catch (e) { e.name }").unwrap(), "TypeError");
}

#[test]
fn a_state_outlives_its_document() {
    use crate::HistoryChange::Push;
    let mut r = rt("<body>x</body>");
    r.eval("history.pushState({ a: [1, new Date(5)], m: new Map([[1, 2]]) }, '', 'one'); history.pushState(null, '', 'two')").unwrap();
    let states: Vec<_> = r
        .take_requests()
        .into_iter()
        .filter_map(|q| if let HostRequest::History(Push { state, .. }) = q { Some(state) } else { None })
        .collect();
    assert_eq!(states[1], None);
    let mut r = rt("<body>x</body>");
    r.set_history_state(states[0].as_deref().unwrap());
    let got = "[history.state.a[0], history.state.a[1].getTime(), history.state.m.get(1), history.state === history.state].join()";
    assert_eq!(r.eval(got).unwrap(), "1,5,2,true");
    r.set_history_state("{nonsense");
    assert_eq!(r.eval("typeof history.state").unwrap(), "object");
}

// ---------------------------------------------------------------------------------------
// ES modules

fn module_requests(r: &mut Runtime) -> Vec<String> {
    let mut urls: Vec<String> =
        r.take_requests().into_iter().filter_map(|q| if let HostRequest::LoadModule { url } = q { Some(url) } else { None }).collect();
    urls.sort();
    urls
}

#[test]
fn modules_a_page_made_itself_are_there_at_once() {
    let mut r = rt("<body></body>");
    r.eval(
        "window.log = []; const url = (s) => URL.createObjectURL(new Blob([s], { type: 'text/javascript' }));
        const a = url('export const a = 1'), b = url(`import { a } from '${a}'; export default a + 1`);
        import(b).then((m) => log.push(m.default), (e) => log.push(e));
        import('blob:https://example.com/nothing').catch((e) => log.push(e.name));
        const s = document.createElement('script'); s.type = 'module'; s.src = url('log.push(3)'); document.body.append(s); 0",
    )
    .unwrap();
    assert!(module_requests(&mut r).is_empty());
    assert_eq!(r.eval("log.sort().join()").unwrap(), "2,3,TypeError");
}

#[test]
fn module_graph_loads_in_rounds_and_runs_in_order() {
    let mut r = rt("<body><script type=module id=m></script></body>");
    let m = find(&r, "m");
    r.eval("window.log = []").unwrap();
    r.run_module(
        Some(m),
        None,
        Ok("import { a } from './a.js'; import b from '/lib/b.js'; log.push('main:' + a + b + ':' + import.meta.url);".into()),
    );
    // Inline module scripts resolve against the document; siblings are requested together.
    assert_eq!(module_requests(&mut r), ["https://example.test/dir/a.js", "https://example.test/lib/b.js"]);
    assert!(r.modules_pending());
    // A later parser-inserted module waits for the first, even when it's ready sooner.
    r.run_module(None, Some("https://example.test/dir/c.js"), Ok("log.push('c')".into()));
    assert_eq!(r.eval("log.join()").unwrap(), "");

    r.module_loaded("https://example.test/lib/b.js", Ok("export default 'B'; log.push('b:' + import.meta.url);".into()));
    r.module_loaded("https://example.test/dir/a.js", Ok("export { a } from './deep/d.js'; log.push('a');".into()));
    // The next level is discovered only now.
    assert_eq!(module_requests(&mut r), ["https://example.test/dir/deep/d.js"]);
    assert_eq!(r.eval("log.join()").unwrap(), "");
    r.module_loaded("https://example.test/dir/deep/d.js", Ok("export const a = 'A';".into()));
    assert_eq!(errors(&mut r), Vec::<String>::new());
    assert!(!r.modules_pending());
    assert_eq!(r.eval("log.join()").unwrap(), "a,b:https://example.test/lib/b.js,main:AB:https://example.test/dir/page.html,c");
}

#[test]
fn modules_are_singletons_and_share_state() {
    let mut r = rt("<body></body>");
    r.eval("window.runs = 0").unwrap();
    r.run_module(None, Some("https://example.test/x.js"), Ok("import { n } from './shared.js'; window.x = n;".into()));
    r.run_module(None, Some("https://example.test/y.js"), Ok("import { n, bump } from './shared.js'; bump(); window.y = n;".into()));
    // One request for the shared module, though two graphs import it.
    assert_eq!(module_requests(&mut r), ["https://example.test/shared.js"]);
    r.module_loaded("https://example.test/shared.js", Ok("runs++; export let n = 1; export function bump() { n++; }".into()));
    assert_eq!(r.eval("[runs, x, y].join()").unwrap(), "1,1,2");
}

#[test]
fn module_errors_are_reported() {
    let mut r = rt("<body></body>");
    r.run_module(None, None, Ok("import 'lodash';".into()));
    assert!(errors(&mut r).iter().any(|e| e.contains("Failed to resolve module specifier \"lodash\"")));
    r.run_module(None, None, Ok("import './missing.js';".into()));
    r.module_loaded("https://example.test/dir/missing.js", Err("HTTP 404".into()));
    assert!(errors(&mut r).iter().any(|e| e.contains("HTTP 404")));
    r.run_module(None, None, Ok("export const = 1;".into()));
    assert_eq!(errors(&mut r).len(), 1, "syntax errors are reported");
    r.run_module(None, None, Ok("throw new Error('boom')".into()));
    assert!(errors(&mut r).iter().any(|e| e.contains("boom")));
    // Nothing is left waiting after failures.
    assert!(!r.modules_pending());
}

#[test]
fn import_maps_resolve_bare_specifiers() {
    let mut r =
        rt(r#"<body><script type=importmap>{"imports": {"vue": "/vendor/vue.js", "lib/": "https://cdn.test/lib/"}}</script></body>"#);
    r.run_module(None, None, Ok("import vue from 'vue'; import u from 'lib/util/x.js'; window.got = vue + u;".into()));
    assert_eq!(module_requests(&mut r), ["https://cdn.test/lib/util/x.js", "https://example.test/vendor/vue.js"]);
    r.module_loaded("https://example.test/vendor/vue.js", Ok("export default 'V'".into()));
    r.module_loaded("https://cdn.test/lib/util/x.js", Ok("export default 'U'".into()));
    assert_eq!(r.eval("got").unwrap(), "VU");
}

#[test]
fn dynamic_imports_dont_hold_the_page_up() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "import('./dyn.js').then(m => { window.got = m.v; }); import('./nope.js').catch(e => { window.err = String(e); });
         window.went = 'on';",
        "t",
    );
    assert_eq!(module_requests(&mut r), ["https://example.test/dir/dyn.js", "https://example.test/dir/nope.js"]);
    r.module_loaded("https://example.test/dir/dyn.js", Ok("import { k } from './k.js'; export const v = 'dyn' + k;".into()));
    assert_eq!(r.eval("went + typeof got").unwrap(), "onundefined");
    assert_eq!(module_requests(&mut r), ["https://example.test/dir/k.js"]);
    r.module_loaded("https://example.test/dir/k.js", Ok("export const k = 'K';".into()));
    r.module_loaded("https://example.test/dir/nope.js", Err("HTTP 404".into()));
    assert_eq!(r.eval("got").unwrap(), "dynK");
    assert!(r.eval("err").unwrap().contains("HTTP 404"));
    assert!(!r.modules_pending());
    // Already loaded modules start at once, and errors of a module reach the promise.
    r.run_script(
        None,
        "import('./dyn.js').then(m => { window.again = m.v; }); import('./bad.js').catch(e => { window.bad = e.message; });",
        "t",
    );
    assert_eq!(r.eval("again").unwrap(), "dynK");
    r.module_loaded("https://example.test/dir/bad.js", Ok("throw new Error('at start')".into()));
    assert_eq!(r.eval("bad").unwrap(), "at start");
    assert_eq!(errors(&mut r), Vec::<String>::new());
}

#[test]
fn inserted_scripts_run() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "window.log = [];
         const a = document.createElement('script'); a.textContent = 'log.push(1)'; document.body.appendChild(a);
         const m = document.createElement('script'); m.type = 'module'; m.textContent = 'log.push(2)'; document.body.appendChild(m);
         const x = document.createElement('script'); x.type = 'module'; x.src = 'ext.js'; x.onload = () => log.push('loaded'); document.body.appendChild(x);
         const n = document.createElement('script'); n.noModule = true; n.setAttribute('nomodule', ''); n.textContent = 'log.push(3)'; document.body.appendChild(n);
         document.body.insertAdjacentHTML('beforeend', '<script>log.push(4)</script>');
         const d = document.createElement('div'); d.innerHTML = '<script>log.push(5)</script>'; document.body.appendChild(d);",
        "t",
    );
    assert_eq!(module_requests(&mut r), ["https://example.test/dir/ext.js"]);
    r.module_loaded("https://example.test/dir/ext.js", Ok("log.push('ext')".into()));
    assert_eq!(errors(&mut r), Vec::<String>::new());
    assert_eq!(r.eval("log.join()").unwrap(), "1,2,ext,loaded");
}

// ---------------------------------------------------------------------------------------
// Custom elements and Shadow DOM

#[test]
fn custom_elements_upgrade_and_get_their_callbacks() {
    let mut r = rt("<body><x-greet id=early name=a></x-greet></body>");
    r.run_script(
        None,
        r#"
        window.log = [];
        class Greet extends HTMLElement {
          static get observedAttributes() { return ['name']; }
          constructor() { super(); this.made = true; log.push('ctor'); }
          connectedCallback() { log.push('connected:' + this.getAttribute('name')); }
          disconnectedCallback() { log.push('disconnected'); }
          attributeChangedCallback(n, o, v) { log.push(`attr:${n}:${o}:${v}`); }
          hello() { return 'hi ' + this.getAttribute('name'); }
        }
        customElements.whenDefined('x-greet').then((c) => log.push('defined:' + (c === Greet)));
        customElements.define('x-greet', Greet);
        const early = document.getElementById('early');
        log.push('upgraded:' + (early instanceof Greet) + ':' + early.hello());
        early.setAttribute('name', 'b');
        early.setAttribute('other', 'x');
        const made = document.createElement('x-greet');
        log.push('created:' + made.made + ':' + made.isConnected);
        document.body.appendChild(made);
        made.remove();
        const viaNew = new Greet();
        log.push('new:' + viaNew.localName);
        document.body.innerHTML += '<x-greet name=c></x-greet>';
        "#,
        "t",
    );
    assert_eq!(errors(&mut r), Vec::<String>::new());
    assert_eq!(
        r.eval("log.join(' ')").unwrap(),
        // `innerHTML +=` re-creates the early element too (as in browsers).
        "ctor attr:name:null:a connected:a upgraded:true:hi a attr:name:a:b ctor created:true:false connected:null disconnected ctor new:x-greet \
         disconnected ctor attr:name:null:b connected:b ctor attr:name:null:c connected:c defined:true"
    );
    assert!(r.eval("customElements.get('x-greet') === Greet && customElements.get('x-nope') === undefined").is_ok());
    assert!(
        r.eval("try { customElements.define('nodash', class extends HTMLElement {}); 'no' } catch (e) { e.name }").unwrap()
            == "SyntaxError"
    );
}

#[test]
fn shadow_roots_are_encapsulated_and_slots_assign_light_children() {
    let mut r = rt("<body><div id=host><span slot=title id=t>Title</span><i id=rest>rest</i></div></body>");
    r.run_script(
        None,
        r#"
        const host = document.getElementById('host');
        const root = host.attachShadow({ mode: 'open' });
        root.innerHTML = '<h1><slot name=title></slot></h1><p id=inner>inside</p><slot></slot>';
        window.res = [
          root instanceof ShadowRoot, root.host === host, host.shadowRoot === root,
          document.getElementById('inner') === null, document.querySelectorAll('p').length,
          root.getElementById('inner').textContent, root.querySelector('p').getRootNode() === root,
          root.querySelector('slot[name=title]').assignedNodes().map((n) => n.id).join(),
          root.querySelector('slot:not([name])').assignedElements().map((n) => n.id).join(),
          document.getElementById('t').assignedSlot.name,
          root.querySelector('p').isConnected,
        ].join();
        let failed = false;
        try { host.attachShadow({ mode: 'open' }); } catch (e) { failed = e.name; }
        window.again = failed;
        const closed = document.createElement('div').attachShadow({ mode: 'closed' });
        window.closedHidden = closed.host.shadowRoot === null;
        "#,
        "t",
    );
    assert_eq!(errors(&mut r), Vec::<String>::new());
    assert_eq!(r.eval("res").unwrap(), "true,true,true,true,0,inside,true,t,rest,title,true");
    assert_eq!(r.eval("again").unwrap(), "NotSupportedError");
    assert_eq!(r.eval("closedHidden").unwrap(), "true");
}

#[test]
fn events_from_shadow_trees_are_retargeted_to_the_host() {
    let mut r = rt("<body><div id=host></div></body>");
    r.run_script(
        None,
        r#"
        window.seen = [];
        const host = document.getElementById('host');
        const root = host.attachShadow({ mode: 'open' });
        root.innerHTML = '<button id=b>go</button>';
        const b = root.getElementById('b');
        b.addEventListener('click', (e) => seen.push('button:' + e.target.id));
        root.addEventListener('click', (e) => seen.push('root:' + e.target.id));
        document.addEventListener('click', (e) => seen.push('doc:' + e.target.id + ':' + e.composedPath().length));
        b.dispatchEvent(new Event('ping', { bubbles: true }));
        document.addEventListener('ping', () => seen.push('leaked'));
        b.dispatchEvent(new Event('ping', { bubbles: true }));
        "#,
        "t",
    );
    // A trusted click from the browser on the button inside the shadow tree.
    let button = r.with_document(|d| {
        d.descendants(Document::ROOT)
            .chain((0..d.len() as u32).map(NodeId))
            .find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some("b")))
            .unwrap()
    });
    r.dispatch_click(button);
    assert_eq!(errors(&mut r), Vec::<String>::new());
    // Uncomposed events stay inside; composed ones reach the document as the host.
    assert_eq!(r.eval("seen.join(' ')").unwrap(), "button:b root:b doc:host:7");
}

#[test]
fn textareas_edit_and_move_by_line() {
    let mut r = rt("<body><textarea id=t>first line\nab\nthird</textarea></body>");
    let t = find(&r, "t");
    r.dispatch_click(t);
    let caret = |r: &Runtime| r.form_state().caret;
    assert_eq!(caret(&r), 19, "focus puts the caret at the end");
    r.key_down(&key("Home"));
    assert_eq!(caret(&r), 14, "Home: start of the last line");
    r.key_down(&key("ArrowRight"));
    r.key_down(&key("ArrowRight"));
    r.key_down(&key("ArrowRight"));
    r.key_down(&key("ArrowUp"));
    assert_eq!(caret(&r), 13, "up: same column, clamped to the shorter line");
    r.key_down(&key("ArrowUp"));
    assert_eq!(caret(&r), 2);
    r.key_down(&key("End"));
    assert_eq!(caret(&r), 10);
    r.key_down(&key("Enter"));
    type_text(&mut r, "new");
    assert_eq!(r.eval("document.getElementById('t').value").unwrap(), "first line\nnew\nab\nthird");
    r.key_down(&key("ArrowDown"));
    assert_eq!(caret(&r), 17, "down: same column of the next line, clamped");
}

#[test]
fn field_selections_edit_copy_and_cut() {
    let mut r = rt("<body><input id=q value='hello world'><input id=pw type=password value=secret></body>");
    r.run_script(None, "window.log = []; document.addEventListener('copy', (e) => log.push('copy')); document.addEventListener('cut', (e) => log.push('cut'));", "t");
    let q = find(&r, "q");
    r.dispatch_click(q);
    // A click at char 6, then a drag (or Shift+click) to char 11 selects "world".
    r.set_caret(q, 6, false);
    r.set_caret(q, 11, true);
    assert_eq!(r.eval("const q = document.getElementById('q'); q.selectionStart + ',' + q.selectionEnd").unwrap(), "6,11");
    let ctrl =
        |k: &str| crate::KeyInput { key: k.into(), mods: crate::Modifiers { ctrl: true, ..Default::default() }, ..Default::default() };
    let shift =
        |k: &str| crate::KeyInput { key: k.into(), mods: crate::Modifiers { shift: true, ..Default::default() }, ..Default::default() };
    r.key_down(&ctrl("c"));
    assert!(r.take_requests().contains(&HostRequest::Copy("world".into())));
    // Typing replaces the selection.
    type_text(&mut r, "there");
    assert_eq!(r.eval("q.value").unwrap(), "hello there");
    // Shift+Left selects backwards; Backspace deletes the selection.
    for _ in 0..5 {
        r.key_down(&shift("ArrowLeft"));
    }
    assert_eq!(r.eval("q.selectionStart + ',' + q.selectionEnd").unwrap(), "6,11");
    r.key_down(&key("Backspace"));
    assert_eq!(r.eval("q.value").unwrap(), "hello ");
    // Ctrl+A then cut: everything goes to the clipboard and the field empties.
    r.key_down(&ctrl("a"));
    r.key_down(&ctrl("x"));
    assert!(r.take_requests().contains(&HostRequest::Copy("hello ".into())));
    assert_eq!(r.eval("q.value").unwrap(), "");
    // A listener can replace what's copied.
    r.eval("q.value = 'abc'; q.setSelectionRange(0, 2); q.addEventListener('copy', (e) => { e.clipboardData.setData('text/plain', 'custom'); e.preventDefault(); });").unwrap();
    r.key_down(&ctrl("c"));
    assert!(r.take_requests().contains(&HostRequest::Copy("custom".into())));
    // Without Shift, Left collapses the selection to its start.
    r.eval("q.setSelectionRange(1, 3)").unwrap();
    r.key_down(&key("ArrowLeft"));
    assert_eq!(r.eval("q.selectionStart + ',' + q.selectionEnd").unwrap(), "1,1");
    // Password fields never copy.
    let pw = find(&r, "pw");
    r.dispatch_click(pw);
    r.key_down(&ctrl("a"));
    r.key_down(&ctrl("c"));
    assert!(!r.take_requests().iter().any(|q| matches!(q, HostRequest::Copy(_))));
    assert_eq!(r.eval("log.join()").unwrap(), "copy,cut,copy");
}

#[test]
fn paste_fires_an_event_then_inserts() {
    let mut r = rt("<body><input id=q value=ab><textarea id=t></textarea></body>");
    r.run_script(
        None,
        "window.log = [];
         document.addEventListener('paste', (e) => log.push('paste:' + e.clipboardData.getData('text')));
         document.addEventListener('input', (e) => log.push(e.inputType));",
        "t",
    );
    let q = find(&r, "q");
    r.dispatch_click(q);
    r.set_caret(q, 1, false);
    r.paste("x\r\ny");
    assert_eq!(r.eval("document.getElementById('q').value").unwrap(), "axyb", "single-line fields drop line breaks");
    let t = find(&r, "t");
    r.dispatch_click(t);
    r.paste("one\r\ntwo");
    assert_eq!(r.eval("document.getElementById('t').value").unwrap(), "one\ntwo");
    r.eval("document.getElementById('t').addEventListener('paste', (e) => e.preventDefault())").unwrap();
    r.paste("blocked");
    assert_eq!(r.eval("document.getElementById('t').value").unwrap(), "one\ntwo", "a cancelled paste inserts nothing");
    assert_eq!(r.eval("log.join()").unwrap(), "paste:x\r\ny,insertFromPaste,paste:one\r\ntwo,insertFromPaste,paste:blocked");
}

#[test]
fn selects_change_by_popup_choice_and_arrow_keys() {
    let mut r = rt("<body><select id=s><option>a<option disabled>b<option value=cv>c</select></body>");
    r.run_script(
        None,
        "window.log = []; const s = document.getElementById('s'); s.addEventListener('change', () => log.push(s.value));",
        "t",
    );
    let s = find(&r, "s");
    assert_eq!(r.eval("s.selectedIndex").unwrap(), "0", "the first option is shown when none is selected");
    r.select_option(s, 2);
    r.select_option(s, 2); // no change, no event
    r.select_option(s, 1); // disabled: ignored
    assert_eq!(r.eval("s.value + ':' + s.selectedIndex").unwrap(), "cv:2");
    r.dispatch_click(s);
    r.key_down(&key("ArrowUp"));
    assert_eq!(r.eval("s.selectedIndex").unwrap(), "0", "Up skips the disabled option");
    r.take_requests();
    r.key_down(&key(" "));
    assert_eq!(r.take_requests(), vec![HostRequest::OpenPicker(s)], "Space asks the browser for the popup");
    assert_eq!(r.eval("log.join()").unwrap(), "cv,a");
}

#[test]
fn keys_scroll_the_page_unless_a_field_or_the_page_takes_them() {
    let mut r = rt("<body><input id=q><a id=l href=#x>link</a></body>");
    r.set_layout(std::iter::empty(), (1024.0, 2000.0));
    let scrolls = |r: &mut Runtime| -> Vec<f32> {
        r.take_requests().into_iter().filter_map(|q| if let HostRequest::Scroll { y, .. } = q { Some(y) } else { None }).collect()
    };
    r.key_down(&key("ArrowDown"));
    assert_eq!(scrolls(&mut r), [40.0]);
    r.key_down(&key("PageDown"));
    assert_eq!(scrolls(&mut r), [40.0 + 768.0 * 0.875]);
    r.key_down(&key("End"));
    assert_eq!(scrolls(&mut r), [2000.0 - 768.0], "clamped to the end of the page");
    r.key_down(&key("ArrowDown"));
    assert!(scrolls(&mut r).is_empty(), "already at the end");
    r.key_down(&crate::KeyInput {
        key: " ".into(),
        text: Some(" ".into()),
        mods: crate::Modifiers { shift: true, ..Default::default() },
        ..Default::default()
    });
    assert_eq!(scrolls(&mut r), [2000.0 - 768.0 - 768.0 * 0.875], "Shift+Space goes back a screen");
    // A focused link still lets Space scroll; a text field takes the keys.
    r.dispatch_click(find(&r, "l"));
    r.take_requests();
    r.key_down(&key("Home"));
    assert_eq!(scrolls(&mut r), [0.0]);
    r.dispatch_click(find(&r, "q"));
    r.key_down(&key("End"));
    assert!(scrolls(&mut r).is_empty(), "End moves the caret in a field");
    // A page that cancels the key keeps it.
    r.eval("document.getElementById('q').blur(); addEventListener('keydown', (e) => e.preventDefault())").unwrap();
    r.key_down(&key("End"));
    assert!(scrolls(&mut r).is_empty());
}

#[test]
fn ime_compositions_show_then_commit() {
    let mut r = rt("<body><input id=q value=ab></body>");
    r.run_script(
        None,
        "window.log = []; for (const t of ['compositionstart', 'compositionupdate', 'compositionend', 'input'])
           document.addEventListener(t, (e) => log.push(t + ':' + (e.data ?? '')));",
        "t",
    );
    let q = find(&r, "q");
    r.dispatch_click(q);
    r.set_caret(q, 1, false);
    r.set_composition(Some("ni".into()));
    r.set_composition(Some("你".into()));
    assert_eq!(r.form_state().preedit.as_deref(), Some("你"));
    assert_eq!(r.eval("document.getElementById('q').value").unwrap(), "ab", "composing doesn't change the value");
    r.commit_text("你");
    assert_eq!(r.form_state().preedit, None);
    assert_eq!(r.eval("document.getElementById('q').value").unwrap(), "a你b");
    // A composition cancelled without committing leaves the value alone.
    r.set_composition(Some("x".into()));
    r.set_composition(None);
    assert_eq!(r.eval("document.getElementById('q').value").unwrap(), "a你b");
    assert_eq!(
        r.eval("log.join()").unwrap(),
        "compositionstart:,compositionupdate:ni,compositionupdate:你,compositionend:你,input:你,compositionstart:,compositionupdate:x,compositionend:"
    );
}

#[test]
fn fetch_and_xhr_bodies_are_byte_exact() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "window.out = {};
         fetch('/bin').then((res) => res.arrayBuffer()).then((b) => { const a = new Uint8Array(b); out.bin = a.length + ':' + a[0] + ',' + a[128] + ',' + a[255]; });
         fetch('/text').then((res) => res.text()).then((t) => { out.text = t; });
         const x = new XMLHttpRequest(); x.responseType = 'arraybuffer'; x.open('GET', '/bin');
         x.onload = () => { out.xhr = new Uint8Array(x.response)[200]; }; x.send();
         fetch('/bin').then((res) => res.blob()).then((b) => { out.blob = b.size; });",
        "t",
    );
    let bin: Vec<u8> = (0..=255).collect();
    for q in r.take_requests() {
        let HostRequest::Fetch { id, url, .. } = q else { continue };
        let body = if url.ends_with("/text") { "héllo ✓".as_bytes().to_vec() } else { bin.clone() };
        r.complete_fetch(id, Ok(FetchResponse { status: 200, body, ..Default::default() }));
    }
    assert_eq!(r.eval("[out.bin, out.text, out.xhr, out.blob].join('|')").unwrap(), "256:0,128,255|héllo ✓|200|256");
    assert_eq!(r.eval("new TextDecoder().decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x61, 0xFF]))").unwrap(), "a\u{FFFD}");
}

#[test]
fn local_storage_is_synchronous_and_reports_writes() {
    let mut r = rt("<body></body>");
    r.set_local_storage(vec![("theme".into(), "dark".into())], true);
    r.run_script(
        None,
        "window.log = [];
         addEventListener('storage', (e) => log.push(`${e.key}:${e.oldValue}>${e.newValue}@${e.url}:${e.storageArea === localStorage}`));
         log.push(localStorage.getItem('theme'), localStorage.theme, localStorage.length);
         localStorage.setItem('a', 1);
         localStorage.b = 'two';
         delete localStorage.theme;
         log.push(Object.keys(localStorage).join('+'), localStorage.key(1), 'a' in localStorage, localStorage.missing);
         try { localStorage.setItem('huge', 'x'.repeat(6 * 1024 * 1024)); } catch (e) { log.push(e.name); }
         sessionStorage.setItem('s', 'only here');
         log.push(localStorage.getItem('s'), sessionStorage.getItem('s'));",
        "t",
    );
    assert_eq!(errors(&mut r), Vec::<String>::new());
    let writes: Vec<HostRequest> = r.take_requests().into_iter().filter(|q| matches!(q, HostRequest::Storage { .. })).collect();
    assert_eq!(
        writes,
        vec![
            HostRequest::Storage { key: Some("a".into()), value: Some("1".into()) },
            HostRequest::Storage { key: Some("b".into()), value: Some("two".into()) },
            HostRequest::Storage { key: Some("theme".into()), value: None },
        ]
    );
    r.storage_changed(Some("a".into()), Some("1".into()), Some("9".into()), "https://example.test/other");
    assert_eq!(r.eval("localStorage.a").unwrap(), "9");
    assert_eq!(
        r.eval("log.join('|')").unwrap(),
        "dark|dark|1|a+b|b|true||QuotaExceededError||only here|a:1>9@https://example.test/other:true"
    );
}

#[test]
fn websockets_open_exchange_and_close() {
    let mut r = rt("<body></body>");
    r.run_script(
        None,
        "window.log = [];
         const ws = new WebSocket('wss://chat.test/room', ['v2', 'v1']);
         try { ws.send('early'); } catch (e) { log.push(e.name); }
         ws.binaryType = 'arraybuffer';
         ws.onopen = () => { log.push('open:' + ws.protocol + ':' + ws.readyState); ws.send('hi'); ws.send(new Uint8Array([1, 2, 3])); };
         ws.addEventListener('message', (e) => log.push(typeof e.data === 'string' ? 'text:' + e.data : 'bin:' + new Uint8Array(e.data).join('-')));
         ws.onclose = (e) => log.push(`close:${e.code}:${e.reason}:${e.wasClean}:${ws.readyState}`);
         for (const bad of ['ftp://x.test/', 'wss://x.test/#frag']) { try { new WebSocket(bad); } catch (e) { log.push(e.name); } }
         try { ws.close(1001); } catch (e) { log.push(e.name); }",
        "t",
    );
    let reqs = r.take_requests();
    assert!(reqs.contains(&HostRequest::WsOpen { id: 1, url: "wss://chat.test/room".into(), protocols: vec!["v2".into(), "v1".into()] }));
    r.answer(HostAnswer::WsOpened { id: 1, protocol: "v1".into(), extensions: String::new() });
    let sent: Vec<HostRequest> = r.take_requests().into_iter().filter(|q| matches!(q, HostRequest::WsSend { .. })).collect();
    assert_eq!(
        sent,
        vec![
            HostRequest::WsSend { id: 1, data: crate::WsData::Text("hi".into()) },
            HostRequest::WsSend { id: 1, data: crate::WsData::Binary(vec![1, 2, 3]) },
        ]
    );
    r.answer(HostAnswer::WsMessage { id: 1, data: crate::WsData::Text("hello".into()) });
    r.answer(HostAnswer::WsMessage { id: 1, data: crate::WsData::Binary(vec![9, 8]) });
    r.eval("ws.close(4000, 'bye')").unwrap();
    assert!(r.take_requests().contains(&HostRequest::WsClose { id: 1, code: Some(4000), reason: "bye".into() }));
    r.answer(HostAnswer::WsClosed { id: 1, code: 4000, reason: "bye".into(), clean: true, error: false });
    assert_eq!(errors(&mut r), Vec::<String>::new());
    assert_eq!(
        r.eval("log.join('|')").unwrap(),
        "InvalidStateError|SyntaxError|SyntaxError|InvalidAccessError|open:v1:1|text:hello|bin:9-8|close:4000:bye:true:3"
    );
}

#[test]
fn canvas_2d_draws_and_reads_back() {
    let mut r = rt("<body><canvas id=c width=40 height=20></canvas><canvas id=d></canvas></body>");
    r.run_script(
        None,
        "const c = document.getElementById('c'), x = c.getContext('2d');
         const px = (cx, cy) => Array.from(x.getImageData(cx, cy, 1, 1).data).join(',');
         window.out = [];
         x.fillStyle = 'rgb(255, 0, 0)'; x.fillRect(0, 0, 10, 10);
         out.push(px(5, 5), px(15, 5));
         x.save(); x.translate(10, 0); x.scale(2, 1); x.fillStyle = '#00f'; x.fillRect(0, 0, 5, 5); x.restore();
         out.push(px(19, 2), px(21, 2));
         x.save(); x.beginPath(); x.rect(30, 0, 10, 10); x.clip();
         x.fillStyle = 'lime'; x.fillRect(25, 0, 15, 20);
         out.push(px(27, 5), px(35, 5), px(35, 15));
         const g = x.createLinearGradient(0, 0, 10, 0); g.addColorStop(0, 'black'); g.addColorStop(1, 'white');
         x.restore(); x.fillStyle = g;
         x.beginPath(); x.arc(5, 15, 4, 0, Math.PI * 2); x.fill();
         out.push(px(5, 15) !== '0,0,0,0');
         const img = x.createImageData(1, 1); img.data.set([1, 2, 3, 255]); x.putImageData(img, 39, 19);
         out.push(px(39, 19));
         out.push(x.measureText('hello').width > 10, c.toDataURL().startsWith('data:image/png;base64,'));
         x.font = 'bold 16px sans-serif'; x.fillStyle = '#000'; x.textBaseline = 'top'; x.fillText('W', 12, 2);
         const d = document.getElementById('d');
         out.push(d.width + 'x' + d.height);
         d.getContext('2d').drawImage(c, 0, 0);
         out.push(Array.from(d.getContext('2d').getImageData(5, 5, 1, 1).data).join(','));
         c.width = 8;
         out.push(c.width, px(5, 5));",
        "t",
    );
    assert_eq!(errors(&mut r), Vec::<String>::new());
    assert_eq!(
        r.eval("out.join('|')").unwrap(),
        "255,0,0,255|0,0,0,0|0,0,255,255|0,0,0,0|0,0,0,0|0,255,0,255|0,0,0,0|true|1,2,3,255|true|true|300x150|255,0,0,255|8|0,0,0,0"
    );
    let frames = r.take_canvas_frames();
    assert_eq!(frames.len(), 2, "both canvases changed");
    let (_, w, h, px) = frames.iter().find(|f| f.1 == 8).unwrap();
    assert_eq!((*w, *h, px.len()), (8, 20, 8 * 20 * 4), "resizing cleared it to the new size");
}

#[test]
fn date_and_time_fields_take_typing() {
    let mut r = rt("<body><input id=t type=time max=18:00><input id=d type=date value=2026-02-30></body>");
    r.eval("t.focus(); window.seen = []; t.oninput = () => seen.push(t.value || t.validity.badInput)").unwrap();
    for c in "19:30".chars() {
        r.insert_text(&c.to_string());
    }
    assert_eq!(r.eval("seen.join() + t.validity.rangeOverflow + '|' + d.value").unwrap(), "true,true,true,true,19:30true|");
    r.eval("t.value = 'soon'").unwrap();
    assert_eq!(r.eval("t.value + t.validity.badInput").unwrap(), "false");
}

#[test]
fn a_checkbox_in_a_link_doesnt_follow_it() {
    let mut r = rt("<body><a href='#there'><input id=c type=checkbox><b id=b>x</b></a></body>");
    r.eval("c.click()").unwrap();
    assert_eq!(r.eval("c.checked + location.hash").unwrap(), "true");
    r.eval("b.click()").unwrap();
    assert_eq!(r.eval("location.hash").unwrap(), "#there");
}

#[test]
fn elements_are_globals_by_id_and_name() {
    let mut r = rt("<body><img name=pic><p id=one></p></body>");
    assert_eq!(r.eval("[typeof two, pic.tagName, one.tagName].join()").unwrap(), "undefined,IMG,P");
    r.eval("one.id = 'two'").unwrap();
    assert_eq!(r.eval("[typeof one, two.tagName].join()").unwrap(), "undefined,P");
    r.eval("document.body.insertAdjacentHTML('beforeend', '<b id=three></b>')").unwrap();
    assert_eq!(r.eval("three.tagName").unwrap(), "B");
    r.eval("three.remove()").unwrap();
    assert_eq!(r.eval("typeof three").unwrap(), "undefined");
}
