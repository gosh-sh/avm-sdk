//! Changed account bytes of a `ChunkDelta` as byte ranges (`avm-block.md`,
//! AccountBodyDeltas, `ChunkRangeSet`).
//!
//! A changed chunk carries only the bytes that differ from its base chunk:
//! the same index of the previous canonical account image, or nothing for a
//! chunk beyond it. The range set is canonical, so the producer and every
//! verifier derive byte-identical payloads.

use avm_canonical::hash_domain;
use avm_canonical::HashDomain;

use crate::AvmBlockError;

/// `ChunkByteRange` header: `offset u32 LE` and `len u32 LE`.
pub const CHUNK_BYTE_RANGE_HEADER_LEN: usize = 8;
/// A changed chunk 0 always carries the image bytes `[0, 33)`: `flags` and
/// `selected_code_id`.
pub const CHUNK_ZERO_HEADER_LEN: usize = 33;

const RANGE_COUNT_LEN: usize = 4;
const CHANGED_CHUNK_RECORD_LEN: usize = 48;
const ERROR: AvmBlockError = AvmBlockError::InvalidAccountBodyDelta;

#[cfg(test)]
std::thread_local! {
    static PARSED_RANGE_SETS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One `ChangedChunkRecord` and its `ChunkRangeSet` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangedChunkRanges<'a> {
    pub chunk_index: u32,
    pub chunk_hash: [u8; 32],
    pub chunk_len: u32,
    pub ranges: &'a [u8],
}

/// The changed chunk records of a `ChunkDelta` payload in order. A range set
/// ends where the next record's set starts, or at the end of the blob.
pub fn changed_chunk_ranges(
    changed_chunk_count: u32,
    changed_chunks_bytes: &[u8],
) -> impl Iterator<Item = Result<ChangedChunkRanges<'_>, AvmBlockError>> {
    let split = usize::try_from(changed_chunk_count)
        .ok()
        .and_then(|count| count.checked_mul(CHANGED_CHUNK_RECORD_LEN))
        .and_then(|len| changed_chunks_bytes.split_at_checked(len));
    let (records, blob) = split.map_or((&[][..], &[][..]), |(records, blob)| (records, blob));
    let records = records.as_chunks::<CHANGED_CHUNK_RECORD_LEN>().0;
    let malformed = split.is_none();
    (0..records.len())
        .map(move |position| {
            if malformed {
                return Err(ERROR);
            }
            let record = &records[position];
            let start = record_offset(record)?;
            if position == 0 && start != 0 {
                return Err(ERROR);
            }
            let end = match records.get(position + 1) {
                Some(next) => record_offset(next)?,
                None => blob.len(),
            };
            Ok(ChangedChunkRanges {
                chunk_index: u32::from_le_bytes(record[0..4].try_into().map_err(|_| ERROR)?),
                chunk_hash: record[4..36].try_into().map_err(|_| ERROR)?,
                chunk_len: u32::from_le_bytes(record[36..40].try_into().map_err(|_| ERROR)?),
                ranges: blob.get(start..end).ok_or(ERROR)?,
            })
        })
        .chain(malformed.then_some(Err(ERROR)))
}

fn record_offset(record: &[u8; CHANGED_CHUNK_RECORD_LEN]) -> Result<usize, AvmBlockError> {
    usize::try_from(u64::from_le_bytes(record[40..48].try_into().map_err(|_| ERROR)?))
        .map_err(|_| ERROR)
}

/// The first `ChunkByteRange` bytes of a changed chunk 0: image offset 0 and
/// at least `CHUNK_ZERO_HEADER_LEN` bytes in a validated payload. `None` when
/// chunk 0 is unchanged.
pub fn changed_chunk_zero_header(
    changed_chunk_count: u32,
    changed_chunks_bytes: &[u8],
) -> Option<&[u8]> {
    let first = changed_chunk_ranges(changed_chunk_count, changed_chunks_bytes).next()?.ok()?;
    if first.chunk_index != 0 {
        return None;
    }
    let mut header = None;
    parse_chunk_ranges(first.ranges, usize::try_from(first.chunk_len).ok()?, |offset, bytes| {
        if offset == 0 && header.is_none() {
            header = Some(bytes);
        }
    })
    .ok()?;
    header
}

/// The first range of an `ImageRanges` set: image offset 0 and at least
/// `CHUNK_ZERO_HEADER_LEN` bytes in a validated payload.
pub fn image_ranges_header(new_image_len: u32, ranges: &[u8]) -> Option<&[u8]> {
    let mut header = None;
    parse_chunk_ranges(ranges, usize::try_from(new_image_len).ok()?, |offset, bytes| {
        if offset == 0 && header.is_none() {
            header = Some(bytes);
        }
    })
    .ok()?;
    header
}

/// Validates the framing of one `ChunkRangeSet` that starts `bytes` and calls
/// `visit(offset, bytes)` for each range in order. Ranges are non-empty, inside
/// `chunk_len`, sorted, and separated by at least `CHUNK_BYTE_RANGE_HEADER_LEN`
/// bytes. Returns the length of the set.
pub(crate) fn parse_chunk_ranges<'a>(
    bytes: &'a [u8],
    chunk_len: usize,
    mut visit: impl FnMut(usize, &'a [u8]),
) -> Result<usize, AvmBlockError> {
    #[cfg(test)]
    PARSED_RANGE_SETS.set(PARSED_RANGE_SETS.get() + 1);
    let count = u32::from_le_bytes(
        bytes.get(..RANGE_COUNT_LEN).ok_or(ERROR)?.try_into().map_err(|_| ERROR)?,
    );
    let mut position = RANGE_COUNT_LEN;
    let mut next_allowed = 0usize;
    for index in 0..count {
        let header = bytes
            .get(position..position.checked_add(CHUNK_BYTE_RANGE_HEADER_LEN).ok_or(ERROR)?)
            .ok_or(ERROR)?;
        let offset =
            usize::try_from(u32::from_le_bytes(header[0..4].try_into().map_err(|_| ERROR)?))
                .map_err(|_| ERROR)?;
        let len = usize::try_from(u32::from_le_bytes(header[4..8].try_into().map_err(|_| ERROR)?))
            .map_err(|_| ERROR)?;
        let end = offset.checked_add(len).ok_or(ERROR)?;
        if len == 0 || end > chunk_len || (index > 0 && offset < next_allowed) {
            return Err(ERROR);
        }
        position += CHUNK_BYTE_RANGE_HEADER_LEN;
        let payload_end = position.checked_add(len).ok_or(ERROR)?;
        visit(offset, bytes.get(position..payload_end).ok_or(ERROR)?);
        position = payload_end;
        next_allowed = end.checked_add(CHUNK_BYTE_RANGE_HEADER_LEN).ok_or(ERROR)?;
    }
    Ok(position)
}

/// Appends the canonical `ChunkRangeSet` of chunk `chunk_index` with bytes
/// `next` against its base chunk `base` to `out`.
pub(crate) fn encode_chunk_ranges(
    chunk_index: usize,
    base: &[u8],
    next: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), AvmBlockError> {
    let count_at = out.len();
    out.extend_from_slice(&[0; RANGE_COUNT_LEN]);
    let mut count = 0u32;
    let mut result = Ok(());
    for_each_canonical_range(chunk_index, base, next, |start, end| {
        let fields =
            u32::try_from(start).and_then(|offset| Ok((offset, u32::try_from(end - start)?)));
        match fields {
            Ok((start, len)) if result.is_ok() => {
                out.extend_from_slice(&start.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&next[start as usize..end]);
                count += 1;
            }
            Ok(_) => {}
            Err(_) => result = Err(ERROR),
        }
    });
    result?;
    out[count_at..count_at + RANGE_COUNT_LEN].copy_from_slice(&count.to_le_bytes());
    Ok(())
}

/// Calls `emit(start, end)` for each canonical range of `next` against `base`:
/// maximal runs of changed positions (a position at or beyond `base.len()`,
/// a differing byte, or a chunk 0 header position), merged left to right when
/// the gap between two runs is smaller than `CHUNK_BYTE_RANGE_HEADER_LEN`.
fn for_each_canonical_range(
    chunk_index: usize,
    base: &[u8],
    next: &[u8],
    mut emit: impl FnMut(usize, usize),
) {
    let common = base.len().min(next.len());
    let forced = if chunk_index == 0 { CHUNK_ZERO_HEADER_LEN.min(next.len()) } else { 0 };
    let mut pending = (forced > 0).then_some((0, forced));
    let mut position = forced;
    loop {
        if position < common {
            position += equal_prefix_len(&base[position..common], &next[position..common]);
        }
        if position >= next.len() {
            break;
        }
        let start = position;
        let mut end = if position < common {
            position + differing_prefix_len(&base[position..common], &next[position..common])
        } else {
            next.len()
        };
        if end == common {
            end = next.len();
        }
        pending = match pending {
            Some((first, last)) if start - last < CHUNK_BYTE_RANGE_HEADER_LEN => Some((first, end)),
            Some((first, last)) => {
                emit(first, last);
                Some((start, end))
            }
            None => Some((start, end)),
        };
        position = end;
    }
    if let Some((first, last)) = pending {
        emit(first, last);
    }
}

/// The length of the common prefix of `left` and `right`: whole 256-byte
/// blocks first (one slice comparison each), then 8-byte words, whose first
/// differing byte is the lowest non-zero byte of their XOR, then bytes.
fn equal_prefix_len(left: &[u8], right: &[u8]) -> usize {
    let mut equal = 0;
    for (left, right) in left.as_chunks::<256>().0.iter().zip(right.as_chunks::<256>().0) {
        if left != right {
            break;
        }
        equal += 256;
    }
    let (left, right) = (&left[equal..], &right[equal..]);
    let mut words = 0;
    for (left, right) in left.as_chunks::<8>().0.iter().zip(right.as_chunks::<8>().0) {
        let xor = u64::from_le_bytes(*left) ^ u64::from_le_bytes(*right);
        if xor != 0 {
            return equal + words + (xor.trailing_zeros() / 8) as usize;
        }
        words += 8;
    }
    equal
        + words
        + left[words..]
            .iter()
            .zip(&right[words..])
            .take_while(|(left, right)| left == right)
            .count()
}

/// The length of the prefix of `left` and `right` in which every byte
/// differs: in 8-byte words, the first equal byte is the lowest zero byte of
/// their XOR.
fn differing_prefix_len(left: &[u8], right: &[u8]) -> usize {
    const LOW_SEVEN: u64 = u64::from_le_bytes([0x7f; 8]);
    let mut differing = 0;
    for (left, right) in left.as_chunks::<8>().0.iter().zip(right.as_chunks::<8>().0) {
        let xor = u64::from_le_bytes(*left) ^ u64::from_le_bytes(*right);
        // The high bit of each byte that is zero in `xor`, exactly.
        let zero = !(((xor & LOW_SEVEN).wrapping_add(LOW_SEVEN)) | xor | LOW_SEVEN);
        if zero != 0 {
            return differing + (zero.trailing_zeros() / 8) as usize;
        }
        differing += 8;
    }
    differing
        + left[differing..]
            .iter()
            .zip(&right[differing..])
            .take_while(|(left, right)| left != right)
            .count()
}

/// `chunk_delta_len` of `avm-block.md` AccountBodyDeltas: the length of the
/// canonical `ChunkDelta` payload of `next` over its parent image `previous`,
/// that is the manifest, `changed_chunk_count`, one record per changed chunk
/// and its `ChunkRangeSet`. A chunk is changed when its bytes differ from its
/// base chunk.
fn chunk_delta_len(previous: &[u8], next: &[u8], chunk_size: usize) -> usize {
    let chunk_size = chunk_size.max(1);
    let chunk_count = next.len().div_ceil(chunk_size);
    // AccountChunkManifest header and hashes, then `changed_chunk_count` u32.
    let mut len = 16 + 32 * chunk_count + 4;
    for index in 0..chunk_count {
        let start = index * chunk_size;
        let new = &next[start..next.len().min(start + chunk_size)];
        let base = previous.get(start..previous.len().min(start + chunk_size)).unwrap_or(&[]);
        if base != new {
            len += CHANGED_CHUNK_RECORD_LEN + RANGE_COUNT_LEN;
            for_each_canonical_range(index, base, new, |first, last| {
                len += CHUNK_BYTE_RANGE_HEADER_LEN + last - first;
            });
        }
    }
    len
}

/// `image_ranges_len` of `avm-block.md` AccountBodyDeltas: `new_image_len`
/// and the canonical `ChunkRangeSet` of a one-chunk image `next` over the
/// first chunk of `previous`.
fn image_ranges_len(previous: &[u8], next: &[u8], chunk_size: usize) -> usize {
    let base = &previous[..previous.len().min(chunk_size)];
    let mut len = 4 + RANGE_COUNT_LEN;
    for_each_canonical_range(0, base, next, |first, last| {
        len += CHUNK_BYTE_RANGE_HEADER_LEN + last - first;
    });
    len
}

/// The representation rule for an account whose parent state holds a body
/// (`avm-block.md`, AccountBodyDeltas): `FullImage` when the new image is a
/// code deploy image over a previous image within
/// `max_full_replace_account_bytes`, or when the new image is no longer than
/// its canonical `ImageRanges` (one chunk) or `ChunkDelta` payload.
pub fn full_image_required(
    previous: &[u8],
    next: &[u8],
    config: &avm_config::AvmExecutionConfig,
) -> bool {
    let chunk_size = config.limits.max_account_chunk_bytes as usize;
    code_deploy_full_image(previous.len(), next.first(), config)
        || next.len()
            <= if next.len() <= chunk_size {
                image_ranges_len(previous, next, chunk_size)
            } else {
                chunk_delta_len(previous, next, chunk_size)
            }
}

/// A code deploy image over a previous image within
/// `max_full_replace_account_bytes` is a `FullImage`: its publishing record
/// reads the full envelope from the new image (`avm-block.md`, Code Deploy
/// Records).
pub fn code_deploy_full_image(
    previous_len: usize,
    next_flags: Option<&u8>,
    config: &avm_config::AvmExecutionConfig,
) -> bool {
    next_flags == Some(&crate::CODE_DEPLOY_ACCOUNT_FLAGS)
        && previous_len as u64 <= u64::from(config.limits.max_full_replace_account_bytes)
}

/// Rebuilds a changed chunk into `out` from its base chunk (the same index of
/// the previous image, empty beyond it) and its range set: the base bytes up
/// to `chunk_len`, then every range. Positions at or beyond `base.len()` must
/// be covered by ranges, and the result must hash to `chunk_hash`. With
/// `check_canonical` the range set must also be the canonical one.
pub fn rebuild_changed_chunk(
    base: &[u8],
    changed: &ChangedChunkRanges<'_>,
    check_canonical: bool,
    out: &mut Vec<u8>,
) -> Result<(), AvmBlockError> {
    let chunk_index = usize::try_from(changed.chunk_index).map_err(|_| ERROR)?;
    let chunk_len = usize::try_from(changed.chunk_len).map_err(|_| ERROR)?;
    overlay_ranges(chunk_index, base, chunk_len, changed.ranges, check_canonical, out)?;
    if hash_domain(HashDomain::AccountChunk, out) != changed.chunk_hash {
        return Err(ERROR);
    }
    Ok(())
}

/// Rebuilds the new image of an `ImageRanges` delta into `out`: its ranges
/// over `base`, the first `max_account_chunk_bytes` bytes of the previous image,
/// as for chunk 0 (`avm-block.md`, `ImageRanges` payload). The caller checks
/// the `AccountHash` of the result.
pub fn rebuild_image_ranges(
    base: &[u8],
    new_image_len: u32,
    ranges: &[u8],
    check_canonical: bool,
    out: &mut Vec<u8>,
) -> Result<(), AvmBlockError> {
    let image_len = usize::try_from(new_image_len).map_err(|_| ERROR)?;
    overlay_ranges(0, base, image_len, ranges, check_canonical, out)
}

/// `base[..min(base.len(), len)]` with every range written over it into
/// `out`. Positions at or beyond `base.len()` must be covered by ranges; with
/// `check_canonical` the ranges must be the canonical ones.
fn overlay_ranges(
    chunk_index: usize,
    base: &[u8],
    len: usize,
    ranges: &[u8],
    check_canonical: bool,
    out: &mut Vec<u8>,
) -> Result<(), AvmBlockError> {
    let kept = base.len().min(len);
    out.clear();
    out.reserve_exact(len);
    out.extend_from_slice(&base[..kept]);
    out.resize(len, 0);
    let mut covered = kept;
    let mut gap = false;
    let header_len = if chunk_index == 0 { len.min(CHUNK_ZERO_HEADER_LEN) } else { 0 };
    let mut canonical = true;
    let mut header_covered = header_len == 0;
    let set_len = parse_chunk_ranges(ranges, len, |offset, bytes| {
        let end = offset + bytes.len();
        out[offset..end].copy_from_slice(bytes);
        if end > covered {
            gap |= offset > covered;
            covered = end;
        }
        if check_canonical {
            let carries_header = header_len != 0 && offset == 0;
            header_covered |= carries_header && end >= header_len;
            // Framing separates ranges by at least the merge threshold, and
            // uncovered positions retain their base bytes. Only the carried
            // slice can contain a difference (the forced header is checked above).
            let base_slice = &base[offset.min(kept)..end.min(kept)];
            let mut exact = false;
            for_each_canonical_range(
                usize::from(!carries_header),
                base_slice,
                bytes,
                |start, end| {
                    exact |= start == 0 && end == bytes.len();
                },
            );
            canonical &= exact;
        }
    })?;
    if set_len != ranges.len()
        || gap
        || covered < len
        || check_canonical && (!canonical || !header_covered)
    {
        return Err(ERROR);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_overlay_visits_the_carried_ranges_once() {
        let parent = [0x6a; 512];
        let mut next = parent.to_vec();
        next[36] ^= 0x11;
        next[48] ^= 0x22;
        next[50] ^= 0x33;
        next.extend([0x21, 0x54]);
        let mut ranges = Vec::new();
        encode_chunk_ranges(0, &parent, &next, &mut ranges).unwrap();
        let mut rebuilt = Vec::new();
        PARSED_RANGE_SETS.set(0);
        rebuild_image_ranges(&parent, next.len() as u32, &ranges, true, &mut rebuilt).unwrap();
        assert_eq!(rebuilt, next);
        assert_eq!(PARSED_RANGE_SETS.get(), 1);
    }

    #[test]
    fn canonical_overlay_matches_full_diff_for_framed_ranges() {
        // Include a forced header, equal bytes at range boundaries, a gap at
        // the merge threshold, strict prefixes and bytes past the base.
        let parent = [0x6a; 110];
        let shapes: &[&[(u32, u32)]] = &[
            &[],
            &[(0, 27)],
            &[(0, 33)],
            &[(0, 55)],
            &[(1, 54)],
            &[(0, 33), (41, 5)],
            &[(0, 33), (42, 5)],
            &[(0, 42), (50, 10), (100, 8)],
        ];
        for chunk_index in [0, 1] {
            for base_len in [0, 27, 55, 102, parent.len()] {
                for image_len in [0, 27, 33, 54, 60, 108, 110] {
                    for ranges in shapes {
                        for stride in [1, 2, 7, 9] {
                            let mut encoded = (ranges.len() as u32).to_le_bytes().to_vec();
                            for &(start, len) in *ranges {
                                encoded.extend_from_slice(&start.to_le_bytes());
                                encoded.extend_from_slice(&len.to_le_bytes());
                                encoded.extend((0..len).map(|p| {
                                    if p % stride == 0 {
                                        0x31
                                    } else {
                                        0x6a
                                    }
                                }));
                            }
                            let base = &parent[..base_len];
                            let mut image = Vec::new();
                            let mut expected = Vec::new();
                            let valid = overlay_ranges(
                                chunk_index,
                                base,
                                image_len,
                                &encoded,
                                false,
                                &mut image,
                            )
                            .is_ok();
                            if valid {
                                encode_chunk_ranges(chunk_index, base, &image, &mut expected)
                                    .unwrap();
                            }
                            let mut rebuilt = Vec::new();
                            let actual = overlay_ranges(
                                chunk_index,
                                base,
                                image_len,
                                &encoded,
                                true,
                                &mut rebuilt,
                            );
                            assert_eq!(actual.is_ok(), valid && encoded == expected);
                            if actual.is_ok() {
                                assert_eq!(rebuilt, image);
                            }
                        }
                    }
                }
            }
        }
    }

    /// The word and block skips return what a byte-by-byte scan returns, at
    /// every alignment and run length.
    #[test]
    fn prefix_scans_match_byte_by_byte_scans() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..4_000 {
            let len = (random() % 700) as usize;
            let left = (0..len).map(|_| random() as u8).collect::<Vec<_>>();
            let mut right = left.clone();
            // Runs of differing and equal bytes of mixed lengths.
            let mut position = (random() % 300) as usize;
            while position < len {
                let run = 1 + (random() % 40) as usize;
                for byte in right.iter_mut().skip(position).take(run) {
                    *byte ^= 1 + (random() % 255) as u8;
                }
                position += run + (random() % 20) as usize;
            }
            for start in [0, 1, 7, 13] {
                let (a, b) = (&left[start.min(len)..], &right[start.min(len)..]);
                let equal = a.iter().zip(b).take_while(|(x, y)| x == y).count();
                let differing = a.iter().zip(b).take_while(|(x, y)| x != y).count();
                assert_eq!(equal_prefix_len(a, b), equal);
                assert_eq!(differing_prefix_len(a, b), differing);
            }
        }
    }
}
