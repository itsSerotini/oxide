//! Files, sliders, list boxes, pickers, popovers, commands and `:valid`.

use std::sync::Arc;

use oxide_html::{Document, NodeId};
use url::Url;

use crate::{BodyPart, ChosenFile, FileId, HostRequest, KeyInput, LogLevel, Modifiers, Runtime, WorkerEvent, WorkerHost};

const FILE: FileId = FileId(0xabc);
const CONTENT: &[u8] = b"hello, file";

/// Reads one file; others it doesn't know.
struct Host;
impl WorkerHost for Host {
    fn load_script(&self, _: &Url) -> Result<String, String> {
        Err("no".into())
    }
    fn read_file(&self, id: FileId, start: u64, len: u64) -> Option<Vec<u8>> {
        let end = start.checked_add(len)?;
        (id == FILE).then(|| CONTENT.get(start as usize..end as usize).map(<[u8]>::to_vec)).flatten()
    }
    fn to_page(&self, _: WorkerEvent) {}
    fn log(&self, _: LogLevel, _: String) {}
}

fn page(html: &str) -> Runtime {
    let mut r = Runtime::new(oxide_html::parse(html), Url::parse("https://example.test/dir/page.html").unwrap(), (1024.0, 768.0));
    r.set_worker_host(Arc::new(Host));
    r
}

fn find(r: &Runtime, id: &str) -> NodeId {
    r.with_document(|d| d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap())
}

fn run(r: &mut Runtime, js: &str) {
    r.run_script(None, js, "t");
    let bad: Vec<_> = r.take_console().into_iter().filter(|(l, _)| *l == LogLevel::Error).collect();
    assert_eq!(bad, [], "{js}");
}

fn is(r: &mut Runtime, js: &str, want: &str) {
    assert_eq!(r.eval(js).unwrap(), want, "{js}");
}

fn press(r: &mut Runtime, key: &str, mods: Modifiers) {
    let text = (key.chars().count() == 1).then(|| key.to_string());
    r.key_down(&KeyInput { key: key.into(), text, mods, ..Default::default() });
}

const PLAIN: Modifiers = Modifiers { shift: false, ctrl: false, alt: false, meta: false };
const SHIFT: Modifiers = Modifiers { shift: true, ..PLAIN };
const CTRL: Modifiers = Modifiers { ctrl: true, ..PLAIN };

fn chosen(name: &str) -> ChosenFile {
    ChosenFile { id: FILE, name: name.into(), mime: "text/plain".into(), size: CONTENT.len() as u64, modified: 1000 }
}

/// Runs timers and promises for a while.
fn settle(r: &mut Runtime) {
    for _ in 0..20 {
        r.run_timers(std::time::Instant::now() + std::time::Duration::from_secs(1));
    }
}

const LOG: &str =
    "window.log = []; for (const t of ['input', 'change', 'cancel']) document.addEventListener(t, (e) => log.push(t + ':' + e.target.id));";

#[test]
fn chosen_files_are_read_and_sent_without_their_place() {
    let mut r = page(
        "<body><form id=f method=post enctype=multipart/form-data action=/up><input type=file id=i name=doc multiple><input name=t value=x></form></body>",
    );
    run(&mut r, LOG);
    let i = find(&r, "i");
    is(&mut r, "i.value + i.files.length + (i.files === i.files)", "0true");
    r.files_chosen(i, Some(vec![chosen("a.txt"), chosen("b \"q\".txt")]));
    is(&mut r, "i.value", "C:\\fakepath\\a.txt");
    is(&mut r, "log.join()", "input:i,change:i");
    is(
        &mut r,
        "[...i.files].map((f) => [f instanceof File, f.name, f.type, f.size, f.lastModified].join()).join(';')",
        "true,a.txt,text/plain,11,1000;true,b \"q\".txt,text/plain,11,1000",
    );
    // The same again is a cancelled choice.
    r.files_chosen(i, Some(vec![chosen("a.txt"), chosen("b \"q\".txt")]));
    r.files_chosen(i, None);
    is(&mut r, "log.slice(2).join()", "cancel:i,cancel:i");

    run(
        &mut r,
        "i.files[0].text().then((t) => { window.text = t; });
         i.files[0].slice(7, 11).arrayBuffer().then((b) => { window.part = String.fromCharCode(...new Uint8Array(b)); });
         const fr = new FileReader(); fr.onload = () => { window.url = fr.result; }; fr.readAsDataURL(i.files[0]);
         window.copy = structuredClone(i.files[1]);",
    );
    settle(&mut r);
    is(
        &mut r,
        "[text, part, url, copy.name, copy.size].join('|')",
        "hello, file|file|data:text/plain;base64,aGVsbG8sIGZpbGU=|b \"q\".txt|11",
    );

    run(
        &mut r,
        "f.submit(); fetch('/a', { method: 'POST', body: i.files[0].slice(1, 4) }); fetch('/b', { method: 'POST', body: new FormData(f) });",
    );
    let reqs = r.take_requests();
    let file = BodyPart::File { id: FILE, start: 0, len: 11 };
    let HostRequest::Submit { body, content_type, .. } = &reqs[0] else { panic!("{reqs:?}") };
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    assert_eq!(body.iter().filter(|p| **p == file).count(), 2, "{body:?}");
    let text: String =
        body.iter().map(|p| if let BodyPart::Bytes(b) = p { String::from_utf8_lossy(b).into_owned() } else { "<file>".into() }).collect();
    assert!(text.contains("name=\"doc\"; filename=\"b %22q%22.txt\"\r\nContent-Type: text/plain\r\n\r\n<file>\r\n"), "{text}");
    assert!(text.contains("name=\"t\"\r\n\r\nx\r\n"), "{text}");
    let HostRequest::Fetch { body: Some(body), .. } = &reqs[1] else { panic!("{reqs:?}") };
    assert_eq!(body[..], [BodyPart::File { id: FILE, start: 1, len: 3 }]);
    let HostRequest::Fetch { body: Some(body), headers, .. } = &reqs[2] else { panic!("{reqs:?}") };
    assert!(body.contains(&file) && headers.iter().any(|(k, v)| k == "content-type" && v.starts_with("multipart/form-data; boundary=")));

    run(&mut r, "f.reset()");
    is(&mut r, "i.value + i.files.length", "0");
}

#[test]
fn pages_only_set_files_they_have() {
    let mut r = page("<body><input type=file id=i><input id=t></body>");
    run(
        &mut r,
        "const fails = (f) => { try { f(); return 'no'; } catch (e) { return e.name; } };
         window.out = [
           fails(() => { i.value = 'C:/secret.txt'; }), fails(() => { i.files = ['C:/secret.txt']; }),
           fails(() => { i.files = [new File([], 'x')]; }), fails(() => { i.files = { _files: [{ name: 'C:/x', _parts: [] }] }; }), t.files,
         ];
         i.value = '';
         const dt = new DataTransfer(); dt.items.add(new File(['made'], 'm.txt')); i.files = dt.files;",
    );
    is(&mut r, "JSON.stringify(out)", r#"["InvalidStateError","TypeError","TypeError","TypeError",null]"#);
    is(&mut r, "i.value + ':' + i.files[0].size + ':' + i.files.item(0).name", "C:\\fakepath\\m.txt:4:m.txt");
    // A list is what it was: scribbling on it gives the input nothing.
    run(&mut r, "i.files[0] = 'C:/secret'; const l = i.files; l[1] = new File([], 'y');");
    is(&mut r, "new FormData(Object.assign(document.createElement('form'), {})) && i.value", "C:\\fakepath\\m.txt");
}

#[test]
fn unknown_files_cannot_be_read() {
    let mut r = page("<body><input type=file id=i></body>");
    let i = find(&r, "i");
    r.files_chosen(i, Some(vec![ChosenFile { id: FileId(1), ..chosen("a") }]));
    run(&mut r, "i.files[0].text().then(() => { window.got = 'read'; }, (e) => { window.got = e.name; });");
    settle(&mut r);
    is(&mut r, "got", "NotReadableError");
}

#[test]
fn files_dropped_on_an_input_or_a_page_that_takes_them() {
    let mut r = page("<body><input type=file id=i><div id=d>x</div></body>");
    run(&mut r, LOG);
    let (i, d) = (find(&r, "i"), find(&r, "d"));
    r.files_dropped(Some(i), (5.0, 5.0), vec![chosen("a.txt"), chosen("b.txt")]);
    is(&mut r, "i.files.length + log.join()", "1input:i,change:i");
    // Nobody wants them here.
    r.files_dropped(Some(d), (5.0, 50.0), vec![chosen("a.txt")]);
    run(
        &mut r,
        "window.seen = []; d.ondragover = (e) => { seen.push(e.dataTransfer.types.join() + e.dataTransfer.files.length); e.preventDefault(); };
         d.ondrop = (e) => { e.preventDefault(); seen.push(e.dataTransfer.files[0].name + e.isTrusted); };",
    );
    r.files_dropped(Some(d), (5.0, 50.0), vec![chosen("a.txt")]);
    is(&mut r, "seen.join()", "Files0,a.txttrue");
}

#[test]
fn controls_ask_for_their_pickers() {
    let mut r = page(
        "<body><label id=l for=i>pick</label><input type=file id=i><input type=color id=c><input type=date id=d><input type=file id=x disabled></body>",
    );
    let asked = |r: &mut Runtime| -> Vec<NodeId> {
        r.take_requests().into_iter().filter_map(|q| if let HostRequest::OpenPicker(n) = q { Some(n) } else { None }).collect()
    };
    let (l, i, c, d, x) = (find(&r, "l"), find(&r, "i"), find(&r, "c"), find(&r, "d"), find(&r, "x"));
    is(&mut r, "try { i.showPicker(); 'shown' } catch (e) { e.name }", "NotAllowedError");
    r.click(l);
    assert_eq!(asked(&mut r), [i], "a label opens its control's");
    r.click(x);
    assert_eq!(asked(&mut r), []);
    r.focus(Some(c), true);
    press(&mut r, "Enter", PLAIN);
    assert_eq!(asked(&mut r), [c]);
    r.focus(Some(d), true);
    press(&mut r, "ArrowDown", Modifiers { alt: true, ..PLAIN });
    assert_eq!(asked(&mut r), [d]);
    run(&mut r, "i.showPicker()");
    assert_eq!(asked(&mut r), [i], "the user just did something");

    run(&mut r, LOG);
    r.value_picked(c, Some("#102030".into()), false);
    r.value_picked(c, Some("#112233".into()), false);
    r.value_picked(c, None, true);
    is(&mut r, "c.value + log.join()", "#112233input:c,input:c,change:c");
    r.value_picked(d, Some("2026-02-03".into()), true);
    is(&mut r, "d.value + log.slice(3).join()", "2026-02-03input:d,change:d");
    // Not what a colour can be.
    r.value_picked(c, Some("url(x)".into()), true);
    is(&mut r, "c.value", "#000000");
}

#[test]
fn sliders_move_with_the_keys() {
    let mut r = page("<body><input type=range id=s min=0 max=1 step=0.1 value=0.5></body>");
    run(&mut r, LOG);
    let s = find(&r, "s");
    r.focus(Some(s), true);
    press(&mut r, "ArrowRight", PLAIN);
    is(&mut r, "s.value + log.join()", "0.6input:s,change:s");
    for (key, want) in [("ArrowDown", "0.5"), ("End", "1"), ("ArrowUp", "1"), ("PageDown", "0.9"), ("Home", "0")] {
        press(&mut r, key, PLAIN);
        is(&mut r, "s.value", want);
    }
    run(&mut r, "s.onkeydown = (e) => e.preventDefault()");
    press(&mut r, "End", PLAIN);
    is(&mut r, "s.value", "0");
    run(&mut r, "s.onkeydown = null; s.min = -1e308; s.max = 1e308; s.step = 'any'; s.value = 'NaN'");
    is(&mut r, "s.value", "0");
    press(&mut r, "ArrowRight", PLAIN);
    is(&mut r, "Number.isFinite(Number(s.value)) && s.value !== '0'", "true");
}

#[test]
fn list_boxes_choose_with_pointer_and_keys() {
    let mut r = page(
        "<body><select id=s multiple size=4><option id=a>a<option id=b>b<option id=c disabled>c<option id=d>d<option id=e>e</select><select id=one size=3><option>x<option id=y>y</select></body>",
    );
    run(&mut r, LOG);
    run(&mut r, "window.on = () => [...s.selectedOptions].map((o) => o.id).join('')");
    let hit = |r: &mut Runtime, id: &str, mods: Modifiers| {
        let n = find(r, id);
        // Modifier keys are pressed like any other.
        for (key, held) in [("Shift", mods.shift), ("Control", mods.ctrl)] {
            if held {
                press(r, key, mods);
            }
        }
        r.pointer_down(Some(n), 0);
        r.pointer_up(Some(n), 0);
        r.click(n);
        r.key_up(&KeyInput { key: "Shift".into(), ..Default::default() });
    };
    hit(&mut r, "a", PLAIN);
    is(&mut r, "on() + log.join()", "ainput:s,change:s");
    hit(&mut r, "d", SHIFT);
    is(&mut r, "on()", "abd");
    hit(&mut r, "b", CTRL);
    is(&mut r, "on()", "ad");
    hit(&mut r, "c", PLAIN);
    is(&mut r, "on()", "ad");
    // Dragging takes what it goes over.
    let (b, e) = (find(&r, "b"), find(&r, "e"));
    run(&mut r, "log.length = 0");
    r.pointer_down(Some(b), 0);
    r.pointer_move(Some(e));
    r.pointer_pos(5.0, 5.0);
    r.pointer_up(Some(e), 0);
    is(&mut r, "on() + log.join()", "bdeinput:s,change:s");

    let s = find(&r, "s");
    assert_eq!(r.form_state().focus, Some(s));
    for (key, mods, want) in [
        ("Home", PLAIN, "a"),
        ("ArrowDown", PLAIN, "b"),
        ("ArrowDown", SHIFT, "bd"),
        ("ArrowUp", SHIFT, "b"),
        ("ArrowDown", CTRL, "b"),
        (" ", CTRL, "bd"),
        ("e", PLAIN, "e"),
        ("a", CTRL, "abde"),
        ("End", PLAIN, "e"),
    ] {
        press(&mut r, key, mods);
        is(&mut r, "on()", want);
    }
    hit(&mut r, "y", PLAIN);
    is(&mut r, "one.value + one.selectedIndex", "y1");
    assert!(!r.take_requests().iter().any(|q| matches!(q, HostRequest::OpenPicker(_))), "a list box has no popup");
}

#[test]
fn validity_reaches_selectors() {
    let mut r = page(
        "<body><form id=f><fieldset id=g><input id=i required></fieldset><input id=n type=number min=1 max=5 value=9>
         <input type=radio name=r id=r1 required><input type=radio name=r id=r2><input type=checkbox id=c></form><p id=there></p></body>",
    );
    is(&mut r, "[...document.querySelectorAll(':invalid')].map((e) => e.id).join()", "f,g,i,n,r1,r2");
    is(&mut r, "[...document.querySelectorAll(':out-of-range, :indeterminate')].map((e) => e.id).join()", "n,r1,r2");
    run(&mut r, "i.value = 'x'; n.value = 3; r2.checked = true; c.indeterminate = true;");
    is(
        &mut r,
        "[f.matches(':valid'), g.matches(':valid'), i.matches(':valid'), there.matches(':valid'), c.matches(':indeterminate')].join()",
        "true,true,true,false,true",
    );
    run(&mut r, "i.setCustomValidity('no')");
    is(&mut r, "i.matches(':invalid') + ':' + i.matches(':user-invalid')", "true:false");
    let i = find(&r, "i");
    r.focus(Some(i), true);
    press(&mut r, "y", PLAIN);
    r.focus(None, false);
    is(&mut r, "i.matches(':user-invalid')", "true");
    // The browser hears of it with the document.
    r.take_dirty();
    assert!(r.with_document(|d| d.has_flag(i, oxide_html::checked::flag::INVALID)));
    run(&mut r, "location.hash = 'there'");
    is(&mut r, "document.querySelector(':target').id", "there");
    is(
        &mut r,
        "s = document.body.appendChild(document.createElement('select')), s.innerHTML = '<option>a', s.selectedIndex = -1, s.selectedIndex + s.value",
        "-1",
    );
    let shown = r.with_document(|d| d.shown_option(d.find_element("select").unwrap()));
    assert_eq!(shown, None);
}

#[test]
fn many_controls_are_judged_in_time() {
    let mut r = page("<body><form id=f></form></body>");
    run(&mut r, "f.innerHTML = '<input type=radio name=r required>'.repeat(3000) + '<input required>'.repeat(3000)");
    let start = std::time::Instant::now();
    r.take_dirty();
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

#[test]
fn popovers_open_close_and_get_out_of_the_way() {
    let mut r = page(
        "<body><button id=b popovertarget=p>menu</button><div id=p popover><button id=in>x</button></div><div id=m popover=manual>m</div><p id=out>out</p></body>",
    );
    run(
        &mut r,
        "window.log = []; for (const e of [p, m]) e.addEventListener('toggle', (ev) => log.push(e.id + ev.newState)); window.open_ = () => [p, m].filter((e) => e.matches(':popover-open')).map((e) => e.id).join('')",
    );
    let tap = |r: &mut Runtime, id: &str| {
        let n = find(r, id);
        r.pointer_down(Some(n), 0);
        r.pointer_up(Some(n), 0);
        r.click(n);
    };
    tap(&mut r, "b");
    settle(&mut r);
    is(&mut r, "open_() + log.join()", "ppopen");
    assert!(r.element_state().modals.contains(&Some(find(&r, "p"))), "in the top layer");
    tap(&mut r, "in");
    is(&mut r, "open_()", "p");
    tap(&mut r, "b");
    is(&mut r, "open_()", "");
    run(&mut r, "p.showPopover(); m.showPopover()");
    tap(&mut r, "out");
    is(&mut r, "open_()", "m");
    run(&mut r, "p.showPopover()");
    press(&mut r, "Escape", PLAIN);
    is(&mut r, "open_()", "m");
    run(&mut r, "window.gone = m; m.remove()");
    r.take_dirty();
    is(&mut r, "[gone.matches(':popover-open'), p.popover, b.popoverTargetElement === p].join()", "false,auto,true");
    is(&mut r, "try { out.showPopover() } catch (e) { e.name }", "NotSupportedError");
}

#[test]
fn commands_reach_dialogs_popovers_and_scripts() {
    let mut r = page(
        "<body><button id=b commandfor=d command=show-modal>o</button><dialog id=d><button id=c commandfor=d command=close value=v>x</button></dialog>
         <button id=k commandfor=d command=--mine>k</button><button id=t commandfor=p command=toggle-popover>t</button><div id=p popover>p</div></body>",
    );
    run(&mut r, "d.addEventListener('command', (e) => { window.last = e.command + ':' + e.source.id; })");
    let (b, c, k, t) = (find(&r, "b"), find(&r, "c"), find(&r, "k"), find(&r, "t"));
    r.click(b);
    is(&mut r, "[d.open, d.matches(':modal'), last].join()", "true,true,show-modal:b");
    r.click(c);
    is(&mut r, "[d.open, d.returnValue].join()", "false,v");
    r.click(k);
    is(&mut r, "last", "--mine:k");
    r.click(t);
    is(&mut r, "p.matches(':popover-open')", "true");
}

#[test]
fn inert_parts_cannot_be_focused() {
    let mut r = page("<body><div id=w><input id=i><p id=p tabindex=-1>x</p></div><input id=o></body>");
    let (i, o) = (find(&r, "i"), find(&r, "o"));
    r.focus(Some(i), true);
    run(&mut r, "w.inert = true");
    r.take_dirty();
    assert_eq!(r.form_state().focus, None);
    r.focus_next(false);
    assert_eq!(r.form_state().focus, Some(o));
    run(&mut r, "i.focus(); p.focus()");
    assert_eq!(r.form_state().focus, Some(o));
}

#[test]
fn up_and_down_follow_the_lines_as_they_are_shown() {
    let mut r = page("<body><textarea id=t>one two three four</textarea></body>");
    let t = find(&r, "t");
    r.focus(Some(t), false);
    // "one two ", "three ", "four", with characters 10 px wide.
    let rows = || {
        let row = |start, n: usize| crate::FieldRow { start, xs: (0..=n).map(|i| i as f32 * 10.0).collect() };
        vec![row(0, 7), row(8, 5), row(14, 4)]
    };
    let go = |r: &mut Runtime, k: &str, known: bool| {
        if known {
            r.set_rows(t, rows());
        }
        press(r, k, PLAIN);
        r.eval("document.getElementById('t').selectionStart").unwrap()
    };
    r.eval("document.getElementById('t').setSelectionRange(7, 7)").unwrap();
    assert_eq!(go(&mut r, "ArrowDown", true), "13", "the shorter line's end");
    assert_eq!(go(&mut r, "ArrowDown", true), "18");
    assert_eq!(go(&mut r, "ArrowUp", true), "13");
    assert_eq!(go(&mut r, "ArrowUp", true), "7", "back where it came from");
    assert_eq!(go(&mut r, "ArrowUp", true), "0");
    assert_eq!(go(&mut r, "End", true), "7");
    assert_eq!(go(&mut r, "Home", true), "0");
    // Without them: the text's own lines.
    assert_eq!(go(&mut r, "ArrowDown", false), "18");
    // Lines of another text do no harm.
    r.eval("document.getElementById('t').value = 'x'; document.getElementById('t').setSelectionRange(1, 1)").unwrap();
    for k in ["ArrowDown", "ArrowUp", "End", "Home"] {
        assert!(["0", "1"].contains(&&*go(&mut r, k, true)));
    }
}

#[test]
fn windows_that_pages_open() {
    use crate::{MessageSource, MessageTarget, OpenTab, WindowAsk};
    let mut r = page(
        "<body><p id=p>x</p><iframe name=in src='https://other.test/'></iframe><a id=a target=in href=/a>a</a>
        <a id=b target=shop href=/b>b</a><form id=f method=post target=in action=/f><input name=q value=1></form></body>",
    );
    let open = |url: &str, target: &str, window| {
        HostRequest::OpenTab(OpenTab { url: format!("https://example.test{url}"), target: target.into(), window, post: None })
    };
    // Nobody did anything: no window to have a hold on.
    assert_eq!(r.eval("String(open('/x', 'n'))").unwrap(), "null");
    assert_eq!(r.take_requests(), [open("/x", "n", 0)]);
    let p = find(&r, "p");
    r.dispatch_click(p);
    r.eval("window.w = open('/1', 'n'); window.same = open('/2', 'n') === w; window.alone = open('/3', '_blank', 'width=5,noopener')")
        .unwrap();
    assert_eq!(r.eval("[same, alone, w.closed, w.window === w, w.opener === window].join()").unwrap(), "true,,false,true,true");
    assert_eq!(r.take_requests(), [open("/1", "n", 1), open("/2", "n", 1), open("/3", "", 0)]);
    // What another site's window has.
    let src = "const no = (g) => { try { g(); return 'got it'; } catch (e) { return e.name; } };
        [no(() => w.document), no(() => w.location.href), no(() => String(w.location)), no(() => w.location.reload), w.localStorage].join()";
    assert_eq!(r.eval(src).unwrap(), "SecurityError,SecurityError,SecurityError,SecurityError,");
    r.eval(
        "w.location = '/4'; w.location.href = '/5'; w.location.replace('/6'); w.focus(); w.postMessage('hi', 'https://x.test'); w.close()",
    )
    .unwrap();
    let to = |ask| HostRequest::TellWindow { target: MessageTarget::Window(1), ask };
    let go = |p: &str| to(WindowAsk::Go(format!("https://example.test{p}")));
    let post = HostRequest::PostMessage { target: MessageTarget::Window(1), data: "\"hi\"".into(), target_origin: "https://x.test".into() };
    assert_eq!(r.take_requests(), [go("/4"), go("/5"), go("/6"), to(WindowAsk::Focus), post, to(WindowAsk::Close)]);
    r.eval("onmessage = (e) => { window.got = [e.data, e.origin, e.source === w].join() }").unwrap();
    r.deliver_message("1", "https://x.test", MessageSource::Window(1));
    assert_eq!(r.eval("got").unwrap(), "1,https://x.test,true");
    r.window_closed(1);
    assert_eq!(r.eval("w.closed").unwrap(), "true");
    // Links and forms, with the names of a frame and of a tab.
    r.eval("document.getElementById('a').click(); document.getElementById('f').submit()").unwrap();
    let body = vec![BodyPart::Bytes(b"q=1".to_vec())];
    let sent = OpenTab {
        url: "https://example.test/f".into(),
        target: "in".into(),
        window: 0,
        post: Some(("application/x-www-form-urlencoded".into(), body)),
    };
    assert_eq!(r.take_requests(), [open("/a", "in", 0), HostRequest::OpenTab(sent)]);
    let b = find(&r, "b");
    r.dispatch_click(b);
    assert_eq!(r.take_requests(), [open("/b", "shop", 2)]);
    // The other side.
    r.set_opened("shop");
    r.eval("opener.postMessage(2, '*'); close(); opener.close()").unwrap();
    let post = HostRequest::PostMessage { target: MessageTarget::Opener, data: "2".into(), target_origin: "*".into() };
    assert_eq!(r.take_requests(), [post, HostRequest::TellWindow { target: MessageTarget::Own, ask: WindowAsk::Close }]);
    r.window_closed(0);
    assert_eq!(r.eval("[opener.closed, name].join() + (opener = null, opener)").unwrap(), "true,shopnull");
}

/// A page gives an input only lists of files it was given or has made.
#[test]
fn an_input_takes_no_made_up_files() {
    let mut r = page("<body><p id=p>x</p><input id=i type=file></body>");
    let src = "const i = document.getElementById('i'), no = (v) => { try { i.files = v; return 'taken'; } catch (e) { return e.name; } };
        const like = Object.create(FileList.prototype, { length: { value: 1 }, 0: { value: new File(['x'], 'x') } });
        const value = (() => { try { i.value = 'C:\\\\Windows\\\\win.ini'; return 'set'; } catch (e) { return e.name; } })();
        [no([new File(['x'], 'x')]), no(like), no({ _files: [{ _parts: [{ file: '1', start: 0, len: 9 }], _name: 'x', name: 'x' }] }), value, i.files.length].join()";
    assert_eq!(r.eval(src).unwrap(), "TypeError,TypeError,TypeError,InvalidStateError,0");
    let src = "const d = new DataTransfer(); d.items.add(new File(['abc'], 'a.txt')); i.files = d.files;
        [i.value, i.files.length, i.files[0].name].join()";
    assert_eq!(r.eval(src).unwrap(), "C:\\fakepath\\a.txt,1,a.txt");
    // Nor does another site's window say more than it has to.
    let p = find(&r, "p");
    r.dispatch_click(p);
    assert_eq!(
        r.eval("const w = open('https://x.test/'); JSON.stringify([Object.keys(w), Object.getOwnPropertyNames(w)])").unwrap(),
        "[[],[]]"
    );
}

/// What hears of a popover that closes may ask for styles, which looks after popovers.
#[test]
fn styles_are_current_and_asked_for_anywhere() {
    let mut r = page(
        "<head><style>#i { color: red } #i:invalid { color: lime }</style></head><body><input id=i required value=x><p id=p popover>x</p></body>",
    );
    let src = "const i = document.getElementById('i'), p = document.getElementById('p'), color = () => getComputedStyle(i).color;
        const before = color(); i.value = ''; const after = color();
        let heard = 0; p.addEventListener('beforetoggle', () => { heard++; color(); });
        p.showPopover(); p.removeAttribute('popover'); color(); [before, after, heard].join('|')";
    assert_eq!(r.eval(src).unwrap(), "rgb(255, 0, 0)|rgb(0, 255, 0)|2");
}

#[test]
fn pages_are_told_what_the_user_has_allowed() {
    use crate::{Permit, Power, SiteAsk, SiteSaid};
    let mut r = page("<body><p id=p>x</p></body>");
    let p = find(&r, "p");
    let asked = |r: &mut Runtime| -> Vec<SiteAsk> {
        r.take_requests().into_iter().filter_map(|q| if let HostRequest::Site(a) = q { Some(a) } else { None }).collect()
    };
    is(&mut r, "[isSecureContext, Notification.permission, typeof navigator.clipboard].join()", "true,default,object");
    run(
        &mut r,
        "window.got = []; navigator.permissions.query({ name: 'notifications' }).then((s) => { got.push(s.state); s.onchange = () => got.push('now ' + s.state); });",
    );
    run(
        &mut r,
        "navigator.permissions.query({ name: 'nonsense' }).catch((e) => got.push(e.name)); navigator.permissions.query({ name: 'camera' }).then((s) => got.push(s.state));",
    );
    settle(&mut r);
    is(&mut r, "got.sort().join()", "TypeError,denied,prompt");
    // Without the user nobody is asked.
    run(
        &mut r,
        "got = []; Notification.requestPermission((s) => got.push(s)); navigator.clipboard.writeText('x').catch((e) => got.push(e.name));",
    );
    settle(&mut r);
    assert_eq!(asked(&mut r), []);
    is(&mut r, "got.sort().join()", "NotAllowedError,default");
    r.click(p);
    run(
        &mut r,
        "got = []; Notification.requestPermission().then((s) => got.push(s)); navigator.clipboard.writeText(5).then(() => got.push('written')); navigator.clipboard.readText().then((s) => got.push(s))",
    );
    let all = asked(&mut r);
    let [SiteAsk::Power(a, Power::Notifications), SiteAsk::WriteClip(b, text), SiteAsk::ReadClip(c)] = &all[..] else { panic!("{all:?}") };
    assert_eq!(text, "5");
    r.set_wants(crate::Wants { notifications: Permit::Allow, ..Default::default() });
    for said in
        [SiteSaid::Power(*a, Permit::Allow), SiteSaid::Wrote(*b, true), SiteSaid::Clip(*c, Some("there".into())), SiteSaid::Clip(*c, None)]
    {
        r.site_said(said);
    }
    settle(&mut r);
    is(&mut r, "got.join()", "now granted,granted,written,there");
    run(
        &mut r,
        "got = []; const n = new Notification('T', { body: 'B', tag: 't' }); for (const e of ['show', 'click', 'close']) n.addEventListener(e, (e) => got.push(e.type + e.isTrusted)); n.close();",
    );
    let all = asked(&mut r);
    let [SiteAsk::Notify(id, notice), SiteAsk::CloseNotice(same)] = &all[..] else { panic!("{all:?}") };
    assert_eq!((&*notice.title, &*notice.body, id), ("T", "B", same));
    for e in [crate::NoticeEvent::Show, crate::NoticeEvent::Close, crate::NoticeEvent::Click] {
        r.site_said(SiteSaid::Notice(*id, e));
    }
    is(&mut r, "got.join()", "showtrue,closetrue");
}

#[test]
fn addresses_that_nobody_can_change_on_the_way() {
    for (url, secure) in [
        ("https://a.test/", true),
        ("http://a.test/", false),
        ("http://localhost:80/", true),
        ("http://a.localhost/", true),
        ("http://127.0.0.9/", true),
        ("http://[::1]/", true),
        ("http://localhost.a.test/", false),
        ("http://192.168.0.1/", false),
        ("data:text/html,x", false),
        ("file:///c:/x", false),
    ] {
        assert_eq!(crate::is_secure(&url::Url::parse(url).unwrap()), secure, "{url}");
    }
}

#[test]
fn a_form_that_lacks_something_says_so_and_is_not_sent() {
    let sent = |form: &str, button: &str| {
        let mut r = page(&format!("<form action=/go {form}><input name=q required value=''><button id=b {button}>Go</button></form>"));
        run(
            &mut r,
            "window.seen = []; document.querySelector('form').addEventListener('submit', () => seen.push('submit')); document.querySelector('input').addEventListener('invalid', () => seen.push('invalid')); document.getElementById('b').click();",
        );
        let asked = r.take_requests();
        let complains = asked.iter().filter(|q| matches!(q, HostRequest::Complain { text, .. } if !text.is_empty())).count();
        let goes = asked.iter().filter(|q| matches!(q, HostRequest::Navigate(_))).count();
        (r.eval("seen.join()").unwrap(), complains, goes)
    };
    assert_eq!(sent("", ""), ("invalid".into(), 1, 0));
    assert_eq!(sent("novalidate", ""), ("submit".into(), 0, 1));
    assert_eq!(sent("", "formnovalidate"), ("submit".into(), 0, 1));
}
