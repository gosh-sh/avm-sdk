#![forbid(unsafe_code)]

//! Canonical AVM message parsing, hashing, and internal-message construction.

use core::cmp::Ordering;

use avm_canonical::checked_slice;
use avm_canonical::hash_domain;
use avm_canonical::read_u128_le;
use avm_canonical::read_u16_le;
use avm_canonical::read_u32_le;
use avm_canonical::read_u64_le;
use avm_canonical::CanonicalError;
use avm_canonical::HashDomain;
use avm_config::AvmExecutionConfig;
use avm_types::AccountAddress;
use avm_types::CurrencyAmount;
use avm_types::DiagRecord;
use avm_types::MessageHash;

const INTERNAL_KIND: u8 = 0;
const EXTERNAL_KIND: u8 = 1;

const INTERNAL_HEADER_LEN: usize = 176;
const EXTERNAL_HEADER_LEN: usize = 192;
const INTERNAL_DESTINATION_OFFSET: usize = 112;
const EXTERNAL_DESTINATION_OFFSET: usize = 48;
const CALLBACK_HEADER_LEN: usize = 100;
const CALLBACK_REQUEST_LEN: usize = 8;
const EVENT_READ_PREFIX_LEN: usize = 4;
const EVENT_READ_STRIDE: usize = 72;
const EXTRA_CURRENCY_STRIDE: usize = 20;
const EXTERNAL_SIGNATURE_LEN: usize = 64;

const FLAG_CALLBACK: u8 = 1 << 0;
const FLAG_DEPLOY: u8 = 1 << 1;
const FLAG_CALLBACK_REQUEST: u8 = 1 << 2;
const FLAG_EVENT_READS: u8 = 1 << 3;
/// message-format.md `flags.is_vm_credit`: a VM system message, which only the
/// VM builds.
const FLAG_VM_CREDIT: u8 = 1 << 4;
const FLAG_SELF_DESTRUCT_CREDIT: u8 = 1 << 6;
const SELF_DESTRUCT_CREDIT_FLAGS: u8 = FLAG_VM_CREDIT | FLAG_SELF_DESTRUCT_CREDIT;
/// message-format.md "Deferred self-messages".
const FLAG_DEFERRED: u8 = 1 << 5;
const INTERNAL_FLAG_MASK: u8 =
    FLAG_CALLBACK | FLAG_DEPLOY | FLAG_CALLBACK_REQUEST | FLAG_EVENT_READS | FLAG_VM_CREDIT;

/// The one place that decides whether an account may send itself a deferred
/// message (message-format.md "Deferred self-messages"). It admits the message
/// flag `is_deferred` and the output flags `has_deferred_outbound`; where it is
/// `false`, these bits are reserved.
pub const fn deferred_self_messages_allowed(config: &AvmExecutionConfig) -> bool {
    !config.legacy_balance_rules
}

fn internal_flag_mask(config: &AvmExecutionConfig) -> u8 {
    if !deferred_self_messages_allowed(config) {
        INTERNAL_FLAG_MASK
    } else if config.fee_unit() == avm_config::whole_shells(1) {
        INTERNAL_FLAG_MASK | FLAG_DEFERRED | FLAG_SELF_DESTRUCT_CREDIT
    } else {
        INTERNAL_FLAG_MASK | FLAG_DEFERRED
    }
}

const FLAG_EXTERNAL_SIGNED: u8 = 1 << 0;
const FLAG_EXTERNAL_DEPLOY: u8 = 1 << 1;
const EXTERNAL_FLAG_MASK: u8 = FLAG_EXTERNAL_SIGNED | FLAG_EXTERNAL_DEPLOY;

// `AvmDeployBody` offsets read for an external code deploy (avm-contracts.md).
const DEPLOY_BODY_HEADER_LEN: usize = 288;
const DEPLOY_UI_NAME_LEN_OFFSET: usize = 264;
const DEPLOY_SALT_LEN_OFFSET: usize = 266;
const DEPLOY_INIT_DATA_LEN_OFFSET: usize = 268;
const DEPLOY_CODE_LEN_OFFSET: usize = 272;

const DIAG_TARGET: &str = "avm.message_codec";
const COUNTER_INPUT_COUNT: &str = "avm.message.input.count";
const COUNTER_INPUT_BYTES: &str = "avm.message.input.bytes";
const COUNTER_BORROWED_BODY_BYTES: &str = "avm.message.body.borrowed_bytes";
const COUNTER_HASH_BYTES: &str = "avm.hash.blake3.bytes";
const COUNTER_HASH_OPERATIONS: &str = "avm.hash.operation_count";
const COUNTER_BUILT_COUNT: &str = "avm.message.built.count";
const COUNTER_COPIED_BYTES: &str = "avm.bytes.copied";
const COUNTER_ALLOCATIONS: &str = "avm.memory.allocation_count";

const FN_PARSE_MESSAGE_VIEW: &str = "avm-message-codec.parse_message_view";
const FN_PARSE_MESSAGE_BATCH: &str = "avm-message-codec.parse_message_batch";
const FN_EXTRA_CURRENCY_AT: &str = "avm-message-codec.extra_currency_at";
const FN_INTERNAL_EVENT_READ_AT: &str = "avm-message-codec.internal_event_read_at";
const FN_MESSAGE_HASH: &str = "avm-message-codec.message_hash";
const FN_EXTERNAL_SIGNED_PAYLOAD_HASH: &str = "avm-message-codec.external_signed_payload_hash";
const FN_EXTERNAL_CODE_DEPLOY_CODE_RANGE: &str =
    "avm-message-codec.external_code_deploy_code_range";
const FN_BUILD_INTERNAL_MESSAGE: &str = "avm-message-codec.build_internal_message";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageReadError {
    UnknownKind,
    NonZeroReserved,
    InvalidFlags,
    InvalidLength,
    BodyTooLarge,
    TooManyExtraCurrencies,
    ZeroAddress,
    ExtraCurrenciesUnsorted,
    ExtraCurrenciesDuplicate,
    InvalidCallbackHeader,
    InvalidSystemMessage,
    InvalidCallbackRequest,
    InvalidEventReadSection,
    InvalidExternalSignatureLayout,
    TrailingBytes,
}

impl MessageReadError {
    const fn code(self) -> &'static str {
        match self {
            Self::UnknownKind => "UnknownKind",
            Self::NonZeroReserved => "NonZeroReserved",
            Self::InvalidFlags => "InvalidFlags",
            Self::InvalidLength => "InvalidLength",
            Self::BodyTooLarge => "BodyTooLarge",
            Self::TooManyExtraCurrencies => "TooManyExtraCurrencies",
            Self::ZeroAddress => "ZeroAddress",
            Self::ExtraCurrenciesUnsorted => "ExtraCurrenciesUnsorted",
            Self::ExtraCurrenciesDuplicate => "ExtraCurrenciesDuplicate",
            Self::InvalidCallbackHeader => "InvalidCallbackHeader",
            Self::InvalidSystemMessage => "InvalidSystemMessage",
            Self::InvalidCallbackRequest => "InvalidCallbackRequest",
            Self::InvalidEventReadSection => "InvalidEventReadSection",
            Self::InvalidExternalSignatureLayout => "InvalidExternalSignatureLayout",
            Self::TrailingBytes => "TrailingBytes",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageBatchError {
    TotalLengthOverflow {
        item_index: usize,
    },
    BatchTooLarge {
        item_index: usize,
        attempted_total_bytes: usize,
        limit: usize,
    },
    Item {
        item_index: usize,
        error: MessageReadError,
    },
    DuplicateMessageHash {
        first_item_index: usize,
        duplicate_item_index: usize,
        message_hash: MessageHash,
    },
}

impl MessageBatchError {
    const fn code(self) -> &'static str {
        match self {
            Self::TotalLengthOverflow { .. } => "TotalLengthOverflow",
            Self::BatchTooLarge { .. } => "BatchTooLarge",
            Self::Item { .. } => "Item",
            Self::DuplicateMessageHash { .. } => "DuplicateMessageHash",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageBuildError {
    InvalidOutboundIntent,
    InvalidCallbackHeader,
    InvalidSystemMessage,
    InvalidCallbackRequest,
    BodyTooLarge,
    TooManyExtraCurrencies,
    TooManyInternalEventReads,
    ZeroSourceAddress,
    ZeroDestinationAddress,
    ExtraCurrenciesUnsorted,
    ExtraCurrenciesDuplicate,
    InternalEventReadsUnsorted,
    InternalEventReadsDuplicate,
    InvalidFlags,
    LengthOverflow,
}

impl MessageBuildError {
    const fn code(self) -> &'static str {
        match self {
            Self::InvalidOutboundIntent => "InvalidOutboundIntent",
            Self::InvalidCallbackHeader => "InvalidCallbackHeader",
            Self::InvalidSystemMessage => "InvalidSystemMessage",
            Self::InvalidCallbackRequest => "InvalidCallbackRequest",
            Self::BodyTooLarge => "BodyTooLarge",
            Self::TooManyExtraCurrencies => "TooManyExtraCurrencies",
            Self::TooManyInternalEventReads => "TooManyInternalEventReads",
            Self::ZeroSourceAddress => "ZeroSourceAddress",
            Self::ZeroDestinationAddress => "ZeroDestinationAddress",
            Self::ExtraCurrenciesUnsorted => "ExtraCurrenciesUnsorted",
            Self::ExtraCurrenciesDuplicate => "ExtraCurrenciesDuplicate",
            Self::InternalEventReadsUnsorted => "InternalEventReadsUnsorted",
            Self::InternalEventReadsDuplicate => "InternalEventReadsDuplicate",
            Self::InvalidFlags => "InvalidFlags",
            Self::LengthOverflow => "LengthOverflow",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageView<'a> {
    Internal(InternalMessageView<'a>),
    External(ExternalMessageView<'a>),
}

pub type ThreadQueueOrder = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageInputItem<'a> {
    pub bytes: &'a [u8],
    pub thread_queue_order: Option<ThreadQueueOrder>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedMessage<'a> {
    pub view: MessageView<'a>,
    pub thread_queue_order: Option<ThreadQueueOrder>,
    pub message_hash: MessageHash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMessageBatch<'a> {
    pub messages: Vec<ParsedMessage<'a>>,
    pub total_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternalMessageView<'a> {
    original_canonical_bytes: &'a [u8],
    flags: u8,
    method_id: u64,
    fuel_fee_shells: u128,
    source_account_address: AccountAddress,
    dst_account_address: AccountAddress,
    created_lt: u64,
    created_at: u32,
    callback_header: Option<CallbackHeaderView<'a>>,
    callback_request: Option<CallbackRequestView<'a>>,
    internal_event_reads: InternalEventReadSectionView<'a>,
    extra_currencies: ExtraCurrencyCollectionView<'a>,
    body_offset: usize,
    body: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalMessageView<'a> {
    original_canonical_bytes: &'a [u8],
    unsigned_canonical_bytes: &'a [u8],
    flags: u8,
    method_id: u64,
    fuel_fee_shells: u128,
    dst_account_address: AccountAddress,
    nonce: u64,
    created_at: u32,
    expire_at: u32,
    pubkey: [u8; 32],
    extra_currencies: ExtraCurrencyCollectionView<'a>,
    body_offset: usize,
    body: &'a [u8],
    signature_offset: usize,
    signature: &'a [u8],
}

impl<'a> InternalMessageView<'a> {
    pub fn original_canonical_bytes(&self) -> &'a [u8] {
        self.original_canonical_bytes
    }

    pub fn flags(&self) -> u8 {
        self.flags
    }

    pub fn method_id(&self) -> u64 {
        self.method_id
    }

    pub fn is_deploy(&self) -> bool {
        self.flags & FLAG_DEPLOY != 0
    }

    /// A terminal VM system credit
    /// (message-format.md "VM system messages").
    pub fn is_vm_credit(&self) -> bool {
        self.flags & FLAG_VM_CREDIT != 0
    }

    /// A message of an account to itself that executes in a later block
    /// (message-format.md "Deferred self-messages").
    pub fn is_deferred(&self) -> bool {
        self.flags & FLAG_DEFERRED != 0
    }

    pub fn fuel_fee_shells(&self) -> u128 {
        self.fuel_fee_shells
    }

    pub fn source_account_address(&self) -> AccountAddress {
        self.source_account_address
    }

    pub fn dst_account_address(&self) -> AccountAddress {
        self.dst_account_address
    }

    pub fn created_lt(&self) -> u64 {
        self.created_lt
    }

    pub fn created_at(&self) -> u32 {
        self.created_at
    }

    pub fn callback_header(&self) -> Option<&CallbackHeaderView<'a>> {
        self.callback_header.as_ref()
    }

    pub fn callback_header_bytes(&self) -> Option<&'a [u8]> {
        self.callback_header.map(|view| view.canonical_bytes)
    }

    pub fn callback_request(&self) -> Option<&CallbackRequestView<'a>> {
        self.callback_request.as_ref()
    }

    pub fn callback_request_bytes(&self) -> Option<&'a [u8]> {
        self.callback_request.map(|view| view.canonical_bytes)
    }

    pub fn internal_event_reads(&self) -> &InternalEventReadSectionView<'a> {
        &self.internal_event_reads
    }

    pub fn extra_currencies(&self) -> &ExtraCurrencyCollectionView<'a> {
        &self.extra_currencies
    }

    pub fn extra_bytes(&self) -> &'a [u8] {
        self.extra_currencies.canonical_bytes
    }

    pub fn body_offset(&self) -> usize {
        self.body_offset
    }

    pub fn body(&self) -> &'a [u8] {
        self.body
    }
}

impl<'a> ExternalMessageView<'a> {
    pub fn original_canonical_bytes(&self) -> &'a [u8] {
        self.original_canonical_bytes
    }

    pub fn unsigned_canonical_bytes(&self) -> &'a [u8] {
        self.unsigned_canonical_bytes
    }

    pub fn flags(&self) -> u8 {
        self.flags
    }

    pub fn method_id(&self) -> u64 {
        self.method_id
    }

    pub fn is_deploy(&self) -> bool {
        self.flags & FLAG_EXTERNAL_DEPLOY != 0
    }

    pub fn fuel_fee_shells(&self) -> u128 {
        self.fuel_fee_shells
    }

    pub fn dst_account_address(&self) -> AccountAddress {
        self.dst_account_address
    }

    pub fn nonce(&self) -> u64 {
        self.nonce
    }

    pub fn created_at(&self) -> u32 {
        self.created_at
    }

    pub fn expire_at(&self) -> u32 {
        self.expire_at
    }

    pub fn pubkey(&self) -> [u8; 32] {
        self.pubkey
    }

    pub fn extra_currencies(&self) -> &ExtraCurrencyCollectionView<'a> {
        &self.extra_currencies
    }

    pub fn extra_bytes(&self) -> &'a [u8] {
        self.extra_currencies.canonical_bytes
    }

    pub fn body_offset(&self) -> usize {
        self.body_offset
    }

    pub fn body(&self) -> &'a [u8] {
        self.body
    }

    pub fn signature_offset(&self) -> usize {
        self.signature_offset
    }

    pub fn signature(&self) -> &'a [u8] {
        self.signature
    }

    /// An external code deploy is a deploy whose `AvmDeployBody.code_len`
    /// (body offset 272) is non-zero (message-format.md).
    pub fn is_code_deploy(&self) -> bool {
        is_external_code_deploy(self.flags, self.body)
    }

    /// The unsigned canonical bytes signed by an external code deploy, split
    /// around its omitted `wasm_module_bytes`: `head || tail` is the header,
    /// extra and body without those `code_len` bytes (message-format.md). The
    /// codec reads only the deploy-body length fields that locate the code;
    /// when they do not place it inside the body, nothing is omitted and the
    /// tail is empty. `None` for every other external message.
    pub fn code_deploy_signed_parts(&self) -> Option<(&'a [u8], &'a [u8])> {
        if !self.is_code_deploy() {
            return None;
        }
        let unsigned = self.unsigned_canonical_bytes;
        // The declared body is inside the unsigned bytes, and so is the code.
        Some(match code_deploy_code_range(unsigned) {
            Some(code) => (&unsigned[..code.start], &unsigned[code.end..]),
            None => (unsigned, &unsigned[unsigned.len()..]),
        })
    }
}

/// Byte range of `wasm_module_bytes` in the canonical bytes of an external code
/// deploy, read only from the fields before the code, so that it also locates
/// the omitted code of a code-elided envelope (avm-block.md): inserting the
/// code bytes at `start` restores the full envelope. `None` unless the bytes
/// start with an external deploy whose non-zero `code_len` places the code
/// inside its declared body.
pub fn external_code_deploy_code_range(bytes: &[u8]) -> Option<core::ops::Range<usize>> {
    let range = code_deploy_code_range(bytes);
    record_boundary(FN_EXTERNAL_CODE_DEPLOY_CODE_RANGE, None, None);
    record_counter(FN_EXTERNAL_CODE_DEPLOY_CODE_RANGE, COUNTER_ALLOCATIONS, 0);
    range
}

fn code_deploy_code_range(bytes: &[u8]) -> Option<core::ops::Range<usize>> {
    let u16_at = |offset: usize| {
        let field = bytes.get(offset..offset.checked_add(2)?)?;
        Some(usize::from(u16::from_le_bytes([field[0], field[1]])))
    };
    let u32_at = |offset: usize| {
        let field = bytes.get(offset..offset.checked_add(4)?)?;
        usize::try_from(u32::from_le_bytes([field[0], field[1], field[2], field[3]])).ok()
    };
    if bytes.first() != Some(&EXTERNAL_KIND) || *bytes.get(1)? & FLAG_EXTERNAL_DEPLOY == 0 {
        return None;
    }
    let body_len = u32_at(4)?;
    let body = EXTERNAL_HEADER_LEN.checked_add(u16_at(2)?.checked_mul(EXTRA_CURRENCY_STRIDE)?)?;
    if bytes.len() < body.checked_add(DEPLOY_BODY_HEADER_LEN)? {
        return None;
    }
    let code_len = u32_at(body.checked_add(DEPLOY_CODE_LEN_OFFSET)?)?;
    let code_start = DEPLOY_BODY_HEADER_LEN
        .checked_add(u16_at(body.checked_add(DEPLOY_UI_NAME_LEN_OFFSET)?)?)?
        .checked_add(u16_at(body.checked_add(DEPLOY_SALT_LEN_OFFSET)?)?)?
        .checked_add(u32_at(body.checked_add(DEPLOY_INIT_DATA_LEN_OFFSET)?)?)?;
    let code_end = code_start.checked_add(code_len)?;
    if code_len == 0 || code_end > body_len {
        return None;
    }
    Some(body.checked_add(code_start)?..body.checked_add(code_end)?)
}

fn is_external_code_deploy(flags: u8, body: &[u8]) -> bool {
    flags & FLAG_EXTERNAL_DEPLOY != 0
        && body.len() >= DEPLOY_BODY_HEADER_LEN
        && body[DEPLOY_CODE_LEN_OFFSET..DEPLOY_CODE_LEN_OFFSET + 4] != [0; 4]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtraCurrencyCollectionView<'a> {
    pub canonical_bytes: &'a [u8],
    pub count: u16,
    pub offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallbackHeader {
    pub cause_msg_hash: MessageHash,
    pub cause_account_address: AccountAddress,
    pub status_code: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallbackHeaderView<'a> {
    pub canonical_bytes: &'a [u8],
    pub offset: usize,
    pub header: CallbackHeader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallbackRequest {
    pub handler_method_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallbackRequestView<'a> {
    pub canonical_bytes: &'a [u8],
    pub offset: usize,
    pub request: CallbackRequest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternalEventReadView {
    pub src: AccountAddress,
    pub event_class: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternalEventReadSectionView<'a> {
    pub canonical_bytes: &'a [u8],
    pub count: u16,
    pub offset: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltInternalMessage {
    pub bytes: Vec<u8>,
    pub message_hash: MessageHash,
}

/// Immutable bytes paired with their codec-computed hash, not an authorization.
///
/// ```compile_fail
/// fn change(mut message: avm_message_codec::HashedInternalMessage) {
///     message.bytes[0] ^= 1;
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashedInternalMessage(std::sync::Arc<BuiltInternalMessage>);

impl std::ops::Deref for HashedInternalMessage {
    type Target = BuiltInternalMessage;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl HashedInternalMessage {
    pub fn shared_message(&self) -> std::sync::Arc<BuiltInternalMessage> {
        self.0.clone()
    }

    pub fn into_message(self) -> BuiltInternalMessage {
        std::sync::Arc::try_unwrap(self.0).unwrap_or_else(|message| (*message).clone())
    }
}

pub fn hash_owned_internal_message(mut message: BuiltInternalMessage) -> HashedInternalMessage {
    message.message_hash = *blake3::hash(&message.bytes).as_bytes();
    record_counter(FN_MESSAGE_HASH, COUNTER_HASH_OPERATIONS, 1);
    record_counter(FN_MESSAGE_HASH, COUNTER_HASH_BYTES, usize_to_u64(message.bytes.len()));
    HashedInternalMessage(std::sync::Arc::new(message))
}

pub fn build_hashed_internal_message(
    intent: &OutboundIntentView<'_>,
    context: &InternalMessageBuildContext,
    callback_request: Option<CallbackRequest>,
    config: &AvmExecutionConfig,
) -> Result<HashedInternalMessage, MessageBuildError> {
    build_internal_message(intent, context, callback_request, config)
        .map(|message| HashedInternalMessage(std::sync::Arc::new(message)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutboundIntentView<'a> {
    pub input_index: u32,
    pub is_deploy: bool,
    /// The deferred outbound of its output (execution-abi.md "Deferred outbound").
    pub is_deferred: bool,
    pub dst_account_address: AccountAddress,
    pub fuel_fee_shells: u128,
    pub extra_currencies: ExtraCurrencyCollectionView<'a>,
    pub internal_event_reads: InternalEventReadSectionView<'a>,
    pub method_id: u64,
    pub body: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternalMessageBuildContext {
    pub source_account_address: AccountAddress,
    pub created_lt: u64,
    pub created_at: u32,
    pub callback_header: Option<CallbackHeader>,
}

/// Reads only the fixed header fields that bind a consumed deploy to an
/// address. The queue owner still validates the full canonical message.
pub fn deploy_message_targets(bytes: &[u8], external: bool, address: AccountAddress) -> bool {
    let (kind, flag, header_len, dst) = if external {
        (EXTERNAL_KIND, FLAG_EXTERNAL_DEPLOY, EXTERNAL_HEADER_LEN, EXTERNAL_DESTINATION_OFFSET)
    } else {
        (INTERNAL_KIND, FLAG_DEPLOY, INTERNAL_HEADER_LEN, INTERNAL_DESTINATION_OFFSET)
    };
    bytes.get(..header_len).is_some_and(|header| {
        header[0] == kind
            && header[1] & flag != 0
            && header[dst..dst + 32] == address.dapp_id
            && header[dst + 32..dst + 64] == address.account_id
    })
}

/// Reads the destination and deploy bit from an internal message's fixed
/// header. Full message validation belongs to the queue and replay owners.
pub fn internal_message_destination_and_deploy(bytes: &[u8]) -> Option<(AccountAddress, bool)> {
    let header = bytes.get(..INTERNAL_HEADER_LEN)?;
    if header[0] != INTERNAL_KIND {
        return None;
    }
    let destination = AccountAddress {
        dapp_id: parse_array_32(header, INTERNAL_DESTINATION_OFFSET).ok()?,
        account_id: parse_array_32(header, INTERNAL_DESTINATION_OFFSET + 32).ok()?,
    };
    Some((destination, header[1] & FLAG_DEPLOY != 0))
}

/// Reads the deferred bit from the fixed header of a validated internal
/// message (message-format.md "Deferred self-messages").
pub fn internal_message_is_deferred(bytes: &[u8]) -> bool {
    matches!(bytes, [INTERNAL_KIND, flags, ..] if flags & FLAG_DEFERRED != 0)
}

pub fn parse_message_view<'bytes>(
    bytes: &'bytes [u8],
    config: &AvmExecutionConfig,
) -> Result<MessageView<'bytes>, MessageReadError> {
    match parse_message_view_inner(bytes, config) {
        Ok(view) => {
            record_boundary(FN_PARSE_MESSAGE_VIEW, Some(view_destination(&view)), None);
            record_counter(FN_PARSE_MESSAGE_VIEW, COUNTER_INPUT_COUNT, 1);
            record_counter(FN_PARSE_MESSAGE_VIEW, COUNTER_INPUT_BYTES, usize_to_u64(bytes.len()));
            record_counter(
                FN_PARSE_MESSAGE_VIEW,
                COUNTER_BORROWED_BODY_BYTES,
                usize_to_u64(view_body(&view).len()),
            );
            record_counter(FN_PARSE_MESSAGE_VIEW, COUNTER_COPIED_BYTES, 0);
            record_counter(FN_PARSE_MESSAGE_VIEW, COUNTER_ALLOCATIONS, 0);
            Ok(view)
        }
        Err(error) => {
            record_boundary(FN_PARSE_MESSAGE_VIEW, None, None);
            record_error(FN_PARSE_MESSAGE_VIEW, error.code());
            Err(error)
        }
    }
}

pub fn parse_message_batch<'bytes>(
    items: &[MessageInputItem<'bytes>],
    config: &AvmExecutionConfig,
) -> Result<ParsedMessageBatch<'bytes>, MessageBatchError> {
    match parse_message_batch_inner(items, config) {
        Ok(batch) => {
            let mut borrowed_body_bytes = 0usize;
            let mut raw_hash_operations = 0usize;
            let mut raw_hash_bytes = 0usize;
            for message in &batch.messages {
                borrowed_body_bytes =
                    borrowed_body_bytes.saturating_add(view_body(&message.view).len());
                if let MessageView::Internal(view) = message.view {
                    raw_hash_operations = raw_hash_operations.saturating_add(1);
                    raw_hash_bytes =
                        raw_hash_bytes.saturating_add(view.original_canonical_bytes.len());
                }
            }

            record_boundary(FN_PARSE_MESSAGE_BATCH, None, None);
            record_counter(FN_PARSE_MESSAGE_BATCH, COUNTER_INPUT_COUNT, usize_to_u64(items.len()));
            record_counter(
                FN_PARSE_MESSAGE_BATCH,
                COUNTER_INPUT_BYTES,
                usize_to_u64(batch.total_bytes),
            );
            record_counter(
                FN_PARSE_MESSAGE_BATCH,
                COUNTER_BORROWED_BODY_BYTES,
                usize_to_u64(borrowed_body_bytes),
            );
            record_counter(
                FN_PARSE_MESSAGE_BATCH,
                COUNTER_HASH_OPERATIONS,
                usize_to_u64(raw_hash_operations),
            );
            record_counter(
                FN_PARSE_MESSAGE_BATCH,
                COUNTER_HASH_BYTES,
                usize_to_u64(raw_hash_bytes),
            );
            record_counter(FN_PARSE_MESSAGE_BATCH, COUNTER_COPIED_BYTES, 0);
            record_counter(
                FN_PARSE_MESSAGE_BATCH,
                COUNTER_ALLOCATIONS,
                if items.is_empty() { 0 } else { 2 },
            );
            Ok(batch)
        }
        Err(error) => {
            record_boundary(FN_PARSE_MESSAGE_BATCH, None, None);
            record_error(FN_PARSE_MESSAGE_BATCH, error.code());
            Err(error)
        }
    }
}

pub fn extra_currency_at(
    view: &ExtraCurrencyCollectionView<'_>,
    index: usize,
) -> Option<CurrencyAmount> {
    let result = extra_currency_at_inner(view, index);
    record_boundary(FN_EXTRA_CURRENCY_AT, None, None);
    record_counter(FN_EXTRA_CURRENCY_AT, COUNTER_ALLOCATIONS, 0);
    result
}

pub fn internal_event_read_at(
    view: &InternalEventReadSectionView<'_>,
    index: usize,
) -> Option<InternalEventReadView> {
    let result = internal_event_read_at_inner(view, index);
    record_boundary(FN_INTERNAL_EVENT_READ_AT, result.map(|read| read.src), None);
    record_counter(FN_INTERNAL_EVENT_READ_AT, COUNTER_ALLOCATIONS, 0);
    result
}

pub fn message_hash(view: &MessageView<'_>) -> MessageHash {
    let hash = message_hash_inner(view);
    record_boundary(FN_MESSAGE_HASH, Some(view_destination(view)), Some(hash));
    if let MessageView::Internal(internal) = view {
        record_counter(FN_MESSAGE_HASH, COUNTER_HASH_OPERATIONS, 1);
        record_counter(
            FN_MESSAGE_HASH,
            COUNTER_HASH_BYTES,
            usize_to_u64(internal.original_canonical_bytes.len()),
        );
    }
    record_counter(FN_MESSAGE_HASH, COUNTER_ALLOCATIONS, 0);
    hash
}

pub fn external_signed_payload_hash(
    view: &ExternalMessageView<'_>,
    config: &AvmExecutionConfig,
) -> [u8; 32] {
    // Feedback for a refused call needs the same borrowed signing ranges as
    // external ingress. Never concatenate a rejected message into a buffer.
    let (domain, head, tail) = match view.code_deploy_signed_parts() {
        Some((head, tail)) => (b"AVM_CODE_DEPLOY_SIGNED_PAYLOAD".as_slice(), head, tail),
        None => (b"AVM_EXTERNAL_SIGNED_PAYLOAD".as_slice(), view.unsigned_canonical_bytes, &[][..]),
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(&config.system.network_id);
    hasher.update(head);
    hasher.update(tail);
    let bytes = domain.len() + config.system.network_id.len() + head.len() + tail.len();
    let function = FN_EXTERNAL_SIGNED_PAYLOAD_HASH;
    record_boundary(function, Some(view.dst_account_address), None);
    record_counter(function, COUNTER_HASH_BYTES, usize_to_u64(bytes));
    record_counter(function, COUNTER_HASH_OPERATIONS, 1);
    record_counter(function, COUNTER_COPIED_BYTES, 0);
    record_counter(function, COUNTER_ALLOCATIONS, 0);
    *hasher.finalize().as_bytes()
}

pub fn build_internal_message(
    intent: &OutboundIntentView<'_>,
    context: &InternalMessageBuildContext,
    callback_request: Option<CallbackRequest>,
    config: &AvmExecutionConfig,
) -> Result<BuiltInternalMessage, MessageBuildError> {
    match build_internal_message_inner(intent, context, callback_request, 0, config) {
        Ok(built) => {
            let copied_bytes = intent
                .internal_event_reads
                .canonical_bytes
                .len()
                .saturating_add(intent.extra_currencies.canonical_bytes.len())
                .saturating_add(intent.body.len());
            record_boundary(
                FN_BUILD_INTERNAL_MESSAGE,
                Some(intent.dst_account_address),
                Some(built.message_hash),
            );
            record_counter(FN_BUILD_INTERNAL_MESSAGE, COUNTER_BUILT_COUNT, 1);
            record_counter(FN_BUILD_INTERNAL_MESSAGE, COUNTER_HASH_OPERATIONS, 1);
            record_counter(
                FN_BUILD_INTERNAL_MESSAGE,
                COUNTER_HASH_BYTES,
                usize_to_u64(built.bytes.len()),
            );
            record_counter(
                FN_BUILD_INTERNAL_MESSAGE,
                COUNTER_COPIED_BYTES,
                usize_to_u64(copied_bytes),
            );
            record_counter(FN_BUILD_INTERNAL_MESSAGE, COUNTER_ALLOCATIONS, 1);
            Ok(built)
        }
        Err(error) => {
            record_boundary(FN_BUILD_INTERNAL_MESSAGE, None, None);
            record_error(FN_BUILD_INTERNAL_MESSAGE, error.code());
            Err(error)
        }
    }
}

fn parse_message_view_inner<'bytes>(
    bytes: &'bytes [u8],
    config: &AvmExecutionConfig,
) -> Result<MessageView<'bytes>, MessageReadError> {
    let Some(kind) = bytes.first().copied() else {
        return Err(MessageReadError::InvalidLength);
    };
    match kind {
        INTERNAL_KIND => parse_internal_message(bytes, config).map(MessageView::Internal),
        EXTERNAL_KIND => parse_external_message(bytes, config).map(MessageView::External),
        _ => Err(MessageReadError::UnknownKind),
    }
}

fn parse_internal_message<'bytes>(
    bytes: &'bytes [u8],
    config: &AvmExecutionConfig,
) -> Result<InternalMessageView<'bytes>, MessageReadError> {
    if bytes.len() < INTERNAL_HEADER_LEN {
        return Err(MessageReadError::InvalidLength);
    }

    let flags = bytes[1];
    let extra_count = parse_u16(bytes, 2)?;
    let body_len_wire = parse_u32(bytes, 4)?;
    let method_id = parse_u64(bytes, 8)?;
    let fuel_fee_shells = parse_u128(bytes, 16)?;
    let created_lt = parse_u64(bytes, 32)?;
    let created_at = parse_u32(bytes, 40)?;
    let source_account_address = AccountAddress {
        dapp_id: parse_array_32(bytes, 48)?,
        account_id: parse_array_32(bytes, 80)?,
    };
    let dst_account_address = AccountAddress {
        dapp_id: parse_array_32(bytes, INTERNAL_DESTINATION_OFFSET)?,
        account_id: parse_array_32(bytes, INTERNAL_DESTINATION_OFFSET + 32)?,
    };

    if flags & !internal_flag_mask(config) != 0 {
        return Err(MessageReadError::InvalidFlags);
    }
    let is_callback = flags & FLAG_CALLBACK != 0;
    let is_deploy = flags & FLAG_DEPLOY != 0;
    let has_callback_request = flags & FLAG_CALLBACK_REQUEST != 0;
    let has_event_reads = flags & FLAG_EVENT_READS != 0;
    if bytes[44..48].iter().any(|byte| *byte != 0) {
        return Err(MessageReadError::NonZeroReserved);
    }

    // The checks below follow the precedence of modules/avm-message-codec.md:
    // section lengths, policy caps, section structure, extra order, addresses,
    // end of input.
    let mut cursor = INTERNAL_HEADER_LEN;
    let callback_header = if is_callback {
        let offset = cursor;
        let canonical_bytes = optional_slice(
            bytes,
            offset,
            CALLBACK_HEADER_LEN,
            MessageReadError::InvalidCallbackHeader,
        )?;
        cursor = checked_add_parse(cursor, CALLBACK_HEADER_LEN)?;
        Some(CallbackHeaderView {
            canonical_bytes,
            offset,
            header: CallbackHeader {
                cause_msg_hash: parse_array_32(canonical_bytes, 0)?,
                cause_account_address: AccountAddress {
                    dapp_id: parse_array_32(canonical_bytes, 32)?,
                    account_id: parse_array_32(canonical_bytes, 64)?,
                },
                status_code: parse_u32(canonical_bytes, 96)?,
            },
        })
    } else {
        None
    };

    let callback_request = if has_callback_request {
        let offset = cursor;
        let canonical_bytes = optional_slice(
            bytes,
            offset,
            CALLBACK_REQUEST_LEN,
            MessageReadError::InvalidCallbackRequest,
        )?;
        cursor = checked_add_parse(cursor, CALLBACK_REQUEST_LEN)?;
        Some(CallbackRequestView {
            canonical_bytes,
            offset,
            request: CallbackRequest { handler_method_id: parse_u64(canonical_bytes, 0)? },
        })
    } else {
        None
    };

    let internal_event_reads = if has_event_reads {
        let offset = cursor;
        let prefix = optional_slice(
            bytes,
            offset,
            EVENT_READ_PREFIX_LEN,
            MessageReadError::InvalidEventReadSection,
        )?;
        let count = parse_u16(prefix, 0)?;
        let entries_len = checked_mul_parse(usize::from(count), EVENT_READ_STRIDE)?;
        let section_len = checked_add_parse(EVENT_READ_PREFIX_LEN, entries_len)?;
        let canonical_bytes =
            optional_slice(bytes, offset, section_len, MessageReadError::InvalidEventReadSection)?;
        cursor = checked_add_parse(cursor, section_len)?;
        InternalEventReadSectionView { canonical_bytes, count, offset: Some(offset) }
    } else {
        InternalEventReadSectionView {
            canonical_bytes: bytes.get(cursor..cursor).ok_or(MessageReadError::InvalidLength)?,
            count: 0,
            offset: None,
        }
    };

    let extra_len = checked_mul_parse(usize::from(extra_count), EXTRA_CURRENCY_STRIDE)?;
    let extra_offset = cursor;
    cursor = checked_add_parse(cursor, extra_len)?;
    let body_offset = cursor;
    let body_len = usize::try_from(body_len_wire).map_err(|_| MessageReadError::InvalidLength)?;
    let total_len = checked_add_parse(cursor, body_len)?;

    if total_len > bytes.len() {
        return Err(MessageReadError::InvalidLength);
    }

    let extra_currencies = ExtraCurrencyCollectionView {
        canonical_bytes: parse_slice(bytes, extra_offset, extra_len)?,
        count: extra_count,
        offset: extra_offset,
    };
    let body = parse_slice(bytes, body_offset, body_len)?;

    if body_len_wire > config.limits.max_body_size {
        return Err(MessageReadError::BodyTooLarge);
    }
    let self_destruct_credit = flags & FLAG_SELF_DESTRUCT_CREDIT != 0;
    let currency_limit = if self_destruct_credit {
        config.limits.max_extra_currencies_per_account
    } else {
        config.limits.max_extra_currencies_per_message
    };
    if extra_count > currency_limit {
        return Err(MessageReadError::TooManyExtraCurrencies);
    }

    let vm_credit = flags & FLAG_VM_CREDIT != 0 || self_destruct_credit;
    if vm_credit
        && (method_id != 0
            || fuel_fee_shells != 0
            || body_len_wire != 0
            || if self_destruct_credit {
                flags != SELF_DESTRUCT_CREDIT_FLAGS
                    || extra_count == 0
                    || source_account_address == dst_account_address
            } else {
                flags != FLAG_VM_CREDIT || extra_count != 1
            })
    {
        return Err(MessageReadError::InvalidSystemMessage);
    }
    if is_callback && (is_deploy || has_callback_request) {
        return Err(MessageReadError::InvalidCallbackHeader);
    }
    if let Some(callback) = callback_header {
        let header = callback.header;
        if is_zero_32(header.cause_msg_hash)
            || is_zero_32(header.cause_account_address.dapp_id)
            || is_zero_32(header.cause_account_address.account_id)
            || header.cause_account_address != dst_account_address
            || (method_id == 0 && header.status_code == 0)
            || (header.status_code != 0 && !body.is_empty())
        {
            return Err(MessageReadError::InvalidCallbackHeader);
        }
    }
    if callback_request.is_some_and(|request| request.request.handler_method_id == 0) {
        return Err(MessageReadError::InvalidCallbackRequest);
    }

    if has_event_reads {
        if internal_event_reads.count == 0
            || internal_event_reads.count > config.limits.max_internal_event_reads
        {
            return Err(MessageReadError::InvalidEventReadSection);
        }
        if internal_event_reads.canonical_bytes[2..4].iter().any(|byte| *byte != 0) {
            return Err(MessageReadError::NonZeroReserved);
        }
        validate_event_read_order_parse(&internal_event_reads)?;
    }
    let has_shell =
        validate_extra_order_parse(&extra_currencies, config.economics.shell_currency_id)?;
    if vm_credit
        && if self_destruct_credit {
            !carries_only_positive_amounts(&extra_currencies)
        } else {
            !carries_one_positive_shell(&extra_currencies, config.economics.shell_currency_id)
        }
    {
        return Err(MessageReadError::InvalidSystemMessage);
    }
    if has_callback_request
        && fuel_fee_shells != 0
        && !has_shell
        && extra_count == config.limits.max_extra_currencies_per_message
    {
        return Err(MessageReadError::TooManyExtraCurrencies);
    }
    if address_has_zero_component(source_account_address)
        || address_has_zero_component(dst_account_address)
    {
        return Err(MessageReadError::ZeroAddress);
    }
    if flags & FLAG_DEFERRED != 0 && (is_callback || source_account_address != dst_account_address)
    {
        return Err(MessageReadError::InvalidFlags);
    }
    if total_len < bytes.len() {
        return Err(MessageReadError::TrailingBytes);
    }

    Ok(InternalMessageView {
        original_canonical_bytes: bytes,
        flags,
        method_id,
        fuel_fee_shells,
        source_account_address,
        dst_account_address,
        created_lt,
        created_at,
        callback_header,
        callback_request,
        internal_event_reads,
        extra_currencies,
        body_offset,
        body,
    })
}

fn parse_external_message<'bytes>(
    bytes: &'bytes [u8],
    config: &AvmExecutionConfig,
) -> Result<ExternalMessageView<'bytes>, MessageReadError> {
    if bytes.len() < EXTERNAL_HEADER_LEN {
        return Err(MessageReadError::InvalidLength);
    }

    let flags = bytes[1];
    let extra_count = parse_u16(bytes, 2)?;
    let body_len_wire = parse_u32(bytes, 4)?;
    let method_id = parse_u64(bytes, 8)?;
    let fuel_fee_shells = parse_u128(bytes, 16)?;
    let nonce = parse_u64(bytes, 32)?;
    let created_at = parse_u32(bytes, 40)?;
    let expire_at = parse_u32(bytes, 44)?;
    let dst_account_address = AccountAddress {
        dapp_id: parse_array_32(bytes, EXTERNAL_DESTINATION_OFFSET)?,
        account_id: parse_array_32(bytes, EXTERNAL_DESTINATION_OFFSET + 32)?,
    };
    let pubkey = parse_array_32(bytes, 112)?;
    let signature_len = parse_u16(bytes, 144)?;

    if flags & !EXTERNAL_FLAG_MASK != 0 {
        return Err(MessageReadError::InvalidFlags);
    }
    if bytes[146..192].iter().any(|byte| *byte != 0) {
        return Err(MessageReadError::NonZeroReserved);
    }

    let extra_offset = EXTERNAL_HEADER_LEN;
    let extra_len = checked_mul_parse(usize::from(extra_count), EXTRA_CURRENCY_STRIDE)?;
    let body_offset = checked_add_parse(extra_offset, extra_len)?;
    let body_len = usize::try_from(body_len_wire).map_err(|_| MessageReadError::InvalidLength)?;
    let signature_offset = checked_add_parse(body_offset, body_len)?;
    let signature_len = usize::from(signature_len);
    let total_len = checked_add_parse(signature_offset, signature_len)?;
    if total_len > bytes.len() {
        return Err(MessageReadError::InvalidLength);
    }

    // An external code deploy uses its own body cap (message-format.md); the
    // body bytes are in range because `total_len <= bytes.len()`.
    let body_cap = if is_external_code_deploy(flags, parse_slice(bytes, body_offset, body_len)?) {
        config.limits.max_code_deploy_body_size
    } else {
        config.limits.max_body_size
    };
    if body_len_wire > body_cap {
        return Err(MessageReadError::BodyTooLarge);
    }
    if extra_count > config.limits.max_extra_currencies_per_message {
        return Err(MessageReadError::TooManyExtraCurrencies);
    }
    if flags & FLAG_EXTERNAL_SIGNED == 0 || signature_len != EXTERNAL_SIGNATURE_LEN {
        return Err(MessageReadError::InvalidExternalSignatureLayout);
    }

    let extra_currencies = ExtraCurrencyCollectionView {
        canonical_bytes: parse_slice(bytes, extra_offset, extra_len)?,
        count: extra_count,
        offset: extra_offset,
    };
    validate_extra_order_parse(&extra_currencies, config.economics.shell_currency_id)?;
    if address_has_zero_component(dst_account_address) {
        return Err(MessageReadError::ZeroAddress);
    }
    if total_len < bytes.len() {
        return Err(MessageReadError::TrailingBytes);
    }

    Ok(ExternalMessageView {
        original_canonical_bytes: bytes,
        unsigned_canonical_bytes: parse_slice(bytes, 0, signature_offset)?,
        flags,
        method_id,
        fuel_fee_shells,
        dst_account_address,
        nonce,
        created_at,
        expire_at,
        pubkey,
        extra_currencies,
        body_offset,
        body: parse_slice(bytes, body_offset, body_len)?,
        signature_offset,
        signature: parse_slice(bytes, signature_offset, signature_len)?,
    })
}

fn parse_message_batch_inner<'bytes>(
    items: &[MessageInputItem<'bytes>],
    config: &AvmExecutionConfig,
) -> Result<ParsedMessageBatch<'bytes>, MessageBatchError> {
    let limit = usize::try_from(config.limits.max_input_bytes)
        .map_err(|_| MessageBatchError::TotalLengthOverflow { item_index: 0 })?;
    let mut messages = Vec::with_capacity(items.len());
    let mut hash_index = Vec::with_capacity(items.len());
    let mut total_bytes = 0usize;
    let mut failure = None;

    for (item_index, item) in items.iter().enumerate() {
        let (view, attempted_total_bytes) =
            match parse_batch_item(item_index, item.bytes, total_bytes, limit, config) {
                Ok(parsed) => parsed,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            };
        let hash = message_hash_inner(&view);
        messages.push(ParsedMessage {
            view,
            thread_queue_order: item.thread_queue_order,
            message_hash: hash,
        });
        hash_index.push((hash, item_index));
        total_bytes = attempted_total_bytes;
    }

    hash_index
        .sort_unstable_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let mut best_duplicate: Option<(usize, usize, MessageHash)> = None;
    let mut group_start = 0usize;
    while group_start < hash_index.len() {
        let mut group_end = group_start + 1;
        while group_end < hash_index.len() && hash_index[group_end].0 == hash_index[group_start].0 {
            group_end += 1;
        }
        if group_end - group_start > 1 {
            let first_item_index = hash_index[group_start].1;
            let duplicate_item_index = hash_index[group_start + 1].1;
            if best_duplicate.as_ref().is_none_or(|best| duplicate_item_index < best.0) {
                best_duplicate =
                    Some((duplicate_item_index, first_item_index, hash_index[group_start].0));
            }
        }
        group_start = group_end;
    }
    if let Some((duplicate_item_index, first_item_index, message_hash)) = best_duplicate {
        return Err(MessageBatchError::DuplicateMessageHash {
            first_item_index,
            duplicate_item_index,
            message_hash,
        });
    }
    // The first failing item in input order is reported: a duplicate among the
    // items before the failed one comes first.
    match failure {
        Some(error) => Err(error),
        None => Ok(ParsedMessageBatch { messages, total_bytes }),
    }
}

/// The structure of one batch item, then the total of the batch with it.
fn parse_batch_item<'bytes>(
    item_index: usize,
    bytes: &'bytes [u8],
    total_bytes: usize,
    limit: usize,
    config: &AvmExecutionConfig,
) -> Result<(MessageView<'bytes>, usize), MessageBatchError> {
    let view = parse_message_view_inner(bytes, config)
        .map_err(|error| MessageBatchError::Item { item_index, error })?;
    let attempted_total_bytes = total_bytes
        .checked_add(bytes.len())
        .ok_or(MessageBatchError::TotalLengthOverflow { item_index })?;
    if attempted_total_bytes > limit {
        return Err(MessageBatchError::BatchTooLarge { item_index, attempted_total_bytes, limit });
    }
    Ok((view, attempted_total_bytes))
}

fn extra_currency_at_inner(
    view: &ExtraCurrencyCollectionView<'_>,
    index: usize,
) -> Option<CurrencyAmount> {
    if index >= usize::from(view.count) {
        return None;
    }
    let offset = index.checked_mul(EXTRA_CURRENCY_STRIDE)?;
    Some(CurrencyAmount {
        currency_id: read_u32_le(view.canonical_bytes, offset).ok()?,
        amount: read_u128_le(view.canonical_bytes, offset.checked_add(4)?).ok()?,
    })
}

fn internal_event_read_at_inner(
    view: &InternalEventReadSectionView<'_>,
    index: usize,
) -> Option<InternalEventReadView> {
    if index >= usize::from(view.count) {
        return None;
    }
    let offset = EVENT_READ_PREFIX_LEN.checked_add(index.checked_mul(EVENT_READ_STRIDE)?)?;
    Some(InternalEventReadView {
        src: AccountAddress {
            dapp_id: option_array_32(view.canonical_bytes, offset)?,
            account_id: option_array_32(view.canonical_bytes, offset.checked_add(32)?)?,
        },
        event_class: read_u64_le(view.canonical_bytes, offset.checked_add(64)?).ok()?,
    })
}

fn message_hash_inner(view: &MessageView<'_>) -> MessageHash {
    match view {
        MessageView::Internal(internal) => {
            *blake3::hash(internal.original_canonical_bytes).as_bytes()
        }
        MessageView::External(external) => {
            hash_domain(HashDomain::ExternalMessageId, external.original_canonical_bytes)
        }
    }
}

/// The `extra` of a Library credit (message-format.md "VM system
/// messages"): exactly one entry, SHELL with a positive amount.
fn carries_one_positive_shell(
    extra: &ExtraCurrencyCollectionView<'_>,
    shell_currency_id: u32,
) -> bool {
    extra.count == 1
        && extra_currency_at_inner(extra, 0)
            .is_some_and(|entry| entry.currency_id == shell_currency_id && entry.amount != 0)
}

/// The Library credit message of an AccountBatch slice, a VM system message
/// from its payer with `flags.is_vm_credit` (message-format.md "VM system
/// messages"). Only the effect materializer builds
/// it.
pub fn build_vm_credit_message(
    payer: AccountAddress,
    collector: AccountAddress,
    shell_amount: u128,
    created_lt: u64,
    created_at: u32,
    config: &AvmExecutionConfig,
) -> Result<BuiltInternalMessage, MessageBuildError> {
    let mut extra = [0; EXTRA_CURRENCY_STRIDE];
    extra[..4].copy_from_slice(&config.economics.shell_currency_id.to_le_bytes());
    extra[4..].copy_from_slice(&shell_amount.to_le_bytes());
    build_terminal_credit(payer, collector, &extra, created_lt, created_at, FLAG_VM_CREDIT, config)
}

/// A terminal VM credit carrying the deleted source's canonical nonzero balances.
pub fn build_self_destruct_credit(
    source: AccountAddress,
    beneficiary: AccountAddress,
    balances: &[(u32, u128)],
    created_lt: u64,
    created_at: u32,
    config: &AvmExecutionConfig,
) -> Result<BuiltInternalMessage, MessageBuildError> {
    if internal_flag_mask(config) & FLAG_SELF_DESTRUCT_CREDIT == 0
        || source == beneficiary
        || balances.is_empty()
    {
        return Err(MessageBuildError::InvalidSystemMessage);
    }
    if balances.len() > usize::from(config.limits.max_extra_currencies_per_account) {
        return Err(MessageBuildError::TooManyExtraCurrencies);
    }
    let mut extra = Vec::with_capacity(balances.len() * EXTRA_CURRENCY_STRIDE);
    for &(currency_id, amount) in balances {
        extra.extend_from_slice(&currency_id.to_le_bytes());
        extra.extend_from_slice(&amount.to_le_bytes());
    }
    build_terminal_credit(
        source,
        beneficiary,
        &extra,
        created_lt,
        created_at,
        SELF_DESTRUCT_CREDIT_FLAGS,
        config,
    )
}

fn carries_only_positive_amounts(extra: &ExtraCurrencyCollectionView<'_>) -> bool {
    (0..usize::from(extra.count))
        .all(|index| extra_currency_at_inner(extra, index).is_some_and(|entry| entry.amount != 0))
}

fn build_terminal_credit(
    payer: AccountAddress,
    collector: AccountAddress,
    extra: &[u8],
    created_lt: u64,
    created_at: u32,
    vm_credit_flags: u8,
    config: &AvmExecutionConfig,
) -> Result<BuiltInternalMessage, MessageBuildError> {
    let count = u16::try_from(extra.len() / EXTRA_CURRENCY_STRIDE)
        .map_err(|_| MessageBuildError::TooManyExtraCurrencies)?;
    build_internal_message_inner(
        &OutboundIntentView {
            input_index: 0,
            is_deploy: false,
            is_deferred: false,
            dst_account_address: collector,
            fuel_fee_shells: 0,
            extra_currencies: ExtraCurrencyCollectionView {
                canonical_bytes: extra,
                count,
                offset: 0,
            },
            internal_event_reads: InternalEventReadSectionView {
                canonical_bytes: &[],
                count: 0,
                offset: None,
            },
            method_id: 0,
            body: &[],
        },
        &InternalMessageBuildContext {
            source_account_address: payer,
            created_lt,
            created_at,
            callback_header: None,
        },
        None,
        vm_credit_flags,
        config,
    )
}

fn build_internal_message_inner(
    intent: &OutboundIntentView<'_>,
    context: &InternalMessageBuildContext,
    callback_request: Option<CallbackRequest>,
    vm_credit_flags: u8,
    config: &AvmExecutionConfig,
) -> Result<BuiltInternalMessage, MessageBuildError> {
    // The checks follow the build precedence of modules/avm-message-codec.md:
    // source, intent shape, callback sections, caps, order, total length.
    if address_has_zero_component(context.source_account_address) {
        return Err(MessageBuildError::ZeroSourceAddress);
    }
    let self_destruct_credit = vm_credit_flags == SELF_DESTRUCT_CREDIT_FLAGS;
    if vm_credit_flags != 0
        && if self_destruct_credit {
            !carries_only_positive_amounts(&intent.extra_currencies)
        } else {
            !carries_one_positive_shell(
                &intent.extra_currencies,
                config.economics.shell_currency_id,
            )
        }
    {
        return Err(MessageBuildError::InvalidSystemMessage);
    }
    if address_has_zero_component(intent.dst_account_address) {
        return Err(MessageBuildError::ZeroDestinationAddress);
    }
    let extra_count = usize::from(intent.extra_currencies.count);
    let expected_extra_len = extra_count
        .checked_mul(EXTRA_CURRENCY_STRIDE)
        .ok_or(MessageBuildError::InvalidOutboundIntent)?;
    if expected_extra_len != intent.extra_currencies.canonical_bytes.len() {
        return Err(MessageBuildError::InvalidOutboundIntent);
    }
    let event_section_len = validate_event_section_invariant(&intent.internal_event_reads)?;

    if let Some(header) = context.callback_header {
        if intent.is_deploy || callback_request.is_some() {
            return Err(MessageBuildError::InvalidCallbackHeader);
        }
        if is_zero_32(header.cause_msg_hash)
            || is_zero_32(header.cause_account_address.dapp_id)
            || is_zero_32(header.cause_account_address.account_id)
            || header.cause_account_address != intent.dst_account_address
            || (intent.method_id == 0 && header.status_code == 0)
            || (header.status_code != 0 && !intent.body.is_empty())
        {
            return Err(MessageBuildError::InvalidCallbackHeader);
        }
    }
    if callback_request.is_some_and(|request| request.handler_method_id == 0) {
        return Err(MessageBuildError::InvalidCallbackRequest);
    }

    let max_body_size = usize::try_from(config.limits.max_body_size)
        .map_err(|_| MessageBuildError::LengthOverflow)?;
    if intent.body.len() > max_body_size {
        return Err(MessageBuildError::BodyTooLarge);
    }
    let currency_limit = if self_destruct_credit {
        config.limits.max_extra_currencies_per_account
    } else {
        config.limits.max_extra_currencies_per_message
    };
    if intent.extra_currencies.count > currency_limit {
        return Err(MessageBuildError::TooManyExtraCurrencies);
    }
    if intent.internal_event_reads.count > config.limits.max_internal_event_reads {
        return Err(MessageBuildError::TooManyInternalEventReads);
    }
    validate_event_read_order_build(&intent.internal_event_reads)?;
    let has_shell =
        validate_extra_order_build(&intent.extra_currencies, config.economics.shell_currency_id)?;
    if callback_request.is_some()
        && intent.fuel_fee_shells != 0
        && !has_shell
        && intent.extra_currencies.count == config.limits.max_extra_currencies_per_message
    {
        return Err(MessageBuildError::TooManyExtraCurrencies);
    }

    if intent.is_deferred
        && (!deferred_self_messages_allowed(config)
            || context.callback_header.is_some()
            || intent.dst_account_address != context.source_account_address)
    {
        return Err(MessageBuildError::InvalidFlags);
    }

    let body_len =
        u32::try_from(intent.body.len()).map_err(|_| MessageBuildError::LengthOverflow)?;
    let mut total_len = INTERNAL_HEADER_LEN;
    if context.callback_header.is_some() {
        total_len = checked_add_build(total_len, CALLBACK_HEADER_LEN)?;
    }
    if callback_request.is_some() {
        total_len = checked_add_build(total_len, CALLBACK_REQUEST_LEN)?;
    }
    total_len = checked_add_build(total_len, event_section_len)?;
    total_len = checked_add_build(total_len, expected_extra_len)?;
    total_len = checked_add_build(total_len, intent.body.len())?;

    let mut flags = 0u8;
    if context.callback_header.is_some() {
        flags |= FLAG_CALLBACK;
    }
    if intent.is_deploy {
        flags |= FLAG_DEPLOY;
    }
    if callback_request.is_some() {
        flags |= FLAG_CALLBACK_REQUEST;
    }
    if intent.internal_event_reads.count != 0 {
        flags |= FLAG_EVENT_READS;
    }
    flags |= vm_credit_flags;
    if intent.is_deferred {
        flags |= FLAG_DEFERRED;
    }

    let mut bytes = Vec::with_capacity(total_len);
    bytes.resize(INTERNAL_HEADER_LEN, 0);
    bytes[0] = INTERNAL_KIND;
    bytes[1] = flags;
    bytes[2..4].copy_from_slice(&intent.extra_currencies.count.to_le_bytes());
    bytes[4..8].copy_from_slice(&body_len.to_le_bytes());
    bytes[8..16].copy_from_slice(&intent.method_id.to_le_bytes());
    bytes[16..32].copy_from_slice(&intent.fuel_fee_shells.to_le_bytes());
    bytes[32..40].copy_from_slice(&context.created_lt.to_le_bytes());
    bytes[40..44].copy_from_slice(&context.created_at.to_le_bytes());
    bytes[48..80].copy_from_slice(&context.source_account_address.dapp_id);
    bytes[80..112].copy_from_slice(&context.source_account_address.account_id);
    bytes[112..144].copy_from_slice(&intent.dst_account_address.dapp_id);
    bytes[144..176].copy_from_slice(&intent.dst_account_address.account_id);

    if let Some(header) = context.callback_header {
        bytes.extend_from_slice(&header.cause_msg_hash);
        bytes.extend_from_slice(&header.cause_account_address.dapp_id);
        bytes.extend_from_slice(&header.cause_account_address.account_id);
        bytes.extend_from_slice(&header.status_code.to_le_bytes());
    }
    if let Some(request) = callback_request {
        bytes.extend_from_slice(&request.handler_method_id.to_le_bytes());
    }
    bytes.extend_from_slice(intent.internal_event_reads.canonical_bytes);
    bytes.extend_from_slice(intent.extra_currencies.canonical_bytes);
    bytes.extend_from_slice(intent.body);

    debug_assert_eq!(bytes.len(), total_len);
    #[cfg(any(debug_assertions, test))]
    debug_assert!(
        parse_message_view_inner(&bytes, config).is_ok(),
        "builder emitted invalid canonical bytes"
    );

    let message_hash = *blake3::hash(&bytes).as_bytes();
    Ok(BuiltInternalMessage { bytes, message_hash })
}

fn validate_event_section_invariant(
    view: &InternalEventReadSectionView<'_>,
) -> Result<usize, MessageBuildError> {
    if view.count == 0 {
        if !view.canonical_bytes.is_empty() || view.offset.is_some() {
            return Err(MessageBuildError::InvalidOutboundIntent);
        }
        return Ok(0);
    }
    if view.offset.is_none() {
        return Err(MessageBuildError::InvalidOutboundIntent);
    }
    let entries_len = usize::from(view.count)
        .checked_mul(EVENT_READ_STRIDE)
        .ok_or(MessageBuildError::InvalidOutboundIntent)?;
    let expected_len = EVENT_READ_PREFIX_LEN
        .checked_add(entries_len)
        .ok_or(MessageBuildError::InvalidOutboundIntent)?;
    if view.canonical_bytes.len() != expected_len {
        return Err(MessageBuildError::InvalidOutboundIntent);
    }
    let encoded_count = read_u16_le(view.canonical_bytes, 0)
        .map_err(|_| MessageBuildError::InvalidOutboundIntent)?;
    if encoded_count != view.count || view.canonical_bytes[2..4].iter().any(|byte| *byte != 0) {
        return Err(MessageBuildError::InvalidOutboundIntent);
    }
    Ok(expected_len)
}

fn validate_extra_order_parse(
    view: &ExtraCurrencyCollectionView<'_>,
    shell_currency_id: u32,
) -> Result<bool, MessageReadError> {
    let mut previous = None;
    let mut has_shell = false;
    for index in 0..usize::from(view.count) {
        let currency =
            extra_currency_at_inner(view, index).ok_or(MessageReadError::InvalidLength)?;
        if let Some(previous_id) = previous {
            match currency.currency_id.cmp(&previous_id) {
                Ordering::Less => return Err(MessageReadError::ExtraCurrenciesUnsorted),
                Ordering::Equal => return Err(MessageReadError::ExtraCurrenciesDuplicate),
                Ordering::Greater => {}
            }
        }
        previous = Some(currency.currency_id);
        has_shell |= currency.currency_id == shell_currency_id;
    }
    Ok(has_shell)
}

fn validate_extra_order_build(
    view: &ExtraCurrencyCollectionView<'_>,
    shell_currency_id: u32,
) -> Result<bool, MessageBuildError> {
    let mut previous = None;
    let mut has_shell = false;
    for index in 0..usize::from(view.count) {
        let currency =
            extra_currency_at_inner(view, index).ok_or(MessageBuildError::InvalidOutboundIntent)?;
        if let Some(previous_id) = previous {
            match currency.currency_id.cmp(&previous_id) {
                Ordering::Less => return Err(MessageBuildError::ExtraCurrenciesUnsorted),
                Ordering::Equal => return Err(MessageBuildError::ExtraCurrenciesDuplicate),
                Ordering::Greater => {}
            }
        }
        previous = Some(currency.currency_id);
        has_shell |= currency.currency_id == shell_currency_id;
    }
    Ok(has_shell)
}

fn validate_event_read_order_parse(
    view: &InternalEventReadSectionView<'_>,
) -> Result<(), MessageReadError> {
    let mut previous = None;
    for index in 0..usize::from(view.count) {
        let read = internal_event_read_at_inner(view, index)
            .ok_or(MessageReadError::InvalidEventReadSection)?;
        if let Some(previous_read) = previous {
            match compare_event_read(previous_read, read) {
                Ordering::Less => {}
                Ordering::Equal | Ordering::Greater => {
                    return Err(MessageReadError::InvalidEventReadSection);
                }
            }
        }
        previous = Some(read);
    }
    Ok(())
}

fn validate_event_read_order_build(
    view: &InternalEventReadSectionView<'_>,
) -> Result<(), MessageBuildError> {
    let mut previous = None;
    for index in 0..usize::from(view.count) {
        let read = internal_event_read_at_inner(view, index)
            .ok_or(MessageBuildError::InvalidOutboundIntent)?;
        if let Some(previous_read) = previous {
            match compare_event_read(previous_read, read) {
                Ordering::Less => {}
                Ordering::Equal => return Err(MessageBuildError::InternalEventReadsDuplicate),
                Ordering::Greater => return Err(MessageBuildError::InternalEventReadsUnsorted),
            }
        }
        previous = Some(read);
    }
    Ok(())
}

fn compare_event_read(left: InternalEventReadView, right: InternalEventReadView) -> Ordering {
    left.src
        .dapp_id
        .cmp(&right.src.dapp_id)
        .then_with(|| left.src.account_id.cmp(&right.src.account_id))
        .then_with(|| left.event_class.cmp(&right.event_class))
}

fn parse_slice(bytes: &[u8], offset: usize, len: usize) -> Result<&[u8], MessageReadError> {
    checked_slice(bytes, offset, len).map_err(map_parse_canonical_error)
}

fn optional_slice(
    bytes: &[u8],
    offset: usize,
    len: usize,
    missing_error: MessageReadError,
) -> Result<&[u8], MessageReadError> {
    checked_slice(bytes, offset, len).map_err(|error| match error {
        CanonicalError::IntegerOverflow => MessageReadError::InvalidLength,
        _ => missing_error,
    })
}

fn parse_u16(bytes: &[u8], offset: usize) -> Result<u16, MessageReadError> {
    read_u16_le(bytes, offset).map_err(map_parse_canonical_error)
}

fn parse_u32(bytes: &[u8], offset: usize) -> Result<u32, MessageReadError> {
    read_u32_le(bytes, offset).map_err(map_parse_canonical_error)
}

fn parse_u64(bytes: &[u8], offset: usize) -> Result<u64, MessageReadError> {
    read_u64_le(bytes, offset).map_err(map_parse_canonical_error)
}

fn parse_u128(bytes: &[u8], offset: usize) -> Result<u128, MessageReadError> {
    read_u128_le(bytes, offset).map_err(map_parse_canonical_error)
}

fn parse_array_32(bytes: &[u8], offset: usize) -> Result<[u8; 32], MessageReadError> {
    let slice = parse_slice(bytes, offset, 32)?;
    let mut value = [0u8; 32];
    value.copy_from_slice(slice);
    Ok(value)
}

fn option_array_32(bytes: &[u8], offset: usize) -> Option<[u8; 32]> {
    let slice = checked_slice(bytes, offset, 32).ok()?;
    let mut value = [0u8; 32];
    value.copy_from_slice(slice);
    Some(value)
}

const fn map_parse_canonical_error(_error: CanonicalError) -> MessageReadError {
    MessageReadError::InvalidLength
}

fn checked_add_parse(left: usize, right: usize) -> Result<usize, MessageReadError> {
    left.checked_add(right).ok_or(MessageReadError::InvalidLength)
}

fn checked_mul_parse(left: usize, right: usize) -> Result<usize, MessageReadError> {
    left.checked_mul(right).ok_or(MessageReadError::InvalidLength)
}

fn checked_add_build(left: usize, right: usize) -> Result<usize, MessageBuildError> {
    left.checked_add(right).ok_or(MessageBuildError::LengthOverflow)
}

fn address_has_zero_component(address: AccountAddress) -> bool {
    is_zero_32(address.dapp_id) || is_zero_32(address.account_id)
}

fn is_zero_32(value: [u8; 32]) -> bool {
    value.iter().all(|byte| *byte == 0)
}

fn view_body<'view>(view: &'view MessageView<'_>) -> &'view [u8] {
    match view {
        MessageView::Internal(internal) => internal.body,
        MessageView::External(external) => external.body,
    }
}

fn view_destination(view: &MessageView<'_>) -> AccountAddress {
    match view {
        MessageView::Internal(internal) => internal.dst_account_address,
        MessageView::External(external) => external.dst_account_address,
    }
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn account_address_bytes(address: AccountAddress) -> [u8; 64] {
    let mut bytes = [0u8; 64];
    bytes[..32].copy_from_slice(&address.dapp_id);
    bytes[32..].copy_from_slice(&address.account_id);
    bytes
}

fn record_boundary(
    function_id: &'static str,
    account_address: Option<AccountAddress>,
    message_hash: Option<MessageHash>,
) {
    emit_codec_diagnostic(function_id, account_address, message_hash, None, None, None);
}

fn record_error(function_id: &'static str, error_code: &'static str) {
    emit_codec_diagnostic(function_id, None, None, Some(error_code), None, None);
}

fn record_counter(function_id: &'static str, counter_id: &'static str, counter_value: u64) {
    emit_codec_diagnostic(function_id, None, None, None, Some(counter_id), Some(counter_value));
}

fn emit_codec_diagnostic(
    function_id: &'static str,
    account_address: Option<AccountAddress>,
    message_hash: Option<MessageHash>,
    error_code: Option<&'static str>,
    counter_id: Option<&'static str>,
    counter_value: Option<u64>,
) {
    avm_types::emit_diagnostic_at(
        avm_types::diagnostics::DiagnosticLevel::for_failure(error_code.is_some()),
        DIAG_TARGET,
        function_id,
        || DiagRecord {
            target: DIAG_TARGET,
            function_id,
            run_id: None,
            block_id: None,
            stage_id: None,
            worker_id: None,
            account_address: account_address.map(account_address_bytes),
            message_hash,
            queue_seq: None,
            code_hash: None,
            error_code,
            counter_id,
            counter_value,
        },
    );
}
