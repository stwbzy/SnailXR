//! Reused buffers for encoded access units, so a steady stream allocates
//! nothing per frame: the encoder takes one and whoever drops the finished
//! frame gives it back.

use std::sync::Mutex;

/// A few frames are in flight at once: being encoded, queued and being sent.
const POOL_BUFFERS: usize = 4;
/// Larger buffers are freed rather than kept.
const MAX_POOLED_CAPACITY: usize = 4 * 1024 * 1024;

static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// A copy of `bitstream` in a recycled buffer when one is free. Never blocks.
#[cfg_attr(not(any(test, snail_has_vaapi, snail_has_nvenc)), allow(dead_code))]
pub(crate) fn pooled_copy(bitstream: &[u8]) -> Vec<u8> {
    let mut buffer = POOL
        .try_lock()
        .ok()
        .and_then(|mut pool| pool.pop())
        .unwrap_or_default();
    buffer.extend_from_slice(bitstream);
    buffer
}

/// Gives the bytes of a finished access unit back to the encoder.
pub fn recycle_bitstream(mut buffer: Vec<u8>) {
    if buffer.capacity() == 0 || buffer.capacity() > MAX_POOLED_CAPACITY {
        return;
    }
    buffer.clear();
    if let Ok(mut pool) = POOL.try_lock() {
        if pool.len() < POOL_BUFFERS {
            pool.push(buffer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recycled_buffer_is_handed_out_again() {
        let mut buffer = Vec::with_capacity(1000);
        buffer.push(1);
        let address = buffer.as_ptr();
        recycle_bitstream(buffer);
        // The pool is shared by the whole test binary: only this test uses it.
        let copy = pooled_copy(&[2, 3]);
        assert_eq!(copy, [2, 3]);
        assert_eq!(copy.as_ptr(), address);
    }
}
