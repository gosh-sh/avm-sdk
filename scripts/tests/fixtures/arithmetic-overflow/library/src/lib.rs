//! Plain steps that a linked library compiles by itself.
#![no_std]
#![forbid(unsafe_code)]

#[inline(never)]
pub fn add_64(left: u64, right: u64) -> u64 {
    left + right
}

#[inline(never)]
pub fn add_128(left: u128, right: u128) -> u128 {
    left + right
}
