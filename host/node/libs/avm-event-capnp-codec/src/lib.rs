#![forbid(unsafe_code)]

//! Canonical Cap'n Proto bytes for AVM events and bounded ring records.

use core::cmp::Ordering;
use std::sync::OnceLock;

use avm_canonical::hash_domain;
use avm_canonical::hash_u64_le;
use avm_canonical::HashDomain;
use avm_config::AvmExecutionConfig;
use avm_config::EventSchemaProfile;
use avm_event_binary_codec::validate_dns_record_intent;
use avm_event_binary_codec::DecodedReadableEvent;
use avm_event_binary_codec::EventBinaryError;
use avm_event_binary_codec::EventIntentView;
use avm_event_binary_codec::EventKind;
use avm_event_binary_codec::EventValueView;
use avm_event_binary_codec::OwnedEventField;
use avm_event_binary_codec::OwnedEventValue;
use avm_types::AccountAddress;
use avm_types::DiagRecord;
use avm_types::MessageHash;
use capnp::message::Builder;
use capnp::message::Reader;
use capnp::message::ReaderOptions;
use capnp::message::SegmentArray;

#[rustfmt::skip]
mod event_log_capnp;

const DIAG_TARGET: &str = "avm.event_capnp_codec";
const BUILD_FUNCTION: &str = "avm-event-capnp-codec.build_capnp_event";
const BUILD_LOG_FUNCTION: &str = "avm-event-capnp-codec.build_event_log";
const BUILD_VERIFIED_LOG_FUNCTION: &str = "avm-event-capnp-codec.build_verified_event_log";
const PARSE_LOG_FUNCTION: &str = "avm-event-capnp-codec.parse_event_log";
const DECODE_RING_FUNCTION: &str = "avm-event-capnp-codec.decode_ring_events";
const ENCODE_RING_FUNCTION: &str = "avm-event-capnp-codec.encode_ring_record";
const VERIFY_FUNCTION: &str = "avm-event-capnp-codec.verify_capnp_event";
const DECODE_EVENT_FUNCTION: &str = "avm-event-capnp-codec.decode_capnp_event";

const ACCOUNT_INIT_EVENT_NAME: &str = "avm.account.init";
const DNS_RECORD_EVENT_NAME: &str = "avm.dns.record";
const ACCOUNT_INIT_FIELD_NAMES: [&str; 7] =
    ["account", "init_data_hash", "owner", "package", "salt", "selected_code", "ui_name"];
const HASH_LEN: usize = 32;
const ACCOUNT_INIT_FIELD_COUNT: usize = ACCOUNT_INIT_FIELD_NAMES.len();
const RING_MAGIC: &[u8; 4] = b"AIER";
const RING_HEADER_LEN: usize = 8;
const RING_EVENT_LEN_SIZE: usize = 4;
const EVENT_LOG_FIXED_WORDS: usize = 2;
const CAPNP_MAX_SEGMENT_WORDS: u32 = 1 << 29;

const EVENT_SCHEMA_HASH: [u8; 32] = [
    0x37, 0x37, 0x12, 0x2b, 0x7e, 0x6b, 0x58, 0xc5, 0x6f, 0x96, 0x22, 0x50, 0x0a, 0xaf, 0x71, 0xc3,
    0xab, 0xe6, 0xb6, 0x43, 0x2e, 0xa7, 0x26, 0xf3, 0x95, 0x8b, 0xfb, 0x4b, 0x94, 0xff, 0xde, 0x98,
];
const EVENT_SCHEMA_BYTES: &[u8] = include_bytes!("../../../../specs/avm-vm/event-log.capnp");
static CHECKED_IN_SCHEMA_HASH: OnceLock<[u8; 32]> = OnceLock::new();
static ACCOUNT_INIT_EVENT_CLASS: OnceLock<u64> = OnceLock::new();

pub type CapnpEventBytes = Vec<u8>;
pub type RingRecordBytes = Vec<u8>;

/// Borrowed structural proof, not proof of event field validity or execution.
#[derive(Clone, Copy, Debug)]
pub struct RingRecordFrame<'a> {
    bytes: &'a [u8],
    first_event: Option<&'a [u8]>,
    event_count: usize,
    largest_event: usize,
}

impl<'a> RingRecordFrame<'a> {
    pub fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    pub fn fits_limits(&self, config: &AvmExecutionConfig) -> bool {
        usize_to_u64(self.bytes.len()) <= config.limits.max_internal_event_ring_bytes_per_account
            && self.event_count <= usize::from(config.limits.max_internal_event_ring_depth)
            && usize_to_u64(self.largest_event) <= config.limits.max_event_log_bytes
            && usize_to_u64(self.largest_event / 8) <= config.limits.max_event_capnp_traversal_words
    }

    /// Reads only the first envelope's key; readable event validation stays separate.
    pub fn identity(
        &self,
        config: &AvmExecutionConfig,
    ) -> Result<Option<(AccountAddress, u64)>, EventCapnpError> {
        const FUNCTION: &str = "avm-event-capnp-codec.identity";
        record_boundary(FUNCTION, None, None);
        let result = (|| {
            if !self.fits_limits(config) {
                return Err(EventCapnpError::EventTooLarge);
            }
            let Some(bytes) = self.first_event else { return Ok(None) };
            let segments = [bytes];
            let reader = Reader::new(SegmentArray::new(&segments), reader_options(config)?);
            let event = reader
                .get_root::<event_log_capnp::avm_event::Reader<'_>>()
                .map_err(map_capnp_error)?;
            if event.get_kind().map_err(|_| EventCapnpError::RingRecordMalformed)?
                != event_log_capnp::EventKind::Internal
            {
                return Err(EventCapnpError::RingRecordMalformed);
            }
            let source = AccountAddress {
                dapp_id: event
                    .get_src_dapp()
                    .map_err(map_capnp_error)?
                    .try_into()
                    .map_err(|_| EventCapnpError::RingRecordMalformed)?,
                account_id: event
                    .get_src_account()
                    .map_err(map_capnp_error)?
                    .try_into()
                    .map_err(|_| EventCapnpError::RingRecordMalformed)?,
            };
            Ok(Some((source, event.get_event_class())))
        })();
        if let Err(error) = result {
            record_error(FUNCTION, error);
        }
        result
    }
}

pub fn parse_ring_record_frame<'a>(
    bytes: &'a [u8],
    config: &AvmExecutionConfig,
) -> Result<RingRecordFrame<'a>, EventCapnpError> {
    const FUNCTION: &str = "avm-event-capnp-codec.parse_ring_record_frame";
    record_boundary(FUNCTION, None, None);
    let result = (|| {
        let (event_count, mut cursor) = RingCursor::new(bytes, config)?;
        let mut frame = RingRecordFrame { bytes, first_event: None, event_count, largest_event: 0 };
        for _ in 0..event_count {
            let event = cursor.next()?;
            if event.len() % 8 != 0 {
                return Err(EventCapnpError::RingRecordMalformed);
            }
            frame.first_event.get_or_insert(event);
            frame.largest_event = frame.largest_event.max(event.len());
        }
        cursor.finish()?;
        if !frame.fits_limits(config) {
            return Err(EventCapnpError::EventTooLarge);
        }
        Ok(frame)
    })();
    if let Err(error) = result {
        record_error(FUNCTION, error);
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventEnvelope {
    pub src: AccountAddress,
    pub tx_hash: MessageHash,
    pub lt: u64,
    pub time: u32,
    pub seq: u32,
    pub kind: EventKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedEventCapnp<'a> {
    pub bytes: &'a [u8],
    pub event_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecodedEventMetadata {
    source: AccountAddress,
    kind: EventKind,
    event_class: u64,
}

/// Why an event log is wrong. A caller reads an error as a verdict on the block,
/// so refused memory is not one: a reservation that fails ends the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventCapnpError {
    CapnpNonCanonical,
    CapnpTraversalLimit,
    SchemaHashMismatch,
    EventTooLarge,
    RingRecordMalformed,
}

/// An immutable log whose events were verified under the retained exact profile.
///
/// ```compile_fail
/// let _ = avm_event_capnp_codec::VerifiedEventLog { bytes: Vec::new() };
/// ```
///
/// ```compile_fail
/// # fn mutate(log: &avm_event_capnp_codec::VerifiedEventLog) {
/// log.as_bytes()[0] = 0;
/// # }
/// ```
#[derive(Debug)]
pub struct VerifiedEventLog {
    bytes: Vec<u8>,
    schema: EventSchemaProfile,
    config: AvmExecutionConfig,
}

impl VerifiedEventLog {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn is_valid_for(&self, schema: &EventSchemaProfile, config: &AvmExecutionConfig) -> bool {
        self.schema == *schema && self.config == *config
    }
}

pub fn build_capnp_event(
    envelope: EventEnvelope,
    intent: &EventIntentView<'_>,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<CapnpEventBytes, EventCapnpError> {
    record_boundary(BUILD_FUNCTION, Some(envelope.src), Some(envelope.tx_hash));
    let result = build_capnp_event_inner(envelope, intent, schema, config);
    if let Err(error) = result {
        record_error(BUILD_FUNCTION, error);
    }
    result
}

pub fn build_event_log(
    events: &[CapnpEventBytes],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<Vec<u8>, EventCapnpError> {
    build_event_log_shared(events, schema, config, None)
}

fn build_event_log_shared(
    events: &[CapnpEventBytes],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
    share: Option<&ShareChecks<'_>>,
) -> Result<Vec<u8>, EventCapnpError> {
    record_boundary(BUILD_LOG_FUNCTION, None, None);
    let result = build_event_log_inner(events, schema, config, share);
    if let Err(error) = result {
        record_error(BUILD_LOG_FUNCTION, error);
    }
    result
}

/// Runs the check of events, each by its index, on the workers of the caller.
pub type ShareChecks<'a> = dyn Fn(&(dyn Fn(usize) + Sync)) + 'a;

pub fn build_verified_event_log(
    events: &[CapnpEventBytes],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<VerifiedEventLog, EventCapnpError> {
    build_verified_event_log_shared(events, schema, config, None)
}

/// [`build_verified_event_log`] whose caller shares the checks among its
/// workers. Each event is checked once, an event that `share` leaves out is
/// checked here, and the first error in log order is returned.
pub fn build_verified_event_log_shared(
    events: &[CapnpEventBytes],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
    share: Option<&ShareChecks<'_>>,
) -> Result<VerifiedEventLog, EventCapnpError> {
    record_boundary(BUILD_VERIFIED_LOG_FUNCTION, None, None);
    let result = build_event_log_shared(events, schema, config, share)
        .map(|bytes| VerifiedEventLog { bytes, schema: schema.clone(), config: config.clone() });
    if let Err(error) = result {
        record_error(BUILD_VERIFIED_LOG_FUNCTION, error);
    }
    result
}

/// Extracts event slices after checking the outer log, not the inner event fields.
pub fn parse_event_log<'a>(
    bytes: &'a [u8],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<Vec<&'a [u8]>, EventCapnpError> {
    record_boundary(PARSE_LOG_FUNCTION, None, None);
    let result = (|| {
        require_schema(schema)?;
        let count = event_log_count(bytes, config)?;
        let mut events = Vec::with_capacity(count);
        visit_event_log(bytes, count, config, |event| events.push(event))?;
        Ok(events)
    })();
    if let Err(error) = result {
        record_error(PARSE_LOG_FUNCTION, error);
    }
    result
}

pub fn verify_capnp_event<'a>(
    bytes: &'a [u8],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<VerifiedEventCapnp<'a>, EventCapnpError> {
    record_boundary(VERIFY_FUNCTION, None, None);
    let result = verify_capnp_event_inner(bytes, schema, config).map(|(verified, _)| verified);
    if let Err(error) = result {
        record_error(VERIFY_FUNCTION, error);
    }
    result
}

/// One verified standalone event: the envelope `src` and `kind` plus the
/// Cap'n-Proto-free readable event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedCapnpEvent {
    pub src: AccountAddress,
    pub kind: EventKind,
    pub event: DecodedReadableEvent,
}

/// Verifies one standalone event exactly as [`verify_capnp_event`] does and
/// returns it decoded, in two passes: canonical verification, then field
/// materialization.
pub fn decode_capnp_event(
    bytes: &[u8],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<DecodedCapnpEvent, EventCapnpError> {
    record_boundary(DECODE_EVENT_FUNCTION, None, None);
    let result = (|| {
        let (_, metadata) = verify_capnp_event_inner(bytes, schema, config)?;
        let event = decode_readable_event(bytes, config)?;
        Ok(DecodedCapnpEvent { src: metadata.source, kind: metadata.kind, event })
    })();
    if let Err(error) = result {
        record_error(DECODE_EVENT_FUNCTION, error);
    }
    result
}

/// The envelope fields a filter reads before it decides to decode an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventOrigin {
    pub src: AccountAddress,
    pub kind: EventKind,
    pub event_class: u64,
}

/// Reads the origin of one standalone event without verifying the event and
/// without materializing its fields. For an event that [`decode_capnp_event`]
/// accepts it returns the `src`, the `kind` and the `event_class` of the
/// decoded event. It is no verification: `None` means only that the origin
/// cannot be read, and the caller decides with [`decode_capnp_event`].
pub fn peek_capnp_event_origin(bytes: &[u8], config: &AvmExecutionConfig) -> Option<EventOrigin> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(8) {
        return None;
    }
    let options = reader_options(config).ok()?;
    let segments = [bytes];
    let reader = Reader::new(SegmentArray::new(&segments), options);
    let event = reader.get_root::<event_log_capnp::avm_event::Reader<'_>>().ok()?;
    let metadata = event_metadata(event).ok()?;
    Some(EventOrigin {
        src: metadata.source,
        kind: metadata.kind,
        event_class: metadata.event_class,
    })
}

pub fn encode_ring_record(
    events: &[CapnpEventBytes],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<RingRecordBytes, EventCapnpError> {
    record_boundary(ENCODE_RING_FUNCTION, None, None);
    let result = encode_ring_record_inner(events, schema, config);
    if let Err(error) = result {
        record_error(ENCODE_RING_FUNCTION, error);
    }
    result
}

pub fn decode_ring_events(
    record: &[u8],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<Vec<DecodedReadableEvent>, EventCapnpError> {
    record_boundary(DECODE_RING_FUNCTION, None, None);
    let result = decode_ring_events_inner(record, schema, config);
    if let Err(error) = result {
        record_error(DECODE_RING_FUNCTION, error);
    }
    result
}

fn decode_ring_events_inner(
    record: &[u8],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<Vec<DecodedReadableEvent>, EventCapnpError> {
    require_schema(schema)?;
    let (event_count, mut cursor) = RingCursor::new(record, config)?;
    let mut expected_identity = None;
    for _ in 0..event_count {
        let event = cursor.next()?;
        let (_, metadata) = verify_capnp_event_inner(event, schema, config)?;
        if metadata.kind != EventKind::InternalEvent {
            return Err(EventCapnpError::RingRecordMalformed);
        }
        let identity = (metadata.source, metadata.event_class);
        if expected_identity.is_some_and(|expected| expected != identity) {
            return Err(EventCapnpError::RingRecordMalformed);
        }
        expected_identity = Some(identity);
    }
    cursor.finish()?;

    // Count, framing, canonicality, schema, and every semantic limit have been
    // checked above. Allocate owned readable values only after that preflight.
    let (_, mut cursor) = RingCursor::new(record, config)?;
    let mut decoded = Vec::with_capacity(event_count);
    for _ in 0..event_count {
        decoded.push(decode_readable_event(cursor.next()?, config)?);
    }
    cursor.finish()?;
    Ok(decoded)
}

fn encode_ring_record_inner(
    events: &[CapnpEventBytes],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<RingRecordBytes, EventCapnpError> {
    require_schema(schema)?;
    if events.len() > usize::from(config.limits.max_internal_event_ring_depth)
        || u8::try_from(events.len()).is_err()
    {
        return Err(EventCapnpError::RingRecordMalformed);
    }

    // AIER stores each event length as little-endian u32. This representability
    // gate precedes aggregate sizing, verification, reserve, and allocation.
    for event in events {
        ring_event_len_u32(event.len())?;
    }

    let record_len = events.iter().try_fold(RING_HEADER_LEN, |total, event| {
        total
            .checked_add(RING_EVENT_LEN_SIZE)
            .and_then(|size| size.checked_add(event.len()))
            .ok_or(EventCapnpError::EventTooLarge)
    })?;
    if usize_to_u64(record_len) > config.limits.max_internal_event_ring_bytes_per_account {
        return Err(EventCapnpError::EventTooLarge);
    }

    let mut expected_identity = None;
    for event in events {
        let (_, metadata) = verify_capnp_event_inner(event, schema, config)?;
        if metadata.kind != EventKind::InternalEvent {
            return Err(EventCapnpError::RingRecordMalformed);
        }
        let identity = (metadata.source, metadata.event_class);
        if expected_identity.is_some_and(|expected| expected != identity) {
            return Err(EventCapnpError::RingRecordMalformed);
        }
        expected_identity = Some(identity);
    }

    let mut record = Vec::with_capacity(record_len);
    record.extend_from_slice(RING_MAGIC);
    record.push(u8::try_from(events.len()).map_err(|_| EventCapnpError::RingRecordMalformed)?);
    record.extend_from_slice(&[0; 3]);
    for event in events {
        record.extend_from_slice(&ring_event_len_u32(event.len())?.to_le_bytes());
        record.extend_from_slice(event);
    }
    if record.len() != record_len {
        return Err(EventCapnpError::RingRecordMalformed);
    }
    Ok(record)
}

fn build_capnp_event_inner(
    envelope: EventEnvelope,
    intent: &EventIntentView<'_>,
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<CapnpEventBytes, EventCapnpError> {
    require_schema(schema)?;
    validate_event_input(envelope, intent, config)?;

    let mut message = Builder::new_default();
    {
        let mut event = message.init_root::<event_log_capnp::avm_event::Builder<'_>>();
        event.set_src_dapp(&envelope.src.dapp_id);
        event.set_src_account(&envelope.src.account_id);
        event.set_tx_hash(&envelope.tx_hash);
        event.set_lt(envelope.lt);
        event.set_time(envelope.time);
        event.set_seq(envelope.seq);
        event.set_kind(capnp_kind(envelope.kind));
        event.set_event_class(intent.event_class);
        event.set_event_name(intent.event_name);
        let mut topics = event.reborrow().init_topics(
            u32::try_from(intent.topics.len()).map_err(|_| EventCapnpError::EventTooLarge)?,
        );
        for (index, topic) in intent.topics.iter().enumerate() {
            topics.set(u32::try_from(index).map_err(|_| EventCapnpError::EventTooLarge)?, topic);
        }

        let mut fields = event.reborrow().init_fields(
            u32::try_from(intent.parsed_fields.len())
                .map_err(|_| EventCapnpError::EventTooLarge)?,
        );
        for (index, field) in intent.parsed_fields.iter().enumerate() {
            let mut output = fields
                .reborrow()
                .get(u32::try_from(index).map_err(|_| EventCapnpError::EventTooLarge)?);
            output.set_name(field.name);
            let mut value = output.reborrow().init_value();
            match field.value {
                EventValueView::Null => value.set_null_value(()),
                EventValueView::Bool(inner) => value.set_bool_value(inner),
                EventValueView::U64(inner) => value.set_u64_value(inner),
                EventValueView::I64(inner) => value.set_i64_value(inner),
                EventValueView::U128(inner) => {
                    let mut output = value.reborrow().init_u128_value();
                    output.set_lo(inner as u64);
                    output.set_hi((inner >> 64) as u64);
                }
                EventValueView::I128(inner) => {
                    let mut output = value.reborrow().init_i128_value();
                    output.set_lo(inner as u64);
                    output.set_hi((inner >> 64) as i64);
                }
                EventValueView::Text(inner) => value.set_text_value(inner),
                EventValueView::Data(data) => value.set_data_value(data),
                EventValueView::Address(address) => {
                    let mut output_address = value.reborrow().init_address();
                    output_address.set_dapp_id(&address.dapp_id);
                    output_address.set_account_id(&address.account_id);
                }
            }
        }
    }

    let words = message.into_reader().canonicalize().map_err(map_capnp_error)?;
    let bytes = capnp::Word::words_to_bytes(&words).to_vec();
    verify_capnp_event_inner(&bytes, schema, config)?;
    Ok(bytes)
}

fn build_event_log_inner(
    events: &[CapnpEventBytes],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
    share: Option<&ShareChecks<'_>>,
) -> Result<Vec<u8>, EventCapnpError> {
    require_schema(schema)?;
    // The log has no byte or event cap of its own: the block is bounded by
    // time only, and the log's list limit derives from its own length
    // (event-log.md "Format").
    let input_bytes = events.iter().try_fold(0usize, |total, event| {
        total.checked_add(event.len()).ok_or(EventCapnpError::EventTooLarge)
    })?;

    // Preserve verification/error precedence before allocating the aggregate.
    let verify = |event: &CapnpEventBytes| {
        verify_capnp_event(event, schema, config)?;
        if event.len() >= CAPNP_MAX_SEGMENT_WORDS as usize {
            return Err(EventCapnpError::EventTooLarge);
        }
        require_list_limit(event.len(), config)
    };
    if let Some(share) = share {
        let verdicts: Vec<OnceLock<_>> = events.iter().map(|_| OnceLock::new()).collect();
        let check = |index: usize| *verdicts[index].get_or_init(|| verify(&events[index]));
        share(&|index| {
            let _ = check(index);
        });
        (0..events.len()).try_for_each(check)?;
    } else {
        events.iter().try_for_each(verify)?;
    }
    let directory_bytes = events.len().checked_mul(8).ok_or(EventCapnpError::EventTooLarge)?;
    let payload_start = directory_bytes
        .checked_add(EVENT_LOG_FIXED_WORDS * 8)
        .ok_or(EventCapnpError::EventTooLarge)?;
    let output_bytes =
        payload_start.checked_add(input_bytes).ok_or(EventCapnpError::EventTooLarge)?;
    validate_event_log_size(output_bytes, events.len(), config)?;
    bounded_segment_words(output_bytes / 8)?;

    let mut bytes = Vec::with_capacity(output_bytes);
    bytes.extend_from_slice(&(1u64 << 48).to_le_bytes());
    bytes.extend_from_slice(&(1 | (6u64 << 32) | (usize_to_u64(events.len()) << 35)).to_le_bytes());
    bytes.resize(payload_start, 0);
    for (index, event) in events.iter().enumerate() {
        let pointer_index = EVENT_LOG_FIXED_WORDS + index;
        let offset = bytes.len() / 8 - pointer_index - 1;
        let pointer =
            1 | (usize_to_u64(offset) << 2) | (2u64 << 32) | (usize_to_u64(event.len()) << 35);
        bytes[pointer_index * 8..(pointer_index + 1) * 8].copy_from_slice(&pointer.to_le_bytes());
        bytes.extend_from_slice(event);
    }
    verify_event_log_output(&bytes, events.len(), config)?;
    Ok(bytes)
}

fn verify_event_log_output(
    bytes: &[u8],
    expected_count: usize,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    let count = event_log_count(bytes, config)?;
    if count != expected_count {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    visit_event_log(bytes, count, config, |_| {})
}

fn validate_event_log_size(
    byte_len: usize,
    count: usize,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    // The outer log's own length bounds it: its traversal at byte_len / 8
    // words, and its event list at byte_len / 16 elements, a directory word
    // and at least one payload word per event (event-log.md "Format").
    if count >= CAPNP_MAX_SEGMENT_WORDS as usize {
        return Err(EventCapnpError::EventTooLarge);
    }
    if count > byte_len / 16
        || config.limits.max_event_capnp_pointer_depth < if count == 0 { 2 } else { 3 }
    {
        return Err(EventCapnpError::CapnpTraversalLimit);
    }
    Ok(())
}

fn event_log_count(bytes: &[u8], config: &AvmExecutionConfig) -> Result<usize, EventCapnpError> {
    if bytes.len() < EVENT_LOG_FIXED_WORDS * 8 || !bytes.len().is_multiple_of(8) {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    let list = word_at(bytes, 1)?;
    if word_at(bytes, 0)? != 1u64 << 48 || list & 0xffff_ffff != 1 || (list >> 32) & 7 != 6 {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    let count = usize::try_from(list >> 35).map_err(|_| EventCapnpError::CapnpNonCanonical)?;
    validate_event_log_size(bytes.len(), count, config)?;
    let directory_end = count
        .checked_add(EVENT_LOG_FIXED_WORDS)
        .and_then(|words| words.checked_mul(8))
        .ok_or(EventCapnpError::CapnpNonCanonical)?;
    if directory_end > bytes.len() {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    Ok(count)
}

fn visit_event_log<'a>(
    bytes: &'a [u8],
    count: usize,
    config: &AvmExecutionConfig,
    mut visit: impl FnMut(&'a [u8]),
) -> Result<(), EventCapnpError> {
    let mut cursor = (EVENT_LOG_FIXED_WORDS + count) * 8;
    for index in EVENT_LOG_FIXED_WORDS..EVENT_LOG_FIXED_WORDS + count {
        let pointer = word_at(bytes, index)?;
        if pointer & 3 != 1
            || (pointer >> 32) & 7 != 2
            || pointer_target(index, pointer)? != cursor / 8
        {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
        let len = usize::try_from(pointer >> 35).map_err(|_| EventCapnpError::CapnpNonCanonical)?;
        if len == 0 || len % 8 != 0 {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
        require_list_limit(len, config)?;
        let end = cursor.checked_add(len).ok_or(EventCapnpError::CapnpNonCanonical)?;
        let event = bytes.get(cursor..end).ok_or(EventCapnpError::CapnpNonCanonical)?;
        visit(event);
        cursor = end;
    }
    if cursor != bytes.len() {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    Ok(())
}

fn verify_capnp_event_inner<'a>(
    bytes: &'a [u8],
    schema: &EventSchemaProfile,
    config: &AvmExecutionConfig,
) -> Result<(VerifiedEventCapnp<'a>, DecodedEventMetadata), EventCapnpError> {
    require_schema(schema)?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(8) {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    if usize_to_u64(bytes.len()) > config.limits.max_event_log_bytes {
        return Err(EventCapnpError::EventTooLarge);
    }

    let options = reader_options(config)?;
    let word_count = bytes.len() / 8;
    if usize_to_u64(word_count) > config.limits.max_event_capnp_traversal_words {
        return Err(EventCapnpError::CapnpTraversalLimit);
    }

    let canonical_segments = [bytes];
    let canonical_reader = Reader::new(SegmentArray::new(&canonical_segments), options);
    if !canonical_reader.is_canonical().map_err(map_capnp_error)? {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    validate_known_capnp_shape(bytes)?;

    let semantic_segments = [bytes];
    let semantic_reader = Reader::new(SegmentArray::new(&semantic_segments), options);
    let event = semantic_reader
        .get_root::<event_log_capnp::avm_event::Reader<'_>>()
        .map_err(map_capnp_error)?;
    validate_decoded_event(event, config)?;
    Ok((VerifiedEventCapnp { bytes, event_count: 1 }, event_metadata(event)?))
}

fn event_metadata(
    event: event_log_capnp::avm_event::Reader<'_>,
) -> Result<DecodedEventMetadata, EventCapnpError> {
    let source = AccountAddress {
        dapp_id: event
            .get_src_dapp()
            .map_err(map_capnp_error)?
            .try_into()
            .map_err(|_| EventCapnpError::CapnpNonCanonical)?,
        account_id: event
            .get_src_account()
            .map_err(map_capnp_error)?
            .try_into()
            .map_err(|_| EventCapnpError::CapnpNonCanonical)?,
    };
    let kind = match event.get_kind().map_err(|_| EventCapnpError::CapnpNonCanonical)? {
        event_log_capnp::EventKind::External => EventKind::ExternalEvent,
        event_log_capnp::EventKind::Internal => EventKind::InternalEvent,
    };
    Ok(DecodedEventMetadata { source, kind, event_class: event.get_event_class() })
}

fn validate_event_input(
    envelope: EventEnvelope,
    intent: &EventIntentView<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    if envelope.kind != intent.kind {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    validate_event_name(intent.event_name)?;
    if intent.event_name == ACCOUNT_INIT_EVENT_NAME {
        return validate_account_init(envelope, intent, config);
    }
    if intent.event_name == DNS_RECORD_EVENT_NAME {
        validate_dns_record_intent(intent, config).map_err(map_binary_error)?;
    }

    require_text_limits(
        intent.event_name.len(),
        usize::from(config.limits.max_event_name_bytes),
        config,
    )?;
    require_list_limit(intent.topics.len(), config)?;
    if intent.topics.len() > usize::from(config.limits.max_event_topics) {
        return Err(EventCapnpError::EventTooLarge);
    }
    require_list_limit(intent.parsed_fields.len(), config)?;
    if intent.parsed_fields.len() > usize::from(config.limits.max_event_fields) {
        return Err(EventCapnpError::EventTooLarge);
    }

    let mut payload_bytes = intent.event_name.len();
    for topic in &intent.topics {
        require_data_limits(topic.len(), config)?;
        if topic.len() > usize::from(config.limits.max_event_topic_bytes) {
            return Err(EventCapnpError::EventTooLarge);
        }
        payload_bytes = checked_payload_add(payload_bytes, topic.len())?;
    }

    let mut previous_name = None;
    for field in &intent.parsed_fields {
        if previous_name
            .is_some_and(|previous: &[u8]| previous.cmp(field.name.as_bytes()) != Ordering::Less)
        {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
        require_text_limits(
            field.name.len(),
            usize::from(config.limits.max_event_field_name_bytes),
            config,
        )?;
        payload_bytes = checked_payload_add(payload_bytes, field.name.len())?;
        payload_bytes =
            checked_payload_add(payload_bytes, validate_input_value(field.value, config)?)?;
        previous_name = Some(field.name.as_bytes());
    }
    if usize_to_u64(payload_bytes) > u64::from(config.limits.max_event_value_bytes) {
        return Err(EventCapnpError::EventTooLarge);
    }
    Ok(())
}

fn validate_input_value(
    value: EventValueView<'_>,
    config: &AvmExecutionConfig,
) -> Result<usize, EventCapnpError> {
    let len = match value {
        EventValueView::Null => 0,
        EventValueView::Bool(_) => 1,
        EventValueView::U64(_) | EventValueView::I64(_) => 8,
        EventValueView::U128(_) | EventValueView::I128(_) => 16,
        EventValueView::Text(text) => {
            require_text_limits(
                text.len(),
                usize::try_from(config.limits.max_event_value_bytes).unwrap_or(usize::MAX),
                config,
            )?;
            text.len()
        }
        EventValueView::Data(data) => {
            require_data_limits(data.len(), config)?;
            data.len()
        }
        EventValueView::Address(address) => {
            require_list_limit(address.dapp_id.len(), config)?;
            require_list_limit(address.account_id.len(), config)?;
            64
        }
    };
    require_value_limit(len, config)?;
    Ok(len)
}

fn checked_payload_add(current: usize, additional: usize) -> Result<usize, EventCapnpError> {
    current.checked_add(additional).ok_or(EventCapnpError::EventTooLarge)
}

fn validate_account_init(
    envelope: EventEnvelope,
    intent: &EventIntentView<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    if intent.input_index != 0
        || intent.event_name != ACCOUNT_INIT_EVENT_NAME
        || intent.event_class != account_init_event_class()
        || intent.kind != EventKind::ExternalEvent
        || envelope.kind != EventKind::ExternalEvent
        || envelope.kind != intent.kind
        || envelope.seq != 0
        || !intent.topics.is_empty()
        || intent.parsed_fields.len() < ACCOUNT_INIT_FIELD_COUNT
    {
        return Err(EventCapnpError::CapnpNonCanonical);
    }

    require_text_limits(
        intent.event_name.len(),
        usize::from(config.limits.max_event_name_bytes),
        config,
    )?;
    require_list_limit(intent.topics.len(), config)?;
    require_list_limit(intent.parsed_fields.len(), config)?;
    if intent.parsed_fields.len() > usize::from(config.limits.max_event_fields) {
        return Err(EventCapnpError::EventTooLarge);
    }

    let mut mandatory_fields_seen = [false; ACCOUNT_INIT_FIELD_COUNT];
    let mut previous_name: Option<&[u8]> = None;
    let mut payload_bytes = intent.event_name.len();
    for field in &intent.parsed_fields {
        let name = field.name.as_bytes();
        if previous_name.is_some_and(|previous| previous >= name) {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
        require_text_limits(
            name.len(),
            usize::from(config.limits.max_event_field_name_bytes),
            config,
        )?;
        let value_len = if let Some(index) = account_init_field_index(field.name) {
            if mandatory_fields_seen[index] {
                return Err(EventCapnpError::CapnpNonCanonical);
            }
            mandatory_fields_seen[index] = true;
            validate_init_value(index, field.value, envelope.src, config)?
        } else {
            validate_input_value(field.value, config)?
        };
        payload_bytes = payload_bytes
            .checked_add(name.len())
            .and_then(|size| size.checked_add(value_len))
            .ok_or(EventCapnpError::EventTooLarge)?;
        previous_name = Some(name);
    }
    if mandatory_fields_seen.iter().any(|seen| !seen) {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    if usize_to_u64(payload_bytes) > u64::from(config.limits.max_event_value_bytes) {
        return Err(EventCapnpError::EventTooLarge);
    }
    Ok(())
}

fn account_init_field_index(name: &str) -> Option<usize> {
    ACCOUNT_INIT_FIELD_NAMES
        .binary_search_by(|candidate| candidate.as_bytes().cmp(name.as_bytes()))
        .ok()
}

fn validate_init_value(
    index: usize,
    value: EventValueView<'_>,
    source: AccountAddress,
    config: &AvmExecutionConfig,
) -> Result<usize, EventCapnpError> {
    match (index, value) {
        (0, EventValueView::Address(address)) if address == source => {
            require_list_limit(address.dapp_id.len(), config)?;
            require_list_limit(address.account_id.len(), config)?;
            require_value_limit(64, config)?;
            Ok(64)
        }
        (1 | 2 | 3 | 5, EventValueView::Data(data)) if data.len() == HASH_LEN => {
            require_data_limits(data.len(), config)?;
            Ok(data.len())
        }
        (4, EventValueView::Data(data)) => {
            require_data_limits(data.len(), config)?;
            Ok(data.len())
        }
        (6, EventValueView::Data(data)) => {
            require_data_limits(data.len(), config)?;
            if data.len() > usize::from(config.limits.max_ui_name_bytes) {
                return Err(EventCapnpError::EventTooLarge);
            }
            Ok(data.len())
        }
        _ => Err(EventCapnpError::CapnpNonCanonical),
    }
}

fn validate_decoded_event(
    event: event_log_capnp::avm_event::Reader<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    let src_dapp = event.get_src_dapp().map_err(map_capnp_error)?;
    let src_account = event.get_src_account().map_err(map_capnp_error)?;
    let tx_hash = event.get_tx_hash().map_err(map_capnp_error)?;
    require_fixed_data(src_dapp, HASH_LEN, config)?;
    require_fixed_data(src_account, HASH_LEN, config)?;
    require_fixed_data(tx_hash, HASH_LEN, config)?;
    event.get_kind().map_err(|_| EventCapnpError::CapnpNonCanonical)?;

    let event_name = event
        .get_event_name()
        .map_err(map_capnp_error)?
        .to_str()
        .map_err(|_| EventCapnpError::CapnpNonCanonical)?;
    require_text_limits(event_name.len(), usize::from(config.limits.max_event_name_bytes), config)?;
    validate_event_name(event_name)?;

    let topics = event.get_topics().map_err(map_capnp_error)?;
    let topic_count =
        usize::try_from(topics.len()).map_err(|_| EventCapnpError::CapnpTraversalLimit)?;
    require_list_limit(topic_count, config)?;
    if topic_count > usize::from(config.limits.max_event_topics) {
        return Err(EventCapnpError::EventTooLarge);
    }

    let fields = event.get_fields().map_err(map_capnp_error)?;
    let field_count =
        usize::try_from(fields.len()).map_err(|_| EventCapnpError::CapnpTraversalLimit)?;
    require_list_limit(field_count, config)?;
    if field_count > usize::from(config.limits.max_event_fields) {
        return Err(EventCapnpError::EventTooLarge);
    }

    let mut payload_bytes = event_name.len();
    for topic in topics.iter() {
        let topic = topic.map_err(map_capnp_error)?;
        require_data_limits(topic.len(), config)?;
        if topic.len() > usize::from(config.limits.max_event_topic_bytes) {
            return Err(EventCapnpError::EventTooLarge);
        }
        payload_bytes = checked_payload_add(payload_bytes, topic.len())?;
    }

    let mut previous_name = None;
    for index in 0..field_count {
        let field = fields
            .try_get(u32::try_from(index).map_err(|_| EventCapnpError::CapnpTraversalLimit)?)
            .ok_or(EventCapnpError::CapnpNonCanonical)?;
        let name = field
            .get_name()
            .map_err(map_capnp_error)?
            .to_str()
            .map_err(|_| EventCapnpError::CapnpNonCanonical)?;
        if previous_name
            .is_some_and(|previous: &[u8]| previous.cmp(name.as_bytes()) != Ordering::Less)
        {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
        require_text_limits(
            name.len(),
            usize::from(config.limits.max_event_field_name_bytes),
            config,
        )?;
        payload_bytes = checked_payload_add(payload_bytes, name.len())?;
        payload_bytes = checked_payload_add(
            payload_bytes,
            validate_decoded_value(field.get_value().map_err(map_capnp_error)?, config)?,
        )?;
        previous_name = Some(name.as_bytes());
    }
    if usize_to_u64(payload_bytes) > u64::from(config.limits.max_event_value_bytes) {
        return Err(EventCapnpError::EventTooLarge);
    }
    if event_name == ACCOUNT_INIT_EVENT_NAME {
        validate_decoded_account_init(event, config)?;
    } else if event_name == DNS_RECORD_EVENT_NAME {
        validate_decoded_dns_record(event, config)?;
    }
    Ok(())
}

fn validate_event_name(name: &str) -> Result<(), EventCapnpError> {
    if matches!(name, ACCOUNT_INIT_EVENT_NAME | DNS_RECORD_EVENT_NAME) {
        return Ok(());
    }
    if name.starts_with("avm.") || !name.contains('.') {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    for segment in name.split('.') {
        let mut bytes = segment.bytes();
        if !bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
            || !bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
    }
    Ok(())
}

fn validate_decoded_dns_record(
    event: event_log_capnp::avm_event::Reader<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    if event.get_kind().map_err(|_| EventCapnpError::CapnpNonCanonical)?
        != event_log_capnp::EventKind::Internal
    {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    let fields = event.get_fields().map_err(map_capnp_error)?;
    let field_count =
        usize::try_from(fields.len()).map_err(|_| EventCapnpError::CapnpTraversalLimit)?;
    if !matches!(field_count, 2 | 3) {
        return Err(EventCapnpError::CapnpNonCanonical);
    }

    let active_field = fields.try_get(0).ok_or(EventCapnpError::CapnpNonCanonical)?;
    if active_field
        .get_name()
        .map_err(map_capnp_error)?
        .to_str()
        .map_err(|_| EventCapnpError::CapnpNonCanonical)?
        != "active"
    {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    let active = match active_field
        .get_value()
        .map_err(map_capnp_error)?
        .which()
        .map_err(|_| EventCapnpError::CapnpNonCanonical)?
    {
        event_log_capnp::event_value::BoolValue(active) => active,
        _ => return Err(EventCapnpError::CapnpNonCanonical),
    };

    let key_field = fields.try_get(1).ok_or(EventCapnpError::CapnpNonCanonical)?;
    if key_field
        .get_name()
        .map_err(map_capnp_error)?
        .to_str()
        .map_err(|_| EventCapnpError::CapnpNonCanonical)?
        != "key"
    {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    let key = match key_field
        .get_value()
        .map_err(map_capnp_error)?
        .which()
        .map_err(|_| EventCapnpError::CapnpNonCanonical)?
    {
        event_log_capnp::event_value::DataValue(key) => key.map_err(map_capnp_error)?,
        _ => return Err(EventCapnpError::CapnpNonCanonical),
    };
    if key.is_empty() {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    if key.len() > usize::from(config.limits.max_dns_record_key_bytes) {
        return Err(EventCapnpError::EventTooLarge);
    }

    if active != (field_count == 3) {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    if active {
        let target_field = fields.try_get(2).ok_or(EventCapnpError::CapnpNonCanonical)?;
        if target_field
            .get_name()
            .map_err(map_capnp_error)?
            .to_str()
            .map_err(|_| EventCapnpError::CapnpNonCanonical)?
            != "target"
        {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
        match target_field
            .get_value()
            .map_err(map_capnp_error)?
            .which()
            .map_err(|_| EventCapnpError::CapnpNonCanonical)?
        {
            event_log_capnp::event_value::Address(target) => {
                target.map_err(map_capnp_error)?;
            }
            _ => return Err(EventCapnpError::CapnpNonCanonical),
        }
    }

    let hash = hash_domain(HashDomain::DnsRecord, key);
    let expected_class =
        u64::from_le_bytes(hash[..8].try_into().map_err(|_| EventCapnpError::CapnpNonCanonical)?);
    if event.get_event_class() != expected_class {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    Ok(())
}

fn decode_readable_event(
    bytes: &[u8],
    config: &AvmExecutionConfig,
) -> Result<DecodedReadableEvent, EventCapnpError> {
    let segments = [bytes];
    let reader = Reader::new(SegmentArray::new(&segments), reader_options(config)?);
    let event =
        reader.get_root::<event_log_capnp::avm_event::Reader<'_>>().map_err(map_capnp_error)?;
    let tx_hash = event
        .get_tx_hash()
        .map_err(map_capnp_error)?
        .try_into()
        .map_err(|_| EventCapnpError::CapnpNonCanonical)?;
    let event_name = event
        .get_event_name()
        .map_err(map_capnp_error)?
        .to_str()
        .map_err(|_| EventCapnpError::CapnpNonCanonical)?
        .to_owned();

    let topic_readers = event.get_topics().map_err(map_capnp_error)?;
    let topic_count =
        usize::try_from(topic_readers.len()).map_err(|_| EventCapnpError::CapnpTraversalLimit)?;
    let mut topics = Vec::with_capacity(topic_count);
    for topic in topic_readers.iter() {
        topics.push(topic.map_err(map_capnp_error)?.to_vec());
    }

    let field_readers = event.get_fields().map_err(map_capnp_error)?;
    let field_count =
        usize::try_from(field_readers.len()).map_err(|_| EventCapnpError::CapnpTraversalLimit)?;
    let mut fields = Vec::with_capacity(field_count);
    for field in field_readers.iter() {
        fields.push(OwnedEventField {
            name: field
                .get_name()
                .map_err(map_capnp_error)?
                .to_str()
                .map_err(|_| EventCapnpError::CapnpNonCanonical)?
                .to_owned(),
            value: decode_owned_value(field.get_value().map_err(map_capnp_error)?)?,
        });
    }

    Ok(DecodedReadableEvent {
        tx_hash,
        lt: event.get_lt(),
        time: event.get_time(),
        seq: event.get_seq(),
        event_name,
        event_class: event.get_event_class(),
        topics,
        fields,
    })
}

fn decode_owned_value(
    value: event_log_capnp::event_value::Reader<'_>,
) -> Result<OwnedEventValue, EventCapnpError> {
    match value.which().map_err(|_| EventCapnpError::CapnpNonCanonical)? {
        event_log_capnp::event_value::NullValue(()) => Ok(OwnedEventValue::Null),
        event_log_capnp::event_value::BoolValue(value) => Ok(OwnedEventValue::Bool(value)),
        event_log_capnp::event_value::U64Value(value) => Ok(OwnedEventValue::U64(value)),
        event_log_capnp::event_value::I64Value(value) => Ok(OwnedEventValue::I64(value)),
        event_log_capnp::event_value::U128Value(value) => {
            let value = value.map_err(map_capnp_error)?;
            Ok(OwnedEventValue::U128(
                (u128::from(value.get_hi()) << 64) | u128::from(value.get_lo()),
            ))
        }
        event_log_capnp::event_value::I128Value(value) => {
            let value = value.map_err(map_capnp_error)?;
            Ok(OwnedEventValue::I128(
                (i128::from(value.get_hi()) << 64) | i128::from(value.get_lo()),
            ))
        }
        event_log_capnp::event_value::TextValue(value) => Ok(OwnedEventValue::Text(
            value
                .map_err(map_capnp_error)?
                .to_str()
                .map_err(|_| EventCapnpError::CapnpNonCanonical)?
                .to_owned(),
        )),
        event_log_capnp::event_value::DataValue(value) => {
            Ok(OwnedEventValue::Data(value.map_err(map_capnp_error)?.to_vec()))
        }
        event_log_capnp::event_value::Address(value) => {
            let value = value.map_err(map_capnp_error)?;
            Ok(OwnedEventValue::Address(AccountAddress {
                dapp_id: value
                    .get_dapp_id()
                    .map_err(map_capnp_error)?
                    .try_into()
                    .map_err(|_| EventCapnpError::CapnpNonCanonical)?,
                account_id: value
                    .get_account_id()
                    .map_err(map_capnp_error)?
                    .try_into()
                    .map_err(|_| EventCapnpError::CapnpNonCanonical)?,
            }))
        }
    }
}

fn validate_decoded_value(
    value: event_log_capnp::event_value::Reader<'_>,
    config: &AvmExecutionConfig,
) -> Result<usize, EventCapnpError> {
    let len = match value.which().map_err(|_| EventCapnpError::CapnpNonCanonical)? {
        event_log_capnp::event_value::NullValue(()) => 0,
        event_log_capnp::event_value::BoolValue(_) => 1,
        event_log_capnp::event_value::U64Value(_) | event_log_capnp::event_value::I64Value(_) => 8,
        event_log_capnp::event_value::U128Value(value) => {
            value.map_err(map_capnp_error)?;
            16
        }
        event_log_capnp::event_value::I128Value(value) => {
            value.map_err(map_capnp_error)?;
            16
        }
        event_log_capnp::event_value::TextValue(value) => {
            let value = value
                .map_err(map_capnp_error)?
                .to_str()
                .map_err(|_| EventCapnpError::CapnpNonCanonical)?;
            require_text_limits(
                value.len(),
                usize::try_from(config.limits.max_event_value_bytes).unwrap_or(usize::MAX),
                config,
            )?;
            value.len()
        }
        event_log_capnp::event_value::DataValue(value) => {
            let value = value.map_err(map_capnp_error)?;
            require_data_limits(value.len(), config)?;
            value.len()
        }
        event_log_capnp::event_value::Address(value) => {
            let value = value.map_err(map_capnp_error)?;
            require_fixed_data(value.get_dapp_id().map_err(map_capnp_error)?, HASH_LEN, config)?;
            require_fixed_data(value.get_account_id().map_err(map_capnp_error)?, HASH_LEN, config)?;
            64
        }
    };
    require_value_limit(len, config)?;
    Ok(len)
}

fn validate_decoded_account_init(
    event: event_log_capnp::avm_event::Reader<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    let src_dapp = event.get_src_dapp().map_err(map_capnp_error)?;
    let src_account = event.get_src_account().map_err(map_capnp_error)?;
    let tx_hash = event.get_tx_hash().map_err(map_capnp_error)?;
    require_fixed_data(src_dapp, HASH_LEN, config)?;
    require_fixed_data(src_account, HASH_LEN, config)?;
    require_fixed_data(tx_hash, HASH_LEN, config)?;

    if event.get_kind().map_err(|_| EventCapnpError::CapnpNonCanonical)?
        != event_log_capnp::EventKind::External
        || event.get_seq() != 0
        || event.get_event_class() != account_init_event_class()
    {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    let event_name = event
        .get_event_name()
        .map_err(map_capnp_error)?
        .to_str()
        .map_err(|_| EventCapnpError::CapnpNonCanonical)?;
    if event_name != ACCOUNT_INIT_EVENT_NAME {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    require_text_limits(event_name.len(), usize::from(config.limits.max_event_name_bytes), config)?;

    let topics = event.get_topics().map_err(map_capnp_error)?;
    require_list_limit(
        usize::try_from(topics.len()).map_err(|_| EventCapnpError::CapnpTraversalLimit)?,
        config,
    )?;
    if !topics.is_empty() {
        return Err(EventCapnpError::CapnpNonCanonical);
    }

    let fields = event.get_fields().map_err(map_capnp_error)?;
    let field_count =
        usize::try_from(fields.len()).map_err(|_| EventCapnpError::CapnpTraversalLimit)?;
    require_list_limit(field_count, config)?;
    if field_count < ACCOUNT_INIT_FIELD_COUNT {
        return Err(EventCapnpError::CapnpNonCanonical);
    }

    let mut mandatory_fields_seen = [false; ACCOUNT_INIT_FIELD_COUNT];
    for index in 0..field_count {
        let field = fields
            .try_get(u32::try_from(index).map_err(|_| EventCapnpError::CapnpTraversalLimit)?)
            .ok_or(EventCapnpError::CapnpNonCanonical)?;
        let name = field
            .get_name()
            .map_err(map_capnp_error)?
            .to_str()
            .map_err(|_| EventCapnpError::CapnpNonCanonical)?;
        require_text_limits(
            name.len(),
            usize::from(config.limits.max_event_field_name_bytes),
            config,
        )?;
        if let Some(mandatory_index) = account_init_field_index(name) {
            if mandatory_fields_seen[mandatory_index] {
                return Err(EventCapnpError::CapnpNonCanonical);
            }
            mandatory_fields_seen[mandatory_index] = true;
            validate_decoded_init_value(
                mandatory_index,
                field.get_value().map_err(map_capnp_error)?,
                src_dapp,
                src_account,
                config,
            )?;
        }
    }
    if mandatory_fields_seen.iter().any(|seen| !seen) {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    Ok(())
}

fn validate_decoded_init_value(
    index: usize,
    value: event_log_capnp::event_value::Reader<'_>,
    src_dapp: &[u8],
    src_account: &[u8],
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    match (index, value.which().map_err(|_| EventCapnpError::CapnpNonCanonical)?) {
        (0, event_log_capnp::event_value::Address(address)) => {
            let address = address.map_err(map_capnp_error)?;
            let dapp_id = address.get_dapp_id().map_err(map_capnp_error)?;
            let account_id = address.get_account_id().map_err(map_capnp_error)?;
            require_fixed_data(dapp_id, HASH_LEN, config)?;
            require_fixed_data(account_id, HASH_LEN, config)?;
            if dapp_id != src_dapp || account_id != src_account {
                return Err(EventCapnpError::CapnpNonCanonical);
            }
            require_value_limit(64, config)
        }
        (1 | 2 | 3 | 5, event_log_capnp::event_value::DataValue(data)) => {
            let data = data.map_err(map_capnp_error)?;
            require_fixed_data(data, HASH_LEN, config)?;
            require_value_limit(data.len(), config)
        }
        (4, event_log_capnp::event_value::DataValue(data)) => {
            let data = data.map_err(map_capnp_error)?;
            require_data_limits(data.len(), config)
        }
        (6, event_log_capnp::event_value::DataValue(data)) => {
            let data = data.map_err(map_capnp_error)?;
            require_data_limits(data.len(), config)?;
            if data.len() > usize::from(config.limits.max_ui_name_bytes) {
                return Err(EventCapnpError::EventTooLarge);
            }
            Ok(())
        }
        _ => Err(EventCapnpError::CapnpNonCanonical),
    }
}

// Cap'n Proto canonicality is schema-independent and intentionally preserves
// fields unknown to an older reader. Base AVM instead pins one strict schema,
// so the exact known struct sizes and unused data bits are checked after the
// runtime has proved that the object graph itself is canonical.
fn validate_known_capnp_shape(bytes: &[u8]) -> Result<(), EventCapnpError> {
    let root = struct_pointer(bytes, 0)?;
    if root.data_words > 4 || root.pointer_count > 6 {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    if root.data_words >= 3 && word_at(bytes, root.target + 2)? & !u64::from(u16::MAX) != 0 {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    // `topics` is a `List(Data)`. The reader takes a list of structs that begin with a
    // pointer as well, so the element size is checked here; 6 stands for pointers.
    if let Some((_, topics_word)) = struct_pointer_slot(bytes, root, 4)? {
        if topics_word != 0 && (topics_word & 3 != 1 || (topics_word >> 32) & 7 != 6) {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
    }
    let Some((fields_pointer, fields_word)) = struct_pointer_slot(bytes, root, 5)? else {
        return Ok(());
    };
    if fields_word == 0 {
        return Ok(());
    }
    let fields = composite_list_pointer(bytes, fields_pointer)?;
    if fields.data_words != 0 || fields.pointer_count > 2 {
        return Err(EventCapnpError::CapnpNonCanonical);
    }

    let stride = usize::from(fields.data_words) + usize::from(fields.pointer_count);
    for index in 0..fields.element_count {
        if fields.pointer_count < 2 {
            continue;
        }
        let value_pointer = fields
            .target
            .checked_add(1)
            .and_then(|start| start.checked_add(index.checked_mul(stride)?))
            .and_then(|start| start.checked_add(1))
            .ok_or(EventCapnpError::CapnpNonCanonical)?;
        if word_at(bytes, value_pointer)? == 0 {
            continue;
        }
        validate_event_value_shape(bytes, struct_pointer(bytes, value_pointer)?)?;
    }
    Ok(())
}

fn validate_event_value_shape(bytes: &[u8], value: StructPointer) -> Result<(), EventCapnpError> {
    if value.data_words > 2 || value.pointer_count > 1 {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    let data_word = if value.data_words == 0 { 0 } else { word_at(bytes, value.target)? };
    let extra_data_word = if value.data_words < 2 { 0 } else { word_at(bytes, value.target + 1)? };
    let tag = (data_word & u64::from(u16::MAX)) as u16;
    match tag {
        0 => {
            if data_word != 0 || extra_data_word != 0 {
                return Err(EventCapnpError::CapnpNonCanonical);
            }
        }
        1 => {
            let allowed = u64::from(u16::MAX) | (1_u64 << 16);
            if data_word & !allowed != 0 || extra_data_word != 0 {
                return Err(EventCapnpError::CapnpNonCanonical);
            }
        }
        2 | 3 => {
            if data_word != u64::from(tag) {
                return Err(EventCapnpError::CapnpNonCanonical);
            }
        }
        4..=8 => {
            if data_word != u64::from(tag) || extra_data_word != 0 {
                return Err(EventCapnpError::CapnpNonCanonical);
            }
        }
        _ => return Err(EventCapnpError::CapnpNonCanonical),
    }

    let pointer = struct_pointer_slot(bytes, value, 0)?;
    if tag <= 3 {
        if pointer.is_some_and(|(_, word)| word != 0) {
            return Err(EventCapnpError::CapnpNonCanonical);
        }
        return Ok(());
    }

    let Some((pointer_index, pointer_word)) = pointer else {
        return Ok(());
    };
    if pointer_word == 0 || matches!(tag, 6 | 7) {
        return Ok(());
    }
    let nested = struct_pointer(bytes, pointer_index)?;
    match tag {
        4 | 5 if nested.data_words <= 2 && nested.pointer_count == 0 => Ok(()),
        8 if nested.data_words == 0 && nested.pointer_count <= 2 => Ok(()),
        _ => Err(EventCapnpError::CapnpNonCanonical),
    }
}

#[derive(Clone, Copy)]
struct StructPointer {
    target: usize,
    data_words: u16,
    pointer_count: u16,
}

#[derive(Clone, Copy)]
struct CompositeListPointer {
    target: usize,
    element_count: usize,
    data_words: u16,
    pointer_count: u16,
}

fn struct_pointer_slot(
    bytes: &[u8],
    structure: StructPointer,
    slot: usize,
) -> Result<Option<(usize, u64)>, EventCapnpError> {
    if slot >= usize::from(structure.pointer_count) {
        return Ok(None);
    }
    let pointer_index = structure
        .target
        .checked_add(usize::from(structure.data_words))
        .and_then(|index| index.checked_add(slot))
        .ok_or(EventCapnpError::CapnpNonCanonical)?;
    Ok(Some((pointer_index, word_at(bytes, pointer_index)?)))
}

fn struct_pointer(bytes: &[u8], pointer_index: usize) -> Result<StructPointer, EventCapnpError> {
    let pointer = word_at(bytes, pointer_index)?;
    if pointer & 3 != 0 {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    Ok(StructPointer {
        target: pointer_target(pointer_index, pointer)?,
        data_words: ((pointer >> 32) & 0xffff) as u16,
        pointer_count: ((pointer >> 48) & 0xffff) as u16,
    })
}

fn composite_list_pointer(
    bytes: &[u8],
    pointer_index: usize,
) -> Result<CompositeListPointer, EventCapnpError> {
    let pointer = word_at(bytes, pointer_index)?;
    if pointer & 3 != 1 || (pointer >> 32) & 7 != 7 {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    let target = pointer_target(pointer_index, pointer)?;
    let tag = word_at(bytes, target)?;
    if tag & 3 != 0 {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    Ok(CompositeListPointer {
        target,
        element_count: usize::try_from((tag >> 2) & 0x3fff_ffff)
            .map_err(|_| EventCapnpError::CapnpNonCanonical)?,
        data_words: ((tag >> 32) & 0xffff) as u16,
        pointer_count: ((tag >> 48) & 0xffff) as u16,
    })
}

fn pointer_target(pointer_index: usize, pointer: u64) -> Result<usize, EventCapnpError> {
    let raw_offset = ((pointer >> 2) & 0x3fff_ffff) as u32;
    let signed_offset = ((raw_offset << 2) as i32) >> 2;
    let base = i64::try_from(pointer_index)
        .ok()
        .and_then(|index| index.checked_add(1))
        .ok_or(EventCapnpError::CapnpNonCanonical)?;
    let target =
        base.checked_add(i64::from(signed_offset)).ok_or(EventCapnpError::CapnpNonCanonical)?;
    usize::try_from(target).map_err(|_| EventCapnpError::CapnpNonCanonical)
}

fn word_at(bytes: &[u8], index: usize) -> Result<u64, EventCapnpError> {
    let offset = index.checked_mul(8).ok_or(EventCapnpError::CapnpNonCanonical)?;
    let word = bytes
        .get(offset..offset.checked_add(8).ok_or(EventCapnpError::CapnpNonCanonical)?)
        .ok_or(EventCapnpError::CapnpNonCanonical)?;
    let mut value = [0u8; 8];
    value.copy_from_slice(word);
    Ok(u64::from_le_bytes(value))
}

struct RingCursor<'a> {
    record: &'a [u8],
    offset: usize,
}

impl<'a> RingCursor<'a> {
    fn new(
        record: &'a [u8],
        config: &AvmExecutionConfig,
    ) -> Result<(usize, Self), EventCapnpError> {
        if usize_to_u64(record.len()) > config.limits.max_internal_event_ring_bytes_per_account {
            return Err(EventCapnpError::EventTooLarge);
        }
        if record.len() < RING_HEADER_LEN
            || record.get(..4) != Some(RING_MAGIC.as_slice())
            || record.get(5..RING_HEADER_LEN) != Some(&[0; 3])
        {
            return Err(EventCapnpError::RingRecordMalformed);
        }
        let event_count = usize::from(record[4]);
        if event_count > usize::from(config.limits.max_internal_event_ring_depth) {
            return Err(EventCapnpError::RingRecordMalformed);
        }
        let minimum_len = event_count
            .checked_mul(RING_EVENT_LEN_SIZE)
            .and_then(|lengths| RING_HEADER_LEN.checked_add(lengths))
            .ok_or(EventCapnpError::EventTooLarge)?;
        if record.len() < minimum_len {
            return Err(EventCapnpError::RingRecordMalformed);
        }
        Ok((event_count, Self { record, offset: RING_HEADER_LEN }))
    }

    fn next(&mut self) -> Result<&'a [u8], EventCapnpError> {
        let length_end = self
            .offset
            .checked_add(RING_EVENT_LEN_SIZE)
            .ok_or(EventCapnpError::RingRecordMalformed)?;
        let length_bytes =
            self.record.get(self.offset..length_end).ok_or(EventCapnpError::RingRecordMalformed)?;
        let event_len = usize::try_from(u32::from_le_bytes(
            length_bytes.try_into().map_err(|_| EventCapnpError::RingRecordMalformed)?,
        ))
        .map_err(|_| EventCapnpError::EventTooLarge)?;
        if event_len == 0 {
            return Err(EventCapnpError::RingRecordMalformed);
        }
        let event_end =
            length_end.checked_add(event_len).ok_or(EventCapnpError::RingRecordMalformed)?;
        let event =
            self.record.get(length_end..event_end).ok_or(EventCapnpError::RingRecordMalformed)?;
        self.offset = event_end;
        Ok(event)
    }

    fn finish(self) -> Result<(), EventCapnpError> {
        if self.offset == self.record.len() {
            Ok(())
        } else {
            Err(EventCapnpError::RingRecordMalformed)
        }
    }
}

fn ring_event_len_u32(len: usize) -> Result<u32, EventCapnpError> {
    u32::try_from(len).map_err(|_| EventCapnpError::EventTooLarge)
}

fn bounded_segment_words(words: usize) -> Result<u32, EventCapnpError> {
    let words = u32::try_from(words).map_err(|_| EventCapnpError::EventTooLarge)?;
    if words > CAPNP_MAX_SEGMENT_WORDS {
        return Err(EventCapnpError::EventTooLarge);
    }
    Ok(words)
}

const fn map_binary_error(error: EventBinaryError) -> EventCapnpError {
    match error {
        EventBinaryError::EventTooLarge | EventBinaryError::TooManyFields => {
            EventCapnpError::EventTooLarge
        }
        EventBinaryError::InvalidIntent
        | EventBinaryError::InvalidEventName
        | EventBinaryError::InvalidEventClass
        | EventBinaryError::FieldNameUnsorted
        | EventBinaryError::FieldNameDuplicate
        | EventBinaryError::InvalidValue
        | EventBinaryError::TrailingBytes => EventCapnpError::CapnpNonCanonical,
    }
}

fn require_schema(schema: &EventSchemaProfile) -> Result<(), EventCapnpError> {
    let checked_in_hash =
        CHECKED_IN_SCHEMA_HASH.get_or_init(|| *blake3::hash(EVENT_SCHEMA_BYTES).as_bytes());
    if *checked_in_hash != EVENT_SCHEMA_HASH || schema.schema_hash != EVENT_SCHEMA_HASH {
        return Err(EventCapnpError::SchemaHashMismatch);
    }
    Ok(())
}

fn account_init_event_class() -> u64 {
    *ACCOUNT_INIT_EVENT_CLASS.get_or_init(|| hash_u64_le(ACCOUNT_INIT_EVENT_NAME.as_bytes()))
}

fn reader_options(config: &AvmExecutionConfig) -> Result<ReaderOptions, EventCapnpError> {
    let traversal_limit = usize::try_from(config.limits.max_event_capnp_traversal_words)
        .map_err(|_| EventCapnpError::CapnpTraversalLimit)?;
    Ok(ReaderOptions {
        traversal_limit_in_words: Some(traversal_limit),
        nesting_limit: i32::from(config.limits.max_event_capnp_pointer_depth),
    })
}

fn require_fixed_data(
    data: &[u8],
    expected: usize,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    if data.len() != expected {
        return Err(EventCapnpError::CapnpNonCanonical);
    }
    require_data_limits(data.len(), config)
}

fn require_data_limits(len: usize, config: &AvmExecutionConfig) -> Result<(), EventCapnpError> {
    require_list_limit(len, config)?;
    require_value_limit(len, config)
}

fn require_text_limits(
    len: usize,
    semantic_limit: usize,
    config: &AvmExecutionConfig,
) -> Result<(), EventCapnpError> {
    if len > semantic_limit {
        return Err(EventCapnpError::EventTooLarge);
    }
    let capnp_elements = len.checked_add(1).ok_or(EventCapnpError::EventTooLarge)?;
    require_list_limit(capnp_elements, config)
}

fn require_value_limit(len: usize, config: &AvmExecutionConfig) -> Result<(), EventCapnpError> {
    if usize_to_u64(len) > u64::from(config.limits.max_event_value_bytes) {
        return Err(EventCapnpError::EventTooLarge);
    }
    Ok(())
}

fn require_list_limit(len: usize, config: &AvmExecutionConfig) -> Result<(), EventCapnpError> {
    if usize_to_u64(len) > u64::from(config.limits.max_event_capnp_list_elements) {
        return Err(EventCapnpError::CapnpTraversalLimit);
    }
    Ok(())
}

const fn capnp_kind(kind: EventKind) -> event_log_capnp::EventKind {
    match kind {
        EventKind::ExternalEvent => event_log_capnp::EventKind::External,
        EventKind::InternalEvent => event_log_capnp::EventKind::Internal,
    }
}

fn map_capnp_error(error: capnp::Error) -> EventCapnpError {
    match error.kind {
        capnp::ErrorKind::MessageIsTooDeeplyNested
        | capnp::ErrorKind::MessageIsTooDeeplyNestedOrContainsCycles
        | capnp::ErrorKind::NestingLimitExceeded
        | capnp::ErrorKind::ReadLimitExceeded => EventCapnpError::CapnpTraversalLimit,
        _ => EventCapnpError::CapnpNonCanonical,
    }
}

const fn usize_to_u64(value: usize) -> u64 {
    value as u64
}

fn record_boundary(
    function_id: &'static str,
    account_address: Option<AccountAddress>,
    message_hash: Option<MessageHash>,
) {
    emit_codec_diagnostic(function_id, account_address, message_hash, None);
}

fn record_error(function_id: &'static str, error: EventCapnpError) {
    emit_codec_diagnostic(function_id, None, None, Some(error_code(error)));
}

fn emit_codec_diagnostic(
    function_id: &'static str,
    account_address: Option<AccountAddress>,
    message_hash: Option<MessageHash>,
    error_code: Option<&'static str>,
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
            counter_id: None,
            counter_value: None,
        },
    );
}

fn account_address_bytes(address: AccountAddress) -> [u8; 64] {
    let mut bytes = [0u8; 64];
    bytes[..32].copy_from_slice(&address.dapp_id);
    bytes[32..].copy_from_slice(&address.account_id);
    bytes
}

const fn error_code(error: EventCapnpError) -> &'static str {
    match error {
        EventCapnpError::CapnpNonCanonical => "CapnpNonCanonical",
        EventCapnpError::CapnpTraversalLimit => "CapnpTraversalLimit",
        EventCapnpError::SchemaHashMismatch => "SchemaHashMismatch",
        EventCapnpError::EventTooLarge => "EventTooLarge",
        EventCapnpError::RingRecordMalformed => "RingRecordMalformed",
    }
}

#[cfg(test)]
mod tests {
    use super::ring_event_len_u32;
    use super::verify_event_log_output;
    use super::EventCapnpError;

    const EMPTY_LOG_BYTES: [u8; 16] = [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00,
        0x00,
    ];

    #[test]
    fn ring_event_u32_gate_rejects_before_any_record_reserve() {
        assert_eq!(ring_event_len_u32(u32::MAX as usize), Ok(u32::MAX));
        if usize::BITS > u32::BITS {
            assert_eq!(
                ring_event_len_u32(u32::MAX as usize + 1),
                Err(EventCapnpError::EventTooLarge),
            );
        }
    }

    #[test]
    fn event_log_output_rejects_event_count_mismatch() {
        let config = avm_config::fixtures::valid_core_profile_minimal();
        assert_eq!(verify_event_log_output(&EMPTY_LOG_BYTES, 0, &config), Ok(()));
        assert_eq!(
            verify_event_log_output(&EMPTY_LOG_BYTES, 1, &config),
            Err(EventCapnpError::CapnpNonCanonical)
        );
    }
}
