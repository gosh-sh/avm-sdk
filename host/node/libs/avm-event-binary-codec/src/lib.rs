#![forbid(unsafe_code)]

//! Canonical borrowed parsing for AVM event intents and event field lists.

use core::cmp::Ordering;

use avm_canonical::hash_domain;
use avm_canonical::HashDomain;
use avm_config::AvmExecutionConfig;
use avm_types::AccountAddress;
use avm_types::DiagRecord;

const DIAG_TARGET: &str = "avm.event_binary_codec";
const EVENT_RECORD_MIN_LEN: usize = 25;
const FIELD_RECORD_MIN_LEN: usize = 5;
const READ_RESULTS_HEADER_LEN: usize = 4;
const READ_RESULT_HEADER_LEN: usize = 4;
const READABLE_EVENT_HEADER_LEN: usize = 64;
const FIELD_LIST_HEADER_LEN: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventIntentView<'a> {
    pub input_index: u32,
    pub event_name: &'a str,
    pub event_class: u64,
    pub kind: EventKind,
    pub topics: Vec<&'a [u8]>,
    pub parsed_fields: Vec<EventFieldView<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventFieldView<'a> {
    pub name: &'a str,
    pub value: EventValueView<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    ExternalEvent,
    InternalEvent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventValueView<'a> {
    Null,
    Bool(bool),
    U64(u64),
    I64(i64),
    U128(u128),
    I128(i128),
    Text(&'a str),
    Data(&'a [u8]),
    Address(AccountAddress),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedEventField {
    pub name: String,
    pub value: OwnedEventValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnedEventValue {
    Null,
    Bool(bool),
    U64(u64),
    I64(i64),
    U128(u128),
    I128(i128),
    Text(String),
    Data(Vec<u8>),
    Address(AccountAddress),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedReadableEvent {
    pub tx_hash: [u8; 32],
    pub lt: u64,
    pub time: u32,
    pub seq: u32,
    pub event_name: String,
    pub event_class: u64,
    pub topics: Vec<Vec<u8>>,
    pub fields: Vec<OwnedEventField>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternalEventReadResultView<'a> {
    pub request_index: u16,
    pub events: &'a [DecodedReadableEvent],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventBinaryError {
    InvalidIntent,
    InvalidEventName,
    InvalidEventClass,
    EventTooLarge,
    TooManyFields,
    FieldNameUnsorted,
    FieldNameDuplicate,
    InvalidValue,
    TrailingBytes,
}

pub fn parse_event_intents<'a>(
    bytes: &'a [u8],
    expected_input_count: usize,
    config: &AvmExecutionConfig,
) -> Result<(Vec<EventIntentView<'a>>, usize), EventBinaryError> {
    const FUNCTION: &str = "avm-event-binary-codec.parse_event_intents";
    record_boundary(FUNCTION);
    let result = parse_event_intents_inner(bytes, expected_input_count, config);
    record_result(FUNCTION, &result);
    result
}

fn parse_event_intents_inner<'a>(
    bytes: &'a [u8],
    expected_input_count: usize,
    config: &AvmExecutionConfig,
) -> Result<(Vec<EventIntentView<'a>>, usize), EventBinaryError> {
    let mut reader = Reader::new(bytes);
    let event_count = to_usize(reader.u32()?)?;
    if event_count > to_usize(config.limits.max_events_per_output)? {
        return Err(EventBinaryError::EventTooLarge);
    }
    let minimum_records_len =
        event_count.checked_mul(EVENT_RECORD_MIN_LEN).ok_or(EventBinaryError::InvalidIntent)?;
    if minimum_records_len > reader.remaining() {
        return Err(EventBinaryError::InvalidIntent);
    }

    let mut intents = Vec::with_capacity(event_count);
    for _ in 0..event_count {
        let input_index = reader.u32()?;
        if to_usize(input_index)? >= expected_input_count {
            return Err(EventBinaryError::InvalidIntent);
        }
        let kind = match reader.u8()? {
            0 => EventKind::ExternalEvent,
            1 => EventKind::InternalEvent,
            _ => return Err(EventBinaryError::InvalidIntent),
        };
        let event_class = reader.u64()?;

        let event_name_len = usize::from(reader.u16()?);
        if event_name_len > usize::from(config.limits.max_event_name_bytes) {
            return Err(EventBinaryError::EventTooLarge);
        }
        let event_name_bytes = reader.take(event_name_len)?;
        let event_name = core::str::from_utf8(event_name_bytes)
            .map_err(|_| EventBinaryError::InvalidEventName)?;
        validate_event_name(event_name)?;

        let topic_count = usize::from(reader.u16()?);
        if topic_count > usize::from(config.limits.max_event_topics) {
            return Err(EventBinaryError::EventTooLarge);
        }
        let minimum_topics_len = topic_count
            .checked_mul(core::mem::size_of::<u16>())
            .ok_or(EventBinaryError::InvalidIntent)?;
        if minimum_topics_len > reader.remaining() {
            return Err(EventBinaryError::InvalidIntent);
        }

        let topics_start = reader.position();
        let mut topic_payload_len = 0usize;
        for _ in 0..topic_count {
            let topic_len = usize::from(reader.u16()?);
            if topic_len > usize::from(config.limits.max_event_topic_bytes) {
                return Err(EventBinaryError::EventTooLarge);
            }
            topic_payload_len =
                topic_payload_len.checked_add(topic_len).ok_or(EventBinaryError::EventTooLarge)?;
            reader.take(topic_len)?;
        }
        let topics_end = reader.position();

        let fields_len = to_usize(reader.u32()?)?;
        let maximum_fields_len = core::mem::size_of::<u32>()
            .checked_add(
                usize::from(config.limits.max_event_fields)
                    .checked_mul(FIELD_RECORD_MIN_LEN)
                    .ok_or(EventBinaryError::EventTooLarge)?,
            )
            .and_then(|len| {
                len.checked_add(usize::try_from(config.limits.max_event_value_bytes).ok()?)
            })
            .ok_or(EventBinaryError::EventTooLarge)?;
        if fields_len > maximum_fields_len {
            return Err(EventBinaryError::EventTooLarge);
        }
        let fields_bytes = reader.take(fields_len)?;
        let field_scan = scan_event_field_list(fields_bytes, config)?;
        let event_payload_len = event_name_len
            .checked_add(topic_payload_len)
            .and_then(|len| len.checked_add(field_scan.payload_len))
            .ok_or(EventBinaryError::EventTooLarge)?;
        if event_payload_len > to_usize(config.limits.max_event_value_bytes)? {
            return Err(EventBinaryError::EventTooLarge);
        }
        if event_name == "avm.dns.record"
            && field_scan
                .key_data_len
                .is_some_and(|len| len > usize::from(config.limits.max_dns_record_key_bytes))
        {
            return Err(EventBinaryError::EventTooLarge);
        }

        // All record counts, lengths, and byte caps have now been checked. Only
        // the bounded collections of borrowed views are allocated below.
        let mut topics = Vec::with_capacity(topic_count);
        let mut topic_reader = Reader::new(&bytes[topics_start..topics_end]);
        for _ in 0..topic_count {
            let topic_len = usize::from(topic_reader.u16()?);
            topics.push(topic_reader.take(topic_len)?);
        }
        debug_assert_eq!(topic_reader.remaining(), 0);
        let parsed_fields = decode_event_field_list(fields_bytes, field_scan.field_count)?;
        let intent =
            EventIntentView { input_index, event_name, event_class, kind, topics, parsed_fields };
        if event_name == "avm.dns.record" {
            validate_dns_record_intent_inner(&intent, config)?;
        }
        intents.push(intent);
    }

    Ok((intents, reader.position()))
}

pub fn parse_event_field_list<'a>(
    bytes: &'a [u8],
    config: &AvmExecutionConfig,
) -> Result<Vec<EventFieldView<'a>>, EventBinaryError> {
    const FUNCTION: &str = "avm-event-binary-codec.parse_event_field_list";
    record_boundary(FUNCTION);
    let result = parse_event_field_list_inner(bytes, config);
    record_result(FUNCTION, &result);
    result
}

pub fn build_internal_event_results(
    reads: &[InternalEventReadResultView<'_>],
    config: &AvmExecutionConfig,
) -> Result<Vec<u8>, EventBinaryError> {
    const FUNCTION: &str = "avm-event-binary-codec.build_internal_event_results";
    record_boundary(FUNCTION);
    let result = build_internal_event_results_inner(reads, config);
    record_result(FUNCTION, &result);
    result
}

fn build_internal_event_results_inner(
    reads: &[InternalEventReadResultView<'_>],
    config: &AvmExecutionConfig,
) -> Result<Vec<u8>, EventBinaryError> {
    let encoded_len = internal_event_results_len(reads, config)?;
    let mut bytes = Vec::with_capacity(encoded_len);
    bytes.extend_from_slice(
        &u16::try_from(reads.len()).map_err(|_| EventBinaryError::EventTooLarge)?.to_le_bytes(),
    );
    bytes.extend_from_slice(&0_u16.to_le_bytes());

    for read in reads {
        bytes.extend_from_slice(&read.request_index.to_le_bytes());
        bytes.push(u8::try_from(read.events.len()).map_err(|_| EventBinaryError::EventTooLarge)?);
        bytes.push(0);
        for event in read.events {
            encode_readable_event(&mut bytes, event)?;
        }
    }
    if bytes.len() != encoded_len {
        return Err(EventBinaryError::InvalidIntent);
    }
    Ok(bytes)
}

fn internal_event_results_len(
    reads: &[InternalEventReadResultView<'_>],
    config: &AvmExecutionConfig,
) -> Result<usize, EventBinaryError> {
    if reads.len() > usize::from(config.limits.max_internal_event_reads)
        || u16::try_from(reads.len()).is_err()
    {
        return Err(EventBinaryError::EventTooLarge);
    }

    let mut total = READ_RESULTS_HEADER_LEN;
    for read in reads {
        if read.events.len() > usize::from(config.limits.max_internal_event_ring_depth)
            || u8::try_from(read.events.len()).is_err()
        {
            return Err(EventBinaryError::EventTooLarge);
        }
        total = checked_len_add(total, READ_RESULT_HEADER_LEN)?;
        for event in read.events {
            total = checked_len_add(total, readable_event_len(event, config)?)?;
        }
        if total > to_usize(config.limits.max_internal_event_read_result_bytes)? {
            return Err(EventBinaryError::EventTooLarge);
        }
    }
    if total > to_usize(config.limits.max_internal_event_read_result_bytes)? {
        return Err(EventBinaryError::EventTooLarge);
    }
    Ok(total)
}

fn readable_event_len(
    event: &DecodedReadableEvent,
    config: &AvmExecutionConfig,
) -> Result<usize, EventBinaryError> {
    validate_event_name(&event.event_name)?;
    require_u16_bounded(event.event_name.len(), usize::from(config.limits.max_event_name_bytes))?;
    if event.topics.len() > usize::from(config.limits.max_event_topics)
        || u16::try_from(event.topics.len()).is_err()
    {
        return Err(EventBinaryError::EventTooLarge);
    }

    let mut payload_len = event.event_name.len();
    let mut encoded_len = checked_len_add(READABLE_EVENT_HEADER_LEN, event.event_name.len())?;
    for topic in &event.topics {
        require_u16_bounded(topic.len(), usize::from(config.limits.max_event_topic_bytes))?;
        payload_len = checked_len_add(payload_len, topic.len())?;
        encoded_len = checked_len_add(encoded_len, core::mem::size_of::<u16>())?;
        encoded_len = checked_len_add(encoded_len, topic.len())?;
    }
    let fields_len = encoded_fields_len(&event.fields, config, &mut payload_len)?;
    u32::try_from(fields_len).map_err(|_| EventBinaryError::EventTooLarge)?;
    encoded_len = checked_len_add(encoded_len, fields_len)?;
    if payload_len > to_usize(config.limits.max_event_value_bytes)? {
        return Err(EventBinaryError::EventTooLarge);
    }
    Ok(encoded_len)
}

fn encoded_fields_len(
    fields: &[OwnedEventField],
    config: &AvmExecutionConfig,
    payload_len: &mut usize,
) -> Result<usize, EventBinaryError> {
    if fields.len() > usize::from(config.limits.max_event_fields)
        || u16::try_from(fields.len()).is_err()
    {
        return Err(EventBinaryError::TooManyFields);
    }
    let mut previous_name: Option<&[u8]> = None;
    let mut encoded_len = FIELD_LIST_HEADER_LEN;
    for field in fields {
        if let Some(previous) = previous_name {
            match field.name.as_bytes().cmp(previous) {
                Ordering::Less => return Err(EventBinaryError::FieldNameUnsorted),
                Ordering::Equal => return Err(EventBinaryError::FieldNameDuplicate),
                Ordering::Greater => {}
            }
        }
        previous_name = Some(field.name.as_bytes());
        require_u16_bounded(
            field.name.len(),
            usize::from(config.limits.max_event_field_name_bytes),
        )?;
        let value_len = owned_value_len(&field.value, config)?;
        u16::try_from(value_len).map_err(|_| EventBinaryError::EventTooLarge)?;
        *payload_len = checked_len_add(*payload_len, field.name.len())?;
        *payload_len = checked_len_add(*payload_len, value_len)?;
        encoded_len = checked_len_add(encoded_len, FIELD_RECORD_MIN_LEN)?;
        encoded_len = checked_len_add(encoded_len, field.name.len())?;
        encoded_len = checked_len_add(encoded_len, value_len)?;
    }
    Ok(encoded_len)
}

fn owned_value_len(
    value: &OwnedEventValue,
    config: &AvmExecutionConfig,
) -> Result<usize, EventBinaryError> {
    let len = match value {
        OwnedEventValue::Null => 0,
        OwnedEventValue::Bool(_) => 1,
        OwnedEventValue::U64(_) | OwnedEventValue::I64(_) => 8,
        OwnedEventValue::U128(_) | OwnedEventValue::I128(_) => 16,
        OwnedEventValue::Text(value) => value.len(),
        OwnedEventValue::Data(value) => value.len(),
        OwnedEventValue::Address(_) => 64,
    };
    if len > to_usize(config.limits.max_event_value_bytes)? {
        return Err(EventBinaryError::EventTooLarge);
    }
    Ok(len)
}

fn encode_readable_event(
    bytes: &mut Vec<u8>,
    event: &DecodedReadableEvent,
) -> Result<(), EventBinaryError> {
    bytes.extend_from_slice(&event.tx_hash);
    bytes.extend_from_slice(&event.lt.to_le_bytes());
    bytes.extend_from_slice(&event.time.to_le_bytes());
    bytes.extend_from_slice(&event.seq.to_le_bytes());
    bytes.extend_from_slice(&event.event_class.to_le_bytes());
    bytes.extend_from_slice(
        &u16::try_from(event.event_name.len())
            .map_err(|_| EventBinaryError::EventTooLarge)?
            .to_le_bytes(),
    );
    bytes.extend_from_slice(
        &u16::try_from(event.topics.len())
            .map_err(|_| EventBinaryError::EventTooLarge)?
            .to_le_bytes(),
    );
    let fields_len = event.fields.iter().try_fold(FIELD_LIST_HEADER_LEN, |total, field| {
        checked_len_add(total, FIELD_RECORD_MIN_LEN)
            .and_then(|total| checked_len_add(total, field.name.len()))
            .and_then(|total| checked_len_add(total, owned_value_len_unchecked(&field.value)))
    })?;
    bytes.extend_from_slice(
        &u32::try_from(fields_len).map_err(|_| EventBinaryError::EventTooLarge)?.to_le_bytes(),
    );
    bytes.extend_from_slice(event.event_name.as_bytes());
    for topic in &event.topics {
        bytes.extend_from_slice(
            &u16::try_from(topic.len()).map_err(|_| EventBinaryError::EventTooLarge)?.to_le_bytes(),
        );
        bytes.extend_from_slice(topic);
    }
    encode_owned_fields(bytes, &event.fields)
}

fn encode_owned_fields(
    bytes: &mut Vec<u8>,
    fields: &[OwnedEventField],
) -> Result<(), EventBinaryError> {
    bytes.extend_from_slice(
        &u16::try_from(fields.len()).map_err(|_| EventBinaryError::EventTooLarge)?.to_le_bytes(),
    );
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    for field in fields {
        let (kind, value_len) = owned_value_kind_and_len(&field.value);
        bytes.extend_from_slice(
            &u16::try_from(field.name.len())
                .map_err(|_| EventBinaryError::EventTooLarge)?
                .to_le_bytes(),
        );
        bytes.push(kind);
        bytes.extend_from_slice(
            &u16::try_from(value_len).map_err(|_| EventBinaryError::EventTooLarge)?.to_le_bytes(),
        );
        bytes.extend_from_slice(field.name.as_bytes());
        encode_owned_value(bytes, &field.value);
    }
    Ok(())
}

fn owned_value_kind_and_len(value: &OwnedEventValue) -> (u8, usize) {
    match value {
        OwnedEventValue::Null => (0, 0),
        OwnedEventValue::Bool(_) => (1, 1),
        OwnedEventValue::U64(_) => (2, 8),
        OwnedEventValue::I64(_) => (3, 8),
        OwnedEventValue::U128(_) => (4, 16),
        OwnedEventValue::I128(_) => (5, 16),
        OwnedEventValue::Text(value) => (6, value.len()),
        OwnedEventValue::Data(value) => (7, value.len()),
        OwnedEventValue::Address(_) => (8, 64),
    }
}

fn owned_value_len_unchecked(value: &OwnedEventValue) -> usize {
    owned_value_kind_and_len(value).1
}

fn encode_owned_value(bytes: &mut Vec<u8>, value: &OwnedEventValue) {
    match value {
        OwnedEventValue::Null => {}
        OwnedEventValue::Bool(value) => bytes.push(u8::from(*value)),
        OwnedEventValue::U64(value) => bytes.extend_from_slice(&value.to_le_bytes()),
        OwnedEventValue::I64(value) => bytes.extend_from_slice(&value.to_le_bytes()),
        OwnedEventValue::U128(value) => bytes.extend_from_slice(&value.to_le_bytes()),
        OwnedEventValue::I128(value) => bytes.extend_from_slice(&value.to_le_bytes()),
        OwnedEventValue::Text(value) => bytes.extend_from_slice(value.as_bytes()),
        OwnedEventValue::Data(value) => bytes.extend_from_slice(value),
        OwnedEventValue::Address(value) => {
            bytes.extend_from_slice(&value.dapp_id);
            bytes.extend_from_slice(&value.account_id);
        }
    }
}

fn require_u16_bounded(len: usize, semantic_cap: usize) -> Result<(), EventBinaryError> {
    if len > semantic_cap || u16::try_from(len).is_err() {
        return Err(EventBinaryError::EventTooLarge);
    }
    Ok(())
}

fn checked_len_add(left: usize, right: usize) -> Result<usize, EventBinaryError> {
    left.checked_add(right).ok_or(EventBinaryError::EventTooLarge)
}

fn parse_event_field_list_inner<'a>(
    bytes: &'a [u8],
    config: &AvmExecutionConfig,
) -> Result<Vec<EventFieldView<'a>>, EventBinaryError> {
    let scan = scan_event_field_list(bytes, config)?;
    decode_event_field_list(bytes, scan.field_count)
}

pub fn validate_dns_record_intent(
    intent: &EventIntentView<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), EventBinaryError> {
    const FUNCTION: &str = "avm-event-binary-codec.validate_dns_record_intent";
    record_boundary(FUNCTION);
    let result = validate_dns_record_intent_inner(intent, config);
    record_result(FUNCTION, &result);
    result
}

fn validate_dns_record_intent_inner(
    intent: &EventIntentView<'_>,
    config: &AvmExecutionConfig,
) -> Result<(), EventBinaryError> {
    if intent.event_name != "avm.dns.record" || intent.kind != EventKind::InternalEvent {
        return Err(EventBinaryError::InvalidIntent);
    }
    validate_view_field_order(&intent.parsed_fields)?;

    let (active, key) = match intent.parsed_fields.as_slice() {
        [EventFieldView { name: "active", value: EventValueView::Bool(active) }, EventFieldView { name: "key", value: EventValueView::Data(key) }] => {
            (*active, *key)
        }
        [EventFieldView { name: "active", value: EventValueView::Bool(active) }, EventFieldView { name: "key", value: EventValueView::Data(key) }, EventFieldView { name: "target", value: EventValueView::Address(_) }] =>
        {
            if !*active {
                return Err(EventBinaryError::InvalidValue);
            }
            (*active, *key)
        }
        _ => return Err(EventBinaryError::InvalidValue),
    };
    if active && intent.parsed_fields.len() != 3 {
        return Err(EventBinaryError::InvalidValue);
    }
    if key.is_empty() {
        return Err(EventBinaryError::InvalidValue);
    }
    if key.len() > usize::from(config.limits.max_dns_record_key_bytes) {
        return Err(EventBinaryError::EventTooLarge);
    }
    let hash = hash_domain(HashDomain::DnsRecord, key);
    let expected_class =
        u64::from_le_bytes(hash[..8].try_into().map_err(|_| EventBinaryError::InvalidEventClass)?);
    if intent.event_class != expected_class {
        return Err(EventBinaryError::InvalidEventClass);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct FieldScan {
    field_count: usize,
    payload_len: usize,
    key_data_len: Option<usize>,
}

fn scan_event_field_list(
    bytes: &[u8],
    config: &AvmExecutionConfig,
) -> Result<FieldScan, EventBinaryError> {
    let mut reader = Reader::new(bytes);
    let field_count = usize::from(reader.u16()?);
    if field_count > usize::from(config.limits.max_event_fields) {
        return Err(EventBinaryError::TooManyFields);
    }
    if reader.u16()? != 0 {
        return Err(EventBinaryError::InvalidIntent);
    }
    let minimum_fields_len =
        field_count.checked_mul(FIELD_RECORD_MIN_LEN).ok_or(EventBinaryError::InvalidIntent)?;
    if minimum_fields_len > reader.remaining() {
        return Err(EventBinaryError::InvalidIntent);
    }

    let mut previous_name: Option<&[u8]> = None;
    let mut payload_len = 0usize;
    let mut key_data_len = None;
    for _ in 0..field_count {
        let name_len = usize::from(reader.u16()?);
        if name_len > usize::from(config.limits.max_event_field_name_bytes) {
            return Err(EventBinaryError::EventTooLarge);
        }
        let value_kind = reader.u8()?;
        let value_len = usize::from(reader.u16()?);
        let name = reader.take(name_len)?;
        core::str::from_utf8(name).map_err(|_| EventBinaryError::InvalidValue)?;
        if let Some(previous) = previous_name {
            match name.cmp(previous) {
                Ordering::Less => return Err(EventBinaryError::FieldNameUnsorted),
                Ordering::Equal => return Err(EventBinaryError::FieldNameDuplicate),
                Ordering::Greater => {}
            }
        }
        previous_name = Some(name);

        let value = reader.take(value_len)?;
        validate_value_bytes(value_kind, value)?;
        if name == b"key" && value_kind == 7 {
            key_data_len = Some(value_len);
        }
        payload_len = payload_len
            .checked_add(name_len)
            .and_then(|len| len.checked_add(value_len))
            .ok_or(EventBinaryError::EventTooLarge)?;
        if payload_len > to_usize(config.limits.max_event_value_bytes)? {
            return Err(EventBinaryError::EventTooLarge);
        }
    }
    reader.finish()?;
    Ok(FieldScan { field_count, payload_len, key_data_len })
}

fn decode_event_field_list<'a>(
    bytes: &'a [u8],
    field_count: usize,
) -> Result<Vec<EventFieldView<'a>>, EventBinaryError> {
    let mut reader = Reader::new(bytes);
    if usize::from(reader.u16()?) != field_count || reader.u16()? != 0 {
        return Err(EventBinaryError::InvalidIntent);
    }
    let mut fields = Vec::with_capacity(field_count);
    for _ in 0..field_count {
        let name_len = usize::from(reader.u16()?);
        let value_kind = reader.u8()?;
        let value_len = usize::from(reader.u16()?);
        let name = core::str::from_utf8(reader.take(name_len)?)
            .map_err(|_| EventBinaryError::InvalidValue)?;
        let value = decode_value(value_kind, reader.take(value_len)?)?;
        fields.push(EventFieldView { name, value });
    }
    reader.finish()?;
    Ok(fields)
}

fn validate_value_bytes(kind: u8, bytes: &[u8]) -> Result<(), EventBinaryError> {
    match kind {
        0 if bytes.is_empty() => Ok(()),
        1 if bytes.len() == 1 && matches!(bytes[0], 0 | 1) => Ok(()),
        2 | 3 if bytes.len() == 8 => Ok(()),
        4 | 5 if bytes.len() == 16 => Ok(()),
        6 if core::str::from_utf8(bytes).is_ok() => Ok(()),
        7 => Ok(()),
        8 if bytes.len() == 64 => Ok(()),
        _ => Err(EventBinaryError::InvalidValue),
    }
}

fn decode_value(kind: u8, bytes: &[u8]) -> Result<EventValueView<'_>, EventBinaryError> {
    validate_value_bytes(kind, bytes)?;
    match kind {
        0 => Ok(EventValueView::Null),
        1 => Ok(EventValueView::Bool(bytes[0] == 1)),
        2 => Ok(EventValueView::U64(u64::from_le_bytes(array(bytes)?))),
        3 => Ok(EventValueView::I64(i64::from_le_bytes(array(bytes)?))),
        4 => Ok(EventValueView::U128(u128::from_le_bytes(array(bytes)?))),
        5 => Ok(EventValueView::I128(i128::from_le_bytes(array(bytes)?))),
        6 => Ok(EventValueView::Text(
            core::str::from_utf8(bytes).map_err(|_| EventBinaryError::InvalidValue)?,
        )),
        7 => Ok(EventValueView::Data(bytes)),
        8 => Ok(EventValueView::Address(AccountAddress {
            dapp_id: array(&bytes[..32])?,
            account_id: array(&bytes[32..])?,
        })),
        _ => Err(EventBinaryError::InvalidValue),
    }
}

fn array<const N: usize>(bytes: &[u8]) -> Result<[u8; N], EventBinaryError> {
    bytes.try_into().map_err(|_| EventBinaryError::InvalidValue)
}

fn validate_event_name(name: &str) -> Result<(), EventBinaryError> {
    if name == "avm.dns.record" {
        return Ok(());
    }
    if name.starts_with("avm.") || !name.contains('.') {
        return Err(EventBinaryError::InvalidEventName);
    }
    let mut saw_segment = false;
    for segment in name.split('.') {
        let mut bytes = segment.bytes();
        if !bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
            || !bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(EventBinaryError::InvalidEventName);
        }
        saw_segment = true;
    }
    if !saw_segment {
        return Err(EventBinaryError::InvalidEventName);
    }
    Ok(())
}

fn validate_view_field_order(fields: &[EventFieldView<'_>]) -> Result<(), EventBinaryError> {
    for pair in fields.windows(2) {
        match pair[1].name.as_bytes().cmp(pair[0].name.as_bytes()) {
            Ordering::Less => return Err(EventBinaryError::FieldNameUnsorted),
            Ordering::Equal => return Err(EventBinaryError::FieldNameDuplicate),
            Ordering::Greater => {}
        }
    }
    Ok(())
}

fn to_usize(value: u32) -> Result<usize, EventBinaryError> {
    usize::try_from(value).map_err(|_| EventBinaryError::InvalidIntent)
}

fn record_boundary(function_id: &'static str) {
    emit_event_diagnostic(function_id, None);
}

fn record_result<T>(function_id: &'static str, result: &Result<T, EventBinaryError>) {
    if let Err(error) = result {
        emit_event_diagnostic(function_id, Some(error.code()));
    }
}

fn emit_event_diagnostic(function_id: &'static str, error_code: Option<&'static str>) {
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
            account_address: None,
            message_hash: None,
            queue_seq: None,
            code_hash: None,
            error_code,
            counter_id: None,
            counter_value: None,
        },
    );
}

impl EventBinaryError {
    const fn code(self) -> &'static str {
        match self {
            Self::InvalidIntent => "InvalidIntent",
            Self::InvalidEventName => "InvalidEventName",
            Self::InvalidEventClass => "InvalidEventClass",
            Self::EventTooLarge => "EventTooLarge",
            Self::TooManyFields => "TooManyFields",
            Self::FieldNameUnsorted => "FieldNameUnsorted",
            Self::FieldNameDuplicate => "FieldNameDuplicate",
            Self::InvalidValue => "InvalidValue",
            Self::TrailingBytes => "TrailingBytes",
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], EventBinaryError> {
        let end = self.position.checked_add(length).ok_or(EventBinaryError::InvalidIntent)?;
        let value = self.bytes.get(self.position..end).ok_or(EventBinaryError::InvalidIntent)?;
        self.position = end;
        Ok(value)
    }

    fn u8(&mut self) -> Result<u8, EventBinaryError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, EventBinaryError> {
        Ok(u16::from_le_bytes(array(self.take(2)?)?))
    }

    fn u32(&mut self) -> Result<u32, EventBinaryError> {
        Ok(u32::from_le_bytes(array(self.take(4)?)?))
    }

    fn u64(&mut self) -> Result<u64, EventBinaryError> {
        Ok(u64::from_le_bytes(array(self.take(8)?)?))
    }

    const fn position(&self) -> usize {
        self.position
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn finish(self) -> Result<(), EventBinaryError> {
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            Err(EventBinaryError::TrailingBytes)
        }
    }
}
