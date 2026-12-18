//! Reductions of what real sites (Google, YouTube) need from the platform: each test
//! is a small, spec-shaped check of an API a site's scripts were seen to use.

use url::Url;

use crate::{LogLevel, Runtime, ScriptEngine};

fn rt(html: &str) -> Runtime {
    Runtime::new(oxide_html::parse(html), Url::parse("https://example.test/dir/page.html").unwrap(), (1024.0, 768.0))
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
        ("document.createElement('script').async + ':' + document.createElement('button').type", "false:submit"),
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
