//! What pages and workers ask of the browser alike: `fetch` and `XMLHttpRequest`, WebSockets
//! and databases (`net.js`, `idb.js`), and how its answers get to them.
//!
//! A page's requests wait in its state until the host takes them; a worker's go to the host
//! at once, which knows whose they are.

use serde::{Deserialize, Serialize};

use crate::Blob;
use crate::engine::{Call, Native, Result, Value};
use crate::idb::{IdbAsk, IdbError, IdbKind, IdbOp, IdbRange, IdbReply, IdbResult, IdbScan, IdbWant, IndexKey, StoreInfo};
use crate::natives::{self, HostRequest, WsData};
use crate::{forms, worker};

/// The start of a response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchHead {
    pub status: u16,
    pub status_text: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// A response, as it comes: a head, parts of the body, and the end (`Some`: it failed,
/// which may be all there is).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FetchPart {
    Head(FetchHead),
    Data(Blob),
    End(Option<String>),
}

/// What the browser says to the page or worker that asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostAnswer {
    Fetch {
        id: u32,
        part: FetchPart,
    },
    /// The socket connected, with the subprotocol and extensions agreed.
    WsOpened {
        id: u32,
        protocol: String,
        extensions: String,
    },
    WsMessage {
        id: u32,
        data: WsData,
    },
    /// So many bytes of what was sent have gone to the network.
    WsSent {
        id: u32,
        bytes: u64,
    },
    /// `error`: it failed, or closed uncleanly.
    WsClosed {
        id: u32,
        code: u16,
        reason: String,
        clean: bool,
        error: bool,
    },
    Idb(IdbReply),
}

impl HostAnswer {
    /// The function of the page's that hears it, and what of.
    pub(crate) fn call(self) -> (&'static str, Vec<Value>) {
        let v = |items: Vec<Value>| items;
        match self {
            Self::Fetch { id, part } => {
                let mut args = v(vec![id.into()]);
                match part {
                    FetchPart::Head(h) => {
                        let headers = Value::list(h.headers.into_iter().flat_map(|(k, v)| [k, v]));
                        args.extend(["head".into(), h.status.into(), h.status_text.into(), h.url.into(), headers]);
                    }
                    FetchPart::Data(b) => args.extend(["data".into(), Value::Memory(b.0.into())]),
                    FetchPart::End(e) => args.extend(["end".into(), e.into()]),
                }
                ("__oxide_fetch", args)
            }
            Self::WsOpened { id, protocol, extensions } => {
                ("__oxide_ws", vec![id.into(), "open".into(), protocol.into(), extensions.into()])
            }
            Self::WsMessage { id, data } => {
                let data = match data {
                    WsData::Text(t) => Value::Str(t),
                    WsData::Binary(b) => Value::Memory(b.into()),
                };
                ("__oxide_ws", vec![id.into(), "message".into(), data])
            }
            Self::WsSent { id, bytes } => ("__oxide_ws", vec![id.into(), "sent".into(), bytes.into()]),
            Self::WsClosed { id, code, reason, clean, error } => {
                ("__oxide_ws", vec![id.into(), "close".into(), code.into(), reason.into(), clean.into(), error.into()])
            }
            Self::Idb(r) => ("__oxide_idb", reply(r)),
        }
    }
}

fn stores(all: Vec<StoreInfo>) -> Value {
    Value::List(
        all.into_iter()
            .map(|s| {
                let indexes = s.indexes.into_iter().map(|i| {
                    let all: [Value; 5] = [i.id.into(), i.name.into(), i.key_path.into(), i.unique.into(), i.multi.into()];
                    Value::list(all)
                });
                let all: [Value; 5] = [s.id.into(), s.name.into(), s.key_path.into(), s.auto.into(), Value::list(indexes)];
                Value::list(all)
            })
            .collect(),
    )
}

/// What `heard` in `idb.js` is given.
fn reply(r: IdbReply) -> Vec<Value> {
    let failed = |kind: &str, id: u32, e: IdbError| vec![kind.into(), id.into(), e.name.into(), e.message.into()];
    match r {
        IdbReply::Opened { req, schema } => vec!["opened".into(), req.into(), schema.version.into(), stores(schema.stores)],
        IdbReply::Upgrade { req, schema, to } => {
            vec!["upgrade".into(), req.into(), schema.version.into(), stores(schema.stores), to.into()]
        }
        IdbReply::Blocked { req, old, new } => vec!["blocked".into(), req.into(), old.into(), new.into()],
        IdbReply::Failed { req, error } => failed("failed", req, error),
        IdbReply::Deleted { req, old } => vec!["deleted".into(), req.into(), old.into()],
        IdbReply::Listed { req, all } => {
            let all = all.into_iter().map(|(name, version)| Value::list([Value::from(name), version.into()]));
            vec!["listed".into(), req.into(), Value::list(all)]
        }
        IdbReply::Estimated { req, usage, quota } => vec!["estimated".into(), req.into(), usage.into(), quota.into()],
        IdbReply::VersionChange { conn, old, new } => vec!["versionchange".into(), conn.into(), old.into(), new.into()],
        IdbReply::Closed { conn } => vec!["closed".into(), conn.into()],
        IdbReply::Done { req, result: Err(e), .. } => vec!["done".into(), req.into(), false.into(), e.name.into(), e.message.into()],
        IdbReply::Done { req, result: Ok(r), .. } => {
            let mut args: Vec<Value> = vec!["done".into(), req.into(), true.into()];
            match r {
                IdbResult::Nothing => {}
                IdbResult::Key(k) => args.push(k.0.into()),
                IdbResult::Count(n) => args.push(n.into()),
                IdbResult::Records { records, more } => {
                    let mut all = Vec::new();
                    for r in records {
                        all.extend([Value::Bytes(r.key.0), Value::Bytes(r.primary.0)]);
                        all.extend(r.value.map(|v| Value::Bytes(v.0)));
                    }
                    args.extend([Value::List(all), more.into()]);
                }
            }
            args
        }
        IdbReply::Ended { tx, error: None } => vec!["ended".into(), tx.into(), Value::Null],
        IdbReply::Ended { tx, error: Some(e) } => failed("ended", tx, e),
    }
}

/// Takes a request to where the host gets it.
fn tell(req: HostRequest) {
    match worker::here() {
        Some((hub, id)) => hub.host().request(id, req),
        None => natives::with(|st| st.requests.push(req)),
    }
}

fn next_id() -> u32 {
    if worker::here().is_some() { worker::next_ask() } else { natives::with(|st| st.next_ask()) }
}

fn number(c: &Call, i: usize) -> f64 {
    c.num(i).filter(|n| n.is_finite()).unwrap_or(0.0)
}

fn id(c: &Call, i: usize) -> u32 {
    number(c, i) as u32
}

/// A request, from `fetch`'s arguments.
pub(crate) fn fetch_request(c: &mut Call) -> Result<HostRequest> {
    let url = c.str(0)?;
    let method = c.str(1)?;
    let headers = c.strs(2)?.as_chunks::<2>().0.iter().map(|[k, v]| (k.clone(), v.clone())).collect();
    let (mode, credentials) = (c.str(3)?, c.str(4)?);
    let body = forms::body(c, 5)?;
    let (redirect, cache) = (c.str(8)?, c.str(9)?);
    Ok(HostRequest::Fetch { id: next_id(), url, method, body, headers, mode, credentials, redirect, cache })
}

/// `fetch(url, method, headers[k, v, …], mode, credentials, body, binary, layout, redirect,
/// cache)` → id.
fn fetch(c: &mut Call) -> Result<Value> {
    let req = fetch_request(c)?;
    let HostRequest::Fetch { id, .. } = req else { return Ok(Value::Null) };
    tell(req);
    Ok(id.into())
}

/// `fetchTook(id, bytes)`: so much of the body has been used, more may come.
fn fetch_took(c: &mut Call) -> Result<Value> {
    tell(HostRequest::FetchTook { id: id(c, 0), bytes: number(c, 1) as u64 });
    Ok(Value::Undefined)
}

fn fetch_abort(c: &mut Call) -> Result<Value> {
    tell(HostRequest::FetchAbort { id: id(c, 0) });
    Ok(Value::Undefined)
}

/// `utf8Length(text)`
fn utf8_length(c: &mut Call) -> Result<Value> {
    Ok(c.str(0)?.len().into())
}

/// `wsOpen(url, protocols)` → the socket's id.
fn ws_open(c: &mut Call) -> Result<Value> {
    let (url, protocols, id) = (c.str(0)?, c.strs(1)?, next_id());
    tell(HostRequest::WsOpen { id, url, protocols });
    Ok(id.into())
}

/// `wsSend(id, data)`: a string is a text message, a Uint8Array a binary one.
fn ws_send(c: &mut Call) -> Result<Value> {
    let data = match c.bytes(1)? {
        Some(b) => WsData::Binary(b),
        None => WsData::Text(c.str(1)?),
    };
    tell(HostRequest::WsSend { id: id(c, 0), data });
    Ok(Value::Undefined)
}

/// `wsClose(id, code, reason)` (`code` -1: none).
fn ws_close(c: &mut Call) -> Result<Value> {
    let code = c.num(1).unwrap_or(-1.0);
    let code = (0.0..=65535.0).contains(&code).then_some(code as u16);
    tell(HostRequest::WsClose { id: id(c, 0), code, reason: c.str(2)? });
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------------------------------
// Databases: see `idb.js` for what calls these, and `idb.rs` for what comes of it.

fn ask(a: IdbAsk) -> Result<Value> {
    tell(HostRequest::Idb(a));
    Ok(Value::Undefined)
}

/// Does `op` (the first two arguments: the transaction, and the request).
fn op(c: &Call, op: IdbOp) -> Result<Value> {
    ask(IdbAsk::Do { tx: id(c, 0), req: id(c, 1), op })
}

fn blob(c: &mut Call, i: usize) -> Result<Option<Blob>> {
    Ok(c.bytes(i)?.map(Blob))
}

fn blobs(c: &mut Call, i: usize) -> Result<Vec<Blob>> {
    Ok(c.all_bytes(i)?.into_iter().map(Blob).collect())
}

const LOWER_OPEN: u32 = 1;
const UPPER_OPEN: u32 = 2;
const BACK: u32 = 4;
const UNIQUE: u32 = 8;
const SOME: u32 = 16;
const VALUES: u32 = 32;

/// Arguments `i` to `i + 2`: the ends (or `null`), and flags.
fn range(c: &mut Call, i: usize) -> Result<IdbRange> {
    let flags = id(c, i + 2);
    Ok(IdbRange { lower: blob(c, i)?, upper: blob(c, i + 1)?, lower_open: flags & LOWER_OPEN != 0, upper_open: flags & UPPER_OPEN != 0 })
}

/// An index, or -1 for the store itself.
fn index(c: &Call, i: usize) -> Option<u64> {
    let n = number(c, i);
    (n >= 0.0).then_some(n as u64)
}

/// Something is on `idb.js`'s list of events.
fn idb_wake(_: &mut Call) -> Result<Value> {
    if worker::here().is_some() {
        worker::idb_due()
    } else {
        natives::with(|st| st.idb_due = true)
    }
    Ok(Value::Undefined)
}

/// A transaction was made, which can be used until the task is over.
fn idb_fresh(_: &mut Call) -> Result<Value> {
    if worker::here().is_some() {
        worker::idb_fresh()
    } else {
        natives::with(|st| st.idb_fresh = true)
    }
    Ok(Value::Undefined)
}

fn may_store(_: &mut Call) -> Result<Value> {
    Ok(if worker::here().is_some() { worker::may_store() } else { natives::with(|st| st.may_store()) }.into())
}

fn idb_open(c: &mut Call) -> Result<Value> {
    let version = c.num(3).filter(|v| *v >= 0.0).map(|v| v as u64);
    let kind = if number(c, 1) == 0.0 { IdbKind::Database } else { IdbKind::Cache };
    ask(IdbAsk::Open { req: id(c, 0), kind, name: c.str(2)?, version })
}

fn idb_delete(c: &mut Call) -> Result<Value> {
    ask(IdbAsk::Delete { req: id(c, 0), name: c.str(1)? })
}

fn idb_list(c: &mut Call) -> Result<Value> {
    ask(IdbAsk::List { req: id(c, 0) })
}

fn idb_estimate(c: &mut Call) -> Result<Value> {
    ask(IdbAsk::Estimate { req: id(c, 0) })
}

fn idb_close(c: &mut Call) -> Result<Value> {
    ask(IdbAsk::Close { conn: id(c, 0) })
}

fn idb_heard(c: &mut Call) -> Result<Value> {
    ask(IdbAsk::Heard { conn: id(c, 0) })
}

fn idb_begin(c: &mut Call) -> Result<Value> {
    let stores = c.nums(2)?.into_iter().map(|n| n as u64).collect();
    ask(IdbAsk::Begin { conn: id(c, 0), tx: id(c, 1), stores, write: c.truthy(3), strict: c.truthy(4) })
}

fn idb_commit(c: &mut Call) -> Result<Value> {
    ask(IdbAsk::Commit { tx: id(c, 0) })
}

fn idb_abort(c: &mut Call) -> Result<Value> {
    ask(IdbAsk::Abort { tx: id(c, 0) })
}

fn idb_put(c: &mut Call) -> Result<Value> {
    let (key, value) = (blob(c, 3)?, blob(c, 4)?.unwrap_or_default());
    let (ids, holes, keys) = (c.nums(6)?, c.nums(7)?, blobs(c, 8)?);
    let mut indexes: Vec<(u64, Vec<IndexKey>)> = Vec::new();
    for ((id, hole), key) in ids.into_iter().zip(holes).zip(keys) {
        let key = IndexKey { key, hole: (hole >= 0.0).then_some(hole as u32) };
        match indexes.last_mut() {
            Some((last, keys)) if *last == id as u64 => keys.push(key),
            _ => indexes.push((id as u64, vec![key])),
        }
    }
    op(c, IdbOp::Put { store: id(c, 2).into(), key, value, add: c.truthy(5), indexes })
}

fn idb_delete_range(c: &mut Call) -> Result<Value> {
    let range = range(c, 3)?;
    op(c, IdbOp::Delete { store: id(c, 2).into(), range })
}

fn idb_clear(c: &mut Call) -> Result<Value> {
    op(c, IdbOp::Clear { store: id(c, 2).into() })
}

fn idb_count(c: &mut Call) -> Result<Value> {
    let range = range(c, 4)?;
    op(c, IdbOp::Count { store: id(c, 2).into(), index: index(c, 3), range })
}

fn idb_scan(c: &mut Call) -> Result<Value> {
    let (flags, range) = (id(c, 6), range(c, 4)?);
    let scan = IdbScan {
        store: id(c, 2).into(),
        index: index(c, 3),
        range,
        back: flags & BACK != 0,
        unique: flags & UNIQUE != 0,
        after: blob(c, 7)?.zip(blob(c, 8)?),
        to: match blob(c, 9)? {
            Some(k) => Some((k, blob(c, 10)?)),
            None => None,
        },
        skip: id(c, 11),
        limit: id(c, 12),
        some: flags & SOME != 0,
        want: if flags & VALUES != 0 { IdbWant::Values } else { IdbWant::Keys },
    };
    op(c, IdbOp::Scan(scan))
}

fn idb_create_store(c: &mut Call) -> Result<Value> {
    let (name, key_path) = (c.str(3)?, c.str(4)?);
    op(c, IdbOp::CreateStore { id: id(c, 2).into(), name, key_path, auto: c.truthy(5) })
}

fn idb_delete_store(c: &mut Call) -> Result<Value> {
    op(c, IdbOp::DeleteStore { id: id(c, 2).into() })
}

fn idb_rename_store(c: &mut Call) -> Result<Value> {
    let name = c.str(3)?;
    op(c, IdbOp::RenameStore { id: id(c, 2).into(), name })
}

fn idb_create_index(c: &mut Call) -> Result<Value> {
    let (name, key_path) = (c.str(4)?, c.str(5)?);
    let (store, id) = (id(c, 2).into(), id(c, 3).into());
    op(c, IdbOp::CreateIndex { store, id, name, key_path, unique: c.truthy(6), multi: c.truthy(7) })
}

fn idb_delete_index(c: &mut Call) -> Result<Value> {
    op(c, IdbOp::DeleteIndex { id: id(c, 2).into() })
}

fn idb_rename_index(c: &mut Call) -> Result<Value> {
    let name = c.str(3)?;
    op(c, IdbOp::RenameIndex { id: id(c, 2).into(), name })
}

/// `idbFillIndex(tx, request, index, records' keys, how many keys of the index each has, those)`
fn idb_fill_index(c: &mut Call) -> Result<Value> {
    let (primaries, counts, mut keys) = (blobs(c, 3)?, c.nums(4)?, blobs(c, 5)?.into_iter());
    let records = primaries.into_iter().zip(counts).map(|(p, n)| (p, keys.by_ref().take(n as usize).collect())).collect();
    op(c, IdbOp::FillIndex { index: id(c, 2).into(), records })
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("fetch", fetch, 10),
    ("fetchTook", fetch_took, 2),
    ("fetchAbort", fetch_abort, 1),
    ("utf8Length", utf8_length, 1),
    ("decodeUtf8", natives::decode_utf8, 1),
    ("wsOpen", ws_open, 2),
    ("wsSend", ws_send, 2),
    ("wsClose", ws_close, 3),
    ("mayStore", may_store, 0),
    ("idbWake", idb_wake, 0),
    ("idbFresh", idb_fresh, 0),
    ("idbOpen", idb_open, 4),
    ("idbDelete", idb_delete, 2),
    ("idbList", idb_list, 1),
    ("idbEstimate", idb_estimate, 1),
    ("idbClose", idb_close, 1),
    ("idbHeard", idb_heard, 1),
    ("idbBegin", idb_begin, 5),
    ("idbCommit", idb_commit, 1),
    ("idbAbort", idb_abort, 1),
    ("idbPut", idb_put, 9),
    ("idbDeleteRange", idb_delete_range, 6),
    ("idbClear", idb_clear, 3),
    ("idbCount", idb_count, 7),
    ("idbScan", idb_scan, 13),
    ("idbCreateStore", idb_create_store, 6),
    ("idbDeleteStore", idb_delete_store, 3),
    ("idbRenameStore", idb_rename_store, 4),
    ("idbCreateIndex", idb_create_index, 8),
    ("idbDeleteIndex", idb_delete_index, 3),
    ("idbRenameIndex", idb_rename_index, 4),
    ("idbFillIndex", idb_fill_index, 6),
];
