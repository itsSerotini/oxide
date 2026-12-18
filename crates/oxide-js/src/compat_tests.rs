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
