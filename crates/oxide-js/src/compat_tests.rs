//! Reductions of what real sites (Google, YouTube) need from the platform: each test
//! is a small, spec-shaped check of an API a site's scripts were seen to use.

use url::Url;

use crate::{LogLevel, Runtime};

fn rt(html: &str) -> Runtime {
    Runtime::new(oxide_html::parse(html), Url::parse("https://example.test/dir/page.html").unwrap(), (1024.0, 768.0))
}

fn find_id(r: &Runtime, id: &str) -> oxide_html::NodeId {
    r.with_document(|d| {
        d.descendants(oxide_html::Document::ROOT).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
    })
}

fn errors(r: &mut Runtime) -> Vec<String> {
    r.take_console().into_iter().filter(|(l, _)| *l == LogLevel::Error).map(|(_, m)| m).collect()
}

/// Runs `src` and expects no uncaught errors.
fn run(r: &mut Runtime, src: &str) {
    r.run_script(None, src, "test");
    assert_eq!(errors(r), Vec::<String>::new());
}

#[test]
fn performance_timing_and_entries() {
    // YouTube's first inline script reads `performance.timing.responseStart`.
    let mut r = rt("<body></body>");
    run(&mut r, "window.t0 = performance.timing.navigationStart; window.rs = performance.timing.responseStart;");
    assert_eq!(r.eval("t0 > 1.6e12 && rs >= t0 && performance.timeOrigin === t0").unwrap(), "true");
    assert_eq!(r.eval("performance.timing.domInteractive").unwrap(), "0");
    assert_eq!(r.eval("performance.navigation instanceof PerformanceNavigation && PerformanceNavigation.TYPE_BACK_FORWARD").unwrap(), "2");
    r.lifecycle("interactive");
    r.lifecycle("complete");
    assert_eq!(
        r.eval("performance.timing.domInteractive >= t0 && performance.timing.loadEventEnd >= performance.timing.loadEventStart").unwrap(),
        "true"
    );
    assert_eq!(r.eval("performance.getEntriesByType('navigation')[0].type + ':' + performance.navigation.type").unwrap(), "navigate:0");
    run(&mut r, "performance.mark('a'); performance.mark('b'); window.m = performance.measure('ab', 'a', 'b');");
    assert_eq!(r.eval("m.entryType + ':' + (m.duration >= 0) + ':' + performance.getEntriesByName('a').length").unwrap(), "measure:true:1");
    run(&mut r, "performance.clearMarks(); window.left = performance.getEntriesByType('mark').length;");
    assert_eq!(
        r.eval("left + ':' + (performance instanceof Performance) + ':' + (performance instanceof EventTarget)").unwrap(),
        "0:true:true"
    );
    assert_eq!(r.eval("PerformanceObserver.supportedEntryTypes.includes('mark')").unwrap(), "true");
}

/// Facebook and Instagram put a `setTimeout` of their own in its place that is made of messages.
#[test]
fn pages_may_replace_timers() {
    let mut r = rt("<body></body>");
    run(
        &mut r,
        "window.ran = []; const own = [], c = new MessageChannel(); c.port1.onmessage = () => own.shift()();
         window.setTimeout = (f) => { own.push(f); c.port2.postMessage(0); return 1; };
         window.clearTimeout = window.requestAnimationFrame = () => { throw new Error('not for the browser'); };
         setTimeout(() => ran.push('timer')); const d = new MessageChannel(); d.port1.onmessage = () => ran.push('port'); d.port2.postMessage(1);",
    );
    for i in 1..9 {
        r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(20 * i));
    }
    assert_eq!(r.eval("ran.join()").unwrap(), "timer,port");
}

#[test]
fn element_interfaces_follow_the_platform() {
    // ShadyDOM (forced on by YouTube) patches every interface's prototype, including
    // CDATASection and ProcessingInstruction, and reads descriptors from them.
    let mut r = rt("<body><div id=d></div><input id=i><a id=a href='/x?q=1#h'>a</a><svg id=s><path id=\"p\"/></svg></body>");
    run(&mut r, "for (const id of ['d', 'i', 'a', 's', 'p']) window[id] = document.getElementById(id);");
    let checks = [
        (
            "[Text, Comment, CDATASection, ProcessingInstruction, DocumentType].every((C) => typeof C === 'function' && C.prototype instanceof Node)",
            "true",
        ),
        ("CDATASection.prototype instanceof Text && ProcessingInstruction.prototype instanceof CharacterData", "true"),
        ("d instanceof HTMLDivElement && d instanceof HTMLElement && d instanceof Element && d.constructor === HTMLDivElement", "true"),
        ("Object.prototype.toString.call(d)", "[object HTMLDivElement]"),
        ("'value' in d || 'href' in d || 'checked' in d", "false"),
        (
            "['async', 'defer', 'tabIndex', 'name', 'type', 'title'].filter((k) => Object.getOwnPropertyDescriptor(Element.prototype, k)).join()",
            "",
        ),
        ("i instanceof HTMLInputElement && 'value' in i && i.type", "text"),
        ("Object.getOwnPropertyDescriptor(Node.prototype, 'firstChild').get !== undefined", "true"),
        (
            "!!Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML') && !Object.getOwnPropertyDescriptor(Element.prototype, 'style')",
            "true",
        ),
        ("!!Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'style')", "true"),
        ("a.pathname + a.search + a.hash + ':' + a.hostname", "/x?q=1#h:example.test"),
        ("s instanceof SVGSVGElement && p instanceof SVGPathElement && p instanceof SVGElement && !(p instanceof HTMLElement)", "true"),
        ("p.tagName + ':' + p.namespaceURI", "path:http://www.w3.org/2000/svg"),
        ("document.createElementNS('http://www.w3.org/2000/svg', 'linearGradient').tagName", "linearGradient"),
        (
            "document.createElement('x-foo').constructor === HTMLElement && document.createElement('blink') instanceof HTMLUnknownElement",
            "true",
        ),
        ("document.createElement('img') instanceof HTMLImageElement && new Image() instanceof HTMLImageElement", "true"),
        ("Node.ELEMENT_NODE === d.ELEMENT_NODE && Node.DOCUMENT_POSITION_CONTAINED_BY", "16"),
        ("typeof HTMLElement === 'function' && Object.getPrototypeOf(HTMLElement) === Element", "true"),
        ("document.createElement('script').async + ':' + document.createElement('button').type", "true:submit"),
        ("document.createDocumentFragment() instanceof Element", "false"),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
    assert_eq!(errors(&mut r), Vec::<String>::new());
}

#[test]
fn template_contents_and_fragment_clones() {
    // Polymer stamps templates with `importNode(template.content, true)`.
    let mut r = rt("<body><template id=t><p class=x>hi</p><x-el></x-el></template><div id=out></div></body>");
    run(
        &mut r,
        "window.upgraded = 0;
         customElements.define('x-el', class extends HTMLElement { constructor() { super(); upgraded++; } });
         const t = document.getElementById('t');
         window.frag = t.content;
         window.copy = document.importNode(t.content, true);
         document.getElementById('out').appendChild(copy);",
    );
    let checks = [
        ("frag instanceof DocumentFragment && frag.nodeType", "11"),
        ("t.childNodes.length + ':' + frag.childNodes.length", "0:2"),
        ("copy.childNodes.length", "0"),
        ("document.getElementById('out').innerHTML", "<p class=\"x\">hi</p><x-el></x-el>"),
        // Only the stamped copy was upgraded: template contents are inert.
        ("upgraded", "1"),
        ("t.innerHTML", "<p class=\"x\">hi</p><x-el></x-el>"),
        ("(() => { const c = t.cloneNode(true); return c.content.childNodes.length + ':' + (c.content !== t.content); })()", "2:true"),
        (
            "(() => { const f = document.createDocumentFragment(); f.append('a', document.createElement('b')); const g = f.cloneNode(true); document.body.append(g); return g.nodeType + ':' + document.body.lastChild.nodeName; })()",
            "11:B",
        ),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
    assert_eq!(errors(&mut r), Vec::<String>::new());
}

#[test]
fn character_data_and_parent_node_members() {
    let mut r = rt("<body><p id=p>hello</p></body>");
    run(
        &mut r,
        "window.p = document.getElementById('p'); const t = p.firstChild; t.appendData('!'); t.insertData(0, '>'); window.rest = t.splitText(3);
         window.f = document.createDocumentFragment(); f.append(document.createElement('i'), 'x');",
    );
    let checks = [
        ("p.childNodes.length + ':' + p.firstChild.data + '|' + rest.data", "2:>he|llo!"),
        ("f.children.length + ':' + f.firstElementChild.tagName + ':' + f.querySelector('i').nodeName", "1:I:I"),
        ("document.children.length + ':' + document.firstElementChild.tagName", "1:HTML"),
        ("rest.previousElementSibling === null && rest.substringData(1, 2)", "lo"),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
}

#[test]
fn the_global_object_is_a_window() {
    let mut r = rt("<body></body>");
    run(&mut r, "window.seen = 0; addEventListener('x', () => seen++); dispatchEvent(new Event('x'));");
    assert_eq!(r.eval("window instanceof Window && window instanceof EventTarget && seen === 1").unwrap(), "true");
    assert_eq!(
        r.eval("Object.prototype.toString.call(window) + ':' + (Object.getPrototypeOf(window) === Window.prototype)").unwrap(),
        "[object Window]:true"
    );
}

#[test]
fn ranges_and_selection() {
    // YouTube's bundle names `Range` in type metadata; editors use ranges for real.
    let mut r = rt("<body><p id=p>one <b>two</b> three</p></body>");
    run(
        &mut r,
        "window.p = document.getElementById('p');
         window.rg = document.createRange();
         rg.setStart(p.firstChild, 2); rg.setEnd(p.lastChild, 3);
         window.text = rg.toString();
         window.copy = rg.cloneContents();
         window.common = rg.commonAncestorContainer === p;",
    );
    let checks = [
        (
            "[p.firstChild.compareDocumentPosition(p.lastChild), p.lastChild.compareDocumentPosition(p.firstChild), p.compareDocumentPosition(p.firstChild), p.firstChild.compareDocumentPosition(p), p.compareDocumentPosition(document.createElement('a')) & 1].join()",
            "4,2,20,10,1",
        ),
        ("rg instanceof Range && rg instanceof AbstractRange && Range.END_TO_START", "3"),
        ("text", "e two th"),
        ("common + ':' + rg.collapsed", "true:false"),
        ("(() => { const d = document.createElement('div'); d.append(copy); return d.innerHTML; })()", "e <b>two</b> th"),
        ("rg.intersectsNode(p.querySelector('b')) + ':' + rg.comparePoint(p, 0)", "true:-1"),
        ("(() => { rg.deleteContents(); return p.innerHTML + ':' + rg.collapsed; })()", "onree:true"),
        (
            "(() => { const s = getSelection(); s.selectAllChildren(p); return s.rangeCount + ':' + s.type + ':' + s.toString(); })()",
            "1:Range:onree",
        ),
        (
            "(() => { const q = document.createRange(); q.selectNodeContents(p); q.insertNode(document.createElement('i')); return p.firstChild.nodeName; })()",
            "I",
        ),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
}

#[test]
fn event_interfaces() {
    let mut r = rt("<body></body>");
    let checks = [
        (
            "[AnimationEvent, TransitionEvent, WheelEvent, CompositionEvent, PopStateEvent, HashChangeEvent, PromiseRejectionEvent].every((C) => new C('x') instanceof Event)",
            "true",
        ),
        ("new WheelEvent('wheel', { deltaY: 3 }) instanceof MouseEvent && new WheelEvent('wheel', { deltaY: 3 }).deltaY", "3"),
        ("new KeyboardEvent('keydown', { key: 'Enter' }).keyCode + ':' + new KeyboardEvent('keydown', { key: 'a' }).which", "13:65"),
        (
            "new MouseEvent('click', { clientX: 5, shiftKey: true }).x + ':' + new MouseEvent('click', { shiftKey: true }).getModifierState('Shift')",
            "5:true",
        ),
        ("new AnimationEvent('animationend', { animationName: 'spin' }).animationName", "spin"),
        ("document.createEvent('HTMLEvents') instanceof Event && document.createEvent('WheelEvent') instanceof WheelEvent", "true"),
        // A desktop without a touch screen.
        ("'ontouchstart' in window", "false"),
        ("'onanimationend' in document.body && 'onpointermove' in window", "true"),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
}

#[test]
fn attributes_are_a_live_named_node_map() {
    // YouTube's template code calls `el.attributes.getNamedItem(…)`.
    let mut r = rt("<body><div id=d class=a data-x=1></div></body>");
    run(&mut r, "window.d = document.getElementById('d'); window.attrs = d.attributes;");
    let checks = [
        ("attrs instanceof NamedNodeMap && attrs === d.attributes && attrs.length", "3"),
        (
            "attrs[1].name + '=' + attrs[1].value + ':' + attrs.getNamedItem('data-x').value + ':' + attrs.item(0).ownerElement.id",
            "class=a:1:d",
        ),
        (
            "attrs.getNamedItem('nope') + ':' + attrs['class'].value + ':' + Array.from(attrs, (a) => a.name).join()",
            "null:a:id,class,data-x",
        ),
        ("(() => { d.setAttribute('title', 't'); return attrs.length + ':' + attrs[3].name; })()", "4:title"),
        (
            "(() => { while (attrs.length > 1) d.removeAttribute(attrs[attrs.length - 1].name); return d.outerHTML; })()",
            "<div id=\"d\"></div>",
        ),
        (
            "(() => { const a = document.createAttribute('role'); a.value = 'x'; d.setAttributeNode(a); return d.getAttribute('role') + ':' + (d.getAttributeNode('role') === a) + ':' + (a instanceof Attr) + ':' + a.nodeType; })()",
            "x:true:true:2",
        ),
        ("(() => { d.style = 'color: red'; return d.style.color + ':' + d.getAttribute('style'); })()", "red:color: red"),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
}

#[test]
fn unhandled_rejections_are_reported_and_can_be_cancelled() {
    // A rejected promise nobody handles must not vanish: pages (and we) need to see it.
    let mut r = rt("<body></body>");
    r.run_script(None, "Promise.reject(new TypeError('boom')); Promise.reject(1).catch(() => {});", "t");
    let errs = errors(&mut r);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].starts_with("Uncaught (in promise) TypeError: boom"), "{errs:?}");
    run(
        &mut r,
        "window.seen = [];
         addEventListener('unhandledrejection', (e) => { seen.push(e.reason + ':' + (e.promise instanceof Promise)); e.preventDefault(); });
         Promise.reject('quiet');",
    );
    assert_eq!(r.eval("seen.join()").unwrap(), "quiet:true");
}

#[test]
fn resize_observers_follow_layout() {
    // YouTube's rich grid lays its items out from a ResizeObserver callback.
    let mut r = rt("<body><div id=g></div><div id=h></div></body>");
    let (g, h) = (find_id(&r, "g"), find_id(&r, "h"));
    run(
        &mut r,
        "window.seen = [];
         window.ro = new ResizeObserver((entries) => { for (const e of entries) seen.push(e.target.id + ':' + e.contentRect.width + 'x' + e.contentRect.height + ':' + e.borderBoxSize[0].inlineSize); });
         ro.observe(document.getElementById('g')); ro.observe(document.getElementById('h'));",
    );
    // Observation starts with what is known: not laid out yet, so 0×0 (as
    // getBoundingClientRect says too). The real size then arrives as a change.
    r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(50));
    assert_eq!(r.eval("seen.join()").unwrap(), "g:0x0:0,h:0x0:0");
    r.set_layout([(g, [0.0, 0.0, 800.0, 40.0])], (1024.0, 768.0));
    assert_eq!(r.eval("seen.join()").unwrap(), "g:0x0:0,h:0x0:0,g:800x40:800");
    // Same sizes: no new entries. A change, and a target becoming rendered, are reported.
    r.set_layout([(g, [0.0, 0.0, 800.0, 40.0])], (1024.0, 768.0));
    r.set_layout([(g, [0.0, 0.0, 640.0, 40.0]), (h, [0.0, 40.0, 10.0, 10.0])], (1024.0, 768.0));
    assert_eq!(r.eval("seen.join()").unwrap(), "g:0x0:0,h:0x0:0,g:800x40:800,g:640x40:640,h:10x10:10");
    run(&mut r, "ro.unobserve(document.getElementById('h'));");
    r.set_layout([(g, [0.0, 0.0, 640.0, 40.0])], (1024.0, 768.0));
    assert_eq!(r.eval("seen.length + ':' + (new ResizeObserver(() => {}) instanceof ResizeObserver)").unwrap(), "5:true");
}

#[test]
fn window_and_screen_sizes_are_whole_pixels() {
    // YouTube sends screen.height to its API, which rejects 691.25 with a 400.
    let mut r = Runtime::new(oxide_html::parse("<body></body>"), Url::parse("https://example.test/").unwrap(), (1106.0, 691.25));
    let sizes = "[innerWidth, innerHeight, outerHeight, screen.width, screen.height, screen.availHeight, document.documentElement.clientHeight].join()";
    assert_eq!(r.eval(sizes).unwrap(), "1106,691,691,1106,691,691,691");
}

#[test]
fn css_namespace_answers_for_what_oxide_implements() {
    // YouTube animates its guide only when CSS.supports('clip-path', …): Oxide doesn't
    // render clip-path, so it must say so.
    let mut r = rt("<body></body>");
    let checks = [
        ("CSS.supports('display', 'grid') + ':' + CSS.supports('clip-path', 'inset(0 0 0 0)')", "true:true"),
        (
            "CSS.supports('(display: flex) and (not (display: nope))') + ':' + CSS.supports('(clip-path: none) or (color: red)')",
            "true:true",
        ),
        ("CSS.supports('selector(:hover)') + ':' + CSS.supports('selector(::nope(')", "true:false"),
        ("CSS.supports('--x', 'anything') + ':' + CSS.supports('garbage')", "true:false"),
        ("CSS.escape('a b') + '|' + CSS.escape('1x') + '|' + CSS.escape('-')", "a\\ b|\\31 x|\\-"),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
}

#[test]
fn deep_recursion_with_many_locals_runs() {
    // Google's search check recurses deep, with many locals in each call.
    let mut r = rt("<body></body>");
    run(
        &mut r,
        "function f(n) { const a = n, b = a + 1, c = b + 1, d = c + 1, e = d + 1, g = [a, b, c, d, e]; return n === 0 ? 0 : 1 + f(n - 1) + g.length - 5; }
         window.depth = f(3000);",
    );
    assert_eq!(r.eval("depth").unwrap(), "3000");
}

#[test]
fn document_all_is_the_legacy_undetectable_collection() {
    // YouTube's binding sanitizer (polymer-resin) passes falsy values through with
    // `v || v === document.all ? check(v) : v`. With `document.all` undefined,
    // `undefined` went to the check and came back as a truthy placeholder, which
    // set `hidden` on the search results.
    let mut r = rt("<body><div id=d></div><form name=f></form></body>");
    let checks = [
        (
            "typeof document.all + ':' + !document.all + ':' + (document.all == null) + ':' + (document.all === undefined)",
            "undefined:true:true:false",
        ),
        ("(() => { const v = undefined; return v || v === document.all ? 'checked' : String(v); })()", "undefined"),
        ("document.all === document.all && document.all instanceof HTMLAllCollection", "true"),
        ("document.all.length === document.querySelectorAll('*').length", "true"),
        ("document.all.item(0).localName + ':' + document.all.item('d').id + ':' + document.all.namedItem('f').localName", "html:d:form"),
        ("document.all.namedItem('nope') + ':' + Object.prototype.toString.call(document.all)", "null:[object HTMLAllCollection]"),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
}

#[test]
fn template_contents_have_an_inert_owner_document() {
    // Polymer turns `<template is="dom-repeat" items="[[…]]">` into a `<dom-repeat>` made
    // with `template.content.ownerDocument.createElement` and copies the binding text
    // onto it. That document has no browsing context, so the element mustn't upgrade
    // (and read `[[…]]` as data) until a stamped copy is inserted into the page.
    let mut r = rt("<body><template id=t><p>x</p></template></body>");
    run(
        &mut r,
        "window.seen = [];
         customElements.define('x-rep', class extends HTMLElement {
           static get observedAttributes() { return ['items']; }
           attributeChangedCallback(n, o, v) { seen.push(v); }
         });
         window.t = document.getElementById('t'); window.doc = t.content.ownerDocument;
         window.rep = doc.createElement('x-rep'); rep.setAttribute('items', '[[data]]');
         t.content.appendChild(rep);",
    );
    let checks = [
        ("doc !== document && doc === t.content.firstChild.ownerDocument && doc.nodeType", "9"),
        ("t.ownerDocument === document && doc.defaultView === null && doc.ownerDocument === null", "true"),
        ("seen.length + ':' + (rep instanceof customElements.get('x-rep'))", "0:false"),
        (
            "(() => { rep.removeAttribute('items'); const c = document.importNode(t.content, true); document.body.appendChild(c); const up = document.querySelector('x-rep'); up.setAttribute('items', 'ok'); return seen.join() + ':' + (up instanceof customElements.get('x-rep')) + ':' + (up.ownerDocument === document); })()",
            "ok:true:true",
        ),
        ("document.implementation.createHTMLDocument('d').body.ownerDocument.title", "d"),
        ("document.createElement('x-rep') instanceof customElements.get('x-rep')", "true"),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
}

#[test]
fn intersection_observers_are_the_platforms() {
    // YouTube always loads the W3C IntersectionObserver polyfill, which replaces the
    // native observer unless `IntersectionObserverEntry.prototype` has
    // `intersectionRatio`; its replacement never saw the search thumbnails. YouTube's
    // own observer uses `rootMargin: '10%'`.
    let mut r = rt("<body><div id=a></div></body>");
    let a = find_id(&r, "a");
    run(
        &mut r,
        "window.seen = [];
         const cb = (tag) => (es, o) => { for (const e of es) seen.push(tag + ':' + e.isIntersecting + ':' + e.intersectionRect.height + ':' + (e instanceof IntersectionObserverEntry) + ':' + (o === obs[tag])); };
         window.obs = { pct: new IntersectionObserver(cb('pct'), { rootMargin: '10%', threshold: 0.01 }), none: new IntersectionObserver(cb('none')) };
         obs.pct.observe(document.getElementById('a')); obs.none.observe(document.getElementById('a'));",
    );
    let checks = [
        (
            "'IntersectionObserverEntry' in window && 'intersectionRatio' in IntersectionObserverEntry.prototype && 'isIntersecting' in IntersectionObserverEntry.prototype",
            "true",
        ),
        (
            "obs.pct.rootMargin + ' / ' + obs.none.rootMargin + ' / ' + obs.pct.thresholds.join()",
            "10% 10% 10% 10% / 0px 0px 0px 0px / 0.01",
        ),
        ("new IntersectionObserver(() => {}, { rootMargin: '1px 2%' }).rootMargin", "1px 2% 1px 2%"),
        (
            "(() => { try { new IntersectionObserver(() => {}, { rootMargin: '5em' }); return 'no'; } catch (e) { return e.name; } })()",
            "SyntaxError",
        ),
        ("new IntersectionObserverEntry({ intersectionRatio: 0.5, isIntersecting: true }).intersectionRatio", "0.5"),
    ];
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
    // 30px below the 768px viewport: inside a 10% (76.8px) margin, outside none.
    r.set_layout([(a, [0.0, 798.0, 500.0, 1.0])], (1024.0, 2000.0));
    assert_eq!(r.eval("seen.join()").unwrap(), "pct:true:1:true:true,none:false:0:true:true");
}

#[test]
fn images_load_and_report_their_size() {
    // YouTube's thumbnails stay `visibility: hidden` until their `load` handler marks them
    // loaded; they also pick a size from `naturalWidth`.
    let mut r = rt("<body><img id=p src=/a.png><template><img src=/inert.png></template></body>");
    let urls = |r: &mut Runtime| -> Vec<String> {
        r.take_requests().into_iter().filter_map(|q| if let crate::HostRequest::LoadImage { url } = q { Some(url) } else { None }).collect()
    };
    // The parser's image asks at startup; template contents never load.
    assert_eq!(urls(&mut r), ["https://example.test/a.png"]);
    run(
        &mut r,
        "window.seen = []; window.p = document.getElementById('p');
         p.onload = () => seen.push('p:load:' + p.naturalWidth + 'x' + p.naturalHeight + ':' + p.complete);
         window.i = new Image(); i.addEventListener('load', () => seen.push('i:load')); i.addEventListener('error', () => seen.push('i:error'));
         i.src = 'b.png'; window.c = i.complete;
         window.dec = i.decode().then(() => seen.push('i:decoded'), () => seen.push('i:undecodable'));",
    );
    assert_eq!(urls(&mut r), ["https://example.test/dir/b.png"]);
    assert_eq!(r.eval("c + ':' + p.complete + ':' + p.naturalWidth").unwrap(), "false:false:0");
    r.image_loaded("https://example.test/a.png", Some((120.0, 90.0)), 1);
    r.image_loaded("https://example.test/dir/b.png", None, 1);
    assert_eq!(r.eval("seen.join()").unwrap(), "p:load:120x90:true,i:error,i:undecodable");
    // A known URL settles from what is known, in a task, without asking again.
    run(
        &mut r,
        "window.q = document.createElement('img'); q.onload = () => seen.push('q:' + q.naturalWidth + ':' + q.currentSrc); q.src = '/a.png';",
    );
    assert!(urls(&mut r).is_empty());
    r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(10));
    assert_eq!(r.eval("seen.slice(3).join()").unwrap(), "q:120:https://example.test/a.png");
    // innerHTML and clones ask too; a removed src makes the image complete with no size.
    run(&mut r, "document.body.insertAdjacentHTML('beforeend', '<div><img src=/c.png></div>'); p.cloneNode(); p.removeAttribute('src');");
    assert_eq!(urls(&mut r), ["https://example.test/c.png"]);
    assert_eq!(r.eval("p.complete + ':' + p.naturalWidth + ':' + JSON.stringify(p.currentSrc)").unwrap(), "true:0:\"\"");
}

#[test]
fn a_function_with_many_vars_loads_in_linear_time() {
    // Bundlers wrap a whole app in one function: YouTube's 9.8 MB bundle has thousands of
    // `var`s in one scope, so nothing may take time quadratic in them.
    let n = 30_000;
    let mut src = String::from("(function (_) {");
    for i in 0..n {
        src.push_str(&format!("var v{i} = function (f) {{ return v{} + _.x; }};\n", (i * 7) % n));
    }
    src.push_str("window.loaded = typeof v29999; })({ x: 1 });");
    let mut r = rt("<body></body>");
    let t = std::time::Instant::now();
    run(&mut r, &src);
    let took = t.elapsed();
    assert_eq!(r.eval("loaded").unwrap(), "function");
    assert!(took < std::time::Duration::from_secs(5), "took {took:?}");
}

fn media_rt(html: &str) -> Runtime {
    let mut r = rt(html);
    r.set_media_caps(|| oxide_media::Caps {
        codecs: vec![oxide_media::CodecKind::H264, oxide_media::CodecKind::Aac],
        containers: vec![oxide_media::Container::Mp4],
    });
    r
}

fn media_cmds(r: &mut Runtime) -> Vec<oxide_media::engine::Command> {
    r.take_requests().into_iter().filter_map(|q| if let crate::HostRequest::Media(c) = q { Some(c) } else { None }).collect()
}

fn tick(r: &mut Runtime) {
    r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(5));
}

#[test]
fn media_events_reach_handler_properties() {
    let mut r = rt("<video id=v></video>");
    run(
        &mut r,
        "window.seen = []; const v = document.getElementById('v'); window.v = v; window.was = v.onended; for (const t of ['ended', 'timeupdate', 'loadedmetadata', 'play', 'pause']) { v['on' + t] = (e) => seen.push(e.type); v.dispatchEvent(new Event(t)); }",
    );
    expect(&mut r, &[("was", "null"), ("seen.join()", "ended,timeupdate,loadedmetadata,play,pause"), ("'ontouchstart' in v", "false")]);
}

#[test]
fn media_capabilities_answer_for_what_decodes() {
    // YouTube's player gives up ("Your browser can't play this video") without
    // MediaSource and codecs; it then picks formats by `isTypeSupported`.
    let mut r = media_rt("<body><video id=v></video></body>");
    let checks = [
        ("typeof MediaSource + typeof SourceBuffer + typeof TimeRanges + typeof MediaError", "functionfunctionfunctionfunction"),
        (r#"MediaSource.isTypeSupported('video/mp4; codecs="avc1.4D400C"')"#, "true"),
        (r#"MediaSource.isTypeSupported('audio/mp4; codecs="mp4a.40.2"; channels=99')"#, "true"),
        (r#"MediaSource.isTypeSupported('video/webm; codecs="vp9"')"#, "false"),
        (r#"document.getElementById('v').canPlayType('video/mp4; codecs="avc1.42E01E, mp4a.40.2"')"#, "probably"),
        ("document.getElementById('v').canPlayType('video/mp4')", "maybe"),
        ("document.getElementById('v').canPlayType('video/ogg')", ""),
        ("document.createElement('audio') instanceof HTMLMediaElement", "true"),
    ];
    for (js, want) in checks {
        assert_eq!(r.eval(js).unwrap(), want, "{js}");
    }
}

#[test]
fn media_source_drives_the_element_through_its_states() {
    use oxide_media::engine::{Command, Event, InitInfo};
    let mut r = media_rt("<body><video id=v></video></body>");
    run(
        &mut r,
        r#"
        window.log = [];
        const v = document.getElementById('v');
        for (const t of ['loadstart', 'durationchange', 'loadedmetadata', 'loadeddata', 'canplay', 'canplaythrough', 'play',
            'playing', 'waiting', 'pause', 'seeking', 'seeked', 'timeupdate', 'ended', 'resize', 'volumechange', 'ratechange', 'progress'])
            v.addEventListener(t, () => log.push(t));
        window.ms = new MediaSource();
        ms.addEventListener('sourceopen', () => {
            log.push('sourceopen');
            window.sb = ms.addSourceBuffer('video/mp4; codecs="avc1.4D400C"');
            sb.addEventListener('updateend', () => log.push('updateend'));
            sb.appendBuffer(new Uint8Array([1, 2, 3]));
            log.push('updating:' + sb.updating);
        });
        const url = URL.createObjectURL(ms);
        v.src = url;
        URL.revokeObjectURL(url);
        "#,
    );
    tick(&mut r);
    let cmds = media_cmds(&mut r);
    let player = match &cmds[0] {
        Command::AttachSource { player, ms, .. } => {
            assert_eq!(*ms, 1);
            *player
        }
        c => panic!("{c:?}"),
    };
    let sb = match &cmds[1] {
        Command::AddSourceBuffer { sb, mime, .. } => {
            assert!(mime.contains("avc1"));
            *sb
        }
        c => panic!("{c:?}"),
    };
    assert_eq!(cmds[2], Command::Append { sb, data: vec![1, 2, 3] });
    // The engine parsed an init segment and two seconds of media.
    let init = InitInfo { duration: 19.0, width: 320, height: 240, has_video: true, has_audio: false };
    r.media_event(&Event::Appended { sb, buffered: vec![(0.0, 2.0)], init: Some(init), error: None });
    r.media_event(&Event::State { player, ready: 4, buffered: vec![(0.0, 2.0)] });
    assert_eq!(media_cmds(&mut r), vec![Command::SetDuration { ms: 1, duration: 19.0 }], "the init segment's duration");
    assert_eq!(
        r.eval("log.join()").unwrap(),
        "loadstart,sourceopen,updating:true,durationchange,updateend,progress,durationchange,loadedmetadata,loadeddata,canplay,canplaythrough"
    );
    assert_eq!(
        r.eval("[ms.duration, v.duration, v.videoWidth, v.readyState, sb.buffered.end(0), v.buffered.length].join()").unwrap(),
        "19,19,320,4,2,1"
    );
    // play(): the promise resolves, and the engine hears it.
    run(&mut r, "log.length = 0; v.play().then(() => log.push('resolved'));");
    assert_eq!(r.eval("log.join() + ':' + v.paused").unwrap(), "play,playing,resolved:false");
    assert_eq!(media_cmds(&mut r), vec![Command::Play { player }]);
    // The clock moves currentTime and fires timeupdate.
    r.media_event(&Event::Time { player, time: 1.25, playing: true });
    assert_eq!(r.eval("v.currentTime >= 1.25 && v.currentTime < 1.5").unwrap(), "true");
    // Seeking: `seeking` until the engine says the position has data.
    run(&mut r, "log.length = 0; v.currentTime = 10;");
    assert_eq!(media_cmds(&mut r), vec![Command::Seek { player, time: 10.0 }]);
    assert_eq!(r.eval("v.seeking + ':' + v.currentTime").unwrap(), "true:10");
    r.media_event(&Event::Seeked { player, time: 10.0 });
    assert_eq!(r.eval("log.join() + ':' + v.seeking").unwrap(), "seeking,timeupdate,seeked:false");
    // Volume and rate reach the engine; ending pauses.
    run(&mut r, "log.length = 0; v.volume = 0.5; v.muted = true; v.playbackRate = 2;");
    assert_eq!(
        media_cmds(&mut r),
        vec![
            Command::SetVolume { player, volume: 0.5, muted: false },
            Command::SetVolume { player, volume: 0.5, muted: true },
            Command::SetRate { player, rate: 2.0 }
        ]
    );
    r.media_event(&Event::Ended { player });
    assert_eq!(
        r.eval("log.join() + ':' + v.paused + ':' + v.ended + ':' + v.currentTime").unwrap(),
        "volumechange,volumechange,ratechange,timeupdate,pause,ended:true:true:19"
    );
    // A decode error is the element's error.
    r.media_event(&Event::Error { player, message: "bad stream".into() });
    assert_eq!(r.eval("v.error.code + ':' + v.error.message").unwrap(), "3:bad stream");
}

#[test]
fn a_playing_handler_can_load_something_else() {
    use oxide_media::engine::{Command, Event};
    // YouTube's player does this when it starts. The play() promise was already due to
    // resolve (a rejection reads as "autoplay is blocked"), and nothing more is fired
    // for the old resource.
    let mut r = media_rt("<body><video id=v src='/a.mp4'></video></body>");
    run(
        &mut r,
        "window.log = []; const v = document.getElementById('v');
         for (const t of ['canplay', 'playing', 'emptied', 'canplaythrough']) v.addEventListener(t, () => log.push(t));
         v.addEventListener('playing', () => { v.src = '/b.mp4'; }, { once: true });
         v.play().then(() => log.push('resolved'), (e) => log.push(e.name));",
    );
    let player =
        media_cmds(&mut r).iter().find_map(|c| if let Command::AttachUrl { player, .. } = c { Some(*player) } else { None }).unwrap();
    r.media_event(&Event::State { player, ready: 4, buffered: vec![(0.0, 2.0)] });
    tick(&mut r);
    assert_eq!(r.eval("log.join()").unwrap(), "canplay,playing,emptied,resolved");
}

#[test]
fn unsupported_sources_fail_with_an_error() {
    use oxide_media::engine::{Command, Event};
    // All <source> types rejected by canPlayType fail immediately without attaching.
    let mut r = media_rt("<body><video id=v><source src='/movie.webm' type='video/webm'></video></body>");
    run(
        &mut r,
        "window.log = []; const v = document.getElementById('v'); v.addEventListener('error', () => log.push('error:' + v.error.code)); v.play().catch((e) => log.push(e.name));",
    );
    tick(&mut r);
    tick(&mut r);
    assert!(media_cmds(&mut r).is_empty());
    assert_eq!(r.eval("log.join()").unwrap(), "error:4,NotSupportedError");

    // A progressive URL whose bytes aren't supported fails when the engine reports Unsupported.
    let mut r = media_rt("<body><video id=v src='/movie.mkv'></video></body>");
    run(
        &mut r,
        "window.log = []; const v = document.getElementById('v'); v.addEventListener('error', () => log.push('error:' + v.error.code)); v.play().catch((e) => log.push(e.name));",
    );
    let cmds = media_cmds(&mut r);
    let player = match &cmds[0] {
        Command::AttachUrl { player, url, .. } => {
            assert_eq!(url, "https://example.test/movie.mkv");
            *player
        }
        c => panic!("{c:?}"),
    };
    r.media_event(&Event::Unsupported { player, message: "unsupported media format".into() });
    tick(&mut r);
    assert_eq!(r.eval("log.join()").unwrap(), "error:4,NotSupportedError");
}

#[test]
fn progressive_video_src_and_source_fallback() {
    use oxide_media::engine::{Command, Event, InitInfo};
    let mut r = media_rt(
        "<body><video id=v><source id=s1 src='/a.webm' type='video/webm'><source id=s2 src='/bad.mp4'><source id=s3 src='/good.mp4' type='video/mp4'></video></body>",
    );
    run(
        &mut r,
        r#"
        window.log = [];
        const v = document.getElementById('v');
        for (const t of ['loadedmetadata', 'canplay', 'playing']) v.addEventListener(t, () => log.push(t));
        document.getElementById('s2').addEventListener('error', () => log.push('s2-err'));
        v.play().then(() => log.push('resolved'));
        "#,
    );
    let cmds = media_cmds(&mut r);
    let p1 = match &cmds[0] {
        Command::AttachUrl { player, url, .. } => {
            assert_eq!(url, "https://example.test/bad.mp4");
            *player
        }
        c => panic!("{c:?}"),
    };
    assert_eq!(r.eval("v.currentSrc").unwrap(), "https://example.test/bad.mp4");
    // First candidate fails -> fires error on <source id=s2> and falls back to <source id=s3>.
    r.media_event(&Event::Unsupported { player: p1, message: "HTTP 404".into() });
    let cmds = media_cmds(&mut r);
    let p2 = cmds
        .iter()
        .find_map(|c| match c {
            Command::AttachUrl { player, url, .. } => {
                assert_eq!(url, "https://example.test/good.mp4");
                Some(*player)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected fallback AttachUrl: {cmds:?}"));
    assert_eq!(r.eval("v.currentSrc").unwrap(), "https://example.test/good.mp4");
    r.media_event(&Event::LoadedMeta {
        player: p2,
        info: InitInfo { duration: 12.5, width: 640, height: 360, has_video: true, has_audio: true },
    });
    r.media_event(&Event::State { player: p2, ready: 4, buffered: vec![(0.0, 12.5)] });
    assert_eq!(r.eval("log.join()").unwrap(), "s2-err,loadedmetadata,canplay,playing,resolved");
    assert_eq!(r.eval("[v.duration, v.videoWidth, v.videoHeight, v.readyState, v.buffered.end(0)].join()").unwrap(), "12.5,640,360,4,12.5");
}

#[test]
fn readable_streams_and_response_bodies() {
    // YouTube's player streams media with `fetch` + `response.body.getReader()` when
    // streams exist, and falls back to an XHR path otherwise (whose seeks get no data).
    let mut r = rt("<body></body>");
    run(
        &mut r,
        r#"
        window.out = [];
        const s = new ReadableStream({
            start(c) { c.enqueue('a'); },
            pull(c) { if (!this.n) { this.n = 1; c.enqueue('b'); } else c.close(); },
        });
        (async () => {
            const reader = s.getReader();
            out.push('locked:' + s.locked);
            for (;;) { const { value, done } = await reader.read(); if (done) break; out.push(value); }
            reader.releaseLock();
            const res = new Response(new Uint8Array([104, 105]));
            const chunks = [];
            for await (const c of res.body) chunks.push(...c);
            out.push(String.fromCharCode(...chunks), res.bodyUsed);
            await res.text().catch((e) => out.push(e.name));
            out.push(new Response(null).body === null);
            const [x, y] = ReadableStream.from(['p', 'q']).tee();
            const all = async (st) => { const v = []; for await (const c of st) v.push(c); return v.join(''); };
            out.push(await all(x) + await all(y));
        })().catch((e) => out.push('failed ' + e));
        "#,
    );
    r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(5));
    assert_eq!(r.eval("out.join()").unwrap(), "locked:true,a,b,hi,true,TypeError,true,pqpq");
}

#[test]
fn pointer_pos_fires_mousemove_and_sets_click_coordinates() {
    // YouTube shows controls on mousemove and computes seek targets from click clientX.
    let mut r = rt("<body><div id=bar></div></body>");
    let bar = find_id(&r, "bar");
    r.set_layout(vec![(bar, [10.0, 20.0, 200.0, 40.0])], (800.0, 600.0));
    run(
        &mut r,
        r#"
        window.log = [];
        const bar = document.getElementById('bar');
        for (const t of ['pointermove', 'mousemove', 'mousedown', 'click']) {
            bar.addEventListener(t, (e) => log.push([t, e.clientX, e.clientY, e.x, e.y, e.offsetX, e.offsetY, e.movementX].join(':')));
        }
        "#,
    );
    r.pointer_move(Some(bar));
    r.pointer_pos(110.0, 35.0);
    r.pointer_pos(125.0, 35.0);
    r.pointer_down(Some(bar), 0);
    r.click(bar);
    assert_eq!(
        r.eval("log.join('|')").unwrap(),
        "pointermove:110:35:110:35:100:15:110|mousemove:110:35:110:35:100:15:110|pointermove:125:35:125:35:115:15:15|mousemove:125:35:125:35:115:15:15|mousedown:125:35:125:35:115:15:15|click:125:35:125:35:115:15:15"
    );
}

#[test]
fn shadow_trees_from_html_and_template_contents() {
    // MDN's components come with their shadow trees, styles included, in the page's HTML.
    let mut r = rt("<body><style>i { color: red }</style><x-a id=a><template shadowrootmode=open><style>b { color: blue }</style><b>in</b><slot></slot></template>light</x-a>
         <div id=c><template shadowrootmode=closed>x</template></div><template id=t><style>i { color: green }</style><i id=no>q</i></template><i id=i>r</i></body>");
    assert_eq!(
        r.eval(
            "[a.shadowRoot.mode, a.shadowRoot.querySelector('b').textContent, a.textContent, document.styleSheets.length, getComputedStyle(i).color,
              document.getElementById('no'), document.querySelectorAll('i').length, t.content.querySelectorAll('i').length, c.shadowRoot, c.childNodes.length].join('|')"
        )
        .unwrap(),
        "open|in|light|1|rgb(255, 0, 0)||1|1||0"
    );
    run(
        &mut r,
        "const before = a.shadowRoot; const root = a.attachShadow({ mode: 'open' }); window.same = root === before && root.childNodes.length === 0;
         root.innerHTML = '<slot name=none>x<b>y</b></slot><slot></slot>';
         window.flat = [...root.children].map((s) => s.assignedNodes({ flatten: true }).flatMap((n) => [n.textContent]) + Array.isArray(s.assignedNodes()));
         try { a.attachShadow({ mode: 'open' }); } catch (e) { window.again = e.name; }",
    );
    assert_eq!(r.eval("same + again + flat").unwrap(), "trueNotSupportedErrorx,ytrue,lighttrue");
}

#[test]
fn text_streams_keep_characters_whole() {
    // Reddit reads the next page of a list through a TextDecoderStream.
    let mut r = rt("<body></body>");
    run(
        &mut r,
        "const all = async (s) => { const out = []; for await (const c of s) out.push(c); return out; };
         (async () => {
           const bytes = new TextEncoder().encode('a\\u00e9\\u{1f600}');
           const text = ReadableStream.from([bytes.slice(0, 2), bytes.slice(2, 5), bytes.slice(5)]).pipeThrough(new TextDecoderStream());
           const back = await all(ReadableStream.from(['\\ud83d', '\\ude00x']).pipeThrough(new TextEncoderStream()));
           const bad = await all(ReadableStream.from([new Uint8Array([255])]).pipeThrough(new TextDecoderStream('utf-8', { fatal: true }))).catch((e) => e.name);
           window.out = [(await all(text)).join('|'), back.map((b) => [...b].join()).join('|'), bad].join(' ');
         })();",
    );
    r.run_timers(std::time::Instant::now());
    assert_eq!(r.eval("out").unwrap(), "a|\u{e9}|\u{1f600} 240,159,152,128,120 TypeError");
}

#[test]
fn xml_serializer_and_navigation_timing() {
    let mut r = rt(
        "<body><div id=d title='a\"&amp;b'>x &lt; y<br><!--c--><p></p><template><i>t</i></template><svg width=1><path d=M0></path><use xlink:href='#p'></use></svg></div></body>",
    );
    assert_eq!(
        r.eval("new XMLSerializer().serializeToString(d)").unwrap(),
        "<div xmlns=\"http://www.w3.org/1999/xhtml\" id=\"d\" title=\"a&quot;&amp;b\">x &lt; y<br /><!--c--><p></p><template><i>t</i></template>\
         <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\"><path d=\"M0\"/><use xmlns:xlink=\"http://www.w3.org/1999/xlink\" xlink:href=\"#p\"/></svg></div>"
    );
    assert_eq!(
        r.eval("const f = document.createDocumentFragment(); f.append('a&b', document.createElement('hr')); new XMLSerializer().serializeToString(f)")
            .unwrap(),
        "a&amp;b<hr xmlns=\"http://www.w3.org/1999/xhtml\" />"
    );
    // Reddit and others look for this class by name.
    assert_eq!(r.eval("performance.getEntriesByType('navigation')[0] instanceof PerformanceNavigationTiming").unwrap(), "true");
    assert_eq!(r.eval("try { new XMLSerializer().serializeToString({}) } catch (e) { e.name }").unwrap(), "TypeError");
}

#[test]
fn fullscreen_api_and_its_events() {
    // YouTube's fullscreen button calls requestFullscreen on its player and restyles from
    // `fullscreenchange` and `document.fullscreenElement`.
    let mut r = rt("<body><div id=p><video id=v></video></div></body>");
    run(
        &mut r,
        r#"
        window.log = [];
        document.addEventListener('fullscreenchange', (e) => log.push('change:' + e.target.id + ':' + (document.fullscreenElement && document.fullscreenElement.id)));
        document.getElementById('p').requestFullscreen().then(() => log.push('granted'));
        "#,
    );
    let p = find_id(&r, "p");
    assert_eq!(r.element_state().fullscreen, Some(p));
    assert!(r.take_requests().contains(&crate::HostRequest::Fullscreen(Some(p))));
    assert_eq!(
        r.eval("log.join() + ':' + document.fullscreenEnabled + ':' + document.webkitIsFullScreen").unwrap(),
        "change:p:p,granted:true:true"
    );
    // YouTube picks the event's name this way, and heard nothing when there was no handler.
    assert_eq!(r.eval("['fullscreenchange', 'mozfullscreenchange'].map((t) => 'on' + t in document).join()").unwrap(), "true,false");
    run(&mut r, "document.onfullscreenchange = () => log.push('handler');");
    // The browser left fullscreen (Esc): the page hears it, without asking again.
    r.fullscreen_exited();
    assert_eq!(r.element_state().fullscreen, None);
    assert!(!r.take_requests().iter().any(|q| matches!(q, crate::HostRequest::Fullscreen(_))));
    assert_eq!(r.eval("log.slice(-2) + ':' + document.fullscreenElement").unwrap(), "change:p:null,handler:null");
    run(&mut r, "document.exitFullscreen().catch((e) => log.push(e.name));");
    r.run_timers(std::time::Instant::now());
    assert_eq!(r.eval("log.at(-1)").unwrap(), "TypeError");
}

#[test]
fn crypto_random_values_fill_every_byte_from_the_os() {
    // Pages (and reCAPTCHA's proof-of-work) rely on real randomness. The old shim filled
    // each element with Math.random() * 256, so a Uint32Array only got 8 bits per element.
    let mut r = rt("<body></body>");
    run(&mut r, "window.u = crypto.getRandomValues(new Uint32Array(64)); window.big = u.some((x) => x > 255);");
    assert_eq!(r.eval("big && u.length === 64").unwrap(), "true");
    assert_eq!(r.eval("crypto.getRandomValues(new Uint8Array(0)).length").unwrap(), "0");
    let thrown = |expr: &str| format!("(() => {{ try {{ {expr}; return 'none'; }} catch (e) {{ return e.name; }} }})()");
    assert_eq!(r.eval(&thrown("crypto.getRandomValues(new Float32Array(4))")).unwrap(), "TypeMismatchError");
    assert_eq!(r.eval(&thrown("crypto.getRandomValues(new Uint8Array(65537))")).unwrap(), "QuotaExceededError");
    assert_eq!(
        r.eval("/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID())").unwrap(),
        "true"
    );
    assert_eq!(r.eval("crypto.randomUUID() !== crypto.randomUUID()").unwrap(), "true");
}

/// Each expression must evaluate to the text beside it.
fn expect(r: &mut Runtime, checks: &[(&str, &str)]) {
    for (src, want) in checks {
        assert_eq!(r.eval(src).unwrap_or_else(|e| format!("threw {e}")), *want, "{src}");
    }
    assert_eq!(errors(r), Vec::<String>::new());
}

const STYLES: &str =
    "<style id=s>a { color: red; background: url('x;y.png') } @media (min-width: 1px) { b { top: 0 } }</style><p id=p>x</p>";

#[test]
fn stylesheets_can_be_read_and_changed() {
    // twitch, bbc and imdb read `document.styleSheets`; styled-components and emotion
    // fill `<style>.sheet` with `insertRule`.
    let mut r = rt(STYLES);
    run(&mut r, "var sheet = document.getElementById('s').sheet; var p = document.getElementById('p');");
    expect(
        &mut r,
        &[
            (
                "document.styleSheets.length + ':' + (document.styleSheets[0] === sheet) + ':' + (sheet instanceof CSSStyleSheet)",
                "1:true:true",
            ),
            ("[...sheet.cssRules].map((r) => r.constructor.name + r.type).join()", "CSSStyleRule1,CSSMediaRule4"),
            (
                "sheet.cssRules[0].selectorText + '|' + sheet.cssRules[0].style.color + '|' + sheet.cssRules[0].style.background",
                "a|red|url('x;y.png')",
            ),
            ("sheet.cssRules[1].conditionText + '|' + sheet.cssRules[1].cssRules[0].cssText", "(min-width: 1px)|b { top: 0 }"),
            ("sheet.insertRule('p { color: rgb(1, 2, 3) }', 0) + ':' + getComputedStyle(p).color", "0:rgb(1, 2, 3)"),
            ("sheet.cssRules[0].style.color = 'rgb(4, 5, 6)'; getComputedStyle(p).color", "rgb(4, 5, 6)"),
            ("try { sheet.insertRule('nonsense') } catch (e) { e.name }", "SyntaxError"),
            ("try { sheet.insertRule('a{}', 99) } catch (e) { e.name }", "IndexSizeError"),
            ("sheet.deleteRule(0); getComputedStyle(p).color", "rgb(0, 0, 0)"),
            ("sheet.disabled = true; sheet.disabled", "true"),
        ],
    );
    let id = find_id(&r, "s");
    assert_eq!(r.with_document(|d| d.style_text(id).into_owned()), "", "a disabled sheet has no rules");
    run(&mut r, "sheet.disabled = false; document.getElementById('s').textContent = 'i{}';");
    expect(&mut r, &[("document.getElementById('s').sheet !== sheet && document.styleSheets[0].cssRules[0].selectorText", "i")]);
}

#[test]
fn constructed_stylesheets_apply_where_adopted() {
    // mdn (Lit) and mercadolivre construct sheets.
    let mut r = rt("<div id=h></div><p id=p>x</p>");
    run(
        &mut r,
        "var css = new CSSStyleSheet(); css.replaceSync('p { width: 7px } @import \"x.css\";');
         document.adoptedStyleSheets = [css]; var p = document.getElementById('p');
         var root = document.getElementById('h').attachShadow({ mode: 'open' }); root.innerHTML = '<p>y</p>';",
    );
    expect(
        &mut r,
        &[
            ("getComputedStyle(p).width + ':' + css.cssRules.length", "7px:1"),
            ("getComputedStyle(root.firstChild).width", "1008px"),
            ("root.adoptedStyleSheets.push(css); getComputedStyle(root.firstChild).width", "7px"),
            ("css.replaceSync('p { width: 9px }'); getComputedStyle(root.firstChild).width + getComputedStyle(p).width", "9px9px"),
            ("document.adoptedStyleSheets = []; getComputedStyle(p).width", "1008px"),
            ("try { document.adoptedStyleSheets = [{}] } catch (e) { e.name }", "TypeError"),
        ],
    );
}

struct Sheets;
impl crate::SheetSource for Sheets {
    fn parts(&self, url: &str) -> Option<std::sync::Arc<Vec<oxide_css::sheets::SheetPart>>> {
        let part = |text: &str| oxide_css::sheets::SheetPart { base: url.into(), text: text.into(), media: Vec::new(), layer: Vec::new() };
        url.ends_with("ok.css").then(|| std::sync::Arc::new(vec![part("p { height: 5px }")]))
    }
}

#[test]
fn links_load_stylesheets_and_say_so() {
    // Vite, webpack and Next.js wait for a stylesheet link's `load`; many pages switch a
    // preload or a print sheet on from it.
    let mut r = rt("<link id=a rel=preload as=style href=ok.css onload=\"this.onload=null;this.rel='stylesheet'\"><p id=p>x</p>");
    r.set_sheet_source(std::sync::Arc::new(Sheets));
    r.lifecycle("interactive");
    let asked = |r: &mut Runtime| {
        r.take_requests()
            .into_iter()
            .filter_map(|q| if let crate::HostRequest::LoadSheet { url } = q { Some(url) } else { None })
            .collect::<Vec<_>>()
    };
    let ok = "https://example.test/dir/ok.css";
    assert_eq!(asked(&mut r), [ok]);
    expect(&mut r, &[("document.styleSheets.length", "0")]);
    r.sheet_loaded(ok, true);
    assert_eq!(asked(&mut r), [ok], "now as a stylesheet");
    r.sheet_loaded(ok, true);
    assert_eq!(asked(&mut r), Vec::<String>::new());
    expect(
        &mut r,
        &[
            ("getComputedStyle(document.getElementById('p')).height", "5px"),
            ("document.styleSheets[0].href + document.styleSheets[0].cssRules.length", "https://example.test/dir/ok.css1"),
        ],
    );
    run(
        &mut r,
        "window.log = []; for (const u of ['https://cdn.test/ok.css', '/no.css']) { const l = document.createElement('link'); l.rel = 'stylesheet';
         l.onload = () => log.push('load'); l.onerror = () => log.push('error'); l.href = u; document.head.append(l); }",
    );
    assert_eq!(asked(&mut r), ["https://cdn.test/ok.css", "https://example.test/no.css"]);
    r.sheet_loaded("https://cdn.test/ok.css", true);
    r.sheet_loaded("https://example.test/no.css", false);
    expect(&mut r, &[("log.join()", "load,error"), ("try { document.styleSheets[1].cssRules } catch (e) { e.name }", "SecurityError")]);
}

#[test]
fn a_style_keeps_what_it_had_when_a_script_sets_nonsense() {
    let mut r = rt("<p id=p style='width: 10px; color: red'></p>");
    run(
        &mut r,
        "const p = document.getElementById('p'), s = p.style;
         s.width = 'NaNpx'; s.color = 'nonsense'; s.height = 5; s.margin = '1px 2px'; s.height = 'calc(1px + 2px)';
         s.setProperty('--x', 'anything {goes}'); s.background = 'var(--x)'; s.font = '12px Arial';",
    );
    expect(
        &mut r,
        &[
            ("s.width + '|' + s.color + '|' + s.height + '|' + s.margin", "10px|red|calc(1px + 2px)|1px 2px"),
            ("s.background + '|' + s.font + '|' + s.getPropertyValue('--x')", "var(--x)|12px Arial|anything {goes}"),
            // Read again when somebody else writes it.
            ("p.setAttribute('style', 'top: 1px'), s.length + s.top", "11px"),
            ("s.left = '2px', p.getAttribute('style')", "top: 1px; left: 2px;"),
            ("s.cssText = 'right: 3px', s.bottom = '4px', p.getAttribute('style')", "right: 3px; bottom: 4px;"),
        ],
    );
}

#[test]
fn a_style_element_fires_load_once_it_has_what_it_imports() {
    let mut r = rt("<style id=a onload=\"log.push('a')\">p{}</style>");
    run(&mut r, "window.log = []");
    r.lifecycle("interactive");
    r.take_requests();
    run(
        &mut r,
        "for (const [n, t] of [['b', 'p {}'], ['c', '@import \"x.css\"; @import url(y.css); p {}']]) {
           const s = document.createElement('style'); s.onload = () => log.push(n); s.textContent = t; document.head.append(s); }",
    );
    r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(5));
    expect(&mut r, &[("document.querySelectorAll('style').length", "3"), ("log.join()", "a,b")]);
    r.sheet_loaded("https://example.test/dir/y.css", true);
    expect(&mut r, &[("log.join()", "a,b")]);
    r.sheet_loaded("https://example.test/dir/x.css", true);
    expect(&mut r, &[("log.join()", "a,b,c")]);
}

#[test]
fn a_picture_says_how_it_is_fetched_and_what_became_of_it() {
    let mut r = rt("<img id=i>");
    let of = |r: &mut Runtime| r.eval("i.crossOrigin + ' ' + i.getAttribute('crossorigin')").unwrap();
    assert_eq!(of(&mut r), "null null");
    r.eval("i.crossOrigin = ''").unwrap();
    assert_eq!(of(&mut r), "anonymous ");
    r.eval("i.crossOrigin = 'use-credentials'").unwrap();
    assert_eq!(of(&mut r), "use-credentials use-credentials");
    r.eval("i.crossOrigin = null").unwrap();
    assert_eq!(of(&mut r), "null null");
    // A long address is one like any other; one that is far too long is an error, not silence.
    let asked = |r: &mut Runtime, n: usize| {
        r.eval(&format!("var got = ''; i.onerror = () => got = 'error'; i.src = 'data:image/png;base64,' + 'A'.repeat({n})")).unwrap();
        let n = r.take_requests().into_iter().filter(|q| matches!(q, crate::HostRequest::LoadImage { .. })).count();
        r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(10));
        (n, r.eval("got").unwrap())
    };
    assert_eq!(asked(&mut r, 3 << 20), (1, String::new()));
    assert_eq!(asked(&mut r, 33 << 20), (0, "error".into()));
    // One that isn't on the page is as large as it is (`canvas.width = img.width`).
    r.eval("var off = new Image(); off.src = 'https://example.test/off.png'").unwrap();
    assert_eq!(r.eval("off.width + ' ' + off.height").unwrap(), "0 0");
    r.image_loaded("https://example.test/off.png", Some((120.0, 90.0)), 1);
    assert_eq!(r.eval("off.width + ' ' + off.height").unwrap(), "120 90");
    assert_eq!(r.eval("off.width = 30; off.width + ' ' + off.height").unwrap(), "30 90");
}

#[test]
fn computed_style_is_the_cascade() {
    let mut r = rt(
        "<style>:root { --gap: 3px } .x { padding: var(--gap); font-size: 2em } .x::before { content: 'q' } .off { display: none }</style><div id=d>t</div>",
    );
    run(&mut r, "var d = document.getElementById('d'); var cs = getComputedStyle(d);");
    expect(
        &mut r,
        &[
            ("cs.display + cs.fontSize + cs.paddingTop", "block16px0px"),
            (
                "d.className = 'x'; cs.fontSize + '|' + cs['padding-top'] + '|' + cs.getPropertyValue('--gap') + '|' + cs.padding",
                "32px|3px|3px|3px",
            ),
            ("getComputedStyle(d, '::before').content", "\"q\""),
            ("d.classList.add('off'); cs.display", "none"),
            ("cs.length > 80 && [...cs].includes('display') && 'color' in cs", "true"),
            (
                "d.style.webkitLineClamp = 2; [cs.webkitLineClamp, cs.WebkitLineClamp, d.getAttribute('style')].join('|')",
                "2|2|-webkit-line-clamp: 2;",
            ),
            ("try { cs.color = 'red' } catch (e) { e.name }", "NoModificationAllowedError"),
            ("getComputedStyle(document.createElement('p')).display === ''", "true"),
        ],
    );
}

#[test]
fn checkedness_is_apart_from_the_attribute() {
    // React assigns `defaultChecked` on every input it renders (reddit's, npm's,
    // duckduckgo's, twitch's and nextjs.org's crashes).
    let mut r =
        rt("<form id=f><input id=c type=checkbox checked><input type=radio name=r value=1 checked><input type=radio name=r value=2>
        <select name=s><option>a<option selected>b<option>c</select></form>");
    run(&mut r, "var f = document.getElementById('f'), c = document.getElementById('c'), s = f.elements.s;");
    expect(
        &mut r,
        &[
            ("c.checked = false; c.hasAttribute('checked') + ':' + c.defaultChecked + ':' + c.matches(':checked')", "true:true:false"),
            ("c.defaultChecked = false; c.defaultChecked = true; c.checked", "false"),
            ("c.click(); c.checked", "true"),
            ("f.elements.r.value + (f.elements.r[1].checked = true, f.elements.r.value)", "12"),
            ("s.value + s.selectedIndex + (s.value = 'c') + s.selectedIndex + s.options[1].defaultSelected", "b1c2true"),
            ("s.value = 'none'; s.selectedIndex + ':' + s.value", "-1:"),
            ("new URLSearchParams(new FormData(f)).toString()", "r=2"),
            ("f.reset(); [c.checked, f.elements.r.value, s.value].join()", "true,1,b"),
            ("s.selectedOptions.length + s.querySelector(':checked').textContent", "1b"),
        ],
    );
}

#[test]
fn collections_have_their_interfaces() {
    // reddit calls `form.elements.namedItem`; globo needs DOMTokenList.
    let mut r = rt("<form name=q><input name=email><button id=go></button></form><p class='a b'>");
    run(&mut r, "var f = document.forms.q, p = document.querySelector('p');");
    expect(
        &mut r,
        &[
            (
                "(f.elements.namedItem('email') === f.elements.email) + ':' + f.elements.go.id + ':' + f.elements.namedItem('x')",
                "true:go:null",
            ),
            (
                "[f.elements instanceof HTMLFormControlsCollection, f.children instanceof HTMLCollection, document.querySelectorAll('p') instanceof NodeList].join()",
                "true,true,true",
            ),
            ("p.classList instanceof DOMTokenList && p.classList === p.classList && p.classList[1]", "b"),
            ("try { p.classList.add('x y') } catch (e) { e.name + e.code }", "InvalidCharacterError5"),
            ("p.classList.replace('a', 'c') + p.className", "truec b"),
            ("document.createElement('link').relList.supports('modulepreload')", "true"),
            ("p.getBoundingClientRect() instanceof DOMRect", "true"),
            ("document.getElementsByClassName('nothing').item(0)", "null"),
            // They aren't arrays: YouTube's icons copy one unless it is.
            (
                "[document.querySelectorAll('p'), document.body.children, document.getElementsByTagName('*')].map((l) => [Array.isArray(l), l instanceof Array, [].concat(l).length, [...l].length > 0]).join()",
                "false,false,1,true,false,false,1,true,false,false,1,true",
            ),
            ("Object.keys(document.querySelectorAll('p, input')).join() + Array.from(document.body.children).length", "0,12"),
        ],
    );
}

#[test]
fn uncaught_errors_reach_the_window() {
    let mut r = rt("<body></body>");
    run(
        &mut r,
        "window.seen = []; window.onerror = (m, src, line, col, e) => { seen.push(m + '|' + e.message); return true; };
         addEventListener('error', (e) => seen.push(e.constructor.name)); reportError(new TypeError('a'));
         document.addEventListener('x', () => { throw new Error('b'); }); document.dispatchEvent(new Event('x'));",
    );
    expect(&mut r, &[("seen.join()", "ErrorEvent,Uncaught TypeError: a|a,ErrorEvent,Uncaught Error: b|b")]);
}

/// Libraries that measure pages listen for `load` in the window while it captures, and
/// listen once more for each that comes: with those of pictures there is no end to it.
#[test]
fn the_load_of_a_picture_stays_out_of_the_window() {
    let mut r = rt("<body><img id=i></body>");
    run(
        &mut r,
        "window.seen = []; const say = (who) => () => seen.push(who);
         addEventListener('load', say('window'), true); addEventListener('error', say('error'), true);
         document.addEventListener('load', say('document'), true); i.addEventListener('load', say('picture'));
         i.dispatchEvent(new Event('load')); i.dispatchEvent(new Event('error'));",
    );
    expect(&mut r, &[("seen.join()", "document,picture,error")]);
}

#[test]
fn what_old_libraries_ask_for_is_there() {
    let mut r = rt("<body><a id=a style='top:1px;float:left;opacity:.5;margin:-.5em .25em'></a><script id=s type=x>a && b</script></body>");
    expect(
        &mut r,
        &[
            ("a.style.opacity + ' ' + a.style.margin", "0.5 -0.5em 0.25em"),
            ("a.style.opacity = '.25', a.style.opacity", "0.25"),
            ("a.style.backgroundImage = 'url(x/.5.png)', a.style.backgroundImage", "url(x/.5.png)"),
            ("s.innerHTML", "a && b"),
            ("window.name = { a: 1 }, window.name.length + typeof window.name", "15string"),
            ("navigator.javaEnabled() + ' ' + navigator.connection.saveData + ' ' + navigator.connection.effectiveType", "false false 4g"),
        ],
    );
}

#[test]
fn matrices_and_points() {
    let mut r = rt("<body><canvas id=c></canvas></body>");
    expect(
        &mut r,
        &[
            ("String(new DOMMatrix())", "matrix(1, 0, 0, 1, 0, 0)"),
            ("String(new DOMMatrix('translate(10px, 5px) scale(2)'))", "matrix(2, 0, 0, 2, 10, 5)"),
            ("new WebKitCSSMatrix('none').isIdentity", "true"),
            ("String(new DOMMatrix([1, 2, 3, 4, 5, 6]).inverse())", "matrix(-2, 1, 1.5, -0.5, 1, -2)"),
            ("String(new DOMMatrix().translate(3, 4).scale(2).translateSelf(1, 1))", "matrix(2, 0, 0, 2, 5, 6)"),
            ("new DOMMatrix().rotate(90).transformPoint({ x: 1 }).y", "1"),
            ("const m = new DOMMatrix(); m.e = 7; m.m41 + ' ' + m.is2D", "7 true"),
            ("const d = new DOMMatrix().translate(0, 0, 5); d.is2D + ' ' + d.m43 + ' ' + String(d).slice(0, 9)", "false 5 matrix3d("),
            ("DOMPoint.fromPoint({ x: 2 }).matrixTransform({ a: 3 }).x", "6"),
            ("const g = c.getContext('2d'); g.translate(2, 3); g.getTransform() instanceof DOMMatrix && g.getTransform().f", "3"),
            ("try { new DOMMatrix('nonsense(1)') } catch (e) { e.name }", "SyntaxError"),
            ("new DOMMatrix([0, 0, 0, 0, 0, 0]).inverse().is2D", "false"),
        ],
    );
}

#[test]
fn scripts_that_throw_reach_the_window_too() {
    let mut r = rt("<body></body>");
    run(&mut r, "window.onerror = (m, src, line, col, e) => { window.got = m + '|' + (e instanceof RangeError); };");
    r.run_script(None, "throw new RangeError('z')", "test");
    assert_eq!(errors(&mut r).len(), 1);
    expect(&mut r, &[("got", "Uncaught RangeError: z|true")]);
}

#[test]
fn url_parts_and_search_params_stay_together() {
    let mut r = rt("<body></body>");
    expect(
        &mut r,
        &[
            (
                "var u = new URL('https://me:pw@a.test:81/p?x=1#h'); u.searchParams.set('y', 'a b'); u.href",
                "https://me:pw@a.test:81/p?x=1&y=a+b#h",
            ),
            ("u.search = '?z=2'; u.searchParams.get('z') + u.searchParams.size", "21"),
            ("u.port = ''; u.hash = ''; u.pathname = 'q r'; u.username + u.host + u.pathname + u.hash", "mea.test/q%20r"),
            ("u.host = 'b.test'; u.protocol = 'http'; u.toString()", "http://me:pw@b.test/q%20r?z=2"),
            ("URL.parse('::') + ':' + (new URL('/x?', 'https://a.test').search === '')", "null:true"),
        ],
    );
}

#[test]
fn listeners_can_be_removed_by_a_signal() {
    let mut r = rt("<body></body>");
    expect(
        &mut r,
        &[(
            "var n = 0, ac = new AbortController(); addEventListener('q', () => n++, { signal: ac.signal });
              dispatchEvent(new Event('q')); ac.abort(); dispatchEvent(new Event('q')); addEventListener('q', () => n++, { signal: ac.signal });
              dispatchEvent(new Event('q')); n",
            "1",
        )],
    );
}

#[test]
fn absent_features_look_absent() {
    // x.com reads `navigator.serviceWorker.controller` if the property exists at all.
    let mut r = rt("<body></body>");
    expect(&mut r, &[("['serviceWorker' in navigator, 'mediaDevices' in navigator].join()", "false,false")]);
}

#[test]
fn text_decoder_knows_the_web_encodings() {
    let mut r = rt("<body></body>");
    expect(
        &mut r,
        &[
            ("new TextDecoder('latin1').encoding + new TextDecoder('utf-16').decode(new Uint8Array([65, 0]))", "windows-1252A"),
            (
                "var d = new TextDecoder(); [[0xe2], [0x82], [0xac, 0x41]].map((b) => d.decode(new Uint8Array(b), { stream: true })).join('|')",
                "||€A",
            ),
            ("try { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([255])) } catch (e) { e.name }", "TypeError"),
            ("try { new TextDecoder('nope') } catch (e) { e.name }", "RangeError"),
        ],
    );
}

#[test]
fn media_queries_report_changes() {
    let mut r = rt("<body></body>");
    run(
        &mut r,
        "var m = matchMedia('(max-width: 600px)'), log = []; m.addEventListener('change', (e) => log.push(e.matches)); m.onchange = () => log.push('on');",
    );
    r.set_viewport(500.0, 700.0);
    r.set_layout([], (500.0, 700.0));
    r.set_viewport(400.0, 700.0);
    r.set_layout([], (400.0, 700.0));
    r.set_viewport(900.0, 700.0);
    r.set_layout([], (900.0, 700.0));
    expect(&mut r, &[("log.join() + (m instanceof MediaQueryList)", "true,on,false,ontrue")]);
}

#[test]
fn document_fonts_is_a_set_of_faces() {
    let mut r = rt("<style>@font-face { font-family: 'Brand'; src: url(b.woff2) format('woff2'); font-weight: 700 }</style>");
    expect(
        &mut r,
        &[
            ("[...document.fonts].map((f) => f.family + f.weight + f.status).join()", "Brand700unloaded"),
            ("document.fonts.check('12px Brand') + ':' + document.fonts.check('12px serif')", "false:true"),
            (
                "var f = new FontFace('Mine', 'url(m.woff2)'); document.fonts.add(f); document.fonts.size + ':' + document.fonts.has(f)",
                "2:true",
            ),
            ("document.adoptedStyleSheets.length", "0"),
        ],
    );
    assert!(r.with_document(|d| d.adopted_sheets(oxide_html::Document::ROOT).any(|css| css.contains("m.woff2"))));
    run(&mut r, "document.fonts.load('700 12px Brand').then((l) => { window.got = l[0].status; });");
    let id = r.take_requests().iter().find_map(|q| match q {
        crate::HostRequest::Fetch { id, url, .. } if url.ends_with("b.woff2") => Some(*id),
        _ => None,
    });
    r.complete_fetch(id.unwrap(), Ok(crate::FetchResponse { status: 200, ..Default::default() }));
    // The browser still has to lay the page out with it: until then nothing can be measured.
    expect(&mut r, &[("typeof got", "undefined")]);
    let lay_out = |r: &mut Runtime, coming| {
        let revision = crate::natives::with(|st| st.revision_now());
        let geometry = oxide_layout::Geometry { fonts_coming: coming, ..Default::default() };
        r.set_geometry(revision, u64::MAX, std::sync::Arc::new(geometry), (900.0, 700.0));
    };
    lay_out(&mut r, true);
    expect(&mut r, &[("typeof got", "undefined")]);
    lay_out(&mut r, false);
    expect(&mut r, &[("got", "loaded")]);
}

#[test]
fn inline_styles_keep_urls_priorities_and_names() {
    let mut r = rt("<p id=p style=\"background: url(data:image/png;base64,AA==); --Big: 1\"></p>");
    run(&mut r, "var st = document.getElementById('p').style;");
    expect(
        &mut r,
        &[
            ("st.background + '|' + st.getPropertyValue('--Big')", "url(data:image/png;base64,AA==)|1"),
            ("st.setProperty('color', 'red', 'important'); st.color + st.getPropertyPriority('color') + st.length", "redimportant3"),
            ("st.cssText.endsWith('color: red !important;') && st instanceof CSSStyleDeclaration && 'color' in st", "true"),
        ],
    );
}

#[test]
fn controls_validate() {
    let mut r = rt("<form><input name=a required><input name=b type=email value=x><input name=c pattern='[0-9]+' value=12></form>");
    run(&mut r, "var f = document.forms[0], bad = []; f.addEventListener('invalid', (e) => bad.push(e.target.name), true);");
    expect(
        &mut r,
        &[
            ("f.checkValidity() + bad.join()", "falsea,b"),
            ("f.elements.a.validity.valueMissing + ':' + f.elements.c.validity.valid", "true:true"),
            ("f.elements.a.value = 'z'; f.elements.b.value = 'a@b.c'; f.checkValidity()", "true"),
            ("f.elements.a.setCustomValidity('no'); f.elements.a.validationMessage", "no"),
        ],
    );
}

#[test]
fn urls_resolve_against_the_base_element() {
    let mut r = rt("<head><base href='/other/'></head><a id=a href=x>");
    expect(
        &mut r,
        &[("document.getElementById('a').href + ' ' + document.baseURI", "https://example.test/other/x https://example.test/other/")],
    );
}

#[test]
fn page_objects_keep_their_own_property_names() {
    // reddit's components set `this.__id`, which was the DOM wrappers' own field.
    let mut r = rt("<my-el></my-el>");
    run(&mut r, "customElements.define('my-el', class extends HTMLElement { constructor() { super(); this.__id = 'mine'; } });");
    expect(&mut r, &[("document.querySelector('my-el').__id + document.querySelector('my-el').localName", "minemy-el")]);
}

#[test]
fn scripts_run_from_blob_urls() {
    let mut r = rt("<body></body>");
    run(
        &mut r,
        "window.log = []; const s = document.createElement('script'); s.src = URL.createObjectURL(new Blob(['log.push(\"ran\")']));
         s.onload = () => log.push('load'); document.body.append(s);",
    );
    expect(&mut r, &[("log.join()", "ran,load")]);
}

#[test]
fn digests_match_the_standard() {
    // imdb hashes its session ids with `crypto.subtle.digest`.
    let mut r = rt("<body></body>");
    run(
        &mut r,
        "const hex = (b) => [...new Uint8Array(b)].map((x) => x.toString(16).padStart(2, '0')).join('');
         crypto.subtle.digest('SHA-256', new TextEncoder().encode('abc')).then((b) => { window.a = hex(b); });
         crypto.subtle.digest({ name: 'sha-1' }, new ArrayBuffer(0)).then((b) => { window.b = hex(b); });
         crypto.subtle.digest('MD5', new ArrayBuffer(0)).catch((e) => { window.c = e.name; });",
    );
    expect(
        &mut r,
        &[
            ("a", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            ("b + c", "da39a3ee5e6b4b0d3255bfef95601890afd80709NotSupportedError"),
        ],
    );
}

#[test]
fn dataset_and_plugins_have_their_interfaces() {
    // instagram tests `instanceof DOMStringMap`; chartbeat walks `navigator.plugins`.
    let mut r = rt("<p id=p data-a-b=1></p>");
    expect(
        &mut r,
        &[(
            "[document.getElementById('p').dataset instanceof DOMStringMap, Object.keys(document.getElementById('p').dataset), navigator.plugins.length].join()",
            "true,aB,0",
        )],
    );
}

#[test]
fn inner_html_depends_on_the_element() {
    // BBC adds a consent stub with `script.innerHTML = code`; its `r<t` became a tag.
    let mut r = rt("<body><svg id=s></svg><table><tbody id=t></tbody></table><textarea id=a></textarea></body>");
    run(
        &mut r,
        "window.n = 0;
         const s = document.createElement('script');
         s.innerHTML = 'for (var i=0,t=3;i<t;i++) n++; n += \"&amp;\".length';
         document.body.append(s);
         const $ = (i) => document.getElementById(i);
         $('s').innerHTML = '<path d=\"M0 0\"/><g><rect/><rect/></g>';
         $('t').innerHTML = '<tr><td>1<td>2</tr><tr><td>3';
         $('a').innerHTML = '<b>x</b> &lt;';",
    );
    expect(
        &mut r,
        &[
            ("n", "8"),
            ("s.childNodes.length", "1"),
            ("[...$('s').children].map((e) => e.localName + e.children.length).join()", "path0,g2"),
            ("[...$('t').children].map((e) => e.localName + e.children.length).join()", "tr2,tr1"),
            ("$('a').value + $('a').children.length", "<b>x</b> <0"),
        ],
    );
}

#[test]
fn resize_handlers_measure_the_new_layout() {
    // YouTube sizes its video from the player's box when the window changes.
    let mut r = rt("<div id=d></div>");
    let d = r.with_document(|doc| {
        doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| &*e.name == "div")).unwrap()
    });
    r.set_layout([(d, [0.0, 0.0, 800.0, 10.0])], (800.0, 600.0));
    run(
        &mut r,
        "window.seen = []; addEventListener('resize', () => seen.push(innerWidth + ':' + document.getElementById('d').offsetWidth));",
    );
    r.set_viewport(500.0, 600.0);
    expect(&mut r, &[("seen.length", "0")]);
    r.set_layout([(d, [0.0, 0.0, 500.0, 10.0])], (500.0, 600.0));
    r.set_layout([(d, [0.0, 0.0, 500.0, 10.0])], (500.0, 600.0));
    expect(&mut r, &[("seen.join()", "500:500")]);
}

#[test]
fn measuring_after_new_rules_lays_the_page_out() {
    // Twitch adds the rules for a tag's classes while it makes the tag, and measures it
    // before the browser gets to lay it out.
    let mut r = rt(
        "<!doctype html><style>body{margin:0}</style><style id=s></style><div id=a><div id=b class=tag><b style='display:inline-block;width:30px'>x</b></div></div>",
    );
    r.set_viewport(1000.0, 600.0);
    let b = find_id(&r, "b");
    r.set_layout([(b, [0.0, 0.0, 1000.0, 10.0])], (1000.0, 600.0));
    run(&mut r, "window.width = () => document.getElementById('b').getBoundingClientRect().width;");
    expect(&mut r, &[("width()", "1000")]);
    // In one go: rules are handed over later than that by themselves.
    expect(&mut r, &[("(document.getElementById('s').sheet.insertRule('.tag{display:inline-block}', 0), width())", "30")]);
}

#[test]
fn measuring_what_was_just_restyled_lays_it_out() {
    // YouTube's watch page: a custom property on the page narrows the sidebar, and the
    // player is measured right after. It read the size of the layout before.
    let mut r = rt("<!doctype html><style>body{margin:0} #page{display:flex;--side:400px} #main{flex:1} #side{width:var(--side)}</style>
         <div id=page><div id=main><div id=player style='height:10px'></div></div><div id=side></div></div>");
    r.set_viewport(1000.0, 600.0);
    let (player, side) = (find_id(&r, "player"), find_id(&r, "side"));
    r.set_layout([(player, [0.0, 0.0, 600.0, 10.0]), (side, [600.0, 0.0, 400.0, 10.0])], (1000.0, 600.0));
    let old = r.with_document(|d| d.revision);
    run(
        &mut r,
        "window.page = document.getElementById('page'); window.w = (id) => document.getElementById(id).getBoundingClientRect().width;",
    );
    expect(&mut r, &[("w('player')", "600"), ("(page.style.setProperty('--side', '300px'), w('player') + ':' + w('side'))", "700:300")]);
    // Attributes count as far as rules select on them (`[fullscreen]`, there).
    run(&mut r, "document.querySelector('style').textContent += '#page[wide] { --side: 100px !important } '; w('player');");
    expect(&mut r, &[("(page.setAttribute('wide', ''), w('player'))", "900"), ("(page.removeAttribute('wide'), w('player'))", "700")]);
    // A layout of the document before that comes too late to count; the next one counts.
    assert!(r.take_dirty());
    // Observers see only finished layouts, not what a script measured in between.
    run(
        &mut r,
        "window.sizes = []; new ResizeObserver((e) => sizes.push(e[0].contentRect.width)).observe(document.getElementById('player'));",
    );
    r.set_layout_of(old, [(player, [0.0, 0.0, 600.0, 10.0])], (1000.0, 600.0));
    expect(&mut r, &[("w('player')", "700"), ("sizes.join()", "600")]);
    r.set_layout_of(old + 1, [(player, [0.0, 0.0, 701.0, 10.0])], (1000.0, 600.0));
    expect(&mut r, &[("w('player')", "701"), ("sizes.join()", "600,701")]);
    // `resize` comes with the next layout, which may still be one for the old size: its
    // handler measures the new size. The browser's layout of that counts, though the
    // document is the same.
    run(&mut r, "window.onresize = () => { window.seen = w('player'); };");
    r.take_dirty();
    let now = r.with_document(|d| d.revision);
    r.set_viewport(800.0, 600.0);
    r.set_layout_of(now, [(player, [0.0, 0.0, 700.0, 10.0])], (1000.0, 600.0));
    expect(&mut r, &[("seen", "500")]);
    r.set_layout_of(now, [(player, [0.0, 0.0, 501.0, 10.0])], (800.0, 600.0));
    expect(&mut r, &[("w('player')", "501")]);
}

#[test]
fn what_changed_inside_or_beside_a_box_counts_when_it_is_measured() {
    // CNN's menu hides its entries from the last until the rest fits: it went on forever.
    let mut r = rt("<!doctype html><style>body{margin:0} #row{display:flex} #menu{display:flex;flex:none} i{width:100px;height:10px} #off{display:none;height:7px}</style>
         <div id=row><div id=menu><i></i><i></i><i></i><i></i></div></div><div id=off></div><div id=last>x</div>");
    r.set_viewport(1000.0, 600.0);
    run(&mut r, "window.id = (i) => document.getElementById(i); window.box = (i) => id(i).getBoundingClientRect();");
    let (menu, last) = (find_id(&r, "menu"), find_id(&r, "last"));
    r.set_layout([(menu, [0.0, 0.0, 400.0, 10.0]), (last, [0.0, 10.0, 1000.0, 20.0])], (1000.0, 30.0));
    let fit = "(() => { const all = [...document.querySelectorAll('i')]; let n = 0;
         while (box('menu').width > 250 && n < 5000) { const e = all[all.length - 1 - n++ % all.length]; e.style.display = 'none'; }
         return n + ':' + box('menu').width; })()";
    expect(
        &mut r,
        &[
            (fit, "2:200"),
            // What was hidden until now, and what is below it.
            ("(id('off').style.display = 'block', id('off').offsetHeight)", "7"),
            ("(id('off').style.height = '30px', box('last').y)", "40"),
        ],
    );
}

#[test]
fn custom_element_reactions_run_once_each_and_in_order() {
    // An element reached twice (its container's callback re-inserts it while it still
    // waits for its own) was connected twice: YouTube's Subscribe button drew its
    // contents double.
    let mut r = rt("<body><div id=a></div><div id=b></div></body>");
    run(
        &mut r,
        "window.log = [];
         customElements.define('x-in', class extends HTMLElement {
           static observedAttributes = ['k'];
           connectedCallback() { log.push('in+'); }
           disconnectedCallback() { log.push('in-'); }
           attributeChangedCallback(n, o, v) { log.push(o + '>' + v); }
         });
         customElements.define('x-out', class extends HTMLElement {
           connectedCallback() { log.push('out+'); const c = this.firstChild; c.setAttribute('k', 1); c.remove(); this.appendChild(c); log.push('end'); }
         });
         window.take = () => log.splice(0).join();
         window.out = document.createElement('x-out'); out.appendChild(document.createElement('x-in'));
         document.getElementById('a').appendChild(out);",
    );
    expect(
        &mut r,
        &[
            // What waited for the inner element runs before the changes made to it.
            ("take()", "out+,in+,null>1,in-,in+,end"),
            // A move is a removal and an insertion.
            ("(document.getElementById('b').appendChild(out.firstChild), take())", "in-,in+"),
            // Not upgraded yet: attributes, then the connection.
            ("(document.getElementById('a').innerHTML = '<x-in k=2></x-in>', take())", "null>2,in+"),
            // Siblings in tree order.
            ("(document.getElementById('b').innerHTML = '<x-in k=1></x-in><x-in k=2></x-in>', take())", "in-,null>1,in+,null>2,in+"),
        ],
    );
}

#[test]
fn copies_of_custom_elements_are_upgraded_before_the_call_returns() {
    // Polymer stamps a template with `importNode` and then sets properties on what it
    // got. Set before the upgrade they'd hide the class's accessors: YouTube's video
    // title never showed.
    let mut r =
        rt("<body><template id=t><div><x-t></x-t><template><x-t></x-t></template></div></template><div id=live><x-t></x-t></div></body>");
    run(
        &mut r,
        "window.made = 0;
         customElements.define('x-t', class extends HTMLElement {
           constructor() { super(); made++; }
           set text(v) { this.shown = v; }
           connectedCallback() { this.connected = (this.connected || 0) + 1; }
         });
         window.before = made; window.t = document.getElementById('t');
         window.copy = document.importNode(t.content, true); window.x = copy.querySelector('x-t');
         window.afterImport = made; x.text = 'title';",
    );
    expect(
        &mut r,
        &[
            ("before + ':' + afterImport", "1:2"),
            ("x.shown + ':' + Object.hasOwn(x, 'text') + ':' + x.connected", "title:false:undefined"),
            ("(document.body.appendChild(copy), x.connected + ':' + made)", "1:2"),
            // `cloneNode` upgrades copies for the page's document, not a template's contents.
            ("(document.getElementById('live').cloneNode(true), made)", "3"),
            ("(t.content.cloneNode(true), t.cloneNode(true), made)", "3"),
            ("(document.importNode(x, false) instanceof customElements.get('x-t')) + ':' + made", "true:4"),
        ],
    );
}

#[test]
fn elements_are_variables_of_the_window() {
    let mut r = rt("<div id=box></div><form name=login></form><iframe name=inner></iframe><p id=name></p><p id=mine></p><script></script>");
    run(&mut r, "var mine = 1; window.seen = typeof nowhere;");
    expect(
        &mut r,
        &[
            ("box === document.getElementById('box') && window.login === document.forms[0] && 'box' in window", "true"),
            ("frames.inner === document.querySelector('iframe').contentWindow", "true"),
            ("[mine, seen, 'nowhere' in window, typeof window.nowhere].join()", "1,undefined,false,undefined"),
            ("(() => { const d = document.createElement('i'); d.id = 'later'; document.body.append(d); return later === d; })()", "true"),
            ("(box = 5, window.box)", "5"),
        ],
    );
}

#[test]
fn body_handlers_are_the_windows_and_inline_code_sees_its_element() {
    let mut r = rt(
        "<body onload=\"window.log = 'load' + (this === window)\"><form id=f><input id=i value=v onclick=\"value += f.id + elements.length + (this === i)\"></form>",
    );
    r.lifecycle("interactive");
    r.lifecycle("complete");
    run(
        &mut r,
        "document.getElementById('i').click(); document.body.onresize = () => { log += 'resize'; }; dispatchEvent(new Event('resize'))",
    );
    expect(&mut r, &[("log + document.getElementById('i').value", "loadtrueresizevf1true")]);
}

#[test]
fn a_parsed_document_is_whole() {
    let mut r = rt("<!DOCTYPE html PUBLIC 'p' 's'>");
    expect(
        &mut r,
        &[
            (
                "[document.doctype.publicId, document.doctype.systemId, document.implementation.createDocumentType('a', 'b', 'c').systemId].join()",
                "p,s,c",
            ),
            (
                "(() => { const d = new DOMParser().parseFromString('<title>t</title><link rel=x><p>1<table><tr><td>2', 'text/html');
                  return d.title + d.head.innerHTML + d.body.innerHTML; })()",
                "t<title>t</title><link rel=\"x\"><p>1</p><table><tbody><tr><td>2</td></tr></tbody></table>",
            ),
        ],
    );
}

#[test]
fn selectors_know_scope_definitions_and_placeholders() {
    let mut r = rt("<ul id=u><li><ul><li id=in></li></ul></li></ul><x-late></x-late><input id=q placeholder=Search>");
    expect(
        &mut r,
        &[
            ("document.getElementById('u').querySelectorAll(':scope > li').length", "1"),
            ("document.getElementById('in').closest(':not(:scope)').localName", "ul"),
            ("document.querySelector(':scope').localName", "html"),
            ("document.querySelectorAll('ul:has(ul) > li:has(#in)').length", "1"),
            ("document.querySelector(':not(:defined)').localName", "x-late"),
            ("customElements.define('x-late', class extends HTMLElement {}), document.querySelector(':not(:defined)')", "null"),
            (
                "(() => { const seen = () => q.matches(':placeholder-shown'), a = seen(); q.value = 'x'; const b = seen(); q.value = ''; return [a, b, seen()].join(); })()",
                "true,false,true",
            ),
            ("document.compatMode", "BackCompat"),
        ],
    );
}

#[test]
fn collections_follow_the_document() {
    let mut r = rt("<ul id=u><li class=x>1</li><li class=x name=n>2</li></ul>");
    run(
        &mut r,
        "window.u = document.getElementById('u'); window.x = document.getElementsByClassName('x'); window.li = u.getElementsByTagName('li');
         window.kids = u.children; window.fixed = document.querySelectorAll('.x');",
    );
    expect(
        &mut r,
        &[
            ("[x.length, li.length, kids.length, u.childNodes.length].join()", "2,2,2,2"),
            ("x.n === li[1] && x.namedItem('n') === x.item(1) && 1 in x && !(2 in x)", "true"),
            ("(u.append(document.createElement('li')), [x.length, li.length, kids.length, fixed.length].join())", "2,3,3,2"),
            // The loop that never ends with a list that stays as it is.
            ("(() => { let n = 0; while (x.length && n < 9) { x[0].classList.remove('x'); n++; } return n; })()", "2"),
            ("u.children === kids && Array.from(kids).length + ',' + [...kids].length + ',' + [].concat(kids).length", "3,3,1"),
            ("(() => { while (u.firstChild) u.childNodes[0].remove(); return li.length + kids.length; })()", "0"),
        ],
    );
}

#[test]
fn nodes_only_go_where_they_may() {
    let mut r = rt("<!doctype html><p id=p>t</p>");
    let name = |src: &str| format!("(() => {{ try {{ {src}; return 'fine'; }} catch (e) {{ return e.name; }} }})()");
    for (src, want) in [
        ("p.firstChild.appendChild(document.createElement('b'))", "HierarchyRequestError"),
        ("p.appendChild(document.implementation.createDocumentType('a', '', ''))", "HierarchyRequestError"),
        ("document.appendChild(document.createTextNode('x'))", "HierarchyRequestError"),
        ("p.insertBefore(document.createElement('b'), document.body)", "NotFoundError"),
        ("p.insertBefore(document.createElement('b'), p.firstChild)", "fine"),
    ] {
        expect(&mut r, &[(&name(src), want)]);
    }
}

/// Nothing is asked for twice because the window is only known later; and `load` waits.
#[test]
fn the_first_choice_is_the_right_one() {
    let doc = oxide_html::parse("<img srcset='/small.png 1x, /large.png 2x'><img loading=lazy src=/lazy.png>");
    let media = oxide_css::media::MediaContext { device_pixel_ratio: 2.0, ..Default::default() };
    let mut r = Runtime::with_media(doc, "https://example.test/".parse().unwrap(), media);
    r.set_media(media);
    let asked = |r: &mut Runtime| -> Vec<String> {
        let image = |q| if let crate::HostRequest::LoadImage { url } = q { Some(url) } else { None };
        r.take_requests().into_iter().filter_map(image).collect()
    };
    assert_eq!(asked(&mut r), ["https://example.test/large.png"]);
    assert!(r.images_pending());
    r.image_loaded("https://example.test/large.png", None, 1);
    assert!(!r.images_pending());
    // The lazy one once it is near, or not lazy any more.
    r.eval("document.images[1].loading = 'eager'").unwrap();
    assert_eq!(asked(&mut r), ["https://example.test/lazy.png"]);
    assert!(r.images_pending());
    assert!(r.image_came().is_none());
    r.image_loaded("https://example.test/lazy.png", Some((3.0, 2.0)), 1);
    assert!(r.image_came().is_some(), "load waits for a layout with it");
    let nothing = std::sync::Arc::<oxide_layout::Geometry>::default();
    r.set_geometry(0, 0, nothing.clone(), (800.0, 600.0));
    assert!(r.image_came().is_some(), "this one is older");
    r.set_geometry(0, 1, nothing, (800.0, 600.0));
    assert!(r.image_came().is_none());
    r.image_loaded("https://example.test/lazy.png", Some((3.0, 2.0)), 1);
    assert!(r.image_came().is_none(), "the layout with it came first");
    // Addresses that lead nowhere.
    r.eval(
        "window.bad = []; for (const [k, v] of Object.entries({ empty: '', broken: 'http://[' })) {
           const i = new Image(); i.onerror = () => bad.push(k); i.onload = () => bad.push('load'); i.src = v; }
         const n = new Image(); n.onerror = () => bad.push('none'); n.srcset = '';",
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(15));
    r.run_timers(std::time::Instant::now());
    assert_eq!(r.eval("bad.join()").unwrap(), "empty,broken");
    // Not in a document that loads nothing, but once it comes into this one.
    r.eval(
        "bad = []; const d = document.implementation.createHTMLDocument(''), late = d.createElement('img');
         late.onerror = () => bad.push('late'); d.body.appendChild(late); late.src = ''; document.body.appendChild(late);",
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(15));
    r.run_timers(std::time::Instant::now());
    assert_eq!(r.eval("bad.join()").unwrap(), "late");
}

#[test]
fn pictures_with_a_choice() {
    let mut r = rt("<body><picture id=pic><source type=image/nope srcset=/no.png><source media='(min-width: 2000px)' srcset=/wide.png>\
        <img id=p src=/small.png srcset='/small.png 1x, /large.png 2x'></picture>\
        <img id=w srcset='/a300.png 300w, /a900.png 900w' sizes='(min-width: 1000px) 800px, 100px'></body>");
    let urls = |r: &mut Runtime| -> Vec<String> {
        let asked =
            r.take_requests().into_iter().filter_map(|q| if let crate::HostRequest::LoadImage { url } = q { Some(url) } else { None });
        asked.map(|u| u.rsplit('/').next().unwrap().to_string()).collect()
    };
    assert_eq!(urls(&mut r), ["small.png", "a900.png"]);
    r.image_loaded("https://example.test/a900.png", Some((900.0, 450.0)), 1);
    run(
        &mut r,
        "window.p = document.getElementById('p'); window.w = document.getElementById('w'); window.seen = [];
        p.onload = () => seen.push(p.currentSrc.split('/').pop() + ':' + p.naturalWidth); p.onerror = () => seen.push('error');",
    );
    // 900 pixels for 800 px: the picture's own size is as if it filled them.
    assert_eq!(r.eval("[w.currentSrc.split('/').pop(), w.naturalWidth, w.naturalHeight, w.src].join()").unwrap(), "a900.png,800,400,");
    // A denser window takes the other one, and one that can be wide the <source>'s.
    let mut media = oxide_css::media::MediaContext { device_pixel_ratio: 2.0, width: 1024.0, height: 768.0, ..Default::default() };
    r.set_media(media);
    assert_eq!(urls(&mut r), ["large.png"]);
    r.image_loaded("https://example.test/large.png", Some((200.0, 100.0)), 1);
    assert_eq!(r.eval("seen.join()").unwrap(), "large.png:100");
    media.device_pixel_ratio = 1.0;
    r.set_media(media);
    r.set_viewport(2500.0, 768.0);
    r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(250));
    assert_eq!(urls(&mut r), ["wide.png"]);
    // Changes of the elements around it count as well.
    run(&mut r, "document.querySelector('source[media]').remove(); p.srcset = '/other.png 1x'");
    assert_eq!(urls(&mut r).last().unwrap(), "other.png");
    run(&mut r, "const s = document.createElement('source'); s.srcset = '/first.png'; pic.prepend(s); w.sizes = '10px'");
    assert_eq!(urls(&mut r), ["first.png", "a300.png"]);
    assert_eq!(r.eval("p.currentSrc + p.complete").unwrap(), "https://example.test/first.pngfalse");
    // One from a document that loads nothing is asked for when it comes into the page.
    run(
        &mut r,
        "window.d = new DOMParser().parseFromString('<p><img src=/moved.png></p>', 'text/html').querySelector('p');
        d.firstChild.sizes = '1px'",
    );
    assert_eq!(urls(&mut r), [""; 0]);
    run(&mut r, "document.body.append(d)");
    assert_eq!(urls(&mut r), ["moved.png"]);
}

#[test]
fn ranges_follow_the_document() {
    let mut r = rt("<body><p id=p>one <b>two</b> three</p><p id=q>last</p></body>");
    run(
        &mut r,
        "window.p = document.getElementById('p'); window.q = document.getElementById('q');
         window.at = (g) => [g.startContainer.data ?? g.startContainer.nodeName, g.startOffset, g.endContainer.data ?? g.endContainer.nodeName, g.endOffset].join();
         window.rg = document.createRange(); rg.setStart(p.firstChild, 2); rg.setEnd(p.lastChild, 3);",
    );
    let steps = [
        ("p.firstChild.insertData(0, 'xx'); at(rg)", "xxone ,4, three,3"),
        ("p.lastChild.data = 'new'; at(rg)", "xxone ,4,new,0"),
        ("rg.setEnd(p, 2); p.prepend('é', document.createElement('i')); at(rg)", "xxone ,4,P,4"),
        ("const rest = p.childNodes[2].splitText(3); at(rg) + ':' + p.childNodes.length", "ne ,1,P,5:6"),
        ("rest.previousSibling.data = 'xxo'; p.normalize(); at(rg)", "xxone ,4,P,4"),
        ("q.append(p.querySelector('b')); at(rg)", "xxone ,4,P,3"),
        ("p.childNodes[2].remove(); at(rg)", "P,2,P,2"),
        ("rg.selectNodeContents(q.querySelector('b')); q.innerHTML = 'gone'; at(rg)", "P,0,P,0"),
    ];
    for (src, want) in steps {
        assert_eq!(r.eval(src).unwrap_or_else(|e| e), want, "{src}");
    }
}

#[test]
fn a_page_that_changes_as_it_is_selected_in_breaks_nothing() {
    let mut r = rt("<body><p id=p>hello world</p><p id=q>last<!--note--></p></body>");
    let first = r.with_document(|d| {
        d.descendants(oxide_html::Document::ROOT).find(|&n| matches!(d.node(n).data, oxide_html::NodeData::Text(_))).unwrap()
    });
    run(
        &mut r,
        "window.p = document.getElementById('p'); window.s = getSelection(); p.addEventListener('selectstart', () => { p.firstChild.data = 'hi'; });",
    );
    r.text_selected(Some(((first, 0), (first, 11))));
    assert_eq!(r.eval("s.toString()").unwrap(), "hi");
    run(&mut r, "s.removeAllRanges(); p.addEventListener('selectstart', () => p.firstChild.remove());");
    r.text_selected(Some(((first, 0), (first, 2))));
    assert_eq!(r.eval("s.rangeCount").unwrap(), "0");
    // A comment has no text to see, but there is some before it.
    r.take_requests();
    run(&mut r, "window.q = document.getElementById('q'); s.setBaseAndExtent(q.firstChild, 1, q.lastChild, 2);");
    let told = r.take_requests().into_iter().find_map(|q| if let crate::HostRequest::Select(s) = q { s } else { None });
    assert_eq!(told.map(|((_, a), (_, b))| (a, b)), Some((1, 4)));
}

#[test]
fn the_selection_is_what_the_user_sees() {
    let mut r = rt("<body><p id=p>a😀b <b>two</b></p><p id=q>last</p><div id=h></div></body>");
    let text = |r: &Runtime, i: usize| {
        r.with_document(|d| {
            d.descendants(oxide_html::Document::ROOT).filter(|&n| matches!(d.node(n).data, oxide_html::NodeData::Text(_))).nth(i).unwrap()
        })
    };
    let news = |r: &mut Runtime| {
        r.take_requests().into_iter().filter_map(|q| if let crate::HostRequest::Select(s) = q { Some(s) } else { None }).collect::<Vec<_>>()
    };
    run(
        &mut r,
        "window.log = []; for (const t of ['selectstart', 'selectionchange']) document.addEventListener(t, (e) => log.push(t));
         window.s = getSelection(); window.p = document.getElementById('p');",
    );
    let (a, b) = (text(&r, 0), text(&r, 1));
    // Backwards, from the middle of “two”.
    r.text_selected(Some(((b, 1), (a, 2))));
    r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(20));
    assert_eq!(
        r.eval("[s.toString(), s.anchorOffset, s.focusOffset, s.direction, s.type, log].join()").unwrap(),
        "b t,1,3,backward,Range,selectstart,selectionchange"
    );
    assert_eq!(news(&mut r), [], "the browser knows");
    // Scripts change it, and the browser hears of that once.
    run(&mut r, "s.selectAllChildren(p.lastChild); s.extend(document.getElementById('q').firstChild, 2);");
    let q = text(&r, 2);
    assert_eq!(news(&mut r), [Some(((b, 0), (q, 2)))]);
    assert_eq!(news(&mut r), []);
    run(&mut r, "p.lastChild.remove();");
    assert_eq!(r.eval("s.anchorNode === p && s.toString()").unwrap(), "la");
    assert_eq!(news(&mut r), [Some(((q, 0), (q, 2)))], "it follows the page");
    run(&mut r, "s.removeAllRanges()");
    assert_eq!(news(&mut r), [None]);
    // Where there is no text, none is selected; and nothing is where it can't be seen.
    run(&mut r, "s.selectAllChildren(document.getElementById('h'));");
    run(&mut r, "s.selectAllChildren(document.body); s.getRangeAt(0).selectNodeContents(document.createElement('p'));");
    assert_eq!((news(&mut r), r.eval("s.rangeCount").unwrap().as_str()), (vec![], "0"), "it knew of none before");
    run(
        &mut r,
        "window.t = document.createTextNode('hello'); p.append(t);
         window.threw = (f) => { try { f(); return ''; } catch (e) { return e.name; } };",
    );
    let odd = "[threw(() => t.splitText(-1)), t.data, t.nextSibling, threw(() => s.setBaseAndExtent(document.body, 0, document.implementation.createDocumentType('a', '', ''), 0)),
        threw(() => new Range().comparePoint(document, -1)), threw(() => new Range().isPointInRange(document, 99))].join()";
    assert_eq!(r.eval(odd).unwrap(), "IndexSizeError,hello,,,IndexSizeError,IndexSizeError");
    // An attribute is in no tree, but a range can be in it.
    let attr = "const e = document.createElement('i'); e.setAttribute('x', 'abc'); const at = e.getAttributeNode('x'), ra = new Range();
        ra.setStart(at, 0); ra.deleteContents();
        [ra.startContainer === at, ra.commonAncestorContainer === at, ra.endOffset, threw(() => ra.insertNode(e)), threw(() => ra.setEnd(at, 1)),
         ra.intersectsNode(at), ra.intersectsNode(p)].join()";
    assert_eq!(r.eval(attr).unwrap(), "true,true,0,HierarchyRequestError,IndexSizeError,true,false");
    // A page that takes the press keeps what is selected; one that refuses has nothing new.
    run(&mut r, "s.selectAllChildren(p); document.onselectstart = (e) => e.preventDefault(); s.collapse(p, 0);");
    r.text_selected(Some(((a, 0), (a, 1))));
    assert_eq!(r.eval("s.type").unwrap(), "Caret");
    assert!(r.take_requests().contains(&crate::HostRequest::PressTaken));
}

#[test]
fn slots_say_what_they_are_given_and_hear_of_it() {
    let mut r = rt("<x-a id=one><b id=b slot=m>m</b>text</x-a>");
    run(
        &mut r,
        "window.log = []; window.one = document.getElementById('one');
         class A extends HTMLElement {
           connectedCallback() {
             const s = this.attachShadow({ mode: 'open' });
             s.addEventListener('slotchange', (e) => log.push('root ' + e.target.name + e.target.assignedNodes().length));
             s.innerHTML = '<div><slot name=m></slot></div><slot></slot><slot name=n>else</slot>';
             for (const slot of s.querySelectorAll('slot')) slot.onslotchange = () => log.push(slot.name || 'rest');
           }
         }
         customElements.define('x-a', A);
         one.addEventListener('slotchange', () => log.push('outside'));",
    );
    assert_eq!(r.eval("log.splice(0).join()").unwrap(), "m,root m1,rest,root 1", "n shows its own content still");
    run(&mut r, "window.u = document.createElement('u'); u.slot = 'n'; one.append(u); u.remove(); one.append(u);");
    assert_eq!(r.eval("log.splice(0).join()").unwrap(), "n,root n1", "once for all changes");
    run(&mut r, "u.slot = 'm';");
    assert_eq!(r.eval("log.splice(0).join()").unwrap(), "m,root m2,n,root n0");
    run(&mut r, "one.shadowRoot.querySelector('slot').name = 'q'; b.textContent = 'other';");
    assert_eq!(r.eval("log.splice(0).join()").unwrap(), "q,root q0");
    // Events pass by where a node is shown, and it is what they are about there too.
    run(
        &mut r,
        "one.shadowRoot.querySelector('slot').name = 'm'; const d = one.shadowRoot.querySelector('div');
         const say = (n) => (e) => log.push(n + ' ' + (e.target.id || e.target.localName));
         d.addEventListener('ping', say('div')); one.addEventListener('ping', say('host')); document.body.addEventListener('ping', say('body'));",
    );
    run(&mut r, "log.length = 0; b.dispatchEvent(new Event('ping', { bubbles: true }));");
    assert_eq!(r.eval("log.splice(0).join()").unwrap(), "div b,host b,body b");
    run(&mut r, "one.shadowRoot.querySelector('div').dispatchEvent(new Event('ping', { bubbles: true }));");
    assert_eq!(r.eval("log.splice(0).join()").unwrap(), "div div", "not composed: it stays in the shadow tree");
    run(&mut r, "one.shadowRoot.querySelector('div').dispatchEvent(new Event('ping', { bubbles: true, composed: true }));");
    assert_eq!(r.eval("log.splice(0).join()").unwrap(), "div div,host one,body one");
}

#[test]
fn document_fonts_takes_the_faces_a_text_would_use() {
    let mut r = rt("<style>\
        @font-face { font-family: B; src: url(1.woff2); font-weight: 400 } \
        @font-face { font-family: B; src: url(2.woff2); font-weight: 600 900 } \
        @font-face { font-family: B; src: url(3.woff2); font-style: italic } \
        @font-face { font-family: B; src: url(4.woff2); unicode-range: U+4?? } \
        @font-face { font-family: C; src: url(5.woff2) }</style>");
    run(&mut r, "var got = (f, t) => document.fonts._matching(f, t).map((f) => /\\d/.exec(f._src)[0]).join();");
    expect(
        &mut r,
        &[
            ("got('1em B')", "1"),
            ("got('bold 1em B')", "2"),
            ("got('500 10px B, C')", "1,5"),
            ("got('italic bold 10px/1.5 \"B\"')", "3"),
            ("got('1em B', '\u{44f}a')", "1,4"),
            ("got('1em D') + document.fonts.check('1em D')", "true"),
        ],
    );
}
