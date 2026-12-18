//! Checked adapters for Phoenix's owned HTTP request body.
use std::ffi::{c_int, c_void};
use std::io;
use std::mem::transmute;
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::client::NativeBuild;
use crate::{PROT_EXEC, PROT_READ, PROT_WRITE, getpagesize, mprotect};

mod stream;

pub(super) fn inject(id: String, revision: u64, site: super::Site, text: String) {
    stream::inject(id, revision, site, text);
}

#[repr(C)]
struct Future {
    data: *mut c_void,
    table: *const c_void,
}

type Send = unsafe extern "C-unwind" fn(*const c_void, *mut u8) -> Future;
type Allocate = unsafe extern "C-unwind" fn(usize, usize) -> *mut u8;
type Deallocate = unsafe extern "C-unwind" fn(*mut u8, usize, usize);
type Receive =
    unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *const Event, *mut c_void) -> *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Event {
    name: *const u8,
    name_len: usize,
    data: *const u8,
    len: usize,
    rest: [std::mem::MaybeUninit<usize>; 4],
}

struct Native {
    send: Send,
    allocate: Allocate,
    deallocate: Deallocate,
    receive: [Receive; 4],
}
static NATIVE: OnceLock<Native> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct HostVec {
    capacity: usize,
    data: *mut u8,
    len: usize,
}

// Both checked builds use bytes::Bytes with the vtable first. The callbacks
// crossing back into Phoenix return buffers allocated by Phoenix itself.
#[repr(C)]
struct Bytes {
    table: *const BytesTable,
    data: *const u8,
    len: usize,
    owner: AtomicUsize,
}

#[repr(C)]
struct BytesMut {
    data: *mut u8,
    len: usize,
    capacity: usize,
    representation: usize,
}

#[repr(C)]
struct BytesTable {
    clone: unsafe extern "C-unwind" fn(&AtomicUsize, *const u8, usize) -> Bytes,
    into_vec: unsafe extern "C-unwind" fn(usize, *const u8, usize) -> HostVec,
    into_mut: unsafe extern "C-unwind" fn(usize, *const u8, usize) -> BytesMut,
    unique: unsafe extern "C-unwind" fn(&AtomicUsize) -> bool,
    drop: unsafe extern "C-unwind" fn(usize, *const u8, usize),
}

static BYTES: BytesTable = BytesTable {
    clone: clone_bytes,
    into_vec,
    into_mut,
    unique,
    drop: drop_bytes,
};

// The native allocator owns the backing bytes. Flarecord owns only this
// reference count, reached exclusively through BYTES's callbacks.
struct Buffer {
    count: AtomicUsize,
    data: *mut u8,
    len: usize,
}

fn owned_bytes(data: &[u8]) -> Option<Bytes> {
    let native = NATIVE.get()?;
    let pointer = unsafe { (native.allocate)(data.len(), 1) };
    if pointer.is_null() {
        return None;
    }
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), pointer, data.len()) };
    let buffer = Box::into_raw(Box::new(Buffer {
        count: AtomicUsize::new(1),
        data: pointer,
        len: data.len(),
    }));
    Some(Bytes {
        table: &BYTES,
        data: pointer,
        len: data.len(),
        owner: AtomicUsize::new(buffer.expose_provenance()),
    })
}

unsafe extern "C-unwind" fn clone_bytes(owner: &AtomicUsize, data: *const u8, len: usize) -> Bytes {
    let address = owner.load(Ordering::Relaxed);
    let buffer = unsafe { &*ptr::with_exposed_provenance::<Buffer>(address) };
    if buffer.count.fetch_add(1, Ordering::Relaxed) > isize::MAX as usize {
        std::process::abort();
    }
    Bytes {
        table: &BYTES,
        data,
        len,
        owner: AtomicUsize::new(address),
    }
}

unsafe extern "C-unwind" fn drop_bytes(owner: usize, _: *const u8, _: usize) {
    let pointer = ptr::with_exposed_provenance_mut::<Buffer>(owner);
    if unsafe { (*pointer).count.fetch_sub(1, Ordering::Release) } == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        let buffer = unsafe { Box::from_raw(pointer) };
        unsafe {
            (NATIVE.get().expect("installed LinkReplacer").deallocate)(buffer.data, buffer.len, 1)
        };
    }
}

unsafe extern "C-unwind" fn into_vec(owner: usize, data: *const u8, len: usize) -> HostVec {
    let pointer = if len == 0 {
        ptr::dangling_mut()
    } else {
        let pointer = unsafe { (NATIVE.get().expect("installed LinkReplacer").allocate)(len, 1) };
        if pointer.is_null() {
            std::process::abort();
        }
        unsafe { ptr::copy_nonoverlapping(data, pointer, len) };
        pointer
    };
    unsafe { drop_bytes(owner, data, len) };
    HostVec {
        capacity: len,
        data: pointer,
        len,
    }
}

unsafe extern "C-unwind" fn into_mut(owner: usize, data: *const u8, len: usize) -> BytesMut {
    let vector = unsafe { into_vec(owner, data, len) };
    let capacity_class = (usize::BITS - (vector.capacity >> 10).leading_zeros()).min(7) as usize;
    BytesMut {
        data: vector.data,
        len: vector.len,
        capacity: vector.capacity,
        representation: (capacity_class << 2) | 1,
    }
}

unsafe extern "C-unwind" fn unique(_: &AtomicUsize) -> bool {
    false
}

pub(super) fn installed() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

pub(super) fn install(base: usize, build: NativeBuild) -> io::Result<()> {
    if build == NativeBuild::Unknown {
        return Err(io::Error::other("unverified Phoenix message transport"));
    }
    let send = base + build.offset(0x16dd7835, 0x18160541);
    let send_slot = base + build.offset(0x187fee18, 0x19ca6030);
    let allocate = base + build.offset(0xf2f8662, 0xff6ea27);
    let deallocate = base + build.offset(0xf2f86a7, 0xff6ea83);
    let receive = [
        (
            base + build.offset(0x18854ef8, 0x19cfa2e0),
            base + build.offset(0x176cf100, 0x18ad6490),
        ),
        (
            base + build.offset(0x18854f40, 0x19cfa328),
            base + build.offset(0x176d6d80, 0x18add280),
        ),
        (
            base + build.offset(0x18854f10, 0x19cfa2f8),
            base + build.offset(0x176d33d0, 0x18ada410),
        ),
        (
            base + build.offset(0x18854f28, 0x19cfa310),
            base + build.offset(0x176d33d0, 0x18ada410),
        ),
    ];
    let expected = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x00, 0x10,
        0x00, 0x00,
    ];
    unsafe {
        // Block Telemetry may already own the vtable slot. Hook the checked
        // entry so direct API calls and calls forwarded by that plugin agree.
        let slot = ptr::with_exposed_provenance::<usize>(send_slot).read();
        if slot != send && slot != crate::telemetry::hook_address() {
            return Err(io::Error::other("unexpected Phoenix transport slot"));
        }
        if slice::from_raw_parts(ptr::with_exposed_provenance::<u8>(send), expected.len())
            != expected
        {
            return Err(io::Error::other(
                "unexpected Phoenix message transport entry",
            ));
        }
        for &(slot, original) in &receive {
            if ptr::with_exposed_provenance::<usize>(slot).read() != original {
                return Err(io::Error::other("unexpected Phoenix message reducer"));
            }
        }
        let mut slots = stream::prepare(base, build)?;
        for ((slot, original), callback) in receive.into_iter().zip([
            receive_message::<0> as *const () as usize,
            receive_message::<1> as *const () as usize,
            receive_delete::<2> as *const () as usize,
            receive_delete::<3> as *const () as usize,
        ]) {
            slots.push((slot, original, callback));
        }
        let trampoline = mmap(ptr::null_mut(), 64, PROT_READ | PROT_WRITE, 0x22, -1, 0);
        if trampoline.addr() == usize::MAX {
            return Err(io::Error::last_os_error());
        }
        ptr::copy_nonoverlapping(expected.as_ptr(), trampoline, expected.len());
        trampoline
            .add(expected.len())
            .cast::<[u8; 17]>()
            .write(jump(send + expected.len()));
        if mprotect(trampoline.cast(), 64, PROT_READ | PROT_EXEC) != 0 {
            let error = io::Error::last_os_error();
            munmap(trampoline, 64);
            return Err(error);
        }
        NATIVE
            .set(Native {
                send: transmute::<*mut u8, Send>(trampoline),
                allocate: transmute::<usize, Allocate>(allocate),
                deallocate: transmute::<usize, Deallocate>(deallocate),
                receive: [
                    transmute::<usize, Receive>(receive[0].1),
                    transmute::<usize, Receive>(receive[1].1),
                    transmute::<usize, Receive>(receive[2].1),
                    transmute::<usize, Receive>(receive[3].1),
                ],
            })
            .map_err(|_| io::Error::other("LinkReplacer already initialized"))?;
        let rollback = |count: usize| {
            for &(slot, original, _) in slots[..count].iter().rev() {
                if write_slot(slot, original).is_err() {
                    std::process::abort();
                }
            }
        };
        for (index, &(slot, _, replacement)) in slots.iter().enumerate() {
            if let Err(error) = write_slot(slot, replacement) {
                rollback(index);
                return Err(error);
            }
        }
        let page_size = getpagesize() as usize;
        let start = send / page_size * page_size;
        let length = (send + expected.len() - start).next_multiple_of(page_size);
        let page = ptr::with_exposed_provenance_mut(start);
        if mprotect(page, length, PROT_READ | PROT_WRITE) != 0 {
            let error = io::Error::last_os_error();
            rollback(slots.len());
            return Err(error);
        }
        ptr::with_exposed_provenance_mut::<[u8; 17]>(send)
            .write(jump(send_request as *const () as usize));
        if mprotect(page, length, PROT_READ | PROT_EXEC) != 0 {
            let error = io::Error::last_os_error();
            ptr::with_exposed_provenance_mut::<[u8; 17]>(send).write(expected);
            if mprotect(page, length, PROT_READ | PROT_EXEC) != 0 {
                std::process::abort();
            }
            rollback(slots.len());
            return Err(error);
        }
    }
    INSTALLED.store(true, Ordering::Relaxed);
    Ok(())
}

unsafe fn write_slot(address: usize, value: usize) -> io::Result<()> {
    unsafe {
        let size = getpagesize() as usize;
        let page = ptr::with_exposed_provenance_mut(address / size * size);
        let slot = ptr::with_exposed_provenance_mut::<usize>(address);
        let old = slot.read();
        if mprotect(page, size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        slot.write(value);
        if mprotect(page, size, PROT_READ) != 0 {
            let error = io::Error::last_os_error();
            slot.write(old);
            if mprotect(page, size, PROT_READ) != 0 {
                std::process::abort();
            }
            return Err(error);
        }
        Ok(())
    }
}

unsafe extern "C-unwind" fn receive_message<const KIND: usize>(
    output: *mut c_void,
    store: *mut c_void,
    event: *const Event,
    context: *mut c_void,
) -> *mut c_void {
    let native = NATIVE.get().expect("installed LinkReplacer");
    // This synchronous reducer only rewrites JSON and queues metadata work.
    // Its decoder owns the native records; no store pointer leaves this call.
    let replacement = std::panic::catch_unwind(|| unsafe {
        let event = &*event;
        if event.len > 512 * 1024 {
            return None;
        }
        super::incoming(slice::from_raw_parts(event.data, event.len))
    })
    .ok()
    .flatten();
    unsafe {
        if let Some(replacement) = replacement {
            let mut local = *event;
            local.data = replacement.as_ptr();
            local.len = replacement.len();
            (native.receive[KIND])(output, store, &local, context)
        } else {
            (native.receive[KIND])(output, store, event, context)
        }
    }
}

unsafe extern "C-unwind" fn receive_delete<const KIND: usize>(
    output: *mut c_void,
    store: *mut c_void,
    event: *const Event,
    context: *mut c_void,
) -> *mut c_void {
    let _ = std::panic::catch_unwind(|| unsafe {
        let event = &*event;
        super::receive::cancel(slice::from_raw_parts(event.data, event.len));
    });
    unsafe {
        (NATIVE.get().expect("installed LinkReplacer").receive[KIND])(output, store, event, context)
    }
}

unsafe extern "C-unwind" fn send_request(transport: *const c_void, request: *mut u8) -> Future {
    // The request owns a String at +b0 and a Bytes body (tag 3) at +80.
    // Only channel-message JSON is eligible; uploads and other API bodies pass.
    unsafe {
        let url = &*request.add(0xb0).cast::<HostVec>();
        if url.len <= url.capacity && url.len <= 16 * 1024 {
            let url = str::from_utf8(slice::from_raw_parts(url.data, url.len)).unwrap_or_default();
            if super::SITE.read().is_ok_and(|site| site.is_some()) {
                super::unfurl::observe(request, url);
            }
            if super::message_route(url) && request.add(0x78).cast::<usize>().read() == 3 {
                let body = &mut *request.add(0x80).cast::<Bytes>();
                if body.len <= 8 * 1024 * 1024
                    && !body.table.is_null()
                    && let Some(replacement) =
                        super::outgoing_with_clear_urls(slice::from_raw_parts(body.data, body.len))
                    && let Some(replacement) = owned_bytes(&replacement)
                {
                    let old = ptr::replace(body, replacement);
                    ((*old.table).drop)(old.owner.load(Ordering::Relaxed), old.data, old.len);
                }
            }
        }
        (NATIVE.get().expect("installed LinkReplacer").send)(transport, request)
    }
}

fn jump(target: usize) -> [u8; 17] {
    let mut jump = [
        0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x90, 0x90, 0x90,
    ];
    jump[6..14].copy_from_slice(&target.to_ne_bytes());
    jump
}

unsafe extern "C" {
    fn mmap(
        address: *mut u8,
        length: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut u8;
    fn munmap(address: *mut u8, length: usize) -> c_int;
}
