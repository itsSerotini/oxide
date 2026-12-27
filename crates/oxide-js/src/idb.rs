//! What pages and workers ask of the databases the browser keeps for their site, and what
//! they hear back (IndexedDB, and the Cache API, which is made of the same).
//!
//! The objects scripts see are in `idb.js`; the browser runs the transactions. Whose
//! databases they are is nothing a renderer says. What it does say:
//! - **Ids** of connections, transactions and requests, which it picks itself; an
//!   upgrade's transaction has the number of its connection.
//! - **Names and key paths** as JSON, since they may be text that isn't valid Unicode.
//! - **Keys** as bytes that sort like the keys (see [`check_key`]).
//! - **Values** as bytes that mean something to `messaging.js` only.

use serde::{Deserialize, Serialize};

use crate::Blob;

/// What a database is for. Each kind has names of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum IdbKind {
    /// `indexedDB`.
    Database,
    /// What `caches` keeps.
    Cache,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdbAsk {
    /// The connection gets the number `req`, and so does the transaction of its upgrade.
    Open {
        req: u32,
        kind: IdbKind,
        name: String,
        version: Option<u64>,
    },
    Delete {
        req: u32,
        name: String,
    },
    /// `indexedDB.databases()`.
    List {
        req: u32,
    },
    /// How much the site keeps, and how much it may.
    Estimate {
        req: u32,
    },
    /// The connection is closed once its transactions are done.
    Close {
        conn: u32,
    },
    /// The connection's `versionchange` event is over.
    Heard {
        conn: u32,
    },
    Begin {
        conn: u32,
        tx: u32,
        stores: Vec<u64>,
        write: bool,
        strict: bool,
    },
    Do {
        tx: u32,
        req: u32,
        op: IdbOp,
    },
    Commit {
        tx: u32,
    },
    Abort {
        tx: u32,
    },
}

/// A key of an index: the key a store generates goes into it at `hole`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexKey {
    pub key: Blob,
    pub hole: Option<u32>,
}

/// Keys from `lower` to `upper`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdbRange {
    pub lower: Option<Blob>,
    pub upper: Option<Blob>,
    pub lower_open: bool,
    pub upper_open: bool,
}

/// What is wanted of the records found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdbWant {
    Keys,
    Values,
}

/// Which records of a store, or of an index of it, and in which order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdbScan {
    pub store: u64,
    pub index: Option<u64>,
    pub range: IdbRange,
    pub back: bool,
    /// Of records with the same key only the first.
    pub unique: bool,
    /// Go on after this record (its key, and its key in the store).
    pub after: Option<(Blob, Blob)>,
    /// Not before this key, or this record.
    pub to: Option<(Blob, Option<Blob>)>,
    /// Leave out so many.
    pub skip: u32,
    pub limit: u32,
    /// Fewer will do, if they are large.
    pub some: bool,
    pub want: IdbWant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdbOp {
    /// Answers the record's key. `key`: `None` if the store makes one up.
    Put {
        store: u64,
        key: Option<Blob>,
        value: Blob,
        add: bool,
        indexes: Vec<(u64, Vec<IndexKey>)>,
    },
    Delete {
        store: u64,
        range: IdbRange,
    },
    Clear {
        store: u64,
    },
    Count {
        store: u64,
        index: Option<u64>,
        range: IdbRange,
    },
    Scan(IdbScan),
    // What only an upgrade may do.
    CreateStore {
        id: u64,
        name: String,
        key_path: String,
        auto: bool,
    },
    DeleteStore {
        id: u64,
    },
    RenameStore {
        id: u64,
        name: String,
    },
    CreateIndex {
        store: u64,
        id: u64,
        name: String,
        key_path: String,
        unique: bool,
        multi: bool,
    },
    DeleteIndex {
        id: u64,
    },
    RenameIndex {
        id: u64,
        name: String,
    },
    /// The keys of records that were there before the index.
    FillIndex {
        index: u64,
        records: Vec<(Blob, Vec<Blob>)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexInfo {
    pub id: u64,
    pub name: String,
    pub key_path: String,
    pub unique: bool,
    pub multi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreInfo {
    pub id: u64,
    pub name: String,
    pub key_path: String,
    pub auto: bool,
    pub indexes: Vec<IndexInfo>,
}

/// What a database is made of.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schema {
    pub version: u64,
    pub stores: Vec<StoreInfo>,
}

/// The name of a `DOMException`, and what happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdbError {
    pub name: String,
    pub message: String,
}

impl IdbError {
    pub fn new(name: &str, message: impl Into<String>) -> Self {
        Self { name: name.into(), message: message.into() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdbRecord {
    pub key: Blob,
    pub primary: Blob,
    pub value: Option<Blob>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdbResult {
    Nothing,
    Key(Blob),
    Count(u64),
    /// `more`: there are others, which were too much for one answer.
    Records {
        records: Vec<IdbRecord>,
        more: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdbReply {
    Opened {
        req: u32,
        schema: Schema,
    },
    /// The upgrade's transaction has begun.
    Upgrade {
        req: u32,
        schema: Schema,
        to: u64,
    },
    /// Others are still connected.
    Blocked {
        req: u32,
        old: u64,
        new: Option<u64>,
    },
    Failed {
        req: u32,
        error: IdbError,
    },
    Deleted {
        req: u32,
        old: u64,
    },
    Listed {
        req: u32,
        all: Vec<(String, u64)>,
    },
    Estimated {
        req: u32,
        usage: u64,
        quota: u64,
    },
    /// Someone wants another version of a database this is connected to (`None`: none).
    VersionChange {
        conn: u32,
        old: u64,
        new: Option<u64>,
    },
    /// The browser has ended the connection: its data is gone.
    Closed {
        conn: u32,
    },
    Done {
        tx: u32,
        req: u32,
        result: std::result::Result<IdbResult, IdbError>,
    },
    /// The transaction is over (`None`: what it did is kept).
    Ended {
        tx: u32,
        error: Option<IdbError>,
    },
}

// What keys start with. Everything sorts by its first byte.
const END: u8 = 0;
const NUMBER: u8 = 0x10;
const DATE: u8 = 0x20;
const TEXT: u8 = 0x30;
const BINARY: u8 = 0x40;
const ARRAY: u8 = 0x50;

/// Whether these bytes are one key, as `idb.js` writes them: a number or date is its `f64`
/// with the bits turned so that they sort; text and bytes are their units, in one to three
/// bytes and none of them zero, then a zero; an array is its keys, then a zero.
pub fn check_key(key: &[u8]) -> bool {
    let mut b = key;
    let mut depth = 0usize;
    loop {
        let Some((&tag, rest)) = b.split_first() else { return false };
        b = rest;
        match tag {
            NUMBER | DATE => {
                let Some((bits, rest)) = b.split_first_chunk::<8>() else { return false };
                if number(*bits).is_nan() {
                    return false;
                }
                b = rest;
            }
            TEXT | BINARY => {
                loop {
                    let Some(&c) = b.first() else { return false };
                    let n = match c {
                        END => break,
                        1..=0x7f => 1,
                        0x80..=0xbf => 2,
                        _ => 3,
                    };
                    let Some(rest) = b.get(n..) else { return false };
                    b = rest;
                }
                b = &b[1..];
            }
            ARRAY => {
                depth += 1;
                // (Its first key, or its end.)
                if b.first() != Some(&END) {
                    continue;
                }
            }
            _ => return false,
        }
        while depth > 0 && b.first() == Some(&END) {
            depth -= 1;
            b = &b[1..];
        }
        if depth == 0 {
            return b.is_empty();
        }
    }
}

fn number(bits: [u8; 8]) -> f64 {
    let n = u64::from_be_bytes(bits);
    f64::from_bits(if n >> 63 == 1 { n ^ (1 << 63) } else { !n })
}

/// The number a key is, if it is one.
pub fn key_number(key: &[u8]) -> Option<f64> {
    let (&tag, bits) = key.split_first()?;
    (tag == NUMBER).then(|| bits.try_into().ok().map(number)).flatten()
}

/// The key a number is.
pub fn number_key(n: f64) -> Vec<u8> {
    let bits = (n + 0.0).to_bits();
    let bits = if bits >> 63 == 1 { !bits } else { bits ^ (1 << 63) };
    std::iter::once(NUMBER).chain(bits.to_be_bytes()).collect()
}
