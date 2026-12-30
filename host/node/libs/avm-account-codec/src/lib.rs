#![forbid(unsafe_code)]

//! Canonical AVM account encoding, zero-copy validation, owned decoding, and
//! raw content hashing.

use std::sync::Arc;

use avm_canonical::checked_slice;
use avm_canonical::read_u16_le;
use avm_canonical::read_u32_le;
pub use avm_config::AvmExecutionConfig;
use avm_types::emit_diagnostic;
pub use avm_types::AccountHash;
pub use avm_types::AvmAmount;
use avm_types::DiagRecord;
pub use avm_types::SelectedCodeId;

const BASE_IMAGE_LEN: usize = 39;
const SELECTED_CODE_ID_OFFSET: usize = 1;
const SELECTED_CODE_ID_END: usize = 33;
const EXTRA_COUNT_OFFSET: usize = 33;
const EXTRA_COUNT_END: usize = 35;
const EXTRA_ENTRIES_OFFSET: usize = 35;
const EXTRA_ENTRY_LEN: usize = 20;
const CURRENCY_ID_LEN: usize = 4;
const DATA_LEN_WIDTH: usize = 4;
const FLAG_FROZEN: u8 = 0x01;
/// The non-executable code deploy account of a three-phase code deploy.
const FLAG_CODE_DEPLOY: u8 = 0x02;
/// Encoded-byte presence bit of the `rent` debt (`RentDebt`).
const FLAG_RENT_DEBT: u8 = 0x04;
/// Encoded-byte presence bit of `rent.storage_last_paid` (`RentLastPaid`).
const FLAG_RENT_LAST_PAID: u8 = 0x08;
const RENT_PRESENCE_FLAGS: u8 = FLAG_RENT_DEBT | FLAG_RENT_LAST_PAID;
/// The widest `rent`: unpaid count, a 19-byte LEB128 `u128` and a `u32`.
const MAX_RENT_LEN: usize = 1 + 19 + 4;

const _: () = assert!(core::mem::size_of::<usize>() <= core::mem::size_of::<u64>());

const DIAG_TARGET: &str = "avm.account_codec";
const ACCOUNT_COUNT_COUNTER: &str = "avm.account.codec.account_count";
const ENCODED_BYTES_COUNTER: &str = "avm.account.encoded_bytes";
const DECODED_BYTES_COUNTER: &str = "avm.account.decoded_bytes";
const HASH_BYTES_COUNTER: &str = "avm.hash.blake3.bytes";
const ALLOCATION_COUNT_COUNTER: &str = "avm.memory.allocation_count";
const PEEK_CALL_COUNT_COUNTER: &str = "avm.account.peek_call_count";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvmAccountData {
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvmAccountRecord {
    pub flags: u8,
    pub selected_code_id: SelectedCodeId,
    pub extra: Vec<(u32, AvmAmount)>,
    pub rent: AvmAccountRent,
    pub data: AvmAccountData,
}

/// The storage-rent state candidate staging cannot derive; the default (no
/// debt, rent paid at the block time of the update) encodes no byte
/// (`addressing-and-account-state.md` `rent`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AvmAccountRent {
    pub storage_unpaid_tx_count: u8,
    pub storage_due_payment: AvmAmount,
    pub storage_last_paid: Option<u32>,
}

impl AvmAccountRent {
    fn presence_flags(&self) -> u8 {
        let debt = self.storage_unpaid_tx_count != 0 || self.storage_due_payment != 0;
        (if debt { FLAG_RENT_DEBT } else { 0 })
            | (if self.storage_last_paid.is_some() { FLAG_RENT_LAST_PAID } else { 0 })
    }

    fn encoded_len(&self) -> usize {
        let presence = self.presence_flags();
        let mut len = 0;
        if presence & FLAG_RENT_DEBT != 0 {
            let bits = 128 - self.storage_due_payment.leading_zeros() as usize;
            len += 1 + bits.div_ceil(7).max(1);
        }
        if presence & FLAG_RENT_LAST_PAID != 0 {
            len += 4;
        }
        len
    }

    fn encode(&self, scratch: &mut Vec<u8>) {
        let presence = self.presence_flags();
        if presence & FLAG_RENT_DEBT != 0 {
            scratch.push(self.storage_unpaid_tx_count);
            let mut due = self.storage_due_payment;
            loop {
                let group = (due & 0x7f) as u8;
                due >>= 7;
                if due == 0 {
                    scratch.push(group);
                    break;
                }
                scratch.push(group | 0x80);
            }
        }
        if let Some(last_paid) = self.storage_last_paid {
            scratch.extend_from_slice(&last_paid.to_le_bytes());
        }
    }
}

/// Decodes the `rent` fields its encoded presence bits announce at `offset`:
/// the value and its encoded length. A debt of zero and a non-shortest or
/// over-wide LEB128 are non-canonical.
fn decode_rent(
    bytes: &[u8],
    offset: usize,
    presence: u8,
) -> Result<(AvmAccountRent, usize), DecodeFailure> {
    let eof = || decode_failure(AccountCodecError::UnexpectedEof, usize_to_u64(bytes.len()));
    let mut rent = AvmAccountRent::default();
    let mut cursor = offset;
    if presence & FLAG_RENT_DEBT != 0 {
        rent.storage_unpaid_tx_count = *bytes.get(cursor).ok_or_else(eof)?;
        cursor += 1;
        let mut shift = 0_u32;
        loop {
            let byte = *bytes.get(cursor).ok_or_else(eof)?;
            cursor += 1;
            let group = u128::from(byte & 0x7f);
            let last = byte & 0x80 == 0;
            // The 19th byte holds the top two bits of a `u128`; a zero last
            // group after the first byte is not the shortest form.
            if (shift == 126 && (group >> 2 != 0 || !last)) || (last && shift != 0 && group == 0) {
                return Err(decode_failure(
                    AccountCodecError::NonZeroReserved,
                    usize_to_u64(cursor),
                ));
            }
            rent.storage_due_payment |= group << shift;
            if last {
                break;
            }
            shift += 7;
        }
        if rent.storage_unpaid_tx_count == 0 && rent.storage_due_payment == 0 {
            return Err(decode_failure(AccountCodecError::NonZeroReserved, usize_to_u64(cursor)));
        }
    }
    if presence & FLAG_RENT_LAST_PAID != 0 {
        rent.storage_last_paid = Some(read_u32_le(bytes, cursor).map_err(|_| eof())?);
        cursor += 4;
    }
    Ok((rent, cursor - offset))
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountExtraSectionView<'image> {
    pub canonical_bytes: &'image [u8],
    pub count: u16,
}

impl<'image> IntoIterator for AccountExtraSectionView<'image> {
    type IntoIter = core::iter::Map<
        core::slice::Iter<'image, [u8; EXTRA_ENTRY_LEN]>,
        fn(&[u8; EXTRA_ENTRY_LEN]) -> (u32, AvmAmount),
    >;
    type Item = (u32, AvmAmount);

    fn into_iter(self) -> Self::IntoIter {
        self.canonical_bytes.as_chunks::<EXTRA_ENTRY_LEN>().0.iter().map(decode_extra_entry)
    }
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvmAccountRecordView<'image> {
    pub flags: u8,
    pub selected_code_id: SelectedCodeId,
    pub extra: AccountExtraSectionView<'image>,
    pub rent: AvmAccountRent,
    pub data: &'image [u8],
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedAvmAccount<'image> {
    pub account_hash: AccountHash,
    pub record: AvmAccountRecordView<'image>,
    pub canonical_bytes: &'image [u8],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedAvmAccount {
    image: Arc<OwnedAccountImage>,
}

#[derive(Debug, PartialEq, Eq)]
struct OwnedAccountImage {
    account_hash: AccountHash,
    record: AvmAccountRecord,
    canonical_bytes: Vec<u8>,
}

impl OwnedAvmAccount {
    /// Borrows this sealed owned account as the ordinary execution/read view.
    pub fn as_loaded_account(&self) -> LoadedAvmAccount<'_> {
        const FUNCTION: &str = "avm-account-codec.as_loaded_account";
        emit_boundary(FUNCTION);

        let owner = &self.image;
        let extra_count = owner.record.extra.len() as u16;
        debug_assert_eq!(usize::from(extra_count), owner.record.extra.len());
        let extra_len = usize::from(extra_count) * EXTRA_ENTRY_LEN;
        let extra_end = EXTRA_ENTRIES_OFFSET + extra_len;
        let data_offset = extra_end + owner.record.rent.encoded_len() + DATA_LEN_WIDTH;
        debug_assert_eq!(owner.canonical_bytes.len(), data_offset + owner.record.data.data.len());

        LoadedAvmAccount {
            account_hash: owner.account_hash,
            record: AvmAccountRecordView {
                flags: owner.record.flags,
                selected_code_id: owner.record.selected_code_id,
                extra: AccountExtraSectionView {
                    canonical_bytes: &owner.canonical_bytes[EXTRA_ENTRIES_OFFSET..extra_end],
                    count: extra_count,
                },
                rent: owner.record.rent,
                data: &owner.canonical_bytes[data_offset..],
            },
            canonical_bytes: &owner.canonical_bytes,
        }
    }

    /// Borrow the proof already established by the single owned encode/hash.
    pub fn as_verified_image(&self) -> VerifiedAccountImage<'_> {
        emit_boundary("avm-account-codec.as_verified_image");
        sealed_image(self.image.account_hash, &self.image.canonical_bytes)
    }

    /// Charge owned canonical, decoded-data and decoded-extra capacities.
    pub fn retained_bytes(&self) -> usize {
        emit_boundary("avm-account-codec.retained_bytes");
        retained_size(
            core::mem::size_of::<Self>() + core::mem::size_of::<OwnedAccountImage>(),
            self.image.canonical_bytes.capacity(),
            self.image.record.data.data.capacity(),
            self.image
                .record
                .extra
                .capacity()
                .saturating_mul(core::mem::size_of::<(u32, AvmAmount)>()),
        )
    }

    /// Borrows this sealed owned account as the codec's encoded-image proof.
    pub fn as_encoded_image(&self) -> EncodedAccountImage<'_> {
        const FUNCTION: &str = "avm-account-codec.as_encoded_image";
        emit_boundary(FUNCTION);

        EncodedAccountImage {
            account_hash: self.image.account_hash,
            canonical_bytes: &self.image.canonical_bytes,
            _proof: private::EncodedAccountImageProof,
        }
    }
}

/// Immutable bytes and the fixed layout established by the codec once.
#[derive(Clone, Debug)]
pub struct RetainedAvmAccount {
    account_hash: AccountHash,
    bytes: RetainedAccountBytes,
    layout: RetainedAccountLayout,
}

/// Block detachment preserves its existing single-allocation copy. Raw backend
/// loads move the original Vec, including spare capacity, without a byte copy.
#[derive(Clone, Debug)]
enum RetainedAccountBytes {
    Detached(Arc<[u8]>),
    Moved(Arc<Vec<u8>>),
}

impl RetainedAccountBytes {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Detached(bytes) => bytes,
            Self::Moved(bytes) => bytes,
        }
    }

    fn retained_bytes(&self) -> usize {
        match self {
            Self::Detached(bytes) => bytes.len(),
            Self::Moved(bytes) => core::mem::size_of::<Vec<u8>>().saturating_add(bytes.capacity()),
        }
    }
}

impl PartialEq for RetainedAvmAccount {
    fn eq(&self, other: &Self) -> bool {
        self.account_hash == other.account_hash
            && self.layout == other.layout
            && self.bytes.as_slice() == other.bytes.as_slice()
    }
}

impl Eq for RetainedAvmAccount {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RetainedAccountLayout {
    // All fields are established by the one successful decode. Store rent's
    // decoded scalars without u128 alignment padding in every retained image.
    due_payment: [u8; 16],
    last_paid: Option<u32>,
    data_offset: u32,
    extra_count: u16,
    flags: u8,
    unpaid_tx_count: u8,
}

impl RetainedAccountLayout {
    fn from_loaded(loaded: LoadedAvmAccount<'_>) -> Self {
        let rent = loaded.record.rent;
        Self {
            due_payment: rent.storage_due_payment.to_le_bytes(),
            last_paid: rent.storage_last_paid,
            // Only the fixed prefix, u16 extra entries and at most
            // MAX_RENT_LEN bytes precede data. Their sum fits u32.
            data_offset: u32::try_from(loaded.canonical_bytes.len() - loaded.record.data.len())
                .expect("validated account data offset fits u32"),
            extra_count: loaded.record.extra.count,
            flags: loaded.record.flags,
            unpaid_tx_count: rent.storage_unpaid_tx_count,
        }
    }

    fn rent(self) -> AvmAccountRent {
        AvmAccountRent {
            storage_due_payment: u128::from_le_bytes(self.due_payment),
            storage_last_paid: self.last_paid,
            storage_unpaid_tx_count: self.unpaid_tx_count,
        }
    }
}

impl RetainedAvmAccount {
    /// Detach an already verified block image, preserving its sealed proof.
    /// Raw storage loads use retain_account to move their existing allocation.
    pub fn from_verified(
        verified: &VerifiedAccountImage<'_>,
        config: &AvmExecutionConfig,
    ) -> Result<Self, AccountCodecError> {
        let record = decode_account(verified, config)?;
        let layout = RetainedAccountLayout::from_loaded(LoadedAvmAccount {
            account_hash: verified.account_hash,
            record,
            canonical_bytes: verified.canonical_bytes,
        });
        Ok(Self {
            account_hash: verified.account_hash,
            bytes: RetainedAccountBytes::Detached(Arc::from(verified.canonical_bytes)),
            layout,
        })
    }

    pub fn as_loaded_account(&self) -> LoadedAvmAccount<'_> {
        emit_boundary("avm-account-codec.as_loaded_account");
        let bytes = self.bytes.as_slice();
        let layout = self.layout;
        let extra_end = EXTRA_ENTRIES_OFFSET + usize::from(layout.extra_count) * EXTRA_ENTRY_LEN;
        LoadedAvmAccount {
            account_hash: self.account_hash,
            record: AvmAccountRecordView {
                flags: layout.flags,
                // The selected id occupies the same fixed 32 bytes in every
                // already sealed image. Copy those bytes into the returned
                // view instead of storing a second copy in every RAM owner.
                selected_code_id: bytes[SELECTED_CODE_ID_OFFSET..SELECTED_CODE_ID_END]
                    .try_into()
                    .expect("validated account selected code id"),
                extra: AccountExtraSectionView {
                    canonical_bytes: &bytes[EXTRA_ENTRIES_OFFSET..extra_end],
                    count: layout.extra_count,
                },
                rent: layout.rent(),
                data: &bytes[layout.data_offset as usize..],
            },
            canonical_bytes: bytes,
        }
    }

    /// Borrow the exact retained bytes and their existing full-image proof.
    pub fn as_verified_image(&self) -> VerifiedAccountImage<'_> {
        emit_boundary("avm-account-codec.as_verified_image");
        sealed_image(self.account_hash, self.bytes.as_slice())
    }

    /// Fixed image owners and the actual raw allocation capacity, in O(1).
    pub fn retained_bytes(&self) -> usize {
        emit_boundary("avm-account-codec.retained_bytes");
        retained_size(core::mem::size_of::<Self>(), self.bytes.retained_bytes(), 0, 0)
    }
}

/// Move a raw storage image after exactly one full hash and borrowed decode.
pub fn retain_account(
    expected_hash: AccountHash,
    bytes: Vec<u8>,
    config: &AvmExecutionConfig,
) -> Result<RetainedAvmAccount, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.retain_account";
    emit_boundary(FUNCTION);
    let loaded = load_account(expected_hash, &bytes, config).inspect_err(|error| {
        emit_error(FUNCTION, *error);
    })?;
    let layout = RetainedAccountLayout::from_loaded(loaded);
    let retained = RetainedAvmAccount {
        account_hash: expected_hash,
        bytes: RetainedAccountBytes::Moved(Arc::new(bytes)),
        layout,
    };
    emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 1);
    Ok(retained)
}

fn sealed_image(account_hash: AccountHash, bytes: &[u8]) -> VerifiedAccountImage<'_> {
    VerifiedAccountImage {
        account_hash,
        canonical_bytes: bytes,
        _proof: private::VerifiedAccountImageProof { account_hash, canonical_bytes: bytes },
    }
}

fn retained_size(fixed: usize, canonical: usize, data: usize, extra: usize) -> usize {
    fixed.saturating_add(canonical).saturating_add(data).saturating_add(extra)
}

mod private {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct VerifiedAccountImageProof<'a> {
        pub(super) account_hash: super::AccountHash,
        pub(super) canonical_bytes: &'a [u8],
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct EncodedAccountImageProof;
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedAccountImage<'image> {
    pub account_hash: AccountHash,
    pub canonical_bytes: &'image [u8],
    _proof: private::VerifiedAccountImageProof<'image>,
}

impl VerifiedAccountImage<'_> {
    fn check_binding(&self) -> Result<(), AccountCodecError> {
        if self.account_hash != self._proof.account_hash
            || !core::ptr::eq(self.canonical_bytes, self._proof.canonical_bytes)
        {
            return Err(AccountCodecError::HashMismatch);
        }
        Ok(())
    }
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodedAccountImage<'scratch> {
    pub account_hash: AccountHash,
    pub canonical_bytes: &'scratch [u8],
    _proof: private::EncodedAccountImageProof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountCodecError {
    UnexpectedEof,
    InvalidFlags,
    InvalidLength,
    DataTooLarge,
    TooManyExtraCurrencies,
    ExtraCurrenciesUnsorted,
    ExtraCurrenciesDuplicate,
    NonZeroReserved,
    TrailingBytes,
    HashMismatch,
    EncodedLengthOverflow,
    ScratchCapacityUnavailable,
}

#[derive(Clone, Copy)]
struct DecodeFailure {
    error: AccountCodecError,
    inspected_bytes: u64,
}

#[derive(Clone, Copy)]
struct EncodeLayout {
    extra_count: u16,
    data_len: u32,
    encoded_len: usize,
}

#[derive(Clone, Copy)]
struct EncodeStats {
    encoded_bytes: u64,
    allocation_count: u64,
}

pub fn decode_account<'image>(
    verified: &VerifiedAccountImage<'image>,
    config: &AvmExecutionConfig,
) -> Result<AvmAccountRecordView<'image>, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.decode_account";
    emit_boundary(FUNCTION);

    if let Err(error) = verified.check_binding() {
        emit_error(FUNCTION, error);
        return Err(error);
    }

    match decode_account_view_core(verified.canonical_bytes, config) {
        Ok((view, inspected_bytes)) => {
            emit_counter(FUNCTION, ACCOUNT_COUNT_COUNTER, 1);
            emit_counter(FUNCTION, DECODED_BYTES_COUNTER, inspected_bytes);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
            Ok(view)
        }
        Err(failure) => {
            emit_counter(FUNCTION, DECODED_BYTES_COUNTER, failure.inspected_bytes);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
            emit_error(FUNCTION, failure.error);
            Err(failure.error)
        }
    }
}

pub fn decode_account_owned(
    verified: &VerifiedAccountImage<'_>,
    config: &AvmExecutionConfig,
) -> Result<AvmAccountRecord, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.decode_account_owned";
    emit_boundary(FUNCTION);

    if let Err(error) = verified.check_binding() {
        emit_error(FUNCTION, error);
        return Err(error);
    }

    match decode_account_view_core(verified.canonical_bytes, config) {
        Ok((view, inspected_bytes)) => {
            let (record, allocation_count) = own_account_view(view);
            emit_counter(FUNCTION, ACCOUNT_COUNT_COUNTER, 1);
            emit_counter(FUNCTION, DECODED_BYTES_COUNTER, inspected_bytes);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, allocation_count);
            Ok(record)
        }
        Err(failure) => {
            emit_counter(FUNCTION, DECODED_BYTES_COUNTER, failure.inspected_bytes);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
            emit_error(FUNCTION, failure.error);
            Err(failure.error)
        }
    }
}

pub fn encode_account(
    record: &AvmAccountRecord,
    scratch: &mut Vec<u8>,
    config: &AvmExecutionConfig,
) -> Result<(), AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.encode_account";
    emit_boundary(FUNCTION);

    match encode_account_core(record, scratch, config) {
        Ok((_, stats)) => {
            emit_counter(FUNCTION, ACCOUNT_COUNT_COUNTER, 1);
            emit_counter(FUNCTION, ENCODED_BYTES_COUNTER, stats.encoded_bytes);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, stats.allocation_count);
            Ok(())
        }
        Err(error) => {
            emit_counter(FUNCTION, ENCODED_BYTES_COUNTER, 0);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
            emit_error(FUNCTION, error);
            Err(error)
        }
    }
}

pub fn encode_and_hash<'scratch>(
    record: &AvmAccountRecord,
    scratch: &'scratch mut Vec<u8>,
    config: &AvmExecutionConfig,
) -> Result<EncodedAccountImage<'scratch>, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.encode_and_hash";
    emit_boundary(FUNCTION);

    match encode_account_core(record, scratch, config) {
        Ok((bytes, stats)) => {
            let account_hash = raw_account_hash(bytes);
            emit_counter(FUNCTION, ACCOUNT_COUNT_COUNTER, 1);
            emit_counter(FUNCTION, ENCODED_BYTES_COUNTER, stats.encoded_bytes);
            emit_counter(FUNCTION, HASH_BYTES_COUNTER, stats.encoded_bytes);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, stats.allocation_count);
            Ok(EncodedAccountImage {
                account_hash,
                canonical_bytes: bytes,
                _proof: private::EncodedAccountImageProof,
            })
        }
        Err(error) => {
            emit_counter(FUNCTION, ENCODED_BYTES_COUNTER, 0);
            emit_counter(FUNCTION, HASH_BYTES_COUNTER, 0);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
            emit_error(FUNCTION, error);
            Err(error)
        }
    }
}

pub fn encode_account_owned(
    record: AvmAccountRecord,
    scratch: &mut Vec<u8>,
    config: &AvmExecutionConfig,
) -> Result<OwnedAvmAccount, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.encode_account_owned";
    emit_boundary(FUNCTION);

    let account_hash = match encode_and_hash(&record, scratch, config) {
        Ok(encoded) => encoded.account_hash,
        Err(error) => {
            emit_error(FUNCTION, error);
            return Err(error);
        }
    };
    let canonical_bytes = std::mem::take(scratch);
    let image = Arc::new(OwnedAccountImage { account_hash, record, canonical_bytes });
    emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 1);
    Ok(OwnedAvmAccount { image })
}

pub fn verify_account_image<'image>(
    expected_hash: AccountHash,
    bytes: &'image [u8],
) -> Result<VerifiedAccountImage<'image>, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.verify_account_image";
    emit_boundary(FUNCTION);

    let hash_bytes = usize_to_u64(bytes.len());
    let result = verify_account_image_core(expected_hash, bytes);
    emit_counter(FUNCTION, HASH_BYTES_COUNTER, hash_bytes);
    emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
    if let Err(error) = result {
        emit_error(FUNCTION, error);
    }
    result
}

pub fn load_account<'image>(
    expected_hash: AccountHash,
    bytes: &'image [u8],
    config: &AvmExecutionConfig,
) -> Result<LoadedAvmAccount<'image>, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.load_account";
    emit_boundary(FUNCTION);

    let hash_bytes = usize_to_u64(bytes.len());
    let verified = match verify_account_image_core(expected_hash, bytes) {
        Ok(verified) => verified,
        Err(error) => {
            emit_counter(FUNCTION, HASH_BYTES_COUNTER, hash_bytes);
            emit_counter(FUNCTION, DECODED_BYTES_COUNTER, 0);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
            emit_error(FUNCTION, error);
            return Err(error);
        }
    };

    match decode_account_view_core(verified.canonical_bytes, config) {
        Ok((record, inspected_bytes)) => {
            emit_counter(FUNCTION, ACCOUNT_COUNT_COUNTER, 1);
            emit_counter(FUNCTION, HASH_BYTES_COUNTER, hash_bytes);
            emit_counter(FUNCTION, DECODED_BYTES_COUNTER, inspected_bytes);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
            Ok(LoadedAvmAccount {
                account_hash: verified.account_hash,
                record,
                canonical_bytes: verified.canonical_bytes,
            })
        }
        Err(failure) => {
            emit_counter(FUNCTION, HASH_BYTES_COUNTER, hash_bytes);
            emit_counter(FUNCTION, DECODED_BYTES_COUNTER, failure.inspected_bytes);
            emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
            emit_error(FUNCTION, failure.error);
            Err(failure.error)
        }
    }
}

pub fn peek_selected_code_id(bytes: &[u8]) -> Result<SelectedCodeId, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.peek_selected_code_id";
    emit_boundary(FUNCTION);

    let result = peek_selected_code_id_core(bytes);
    emit_counter(FUNCTION, PEEK_CALL_COUNT_COUNTER, 1);
    emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
    if let Err(error) = result {
        emit_error(FUNCTION, error);
    }
    result
}

pub fn peek_data_len(bytes: &[u8]) -> Result<u32, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.peek_data_len";
    emit_boundary(FUNCTION);

    let result = peek_data_len_core(bytes);
    emit_counter(FUNCTION, PEEK_CALL_COUNT_COUNTER, 1);
    emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
    if let Err(error) = result {
        emit_error(FUNCTION, error);
    }
    result
}

/// Reads the `rent` of an image candidate staging does not decode; an image
/// without presence bits returns the default after one byte. An untrusted
/// hint that does not replace full decoding (`modules/avm-account-codec.md`).
pub fn peek_rent(bytes: &[u8]) -> Result<AvmAccountRent, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.peek_rent";
    emit_boundary(FUNCTION);

    let result = peek_rent_core(bytes);
    emit_counter(FUNCTION, PEEK_CALL_COUNT_COUNTER, 1);
    emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
    if let Err(error) = result {
        emit_error(FUNCTION, error);
    }
    result
}

fn peek_rent_core(bytes: &[u8]) -> Result<AvmAccountRent, AccountCodecError> {
    let presence = bytes.first().ok_or(AccountCodecError::UnexpectedEof)? & RENT_PRESENCE_FLAGS;
    if presence == 0 {
        return Ok(AvmAccountRent::default());
    }
    let extra_count =
        read_u16_le(bytes, EXTRA_COUNT_OFFSET).map_err(|_| AccountCodecError::UnexpectedEof)?;
    let rent_offset = usize::from(extra_count)
        .checked_mul(EXTRA_ENTRY_LEN)
        .and_then(|extra_len| EXTRA_ENTRIES_OFFSET.checked_add(extra_len))
        .ok_or(AccountCodecError::InvalidLength)?;
    decode_rent(bytes, rent_offset, presence).map(|(rent, _)| rent).map_err(|failure| failure.error)
}

/// Reads the `extra[]` section of an image candidate staging does not decode,
/// such as the first chunk of a `ChunkDelta` image. An untrusted hint that
/// checks only the entry order and does not replace full decoding
/// (`modules/avm-account-codec.md`).
pub fn peek_extra(bytes: &[u8]) -> Result<AccountExtraSectionView<'_>, AccountCodecError> {
    const FUNCTION: &str = "avm-account-codec.peek_extra";
    emit_boundary(FUNCTION);

    let result = peek_extra_core(bytes);
    emit_counter(FUNCTION, PEEK_CALL_COUNT_COUNTER, 1);
    emit_counter(FUNCTION, ALLOCATION_COUNT_COUNTER, 0);
    if let Err(error) = result {
        emit_error(FUNCTION, error);
    }
    result
}

fn peek_extra_core(bytes: &[u8]) -> Result<AccountExtraSectionView<'_>, AccountCodecError> {
    let count =
        read_u16_le(bytes, EXTRA_COUNT_OFFSET).map_err(|_| AccountCodecError::UnexpectedEof)?;
    let extra_len =
        usize::from(count).checked_mul(EXTRA_ENTRY_LEN).ok_or(AccountCodecError::InvalidLength)?;
    let canonical_bytes = checked_slice(bytes, EXTRA_ENTRIES_OFFSET, extra_len)
        .map_err(|_| AccountCodecError::UnexpectedEof)?;
    validate_canonical_extra_entries(canonical_bytes, count).map_err(|failure| failure.error)?;
    Ok(AccountExtraSectionView { canonical_bytes, count })
}

fn decode_account_view_core<'image>(
    bytes: &'image [u8],
    config: &AvmExecutionConfig,
) -> Result<(AvmAccountRecordView<'image>, u64), DecodeFailure> {
    let actual_len = usize_to_u64(bytes.len());
    let kind_flags = bytes.first().copied().unwrap_or(0) & !RENT_PRESENCE_FLAGS;
    let maximum_len = checked_max_image_len_for(kind_flags, config)
        .ok_or_else(|| decode_failure(AccountCodecError::InvalidLength, 0))?;
    if bytes.len() < BASE_IMAGE_LEN || actual_len > maximum_len {
        return Err(decode_failure(
            AccountCodecError::InvalidLength,
            actual_len.min(usize_to_u64(BASE_IMAGE_LEN)),
        ));
    }

    let flags = bytes[0] & !RENT_PRESENCE_FLAGS;
    let rent_presence = bytes[0] & RENT_PRESENCE_FLAGS;
    if !valid_flags(flags) || vm_owned(flags) && rent_presence != 0 {
        return Err(decode_failure(AccountCodecError::NonZeroReserved, 1));
    }

    let selected_code_slice = checked_slice(bytes, SELECTED_CODE_ID_OFFSET, 32)
        .map_err(|_| decode_failure(AccountCodecError::UnexpectedEof, actual_len))?;
    let mut selected_code_id = [0_u8; 32];
    selected_code_id.copy_from_slice(selected_code_slice);
    if vm_owned(flags) && selected_code_id != [0; 32] {
        return Err(decode_failure(
            AccountCodecError::NonZeroReserved,
            usize_to_u64(SELECTED_CODE_ID_END),
        ));
    }

    let extra_count = read_u16_le(bytes, EXTRA_COUNT_OFFSET)
        .map_err(|_| decode_failure(AccountCodecError::UnexpectedEof, actual_len))?;
    if extra_count > max_extra_count(config) {
        return Err(decode_failure(
            AccountCodecError::TooManyExtraCurrencies,
            usize_to_u64(EXTRA_COUNT_END),
        ));
    }

    let extra_len = usize::from(extra_count).checked_mul(EXTRA_ENTRY_LEN).ok_or_else(|| {
        decode_failure(AccountCodecError::InvalidLength, usize_to_u64(EXTRA_COUNT_END))
    })?;
    let rent_offset = EXTRA_ENTRIES_OFFSET.checked_add(extra_len).ok_or_else(|| {
        decode_failure(AccountCodecError::InvalidLength, usize_to_u64(EXTRA_COUNT_END))
    })?;
    let (rent, rent_len) = decode_rent(bytes, rent_offset, rent_presence)?;
    let data_len_offset = rent_offset + rent_len;
    let data_offset = data_len_offset.checked_add(DATA_LEN_WIDTH).ok_or_else(|| {
        decode_failure(AccountCodecError::InvalidLength, usize_to_u64(EXTRA_COUNT_END))
    })?;
    if bytes.len() < data_offset {
        return Err(decode_failure(AccountCodecError::UnexpectedEof, actual_len));
    }

    let canonical_bytes = checked_slice(bytes, EXTRA_ENTRIES_OFFSET, extra_len)
        .map_err(|_| decode_failure(AccountCodecError::UnexpectedEof, actual_len))?;
    validate_canonical_extra_entries(canonical_bytes, extra_count)?;

    let data_len = read_u32_le(bytes, data_len_offset)
        .map_err(|_| decode_failure(AccountCodecError::UnexpectedEof, actual_len))?;
    if u64::from(data_len) > max_data_len(flags, config) {
        return Err(decode_failure(AccountCodecError::DataTooLarge, usize_to_u64(data_offset)));
    }

    let data_len_usize = usize::try_from(data_len)
        .map_err(|_| decode_failure(AccountCodecError::InvalidLength, usize_to_u64(data_offset)))?;
    let expected_len = data_offset.checked_add(data_len_usize).ok_or_else(|| {
        decode_failure(AccountCodecError::InvalidLength, usize_to_u64(data_offset))
    })?;
    let expected_len_u64 = usize_to_u64(expected_len);
    if bytes.len() < expected_len {
        return Err(decode_failure(AccountCodecError::UnexpectedEof, actual_len));
    }
    if bytes.len() > expected_len {
        return Err(decode_failure(AccountCodecError::TrailingBytes, expected_len_u64));
    }

    let data = checked_slice(bytes, data_offset, data_len_usize)
        .map_err(|_| decode_failure(AccountCodecError::UnexpectedEof, actual_len))?;
    Ok((
        AvmAccountRecordView {
            flags,
            selected_code_id,
            extra: AccountExtraSectionView { canonical_bytes, count: extra_count },
            rent,
            data,
        },
        actual_len,
    ))
}

fn validate_canonical_extra_entries(entries: &[u8], count: u16) -> Result<(), DecodeFailure> {
    if count < 2 {
        return Ok(());
    }

    let mut chunks = entries.as_chunks::<EXTRA_ENTRY_LEN>().0.iter();
    let Some(first) = chunks.next() else {
        return Err(decode_failure(
            AccountCodecError::InvalidLength,
            usize_to_u64(EXTRA_ENTRIES_OFFSET),
        ));
    };
    let mut previous_currency_id = decode_extra_entry(first).0;
    for (relative_index, entry) in chunks.enumerate() {
        let index = relative_index.checked_add(1).ok_or_else(|| {
            decode_failure(AccountCodecError::InvalidLength, usize_to_u64(EXTRA_ENTRIES_OFFSET))
        })?;
        let currency_id = decode_extra_entry(entry).0;
        let inspected_bytes = EXTRA_ENTRIES_OFFSET
            .checked_add(
                index
                    .checked_mul(EXTRA_ENTRY_LEN)
                    .and_then(|offset| offset.checked_add(CURRENCY_ID_LEN))
                    .ok_or_else(|| {
                        decode_failure(
                            AccountCodecError::InvalidLength,
                            usize_to_u64(EXTRA_ENTRIES_OFFSET),
                        )
                    })?,
            )
            .ok_or_else(|| {
                decode_failure(AccountCodecError::InvalidLength, usize_to_u64(EXTRA_ENTRIES_OFFSET))
            })?;
        if currency_id == previous_currency_id {
            return Err(decode_failure(
                AccountCodecError::ExtraCurrenciesDuplicate,
                usize_to_u64(inspected_bytes),
            ));
        }
        if currency_id < previous_currency_id {
            return Err(decode_failure(
                AccountCodecError::ExtraCurrenciesUnsorted,
                usize_to_u64(inspected_bytes),
            ));
        }
        previous_currency_id = currency_id;
    }
    Ok(())
}

fn decode_extra_entry(entry: &[u8; EXTRA_ENTRY_LEN]) -> (u32, AvmAmount) {
    let currency_id = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
    let amount = u128::from_le_bytes([
        entry[4], entry[5], entry[6], entry[7], entry[8], entry[9], entry[10], entry[11],
        entry[12], entry[13], entry[14], entry[15], entry[16], entry[17], entry[18], entry[19],
    ]);
    (currency_id, amount)
}

fn own_account_view(view: AvmAccountRecordView<'_>) -> (AvmAccountRecord, u64) {
    let extra_len = view.extra.canonical_bytes.len();
    let data_len = view.data.len();
    let mut extra = Vec::with_capacity(usize::from(view.extra.count));
    extra.extend(view.extra);
    let data = view.data.to_vec();
    let allocation_count = u64::from(extra_len != 0) + u64::from(data_len != 0);
    (
        AvmAccountRecord {
            flags: view.flags,
            selected_code_id: view.selected_code_id,
            extra,
            rent: view.rent,
            data: AvmAccountData { data },
        },
        allocation_count,
    )
}

fn checked_encoded_len(extra_count: usize, data_len: usize) -> Result<usize, AccountCodecError> {
    let extra_bytes =
        extra_count.checked_mul(EXTRA_ENTRY_LEN).ok_or(AccountCodecError::EncodedLengthOverflow)?;
    let prefix_and_extra =
        BASE_IMAGE_LEN.checked_add(extra_bytes).ok_or(AccountCodecError::EncodedLengthOverflow)?;
    prefix_and_extra.checked_add(data_len).ok_or(AccountCodecError::EncodedLengthOverflow)
}

fn ensure_scratch_capacity(
    scratch: &mut Vec<u8>,
    encoded_len: usize,
) -> Result<(), AccountCodecError> {
    if scratch.capacity() < encoded_len {
        let additional = encoded_len - scratch.len();
        scratch
            .try_reserve_exact(additional)
            .map_err(|_| AccountCodecError::ScratchCapacityUnavailable)?;
    }
    Ok(())
}

fn validate_record(
    record: &AvmAccountRecord,
    config: &AvmExecutionConfig,
) -> Result<EncodeLayout, AccountCodecError> {
    let flags = record.flags;
    if !valid_flags(flags)
        || vm_owned(flags)
            && (record.selected_code_id != [0; 32] || record.rent != AvmAccountRent::default())
    {
        return Err(AccountCodecError::InvalidFlags);
    }

    let extra_count_u64 = usize_to_u64(record.extra.len());
    if extra_count_u64 > u64::from(max_extra_count(config)) {
        return Err(AccountCodecError::TooManyExtraCurrencies);
    }

    let extra_count =
        u16::try_from(extra_count_u64).map_err(|_| AccountCodecError::TooManyExtraCurrencies)?;

    for pair in record.extra.windows(2) {
        let previous_currency_id = pair[0].0;
        let currency_id = pair[1].0;
        if currency_id == previous_currency_id {
            return Err(AccountCodecError::ExtraCurrenciesDuplicate);
        }
        if currency_id < previous_currency_id {
            return Err(AccountCodecError::ExtraCurrenciesUnsorted);
        }
    }

    let data_len_u64 = usize_to_u64(record.data.data.len());
    if data_len_u64 > max_data_len(flags, config) {
        return Err(AccountCodecError::DataTooLarge);
    }
    let data_len =
        u32::try_from(data_len_u64).map_err(|_| AccountCodecError::EncodedLengthOverflow)?;

    let encoded_len = checked_encoded_len(usize::from(extra_count), record.data.data.len())?
        .checked_add(record.rent.encoded_len())
        .ok_or(AccountCodecError::EncodedLengthOverflow)?;
    let maximum_len =
        checked_max_image_len_for(flags, config).ok_or(AccountCodecError::EncodedLengthOverflow)?;
    if usize_to_u64(encoded_len) > maximum_len {
        return Err(AccountCodecError::EncodedLengthOverflow);
    }

    Ok(EncodeLayout { extra_count, data_len, encoded_len })
}

fn encode_account_core<'scratch>(
    record: &AvmAccountRecord,
    scratch: &'scratch mut Vec<u8>,
    config: &AvmExecutionConfig,
) -> Result<(&'scratch [u8], EncodeStats), AccountCodecError> {
    let layout = validate_record(record, config)?;
    let needs_allocation = scratch.capacity() < layout.encoded_len;
    ensure_scratch_capacity(scratch, layout.encoded_len)?;

    scratch.clear();
    scratch.push(record.flags | record.rent.presence_flags());
    scratch.extend_from_slice(&record.selected_code_id);
    scratch.extend_from_slice(&layout.extra_count.to_le_bytes());
    for (currency_id, amount) in &record.extra {
        scratch.extend_from_slice(&currency_id.to_le_bytes());
        scratch.extend_from_slice(&amount.to_le_bytes());
    }
    record.rent.encode(scratch);
    scratch.extend_from_slice(&layout.data_len.to_le_bytes());
    scratch.extend_from_slice(&record.data.data);

    Ok((
        scratch.as_slice(),
        EncodeStats {
            encoded_bytes: usize_to_u64(layout.encoded_len),
            allocation_count: u64::from(needs_allocation),
        },
    ))
}

fn verify_account_image_core<'image>(
    expected_hash: AccountHash,
    bytes: &'image [u8],
) -> Result<VerifiedAccountImage<'image>, AccountCodecError> {
    let actual = raw_account_hash(bytes);
    if actual != expected_hash {
        return Err(AccountCodecError::HashMismatch);
    }
    Ok(VerifiedAccountImage {
        account_hash: actual,
        canonical_bytes: bytes,
        _proof: private::VerifiedAccountImageProof { account_hash: actual, canonical_bytes: bytes },
    })
}

fn peek_selected_code_id_core(bytes: &[u8]) -> Result<SelectedCodeId, AccountCodecError> {
    if bytes.len() < SELECTED_CODE_ID_END {
        return Err(AccountCodecError::UnexpectedEof);
    }
    let selected = checked_slice(bytes, SELECTED_CODE_ID_OFFSET, 32)
        .map_err(|_| AccountCodecError::UnexpectedEof)?;
    let mut selected_code_id = [0_u8; 32];
    selected_code_id.copy_from_slice(selected);
    Ok(selected_code_id)
}

fn peek_data_len_core(bytes: &[u8]) -> Result<u32, AccountCodecError> {
    if bytes.len() < EXTRA_COUNT_END {
        return Err(AccountCodecError::UnexpectedEof);
    }
    let extra_count =
        read_u16_le(bytes, EXTRA_COUNT_OFFSET).map_err(|_| AccountCodecError::UnexpectedEof)?;
    let extra_len = usize::from(extra_count)
        .checked_mul(EXTRA_ENTRY_LEN)
        .ok_or(AccountCodecError::InvalidLength)?;
    let rent_offset =
        EXTRA_ENTRIES_OFFSET.checked_add(extra_len).ok_or(AccountCodecError::InvalidLength)?;
    let (_, rent_len) = decode_rent(bytes, rent_offset, bytes[0] & RENT_PRESENCE_FLAGS)
        .map_err(|failure| failure.error)?;
    let data_len_offset = rent_offset + rent_len;
    let required_len =
        data_len_offset.checked_add(DATA_LEN_WIDTH).ok_or(AccountCodecError::InvalidLength)?;
    if bytes.len() < required_len {
        return Err(AccountCodecError::UnexpectedEof);
    }
    read_u32_le(bytes, data_len_offset).map_err(|_| AccountCodecError::UnexpectedEof)
}

/// Checked ordinary account image maximum from the active configuration.
/// Includes the widest canonical rent encoding (addressing-and-account-state.md).
pub fn checked_max_image_len(config: &AvmExecutionConfig) -> Option<u64> {
    u64::from(config.limits.max_extra_currencies_per_account)
        .checked_mul(EXTRA_ENTRY_LEN as u64)?
        .checked_add(BASE_IMAGE_LEN as u64)?
        .checked_add(MAX_RENT_LEN as u64)?
        .checked_add(u64::from(config.limits.max_account_data_bytes))
}

/// `Frozen` and `CodeDeploy` are the only flags, at most one set
/// (`addressing-and-account-state.md`).
fn valid_flags(flags: u8) -> bool {
    matches!(flags, 0 | FLAG_FROZEN | FLAG_CODE_DEPLOY)
}

/// A code deploy account runs no code: its `selected_code_id` is zero and its
/// `data` is VM-owned, not contract data.
fn vm_owned(flags: u8) -> bool {
    flags == FLAG_CODE_DEPLOY
}

/// A code deploy account carries the ordinary balance collection. Its
/// `CodeDeployState` data holds at most one full envelope
/// (`addressing-and-account-state.md`).
pub fn checked_max_image_len_for(flags: u8, config: &AvmExecutionConfig) -> Option<u64> {
    if vm_owned(flags) {
        avm_config::checked_max_code_deploy_account_image_len(&config.limits)
    } else {
        checked_max_image_len(config)
    }
}

fn max_extra_count(config: &AvmExecutionConfig) -> u16 {
    config.limits.max_extra_currencies_per_account
}

fn max_data_len(flags: u8, config: &AvmExecutionConfig) -> u64 {
    match flags {
        FLAG_CODE_DEPLOY => avm_config::max_code_deploy_account_data_bytes(&config.limits),
        _ => u64::from(config.limits.max_account_data_bytes),
    }
}

const fn decode_failure(error: AccountCodecError, inspected_bytes: u64) -> DecodeFailure {
    DecodeFailure { error, inspected_bytes }
}

fn raw_account_hash(bytes: &[u8]) -> AccountHash {
    *blake3::hash(bytes).as_bytes()
}

// Rust's supported pointer widths are no wider than the protocol's stable
// `u64` length fields, so this conversion is lossless on every build target.
#[inline]
const fn usize_to_u64(value: usize) -> u64 {
    value as u64
}

#[inline]
fn emit_boundary(function_id: &'static str) {
    emit_diagnostic(DIAG_TARGET, function_id, || diag_record(function_id, None, None, None));
}

#[inline]
fn emit_error(function_id: &'static str, error: AccountCodecError) {
    avm_types::emit_diagnostic_at(
        avm_types::diagnostics::DiagnosticLevel::Error,
        DIAG_TARGET,
        function_id,
        || diag_record(function_id, Some(account_codec_error_code(error)), None, None),
    );
}

#[inline]
fn emit_counter(function_id: &'static str, counter_id: &'static str, counter_value: u64) {
    emit_diagnostic(DIAG_TARGET, function_id, || {
        diag_record(function_id, None, Some(counter_id), Some(counter_value))
    });
}

const fn diag_record(
    function_id: &'static str,
    error_code: Option<&'static str>,
    counter_id: Option<&'static str>,
    counter_value: Option<u64>,
) -> DiagRecord<'static> {
    DiagRecord {
        target: DIAG_TARGET,
        function_id,
        run_id: None,
        block_id: None,
        stage_id: None,
        worker_id: None,
        account_address: None,
        message_hash: None,
        queue_seq: None,
        code_hash: None,
        error_code,
        counter_id,
        counter_value,
    }
}

const fn account_codec_error_code(error: AccountCodecError) -> &'static str {
    match error {
        AccountCodecError::UnexpectedEof => "UnexpectedEof",
        AccountCodecError::InvalidFlags => "InvalidFlags",
        AccountCodecError::InvalidLength => "InvalidLength",
        AccountCodecError::DataTooLarge => "DataTooLarge",
        AccountCodecError::TooManyExtraCurrencies => "TooManyExtraCurrencies",
        AccountCodecError::ExtraCurrenciesUnsorted => "ExtraCurrenciesUnsorted",
        AccountCodecError::ExtraCurrenciesDuplicate => "ExtraCurrenciesDuplicate",
        AccountCodecError::NonZeroReserved => "NonZeroReserved",
        AccountCodecError::TrailingBytes => "TrailingBytes",
        AccountCodecError::HashMismatch => "HashMismatch",
        AccountCodecError::EncodedLengthOverflow => "EncodedLengthOverflow",
        AccountCodecError::ScratchCapacityUnavailable => "ScratchCapacityUnavailable",
    }
}

#[cfg(test)]
#[path = "../tests/unit/decode_contract.rs"]
mod decode_contract;
