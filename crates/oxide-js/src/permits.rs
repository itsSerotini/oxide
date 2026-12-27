//! What a page may do only if the user has said so (`permits.js`): notifications, and
//! reading the clipboard. Also writing to it, which takes a click.
//!
//! The browser decides; what a page is told of an answer is for its own use.

use serde::{Deserialize, Serialize};
use url::Url;

use crate::Runtime;
use crate::engine::{Call, Native, Result, Value};
use crate::natives::{HostRequest, with};

pub(crate) const PERMITS: &str = include_str!("permits.js");

/// The longest text that goes to or from the clipboard.
pub const MAX_CLIP: usize = 16 << 20;
/// The longest title and text of a notification, in characters.
const MAX_NOTICE: usize = 1000;

/// What the user has said to something a site may want.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Permit {
    /// Nothing yet.
    #[default]
    Ask,
    Allow,
    Block,
}

impl Permit {
    fn name(self) -> &'static str {
        match self {
            Self::Ask => "prompt",
            Self::Allow => "granted",
            Self::Block => "denied",
        }
    }
}

/// What the user is asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Power {
    Notifications,
    /// Reading the clipboard.
    Clipboard,
}

/// What a page shows as a notification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub title: String,
    pub body: String,
    /// Takes the place of the one before with the same tag (empty: of none).
    pub tag: String,
    pub silent: bool,
}

/// What a page asks of the browser. The number comes back with the answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SiteAsk {
    Power(u32, Power),
    ReadClip(u32),
    WriteClip(u32, String),
    Notify(u32, Notice),
    CloseNotice(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoticeEvent {
    Show,
    Click,
    Close,
    Error,
}

/// What the browser says to that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SiteSaid {
    Power(u32, Permit),
    /// `None`: it may not.
    Clip(u32, Option<String>),
    Wrote(u32, bool),
    Notice(u32, NoticeEvent),
}

/// Whether what is at `url` came over a connection nobody else can change: `https`, or from
/// this computer.
pub fn is_secure(url: &Url) -> bool {
    match (url.scheme(), url.host()) {
        ("https" | "wss", _) => true,
        ("http" | "ws", Some(url::Host::Domain(d))) => d == "localhost" || d.ends_with(".localhost"),
        ("http" | "ws", Some(url::Host::Ipv4(a))) => a.is_loopback(),
        ("http" | "ws", Some(url::Host::Ipv6(a))) => a.is_loopback(),
        _ => false,
    }
}

impl Runtime {
    pub fn site_said(&mut self, said: SiteSaid) {
        let args: Vec<Value> = match said {
            SiteSaid::Power(id, p) => vec!["power".into(), id.into(), p.name().into()],
            SiteSaid::Clip(id, text) => vec!["clip".into(), id.into(), text.into()],
            SiteSaid::Wrote(id, ok) => vec!["wrote".into(), id.into(), ok.into()],
            SiteSaid::Notice(id, e) => {
                let e = match e {
                    NoticeEvent::Show => "show",
                    NoticeEvent::Click => "click",
                    NoticeEvent::Close => "close",
                    NoticeEvent::Error => "error",
                };
                vec!["notice".into(), id.into(), e.into()]
            }
        };
        self.call_global("__oxide_site", &args);
    }
}

fn ask(of: impl FnOnce(u32) -> SiteAsk) -> Result<Value> {
    Ok(with(|st| {
        let id = st.next_ask();
        st.requests.push(HostRequest::Site(of(id)));
        id
    })
    .into())
}

/// `isSecure()`: of this document alone.
fn secure(_: &mut Call) -> Result<Value> {
    Ok(with(|st| st.principal.as_ref().is_some_and(is_secure)).into())
}

/// `wasUsed()`: whether the user has done something in the page.
fn was_used(_: &mut Call) -> Result<Value> {
    Ok(with(|st| st.activated).into())
}

/// `permits()` → what notifications and the clipboard are now.
fn permits(_: &mut Call) -> Result<Value> {
    let (n, c) = with(|st| (st.wants.notifications, st.wants.clipboard));
    Ok(Value::list([n, c].map(|p| Value::from(p.name()))))
}

/// `askPower(clipboard)` → id.
fn ask_power(c: &mut Call) -> Result<Value> {
    let power = if c.truthy(0) { Power::Clipboard } else { Power::Notifications };
    ask(|id| SiteAsk::Power(id, power))
}

fn read_clip(_: &mut Call) -> Result<Value> {
    ask(SiteAsk::ReadClip)
}

/// `writeClip(text)` → id, or `null`: it is too long.
fn write_clip(c: &mut Call) -> Result<Value> {
    let text = c.str(0)?;
    if text.len() > MAX_CLIP {
        return Ok(Value::Null);
    }
    ask(|id| SiteAsk::WriteClip(id, text))
}

/// `notify(title, body, tag, silent)` → id.
fn notify(c: &mut Call) -> Result<Value> {
    let short = |s: String| s.chars().take(MAX_NOTICE).collect::<String>();
    let notice = Notice { title: short(c.str(0)?), body: short(c.str(1)?), tag: short(c.str(2)?), silent: c.truthy(3) };
    ask(|id| SiteAsk::Notify(id, notice))
}

/// `closeNotice(id)`.
fn close_notice(c: &mut Call) -> Result<Value> {
    let id = c.num(0).unwrap_or(0.0) as u32;
    with(|st| st.requests.push(HostRequest::Site(SiteAsk::CloseNotice(id))));
    Ok(Value::Undefined)
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("isSecure", secure, 0),
    ("permits", permits, 0),
    ("wasUsed", was_used, 0),
    ("askPower", ask_power, 1),
    ("readClip", read_clip, 0),
    ("writeClip", write_clip, 1),
    ("notify", notify, 4),
    ("closeNotice", close_notice, 1),
];
