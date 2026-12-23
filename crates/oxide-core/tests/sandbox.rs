//! What a renderer's confinement keeps from it. This test program starts itself again, the
//! way renderers are started and without confinement, and tries the same things in both.
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::process::{Command, Stdio};
use std::time::Duration;

use oxide_core::sandbox::{Job, lower_current_process, start};

/// Runs [`probe`] alone; the last word (one more name to match) says how it was started.
const CONFINED: [&str; 4] = ["probe", "--exact", "--nocapture", "confined"];
const FREE: [&str; 4] = ["probe", "--exact", "--nocapture", "free"];

/// The other side: does what stdin says, a line each, and says what came of it. (Run by
/// itself, as one of this file's tests, there is nothing to do.)
#[test]
fn probe() {
    let mode = std::env::args().next_back().unwrap_or_default();
    if mode != CONFINED[3] && mode != FREE[3] {
        return;
    }
    let mut out = String::from("\n");
    let mut say = |what: &str, r: Result<String, String>| {
        out += &match r {
            Ok(v) => format!("@{what}: ok {}\n", v.replace('\n', " ")),
            Err(e) => format!("@{what}: refused ({})\n", e.replace('\n', " ")),
        };
    };
    if mode == CONFINED[3] {
        let r = lower_current_process();
        say("report", if r.complete() { Ok(String::new()) } else { Err(format!("{r:?}")) });
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    for line in input.lines() {
        let (what, arg) = line.split_once(' ').unwrap();
        let wait = Duration::from_secs(3);
        let r = match what {
            "read" => std::fs::read_to_string(arg).map_err(|e| e.to_string()),
            "list" => std::fs::read_dir(arg).map(|d| (d.count() > 0).to_string()).map_err(|e| e.to_string()),
            "write" => std::fs::write(arg, "x").map(|()| String::new()).map_err(|e| e.to_string()),
            "tcp" => TcpStream::connect_timeout(&arg.parse::<SocketAddr>().unwrap(), wait)
                .and_then(|mut s| {
                    s.set_read_timeout(Some(wait))?;
                    let mut b = [0; 2];
                    s.read_exact(&mut b)?;
                    Ok(String::from_utf8_lossy(&b).into_owned())
                })
                .map_err(|e| e.to_string()),
            "udp" => UdpSocket::bind("127.0.0.1:0")
                .and_then(|s| {
                    s.set_read_timeout(Some(wait))?;
                    s.send_to(b"x", arg)?;
                    let mut b = [0; 2];
                    s.recv(&mut b)?;
                    Ok(String::from_utf8_lossy(&b).into_owned())
                })
                .map_err(|e| e.to_string()),
            "run" => Command::new(arg).args(["/c", "exit"]).status().map(|_| String::new()).map_err(|e| e.to_string()),
            "env" => std::env::var(arg).map_err(|e| e.to_string()),
            "process" => open_process(arg.parse().unwrap()),
            "codecs" => Ok(format!("{:?}", oxide_media::decode::probe())),
            "engine" => Ok(script()),
            _ => panic!("{what}?"),
        };
        say(what, r);
    }
    print!("{out}");
    std::io::stdout().flush().unwrap();
}

fn open_process(id: u32) -> Result<String, String> {
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_VM_READ};
    // SAFETY: a plain call; the handle goes with the process.
    let h = unsafe { OpenProcess(PROCESS_VM_READ, 0, id) };
    if h.is_null() { Err(std::io::Error::last_os_error().to_string()) } else { Ok(String::new()) }
}

/// Enough rounds for V8's optimising compiler, so that code made at run time runs.
fn script() -> String {
    let url = url::Url::parse("https://a.test/").unwrap();
    let mut page = oxide_js::Runtime::new(oxide_html::parse(""), url, (800.0, 600.0));
    format!("{:?}", page.eval("let n = 0; for (let i = 0; i < 3e7; i++) n = (n * 31 + i) | 0; n"))
}

fn run(confined: bool, orders: &str) -> Vec<(String, bool, String)> {
    let exe = std::env::current_exe().unwrap();
    let mut said = String::new();
    if confined {
        let job = Job::new().unwrap();
        let mut c = start(&exe, &CONFINED, Some(&job)).unwrap();
        c.stdin.take().unwrap().write_all(orders.as_bytes()).unwrap();
        c.stdout.take().unwrap().read_to_string(&mut said).unwrap();
        c.wait();
    } else {
        let mut c = Command::new(exe).args(FREE).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(orders.as_bytes()).unwrap();
        c.stdout.take().unwrap().read_to_string(&mut said).unwrap();
        c.wait().unwrap();
    }
    println!("confined: {confined}\n{said}");
    said.lines()
        .filter_map(|l| {
            let (what, r) = l.strip_prefix('@')?.split_once(": ")?;
            Some((what.to_string(), r.starts_with("ok"), r.to_string()))
        })
        .collect()
}

#[test]
fn a_renderer_reaches_neither_network_nor_files() {
    // One of the user's files, in their own folder.
    let home = std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    let file = home.join(format!("oxide-sandbox-test-{}.txt", std::process::id()));
    std::fs::write(&file, "secret").unwrap();
    let new = file.with_extension("new");
    // Something to connect to that answers, on this computer only.
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (tcp_at, udp_at) = (tcp.local_addr().unwrap(), udp.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in tcp.incoming() {
            let _ = s.unwrap().write_all(b"hi");
        }
    });
    std::thread::spawn(move || {
        let mut b = [0; 8];
        while let Ok((_, from)) = udp.recv_from(&mut b) {
            let _ = udp.send_to(b"hi", from);
        }
    });
    let orders = format!(
        "read {}\nlist {}\nwrite {}\ntcp {tcp_at}\nudp {udp_at}\nrun {}\nenv USERPROFILE\nprocess {}\n",
        file.display(),
        home.display(),
        new.display(),
        std::env::var("ComSpec").unwrap(),
        std::process::id()
    );
    let (free, confined) = (run(false, &orders), run(true, &orders));
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&new);
    assert_eq!(free.len(), 8);
    for (what, ok, said) in &free {
        assert!(ok, "{what} works outside: {said}");
    }
    assert_eq!(confined.len(), 9);
    assert!(confined[0].1, "{}", confined[0].2);
    for (what, ok, said) in &confined[1..] {
        assert!(!ok, "{what} is refused inside: {said}");
    }
}

#[test]
fn a_renderer_has_what_pages_need() {
    let orders = "codecs -\nengine -\n";
    let (free, confined) = (run(false, orders), run(true, orders));
    assert_eq!(free.len(), 2);
    assert_eq!(confined[1..], free[..]);
}
