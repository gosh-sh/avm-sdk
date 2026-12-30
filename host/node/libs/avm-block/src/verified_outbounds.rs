use std::collections::HashMap;

use avm_config::AvmExecutionConfig;
use avm_message_codec::HashedInternalMessage;
use avm_types::MessageHash;
use avm_types::ThreadId;

use crate::AvmBlockError;
use crate::ConsumedIncomingMessageRange;
use crate::ExternalIngressSubsection;
use crate::MessageQueueDelta;
use crate::ProducedInternalMessageBundle;
use crate::SameBlockLocalMessagePayload;
use crate::SameBlockLocalMessageRecord;

/// A queue projection whose outgoing payloads came from one immutable, unique set.
///
/// ```compile_fail
/// fn change(delta: &mut avm_block::VerifiedMessageQueueDelta<'_>) {
///     delta.delta.routing_view_id = [0; 32];
/// }
/// ```
pub struct VerifiedMessageQueueDelta<'a> {
    pub(super) delta: MessageQueueDelta<'a>,
    pub(super) config: &'a AvmExecutionConfig,
}

/// Consumes the producer's existing hash-indexed handoff. Each message can be
/// placed exactly once, either locally or in one produced bundle.
pub struct VerifiedMessageQueueDeltaBuilder<'a, M> {
    messages: HashMap<MessageHash, (HashedInternalMessage, M)>,
    routing_view_id: [u8; 32],
    consumed_ranges: Vec<ConsumedIncomingMessageRange<'a>>,
    local_records: Vec<SameBlockLocalMessageRecord>,
    local_bytes: &'a mut Vec<u8>,
    bundles: Vec<ProducedInternalMessageBundle>,
    external_ingress: ExternalIngressSubsection,
    config: &'a AvmExecutionConfig,
    failed: bool,
}

impl<'a, M> VerifiedMessageQueueDeltaBuilder<'a, M> {
    pub fn new(
        routing_view_id: [u8; 32],
        consumed_ranges: Vec<ConsumedIncomingMessageRange<'a>>,
        messages: HashMap<MessageHash, (HashedInternalMessage, M)>,
        local_record_count: usize,
        local_bytes: &'a mut Vec<u8>,
        config: &'a AvmExecutionConfig,
    ) -> Self {
        local_bytes.clear();
        let local_capacity = local_record_count.min(messages.len());
        Self {
            messages,
            routing_view_id,
            consumed_ranges,
            local_records: Vec::with_capacity(local_capacity),
            local_bytes,
            bundles: Vec::new(),
            external_ingress: ExternalIngressSubsection::default(),
            config,
            failed: false,
        }
    }

    /// Evidence for the externals among the consumed ranges.
    pub fn with_external_ingress(mut self, external_ingress: ExternalIngressSubsection) -> Self {
        self.external_ingress = external_ingress;
        self
    }

    fn take(&mut self, hash: MessageHash) -> Result<(HashedInternalMessage, M), AvmBlockError> {
        let (message, metadata) =
            self.messages.remove(&hash).ok_or(AvmBlockError::InvalidMessageQueueDelta)?;
        if message.message_hash != hash {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        Ok((message, metadata))
    }

    pub fn push_same_block(
        &mut self,
        mut record: SameBlockLocalMessageRecord,
    ) -> Result<(), AvmBlockError> {
        if self.failed {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        self.failed = true;
        let (message, _) = self.take(record.message_hash)?;
        record.byte_offset = u32::try_from(self.local_bytes.len())
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        record.byte_len = u32::try_from(message.bytes.len())
            .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?;
        self.local_bytes.extend_from_slice(&message.bytes);
        self.local_records.push(record);
        self.failed = false;
        Ok(())
    }

    pub fn push_bundle(
        &mut self,
        source_thread_id: ThreadId,
        source_block_id: [u8; 32],
        hashes: impl IntoIterator<Item = MessageHash>,
        mut resolve_slot: impl FnMut(&M) -> Result<u16, AvmBlockError>,
    ) -> Result<(), AvmBlockError> {
        if self.failed {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        self.failed = true;
        let mut slot = None;
        let hashes = hashes.into_iter();
        let mut offsets = Vec::with_capacity(hashes.size_hint().0.min(self.messages.len()) + 1);
        offsets.push(0);
        let mut bytes = Vec::new();
        for hash in hashes {
            let (message, metadata) = self.take(hash)?;
            let resolved = resolve_slot(&metadata)?;
            if slot.is_some_and(|slot| slot != resolved) {
                return Err(AvmBlockError::InvalidMessageQueueDelta);
            }
            slot = Some(resolved);
            bytes.extend_from_slice(&message.bytes);
            offsets.push(
                u32::try_from(bytes.len()).map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
            );
        }
        self.bundles.push(ProducedInternalMessageBundle {
            dst_thread_slot: slot.ok_or(AvmBlockError::InvalidMessageQueueDelta)?,
            source_thread_id,
            source_block_id,
            message_count: u32::try_from(offsets.len() - 1)
                .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
            message_offsets: offsets,
            message_bytes_blob: bytes,
        });
        self.failed = false;
        Ok(())
    }

    pub fn finish(mut self) -> Result<VerifiedMessageQueueDelta<'a>, AvmBlockError> {
        if self.failed || !self.messages.is_empty() {
            return Err(AvmBlockError::InvalidMessageQueueDelta);
        }
        self.bundles.sort_by_key(|bundle| bundle.dst_thread_slot);
        Ok(VerifiedMessageQueueDelta {
            delta: MessageQueueDelta {
                routing_view_id: self.routing_view_id,
                consumed_ranges: self.consumed_ranges,
                same_block_local_messages: SameBlockLocalMessagePayload {
                    record_count: u32::try_from(self.local_records.len())
                        .map_err(|_| AvmBlockError::InvalidMessageQueueDelta)?,
                    records: self.local_records,
                    message_bytes_blob: self.local_bytes.as_slice(),
                },
                produced_internal_message_bundles: self.bundles,
                external_ingress: self.external_ingress,
            },
            config: self.config,
        })
    }
}

#[cfg(test)]
mod tests {
    use avm_message_codec::hash_owned_internal_message;
    use avm_message_codec::BuiltInternalMessage;
    use avm_types::AccountAddress;

    use super::*;

    fn message() -> HashedInternalMessage {
        hash_owned_internal_message(BuiltInternalMessage {
            bytes: vec![1, 2, 3],
            message_hash: [0; 32],
        })
    }

    fn local(hash: MessageHash) -> SameBlockLocalMessageRecord {
        SameBlockLocalMessageRecord {
            flags: 0,
            reserved: [0; 3],
            producer_execution_ordinal: 0,
            producer_output_ordinal: 0,
            consumer_execution_ordinal: 1,
            dst_account_address: AccountAddress { dapp_id: [1; 32], account_id: [2; 32] },
            message_hash: hash,
            byte_offset: 0,
            byte_len: 0,
        }
    }

    #[test]
    fn immutable_bytes_survive_caller_copy_on_write() {
        let checked = message();
        let original = checked.bytes.clone();
        let mut shared = checked.shared_message();
        std::sync::Arc::make_mut(&mut shared).bytes[0] ^= 1;
        assert_eq!(checked.bytes, original);
        assert_ne!(checked.bytes, shared.bytes);
        assert_eq!(checked.message_hash, *blake3::hash(&original).as_bytes());
    }

    #[test]
    fn duplicates_aliases_missing_placements_and_failed_builders_are_rejected() {
        let config = avm_config::fixtures::valid_core_profile_minimal();
        let checked = message();
        let hash = checked.message_hash;
        let bad = AvmBlockError::InvalidMessageQueueDelta;
        for mode in 0..5 {
            let mut bytes = Vec::new();
            let mut messages = HashMap::from([(hash, (checked.clone(), ()))]);
            if mode == 2 {
                messages.insert([9; 32], (checked.clone(), ()));
            }
            let mut builder = VerifiedMessageQueueDeltaBuilder::new(
                [1; 32],
                vec![],
                messages,
                1,
                &mut bytes,
                &config,
            );
            match mode {
                0 => {
                    builder.push_same_block(local(hash)).unwrap();
                    assert_eq!(builder.push_bundle([1; 34], [2; 32], [hash], |_| Ok(0)), Err(bad));
                }
                1 => {
                    builder.push_bundle([1; 34], [2; 32], [hash], |_| Ok(0)).unwrap();
                    assert_eq!(builder.push_bundle([1; 34], [2; 32], [hash], |_| Ok(1)), Err(bad));
                }
                2 => assert_eq!(
                    builder.push_bundle([1; 34], [2; 32], [[9; 32]], |_| Ok(0)),
                    Err(bad)
                ),
                3 => {}
                _ => assert_eq!(
                    builder.push_bundle([1; 34], [2; 32], [hash], |_| Err(bad)),
                    Err(bad)
                ),
            }
            assert!(matches!(builder.finish(), Err(error) if error == bad));
        }
    }
}
