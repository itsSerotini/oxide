//! Multi-process mode end to end: pages run in `oxide --renderer` child processes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::Page;
use oxide_core::script::{HostMsg, RendererMode};
use oxide_css::media::MediaContext;
use oxide_html::{Document, NodeId};
use url::Url;

fn data_url(html: &str) -> Url {
    let enc: String = html
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    Url::parse(&format!("data:text/html,{enc}")).unwrap()
}

fn wait<T>(loader: &mut Loader, mut pick: impl FnMut(&LoadEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        for e in loader.drain() {
            if let Some(v) = pick(&e) {
                return v;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for loader event");
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
}

fn process_loader() -> Loader {
    let mut loader = Loader::new(oxide_net::HttpsMode::HttpsOnly, Arc::new(|| {})).unwrap();
    loader.set_renderer(RendererMode::Process { exe: env!("CARGO_BIN_EXE_oxide").into() });
    loader
}

fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
}

fn kill(pid: u32) {
    let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
}

#[test]
#[cfg(windows)]
fn pages_run_in_sandboxed_renderer_processes() {
    let mut loader = process_loader();
    let tab = TabId(7);
    loader.start(tab, 1, data_url("<style>p:hover { color: rgb(255, 0, 0) }</style><p id=p>before</p><script>document.getElementById('p').textContent = 'after'</script>"), MediaContext::default());
    let page: Arc<Page> = wait(&mut loader, |e| match e {
        LoadEvent::Done { result: Ok(p), .. } => Some(p.clone()),
        _ => None,
    });
    let pid = loader.renderer_pid(tab).expect("a renderer process");
    assert_ne!(pid, std::process::id());
    // The script's DOM change crosses the process boundary and is restyled here.
    let snap = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } => Some(page.clone()),
        _ => None,
    });
    let p = by_id(&snap.document, "p");
    assert_eq!(snap.document.text_content(p), "after");
    // Hover: element state goes over IPC, the restyle reuses the document.
    assert!(loader.send(tab, HostMsg::PointerMove(Some(p))));
    let hovered = wait(&mut loader, |e| match e {
        LoadEvent::Updated { page, .. } => Some(page.clone()),
        _ => None,
    });
    assert_eq!(hovered.styles.get(p).unwrap().color, oxide_css::values::Rgba::rgb(0xff0000));
    assert!(Arc::ptr_eq(&hovered.document, &snap.document));
    drop(page);

    // A renderer that dies is reported as a crash, not a hang.
    kill(pid);
    let reason = wait(&mut loader, |e| match e {
        LoadEvent::Crashed { tab: t, reason, .. } if *t == tab => Some(reason.clone()),
        _ => None,
    });
    assert!(reason.contains("exited"), "{reason}");
}

#[test]
#[cfg(windows)]
fn renderers_die_with_the_browser_and_on_navigation() {
    let mut loader = process_loader();
    let tab = TabId(1);
    loader.start(tab, 1, data_url("<p>one</p>"), MediaContext::default());
    wait(&mut loader, |e| matches!(e, LoadEvent::Done { .. }).then_some(()));
    let first = loader.renderer_pid(tab).unwrap();
    // A new load replaces the renderer.
    loader.start(tab, 2, data_url("<p>two</p>"), MediaContext::default());
    wait(&mut loader, |e| matches!(e, LoadEvent::Done { nav: 2, .. }).then_some(()));
    let second = loader.renderer_pid(tab).unwrap();
    assert_ne!(first, second);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!alive(first), "the replaced renderer was closed");
    // Dropping the browser side kills the rest (job object: kill on close).
    drop(loader);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!alive(second), "renderers don't outlive the browser");
}
