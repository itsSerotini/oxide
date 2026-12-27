//! Memory of `ArrayBuffer`s, which can go from one engine to another.

use v8::{Local, PinScope};

/// What an `ArrayBuffer` held. Cloning it doesn't copy that.
#[derive(Clone)]
pub struct Memory(v8::SharedRef<v8::BackingStore>);

// SAFETY: made of a `Vec`, or taken from a buffer that has let go of it. So no script uses
// it until one engine gets it, and V8 counts and frees such stores on any thread.
unsafe impl Send for Memory {}

impl Memory {
    /// Takes a buffer's memory; one that can't lose it (WebAssembly's) is copied.
    pub(super) fn take(buffer: Local<v8::ArrayBuffer>) -> Self {
        let store = buffer.get_backing_store();
        if buffer.is_detachable() && buffer.detach(None) == Some(true) {
            return Self(store);
        }
        store.iter().map(|b| b.get()).collect::<Vec<u8>>().into()
    }

    pub(super) fn buffer<'s>(&self, scope: &PinScope<'s, '_>) -> Local<'s, v8::ArrayBuffer> {
        v8::ArrayBuffer::with_backing_store(scope, &self.0)
    }
}

impl From<Vec<u8>> for Memory {
    fn from(v: Vec<u8>) -> Self {
        Self(v8::ArrayBuffer::new_backing_store_from_vec(v).make_shared())
    }
}

impl PartialEq for Memory {
    /// Whether they are the same memory.
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(&*self.0, &*other.0)
    }
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Memory({} bytes)", self.0.byte_length())
    }
}
