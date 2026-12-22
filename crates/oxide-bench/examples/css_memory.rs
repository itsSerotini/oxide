//! What a page's parsed CSS costs in memory (Windows): `css_memory <file.css>…`.
//! Prints how much the process grew after parsing, indexing and styling.

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(windows)]
fn private_mb() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    // SAFETY: a plain struct filled by the call, for this process.
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        K32GetProcessMemoryInfo(windows_sys::Win32::System::Threading::GetCurrentProcess(), &mut c, c.cb);
        c.WorkingSetSize as f64 / 1048576.0
    }
}
#[cfg(not(windows))]
fn private_mb() -> f64 {
    0.0
}

fn main() {
    let css: Vec<String> = std::env::args().skip(1).map(|f| std::fs::read_to_string(f).expect("a CSS file")).collect();
    let t = std::time::Instant::now();
    let m0 = private_mb();
    let step = |name: &str| println!("{name}: {:.1} MB, {:?}", private_mb() - m0, t.elapsed());
    let sheets: Vec<_> = css.iter().map(|c| oxide_css::parse_stylesheet(c)).collect();
    step("parsed");
    let doc = oxide_html::parse("<!doctype html><body><div class=a><p>x</p></div>");
    let r = oxide_css::style::resolve::Resolver::new(&doc, sheets, Default::default());
    step("indexed");
    let mut done = Default::default();
    let p = doc.find_element("p").unwrap();
    let s = r.style(&doc, Default::default(), &mut done, p);
    step("one style");
    println!(
        "{} rules, {} custom properties",
        r.sheets().iter().map(|s| s.style_rule_count()).sum::<usize>(),
        s.map_or(0, |s| s.custom.own_len())
    );
}
