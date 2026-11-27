//! Raw evdev helpers shared by the pen, touch and power-button readers.
//!
//! `struct input_event` starts with a `struct timeval`, whose fields are
//! `long`s: 16 bytes on 64-bit ARM (Paper Pro), 8 bytes on 32-bit ARM
//! (reMarkable 2). type u16, code u16 and value i32 follow it.

use std::os::fd::RawFd;

#[cfg(not(target_arch = "arm"))]
pub const EVENT_SIZE: usize = 24;
#[cfg(target_arch = "arm")]
pub const EVENT_SIZE: usize = 16;

const TIMEVAL_SIZE: usize = EVENT_SIZE - 8;

/// (type, code, value) of one `input_event`.
pub fn parse(chunk: &[u8]) -> (u16, u16, i32) {
    let t = TIMEVAL_SIZE;
    (
        u16::from_le_bytes(chunk[t..t + 2].try_into().unwrap()),
        u16::from_le_bytes(chunk[t + 2..t + 4].try_into().unwrap()),
        i32::from_le_bytes(chunk[t + 4..t + 8].try_into().unwrap()),
    )
}

/// The range of an absolute axis (`EVIOCGABS`), as (minimum, maximum).
pub fn abs_range(fd: RawFd, axis: u16) -> Option<(i32, i32)> {
    // struct input_absinfo: value, minimum, maximum, fuzz, flat, resolution.
    let mut info = [0i32; 6];
    // _IOR('E', 0x40 + axis, struct input_absinfo)
    let request = (2u32 << 30) | ((std::mem::size_of_val(&info) as u32) << 16) | (u32::from(b'E') << 8) | (0x40 + u32::from(axis));
    let rc = unsafe { libc::ioctl(fd, request as _, info.as_mut_ptr()) };
    (rc == 0 && info[2] > info[1]).then_some((info[1], info[2]))
}
