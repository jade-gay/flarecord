use std::collections::VecDeque;
use std::ffi::c_void;
use std::io;
use std::mem::transmute;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::task::Waker;
use std::time::{Duration, Instant};

use super::{HostVec, NATIVE};
use crate::client::NativeBuild;
use crate::link_replacer::{Site, receive};

#[repr(C)]
struct Message {
    tag: usize,
    text: HostVec,
}
type Poll = unsafe extern "C-unwind" fn(*mut Message, *mut c_void, *mut c_void) -> *mut c_void;
static ORIGINAL: OnceLock<[Poll; 2]> = OnceLock::new();
struct Stream {
    address: usize,
    seen: Instant,
    waker: Waker,
    yield_to_socket: bool,
}
struct Frame {
    id: String,
    revision: u64,
    site: Site,
    text: String,
    expires: Instant,
    targets: Vec<usize>,
}
static STREAMS: Mutex<Vec<Stream>> = Mutex::new(Vec::new());
static FRAMES: Mutex<VecDeque<Frame>> = Mutex::new(VecDeque::new());

pub(super) fn prepare(base: usize, build: NativeBuild) -> io::Result<Vec<(usize, usize, usize)>> {
    let profiles = [
        (
            base + build.offset(0x186c2190, 0x19b6d4e0),
            base + build.offset(0x1629a530, 0x17569590),
        ),
        (
            base + build.offset(0x186c2168, 0x19b6d4b8),
            base + build.offset(0x1629a810, 0x17569870),
        ),
    ];
    for &(slot, expected) in &profiles {
        if unsafe { ptr::with_exposed_provenance::<usize>(slot).read() } != expected {
            return Err(io::Error::other(
                "unexpected Phoenix gateway receive stream",
            ));
        }
    }
    ORIGINAL
        .set(unsafe {
            [
                transmute::<usize, Poll>(profiles[0].1),
                transmute::<usize, Poll>(profiles[1].1),
            ]
        })
        .map_err(|_| io::Error::other("LinkReplacer streams already initialized"))?;
    Ok(profiles
        .into_iter()
        .zip([
            poll::<0> as *const () as usize,
            poll::<1> as *const () as usize,
        ])
        .map(|((slot, old), new)| (slot, old, new))
        .collect())
}

pub(super) fn inject(id: String, revision: u64, site: Site, text: String) {
    let targets = match STREAMS.lock() {
        Ok(mut streams) => {
            streams.retain(|stream| stream.seen.elapsed() < Duration::from_secs(120));
            streams
                .iter()
                .map(|stream| (stream.address, stream.waker.clone()))
                .collect::<Vec<_>>()
        }
        Err(_) => return,
    };
    if targets.is_empty() {
        return;
    }
    if let Ok(mut frames) = FRAMES.lock() {
        frames.retain(|frame| frame.expires > Instant::now() && !frame.targets.is_empty());
        if frames.len() >= 64 {
            frames.pop_front();
        }
        frames.push_back(Frame {
            id,
            revision,
            site,
            text,
            expires: Instant::now() + Duration::from_secs(10),
            targets: targets.iter().map(|(address, _)| *address).collect(),
        });
    }
    for (_, waker) in targets {
        waker.wake();
    }
}

unsafe extern "C-unwind" fn poll<const KIND: usize>(
    output: *mut Message,
    this: *mut c_void,
    context: *mut c_void,
) -> *mut c_void {
    // Native Context contains the borrowed Waker first. Keep only a cloned
    // Waker and the stream identity; no Context or store pointer escapes.
    let injected = std::panic::catch_unwind(|| unsafe {
        let waker = &**context.cast::<*const Waker>();
        let yield_to_socket = {
            let mut streams = STREAMS.lock().ok()?;
            if let Some(stream) = streams
                .iter_mut()
                .find(|stream| stream.address == this.addr())
            {
                stream.seen = Instant::now();
                if !stream.waker.will_wake(waker) {
                    stream.waker.clone_from(waker);
                }
                std::mem::take(&mut stream.yield_to_socket)
            } else {
                if streams.len() >= 64 {
                    streams.remove(0);
                }
                streams.push(Stream {
                    address: this.addr(),
                    seen: Instant::now(),
                    waker: waker.clone(),
                    yield_to_socket: false,
                });
                false
            }
        };
        let text = {
            let mut frames = FRAMES.lock().ok()?;
            frames.retain(|frame| {
                frame.expires > Instant::now()
                    && !frame.targets.is_empty()
                    && receive::current(&frame.id, frame.revision, &frame.site)
            });
            let frame = frames
                .iter_mut()
                .find(|frame| frame.targets.contains(&this.addr()))?;
            if yield_to_socket {
                waker.wake_by_ref();
                return None;
            }
            let index = frame
                .targets
                .iter()
                .position(|&target| target == this.addr())?;
            frame.targets.swap_remove(index);
            frame.text.clone()
        };
        let pointer = (NATIVE.get()?.allocate)(text.len(), 1);
        if pointer.is_null() {
            return None;
        }
        ptr::copy_nonoverlapping(text.as_ptr(), pointer, text.len());
        // Ready(Some(WsMessage::Text(String))) shares Text's tag and payload.
        output.write(Message {
            tag: 2,
            text: HostVec {
                capacity: text.len(),
                data: pointer,
                len: text.len(),
            },
        });
        if let Ok(mut streams) = STREAMS.lock()
            && let Some(stream) = streams
                .iter_mut()
                .find(|stream| stream.address == this.addr())
        {
            stream.yield_to_socket = true;
        }
        Some(())
    })
    .ok()
    .flatten()
    .is_some();
    if injected {
        output.cast()
    } else {
        unsafe { (ORIGINAL.get().expect("installed gateway streams")[KIND])(output, this, context) }
    }
}
