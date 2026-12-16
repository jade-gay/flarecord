use super::*;

unsafe extern "C" {
    fn mmap(
        address: *mut u8,
        length: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut u8;
    fn munmap(address: *mut u8, length: usize) -> c_int;
}

pub(super) struct Thunks {
    page: *mut u8,
    length: usize,
}

impl Thunks {
    pub(super) unsafe fn new(
        base: usize,
        functions: [usize; 3],
        channel_stack: u32,
    ) -> io::Result<Self> {
        const PRIVATE_ANONYMOUS_NO_REPLACE: c_int = 0x100022;
        let length = unsafe { getpagesize() } as usize;
        for distance in (1..=32).map(|megabytes| megabytes << 20) {
            let Some(hint) = base.checked_sub(distance) else {
                continue;
            };
            let hint = ptr::with_exposed_provenance_mut(hint);
            // Keep the call stubs within rel32 range without replacing an
            // existing mapping.
            let page = unsafe {
                mmap(
                    hint,
                    length,
                    PROT_READ | PROT_WRITE,
                    PRIVATE_ANONYMOUS_NO_REPLACE,
                    -1,
                    0,
                )
            };
            if page.addr() == usize::MAX {
                continue;
            }
            let thunks = Self { page, length };
            unsafe {
                for (index, target) in functions.into_iter().enumerate() {
                    let mut stub = page.add(index * 32);
                    if index == 1 {
                        // Read the selected channel from the caller's frame.
                        // The call pushed its return address before the stub.
                        // lea r8, [rsp + disp32]
                        stub.cast::<[u8; 4]>().write([0x4c, 0x8d, 0x84, 0x24]);
                        stub.add(4)
                            .cast::<[u8; 4]>()
                            .write_unaligned((channel_stack + 8).to_le_bytes());
                        stub = stub.add(8);
                    }
                    let mut jump = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                    jump[6..].copy_from_slice(&target.to_le_bytes());
                    stub.cast::<[u8; 14]>().write(jump);
                }
                if mprotect(page.cast(), length, PROT_READ | PROT_EXEC) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            return Ok(thunks);
        }
        Err(io::Error::other(
            "could not place CallTimer call stubs near Phoenix",
        ))
    }

    pub(super) fn addresses(&self) -> [usize; 3] {
        [
            self.page.addr(),
            self.page.addr() + 32,
            self.page.addr() + 64,
        ]
    }
}

impl Drop for Thunks {
    fn drop(&mut self) {
        unsafe { munmap(self.page, self.length) };
    }
}

pub(super) struct Patch {
    address: usize,
    original: [u8; 8],
    replacement: [u8; 8],
    length: usize,
    protection: c_int,
}

impl Patch {
    pub(super) unsafe fn direct(address: usize, original: usize, shim: usize) -> io::Result<Self> {
        let mut expected = [0xe8, 0, 0, 0, 0, 0, 0, 0];
        expected[1..5].copy_from_slice(&relative(original, address + 5)?);
        unsafe { Self::call(address, expected, shim, 5) }
    }

    pub(super) unsafe fn indirect(address: usize, slot: usize, shim: usize) -> io::Result<Self> {
        let mut expected = [0xff, 0x15, 0, 0, 0, 0, 0, 0];
        expected[2..6].copy_from_slice(&relative(slot, address + 6)?);
        unsafe { Self::call(address, expected, shim, 6) }
    }

    unsafe fn call(
        address: usize,
        original: [u8; 8],
        shim: usize,
        length: usize,
    ) -> io::Result<Self> {
        let mut replacement = [0xe8, 0, 0, 0, 0, 0x90, 0, 0];
        replacement[1..5].copy_from_slice(&relative(shim, address + 5)?);
        let live: &[u8] =
            unsafe { std::slice::from_raw_parts(ptr::with_exposed_provenance(address), length) };
        if live != &original[..length] {
            return Err(io::Error::other("unexpected CallTimer render call"));
        }
        Ok(Self {
            address,
            original,
            replacement,
            length,
            protection: PROT_READ | PROT_EXEC,
        })
    }

    pub(super) unsafe fn slot(base: usize, slot: Slot, shim: usize) -> io::Result<Self> {
        let original = unsafe { slot.check(base)? }.to_le_bytes();
        Ok(Self {
            address: base + slot.0,
            original,
            replacement: shim.to_le_bytes(),
            length: 8,
            protection: PROT_READ,
        })
    }

    unsafe fn write(&self, replacement: bool) -> io::Result<()> {
        let (from, to) = if replacement {
            (&self.original, &self.replacement)
        } else {
            (&self.replacement, &self.original)
        };
        let page_size = unsafe { getpagesize() } as usize;
        let start = self.address / page_size * page_size;
        let bytes = (self.address + self.length - start).next_multiple_of(page_size);
        let page = ptr::with_exposed_provenance_mut(start);
        let patch = ptr::with_exposed_provenance_mut(self.address);
        unsafe {
            if mprotect(page, bytes, PROT_READ | PROT_WRITE) != 0 {
                return Err(io::Error::last_os_error());
            }
            ptr::copy_nonoverlapping(to.as_ptr(), patch, self.length);
            if mprotect(page, bytes, self.protection) != 0 {
                let error = io::Error::last_os_error();
                ptr::copy_nonoverlapping(from.as_ptr(), patch, self.length);
                if mprotect(page, bytes, self.protection) != 0 {
                    eprintln!("Flarecord: could not restore CallTimer page permissions");
                    std::process::exit(1);
                }
                return Err(error);
            }
        }
        Ok(())
    }
}

fn relative(target: usize, end: usize) -> io::Result<[u8; 4]> {
    i32::try_from(target as i128 - end as i128)
        .map(i32::to_le_bytes)
        .map_err(|_| io::Error::other("CallTimer call target is outside rel32 range"))
}

pub(super) unsafe fn install(patches: &[Patch]) -> io::Result<()> {
    for (index, patch) in patches.iter().enumerate() {
        if let Err(error) = unsafe { patch.write(true) } {
            for previous in patches[..index].iter().rev() {
                if unsafe { previous.write(false) }.is_err() {
                    eprintln!("Flarecord: could not restore the original CallTimer targets");
                    std::process::exit(1);
                }
            }
            return Err(error);
        }
    }
    Ok(())
}
