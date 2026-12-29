//! What scripts see of animations: values that move, `element.animate()`, and the styles
//! transitions start from.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_css::animate::{Prop, Restyled, Timeline, Val, clock};
use oxide_css::{StyleContext, Stylesheet, compute_styles};
use oxide_html::{Document, NodeId};
use url::Url;

use crate::{LogLevel, Runtime};

fn rt(html: &str) -> Runtime {
    let doc = oxide_html::parse(html);
    let mut r = Runtime::new(doc.clone(), Url::parse("https://example.test/").unwrap(), (1024.0, 768.0));
    r.shown_as(Arc::new(doc));
    r.run_script(
        None,
        "for (const e of document.querySelectorAll('[id]')) window[e.id] = e; window.css = (e, p) => getComputedStyle(e)[p]",
        "ids",
    );
    r
}

fn run(r: &mut Runtime, src: &str) {
    r.run_script(None, src, "test");
    let errors: Vec<_> = r.take_console().into_iter().filter(|(l, _)| *l == LogLevel::Error).map(|(_, m)| m).collect();
    assert_eq!(errors, Vec::<String>::new());
}

#[track_caller]
fn expect(r: &mut Runtime, code: &str, want: &str) {
    assert_eq!(r.eval(code).unwrap(), want, "{code}");
}

#[track_caller]
fn number(r: &mut Runtime, code: &str) -> f64 {
    r.eval(&format!("String(parseFloat({code}))")).unwrap().parse().unwrap()
}

/// Runs timers for a while, in real time.
fn wait(r: &mut Runtime, ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        r.run_timers(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
    r.run_timers(Instant::now());
}

fn id(r: &Runtime, id: &str) -> NodeId {
    r.with_document(|d| d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap())
}

#[test]
fn values_transition_from_the_style_a_script_looked_at() {
    let mut r = rt("<style>div { transition: opacity 10s linear -5s }</style><div id=a></div><p id=b></p>");
    // Nobody looked in between: it was never visible.
    run(&mut r, "a.style.opacity = 0.2; a.style.opacity = 0.8");
    expect(&mut r, "css(a, 'opacity') > 0.89 && css(a, 'opacity') < 0.91", "true");
    // An element made and looked at, then changed (a drawer opens).
    run(
        &mut r,
        "const n = document.createElement('div'); window.n = n; n.style.opacity = 0; document.body.append(n); n.offsetWidth; n.style.opacity = 1",
    );
    let half = number(&mut r, "css(n, 'opacity')");
    assert!((0.5..0.51).contains(&half), "{half}");
    // The transition is only set afterwards.
    run(&mut r, "b.style.opacity = 0; b.offsetWidth; b.style.transition = 'opacity 10s linear -5s'; b.style.opacity = 1");
    let half = number(&mut r, "css(b, 'opacity')");
    assert!((0.5..0.51).contains(&half), "{half}");
    // The browser hears what was seen, and starts from there.
    let crate::MotionNews { seen, scripts, .. } = r.motion_update(None);
    let b = id(&r, "b");
    let of = |n: NodeId| seen.iter().find(|s| s.0 == n).map(|s| s.1.clone()).unwrap_or_default();
    assert!(of(b).contains(&(Prop::Opacity, Val::Number(0.0))), "{seen:?}");
    assert!(scripts.is_none());
    assert_eq!(r.motion_update(None).seen, []);
    // `transition: none` jumps.
    run(&mut r, "b.style.transition = 'none'; b.style.opacity = 0.3");
    expect(&mut r, "css(b, 'opacity')", "0.3");
}

#[test]
fn what_the_browser_says_runs_shows_in_computed_styles() {
    let html = "<style>@keyframes k { from { width: 0; color: rgb(0, 0, 0) } to { width: 100px; color: rgb(200, 0, 0) } }
        #a { animation: k 10s linear -5s; } #a::before { content: 'x' }</style><div id=a><b id=c></b></div>";
    let mut r = rt(html);
    let doc = oxide_html::parse(html);
    let css = doc.descendants(Document::ROOT).find(|n| doc.element(*n).is_some_and(|e| &*e.name == "style")).unwrap();
    let sheet: Stylesheet = oxide_css::parse_stylesheet(&doc.text_content(css));
    let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
    let mut t = Timeline::default();
    t.restyled(clock(), Restyled { old: None, new: &styles, doc: &doc, seen: &[], scripts: None });
    r.motion_came(0, t.animations().to_send(clock()));
    let w = number(&mut r, "css(a, 'width')");
    assert!((50.0..51.0).contains(&w), "{w}");
    // Inherited, by elements and generated content.
    expect(&mut r, "css(c, 'color') === css(a, 'color') && getComputedStyle(a, '::before').color === css(a, 'color')", "true");
    expect(&mut r, "css(a, 'color')", "rgb(100, 0, 0)");
    // It is over.
    r.motion_came(0, Vec::new());
    run(&mut r, "a.style.animation = 'none'");
    expect(&mut r, "css(c, 'color')", "rgb(0, 0, 0)");
}

#[test]
fn element_animate_plays_and_finishes() {
    let mut r = rt("<div id=a></div>");
    run(
        &mut r,
        "window.log = []; window.x = a.animate([{ opacity: 0 }, { opacity: 0.5 }], { duration: 60, id: 'fade' });
         x.onfinish = (e) => log.push(e.type, e.currentTime, e instanceof AnimationPlaybackEvent);
         x.ready.then((y) => log.push('ready', y === x)); x.finished.then((y) => log.push('finished', y === x))",
    );
    expect(
        &mut r,
        "[x.playState, x.pending, x.id, x instanceof Animation, a.getAnimations()[0] === x, css(a, 'opacity') < 0.2].join()",
        "running,true,fade,true,true,true",
    );
    let scripts = r.motion_update(None).scripts;
    let s = scripts.expect("the browser hears of it");
    assert_eq!((s.len(), s[0].node, s[0].frames.len()), (1, id(&r, "a"), 2));
    assert!(s[0].is_valid() && s[0].frames[1].1 == "opacity:0.5", "{s:?}");
    wait(&mut r, 150);
    expect(
        &mut r,
        "[...log, x.playState, x.currentTime, document.getAnimations().length, css(a, 'opacity')].join()",
        "ready,true,finished,true,finish,60,true,finished,60,0,1",
    );
    assert_eq!(r.motion_update(None).scripts, Some(Vec::new()));
    // With `fill` it stays, until something newer covers it.
    run(&mut r, "window.x = a.animate({ opacity: [1, 0.25] }, { duration: 1, fill: 'forwards' })");
    wait(&mut r, 30);
    expect(&mut r, "css(a, 'opacity') + x.playState + a.getAnimations().length", "0.25finished1");
    run(&mut r, "window.y = a.animate({ opacity: 0.75 }, { duration: 1, fill: 'both' })");
    wait(&mut r, 30);
    expect(&mut r, "[css(a, 'opacity'), x.replaceState, y.replaceState, a.getAnimations().length].join()", "0.75,removed,active,1");
    run(&mut r, "y.cancel()");
    expect(&mut r, "css(a, 'opacity') + y.playState", "1idle");
}

#[test]
fn animations_are_paused_moved_and_reversed() {
    let mut r = rt("<div id=a></div>");
    run(&mut r, "window.x = a.animate({ marginLeft: ['0px', '100px'] }, 10000); x.pause(); x.currentTime = 2500");
    expect(&mut r, "[css(a, 'marginLeft'), x.playState, x.startTime].join()", "25px,paused,");
    run(&mut r, "x.effect.updateTiming({ easing: 'steps(2, end)', direction: 'reverse' })");
    expect(&mut r, "css(a, 'margin-left')", "50px");
    run(
        &mut r,
        "x.effect.updateTiming({ easing: 'linear', direction: 'normal' }); x.effect.setKeyframes([{ marginLeft: '10px' }, { marginLeft: '20px', offset: 0.25 }, { marginLeft: 0 }])",
    );
    expect(&mut r, "css(a, 'margin-left')", "20px");
    run(&mut r, "x.play(); x.reverse()");
    expect(&mut r, "x.playbackRate + x.playState", "-1running");
    run(&mut r, "x.finish()");
    expect(&mut r, "[x.playState, x.currentTime, css(a, 'margin-left')].join()", "finished,0,0px");
    // Its iterations, and what can't be.
    run(
        &mut r,
        "window.y = new Animation(new KeyframeEffect(a, null, { duration: 100, iterations: 3, direction: 'alternate', fill: 'both' })); y.currentTime = 150",
    );
    expect(&mut r, "(({ progress: p, currentIteration: i, endTime: e }) => [p, i, e].join())(y.effect.getComputedTiming())", "0.5,1,300");
    run(&mut r, "y.finish()");
    expect(&mut r, "(({ progress: p, currentIteration: i }) => [p, i].join())(y.effect.getComputedTiming())", "1,2");
    let bad = "[() => a.animate([], { duration: -1 }), () => a.animate([], { easing: 'fast' }), () => a.animate([{ offset: 2 }]), () => a.animate({}, { iterations: Infinity, duration: 1 }).finish()]";
    expect(
        &mut r,
        &format!("{bad}.map((f) => {{ try {{ f(); return 'ok' }} catch (e) {{ return e.name }} }}).join()"),
        "TypeError,TypeError,TypeError,InvalidStateError",
    );
    expect(&mut r, "a.animate([{ opacity: 0 }, {}, { opacity: 1 }]).effect.getKeyframes().map((k) => k.computedOffset).join()", "0,0.5,1");
}

#[test]
fn less_motion_is_a_media_feature() {
    let mut r = rt("<style>@media (prefers-reduced-motion: reduce) { p { width: 5px } }</style><p id=a></p>");
    run(&mut r, "window.m = matchMedia('(prefers-reduced-motion: reduce)'); window.heard = 0; m.addEventListener('change', () => heard++)");
    expect(&mut r, "m.matches", "false");
    r.set_media(oxide_css::media::MediaContext { reduced_motion: true, ..Default::default() });
    expect(&mut r, "[m.matches, heard, css(a, 'width')].join()", "true,1,5px");
}

/// Measuring in a loop keeps to its share of time, and answers all the same.
#[test]
fn a_page_that_looks_all_the_time_is_not_held_up() {
    let mut r = rt(&format!("<style>p {{ transition: width 1s }}</style><div id=a>{}</div>", "<p>x</p>".repeat(3000)));
    let t = Instant::now();
    run(&mut r, "for (let i = 0; i < 3000; i++) { a.style.width = i + 'px'; css(a, 'width') }");
    expect(&mut r, "css(a, 'width')", "2999px");
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn extreme_times_stay_within_what_the_browser_takes() {
    let mut r = rt("<div id=a></div>");
    let extremes = "for (const [time, rate] of [[1e12, 1e9], [-1e12, -1e9], [1e12, 1e-9], [0, 1e9]]) {
        const x = a.animate({ opacity: [0, 1] }, { duration: 1e12, iterations: Infinity });
        x.currentTime = time; x.playbackRate = rate; try { x.currentTime = time } catch {}
    }";
    run(&mut r, extremes);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let scripts = r.motion_update(None).scripts.expect("the browser hears of it");
    assert_eq!(scripts.len(), 4);
    assert!(scripts.iter().all(|s| s.is_valid()), "{:?}", scripts.iter().map(|s| (s.time, s.rate)).collect::<Vec<_>>());
}

/// Pages hear of other languages when there are others, and of Oxide's own when the user's go.
#[test]
fn languages_come_and_go() {
    let mut r = rt("<p>x");
    run(&mut r, "window.heard = 0; onlanguagechange = () => heard++; addEventListener('languagechange', () => heard++)");
    let own = "navigator.language + '|' + navigator.languages + '|' + (navigator.languages === navigator.languages)";
    expect(&mut r, own, "en-US|en-US,en|true");
    let wants = |l: &[&str], autoplay| crate::Wants {
        languages: l.iter().map(|l| l.to_string()).collect(),
        autoplay,
        no_data: false,
        ..Default::default()
    };
    r.set_wants(wants(&[], crate::Autoplay::Muted));
    r.set_wants(wants(&["en-US", "en"], crate::Autoplay::Muted));
    r.activate();
    expect(&mut r, "String(heard)", "0");
    r.set_wants(wants(&["pt-BR", "en"], crate::Autoplay::Allow));
    let before: u32 = r.eval("String(heard)").unwrap().parse().unwrap();
    assert!(before > 0);
    expect(&mut r, own, "pt-BR|pt-BR,en|true");
    r.set_wants(wants(&[], crate::Autoplay::Allow));
    expect(&mut r, own, "en-US|en-US,en|true");
    expect(&mut r, "String(heard)", &(2 * before).to_string());
}

/// What CSS runs has objects as well, and a script plays them.
#[test]
fn css_animations_are_listed_and_played() {
    let mut r = rt(
        "<style>@keyframes k { from { left: 0px } to { left: 100px } } #a { position: absolute; left: 3px; animation: k 100s linear -20s }\
        #b { opacity: 0; transition: opacity 10s linear }</style><div id=a></div><div id=b></div>",
    );
    run(&mut r, "css(b, 'opacity'); b.style.opacity = 1; window.t = document.getAnimations(); window.k = a.getAnimations()[0]");
    expect(
        &mut r,
        "[t.length, t[0] instanceof CSSTransition, t[0].transitionProperty, t[1] === k, k.animationName, k.playState].join()",
        "2,true,opacity,true,k,running",
    );
    expect(
        &mut r,
        "[Math.round(k.currentTime), k.effect.getTiming().duration, k.effect.target === a, css(a, 'left')].join()",
        "0,100000,true,20px",
    );
    expect(&mut r, "JSON.stringify(k.effect.getKeyframes().map((f) => [f.offset, f.left]))", "[[0,\"0px\"],[1,\"100px\"]]");
    expect(&mut r, "JSON.stringify(t[0].effect.getKeyframes().map((f) => [f.offset, f.opacity]))", "[[0,\"0\"],[1,\"1\"]]");
    expect(
        &mut r,
        "k.pause(); k.currentTime = 50000; [css(a, 'left'), k.playState, a.getAnimations()[0] === k].join()",
        "70px,paused,true",
    );
    let news = r.motion_update(None);
    assert_eq!(news.controls.last().map(|c| (c.time, c.paused, c.name.as_str())), Some((Some(50.0), true, "k")));
    expect(&mut r, "k.cancel(); [css(a, 'left'), a.getAnimations().length].join()", "3px,0");
    expect(&mut r, "t[0].finish(); [css(b, 'opacity'), b.getAnimations().length].join()", "1,0");
    // An animation of a style that no longer has it is over.
    run(&mut r, "a.style.animation = 'none'; css(a, 'left'); a.style.animation = ''; window.k = a.getAnimations()[0]");
    expect(&mut r, "a.style.animation = 'none'; [k.playState, a.getAnimations().length].join()", "running,0");
}

/// While a script runs no time goes by, however long it takes.
#[test]
fn time_stands_still_while_a_script_runs() {
    let mut r = rt(
        "<style>@keyframes k { to { left: 1000px } } #a { left: 0; position: relative; animation: k 1s linear }</style><div id=a></div>",
    );
    run(
        &mut r,
        "window.first = [css(a, 'left'), document.timeline.currentTime]; const t = performance.now(); while (performance.now() < t + 30);
        window.then = [css(a, 'left'), document.timeline.currentTime]",
    );
    expect(&mut r, "String(first) === String(then)", "true");
    std::thread::sleep(Duration::from_millis(20));
    run(&mut r, "setTimeout(() => window.later = parseFloat(css(a, 'left')), 0)");
    r.run_timers(Instant::now() + Duration::from_millis(5));
    expect(&mut r, "later > parseFloat(first[0]) + 40", "true");
}

#[test]
fn iterations_are_told_to_who_listens() {
    let mut r = rt("<style>@keyframes k { to { left: 1000px } } #a { animation: k 40ms linear infinite }</style><div id=a></div>");
    run(
        &mut r,
        "window.n = []; a.onanimationiteration = (e) => n.push(e.animationName, Math.round(e.elapsedTime * 1000) % 40); css(a, 'left')",
    );
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(20));
        r.run_timers(Instant::now());
    }
    expect(&mut r, "n.length >= 4 && n[0] === 'k' && n[1] === 0", "true");
    // The names they had first.
    run(&mut r, "window.n = []; a.onanimationiteration = null; a.addEventListener('webkitAnimationEnd', (e) => n.push(e.type))");
    r.motion_event(id(&r, "a"), oxide_css::animate::Part::Element, "animationend", "k", 1.0);
    expect(&mut r, "n.join()", "webkitAnimationEnd");
}
