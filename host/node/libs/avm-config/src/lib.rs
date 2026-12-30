#![forbid(unsafe_code)]

//! Canonical AVM execution configuration, validation, and snapshot construction.

use avm_canonical::HashDomain;

pub const AVM_CORE_WASM_V1: u32 = 1;
pub const AVM_CORE_WASM_V2: u32 = 2;
pub const DIAG_TARGET: &str = "avm.config";

/// Base units of one SHELL. Every SHELL amount of the config, of a message, of
/// an account and of a charge is an integer number of base units.
pub const SHELL_BASE_UNITS: u64 = 1_000_000_000;

/// The amount of `whole` SHELL in base units; it has room for every `whole`.
pub const fn whole_shells(whole: u64) -> u128 {
    whole as u128 * SHELL_BASE_UNITS as u128
}

/// `CALLBACK_FUEL_FEE`, one SHELL, in the configs of the rules 1.0 and 1.1. They
/// hold every fee as the bare number of base units; their blocks and their
/// `config_hash` keep these fees. The rules 1.2 hold whole SHELL.
pub const BARE_CALLBACK_FUEL_FEE: u128 = 1;

impl AvmEconomicsConfig {
    /// Sets every fee that `avm-config.md` gives as a number of SHELL, with
    /// `unit` as one SHELL: `BARE_CALLBACK_FUEL_FEE` or `whole_shells(1)`.
    pub fn set_fee_unit(&mut self, unit: u128) {
        self.callback_fuel_fee_shells = unit;
        self.max_batch_min_fuel_fee_shells = 1_000 * unit;
        self.cross_dapp_message_fee_shells = unit;
        self.code_library_publication_fee_shells = 1_000 * unit;
        self.ui_name_reservation_fee_shells = 10 * unit;
        self.account_init_fee_shells = 10 * unit;
    }
}

impl AvmExecutionConfig {
    /// What the reserve of a callback with a handler is worth under this config;
    /// `None` for an amount that these rules do not take. `CALLBACK_FUEL_FEE`
    /// buys the same FUEL under all rules. So a callback queued before the change
    /// to whole SHELL keeps its FUEL with the fee of the later rules. The earlier
    /// rules know no fee but their own.
    pub fn callback_reserve(&self, reserve: u128) -> Option<u128> {
        let fee = self.economics.callback_fuel_fee_shells;
        let queued = fee == whole_shells(1) && reserve == BARE_CALLBACK_FUEL_FEE;
        (reserve == fee || queued).then_some(fee)
    }

    /// The base units of one SHELL in the fees and the FUEL price of this config:
    /// `fuel_per_shell` FUEL cost this amount.
    pub fn fee_unit(&self) -> u128 {
        if self.economics.callback_fuel_fee_shells == whole_shells(1) {
            whole_shells(1)
        } else {
            BARE_CALLBACK_FUEL_FEE
        }
    }
}

// The 605-byte historical stream plus the `u16` system minter count; each
// designation adds `SYSTEM_MINTER_LEN` bytes (system-mint-revision.md).
const CANONICAL_CONFIG_LEN: usize = 607;
const SYSTEM_MINTER_LEN: usize = 100;

// Format-derived sizes used by the code-deploy predicates of `validate_config`:
// the `MessageInput` frame without its variable sections (execution-abi.md),
// the external message header plus its signature tail (message-format.md), the
// `AvmDeployBody` fixed header (avm-contracts.md), the `BmAuthToken` witness
// (external-messages.md), and the canonical account image header plus the fixed
// `CodeDeployState` fields of a code deploy account (avm-contracts.md).
const MESSAGE_INPUT_FIXED_BYTES: u64 = 274;
const EXTERNAL_MESSAGE_FRAME_BYTES: u64 = 192 + 64;
const DEPLOY_BODY_HEADER_BYTES: u64 = 288;
const BM_AUTH_TOKEN_BYTES: u64 = 124;
const ACCOUNT_IMAGE_BASE_BYTES: u64 = 39;
const CODE_DEPLOY_STATE_FIXED_BYTES: u64 = 140;
const EXTRA_CURRENCY_BYTES: u64 = 20;
// Format-derived sizes used by the batch input predicate of `validate_config`:
// the `BatchInput` fixed header (workload-execution-models.md), and the internal
// message header and one internal event read request (message-format.md).
const BATCH_INPUT_FIXED_BYTES: u64 = 158;
const INTERNAL_MESSAGE_HEADER_BYTES: u64 = 176;
const INTERNAL_EVENT_READ_BYTES: u64 = 72;
const MAX_DEPLOY_FUNCTION_COUNT: u32 = 65_535;
const MAX_COMPILABLE_BR_TABLE_TARGETS: u32 = 65_520;

const VALIDATE_CONFIG_FUNCTION: &str = "avm-config.validate_config";
const CANONICAL_ENCODE_CONFIG_FUNCTION: &str = "avm-config.canonical_encode_config";
const CONFIG_HASH_FUNCTION: &str = "avm-config.config_hash";
const SNAPSHOT_FUNCTION: &str = "avm-config.snapshot";

#[derive(Clone, Debug, Eq)]
#[cfg_attr(feature = "process-backend-experiment", derive(serde::Serialize, serde::Deserialize))]
pub struct AvmExecutionConfig {
    /// Runtime selection for historical blocks. Excluded from the canonical
    /// profile and its hash. The enclosing block supplies the protocol version.
    #[cfg_attr(feature = "process-backend-experiment", serde(skip))]
    pub legacy_balance_rules: bool,
    pub limits: AvmLimits,
    pub wasm: AvmWasmConfig,
    pub code_admission: AvmCodeAdmissionConfig,
    pub economics: AvmEconomicsConfig,
    pub system: AvmSystemConfig,
}

/// Compares the canonical profiles. The rules of a block are no part of them: the
/// state of a network keeps its profile while its blocks change their rules.
impl PartialEq for AvmExecutionConfig {
    fn eq(&self, other: &Self) -> bool {
        let Self { legacy_balance_rules: _, limits, wasm, code_admission, economics, system } =
            self;
        *limits == other.limits
            && *wasm == other.wasm
            && *code_admission == other.code_admission
            && *economics == other.economics
            && *system == other.system
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "process-backend-experiment", derive(serde::Serialize, serde::Deserialize))]
pub struct AvmLimits {
    pub max_input_bytes: u32,
    pub max_body_size: u32,
    pub max_code_deploy_input_bytes: u32,
    pub max_code_deploy_body_size: u32,
    pub code_deploy_window_seconds: u32,

    pub max_account_reads: u32,
    pub max_dirty_accounts: u32,
    pub max_account_inbox_messages: u32,
    pub max_account_inbox_bytes: u64,
    pub max_account_outbox_messages: u32,
    pub max_account_outbox_bytes: u64,
    pub max_account_read_bytes: u64,
    pub max_account_write_bytes: u64,
    pub max_inline_account_bytes: u32,
    pub max_full_replace_account_bytes: u32,
    pub max_account_chunk_bytes: u32,
    pub max_account_chunks_per_account: u32,
    pub max_state_trie_updates: u32,
    pub max_account_data_bytes: u32,
    pub max_ui_name_bytes: u16,

    pub max_batch_input_bytes: u32,
    pub max_batch_output_bytes: u32,
    pub max_message_output_bytes: u32,

    pub max_account_patch_bytes: u32,
    pub max_account_patch_ranges: u16,
    pub max_produced_message_thread_slots: u16,

    pub max_outbound_messages: u32,
    pub max_outbound_bytes: u64,

    pub max_event_records: u32,
    pub max_event_log_bytes: u64,
    pub max_events_per_output: u32,
    pub max_event_value_bytes: u32,
    pub max_internal_event_ring_depth: u8,
    pub max_internal_event_classes_per_account: u32,
    pub max_internal_event_ring_bytes_per_account: u64,
    pub max_internal_event_reads: u16,
    pub max_internal_event_read_result_bytes: u32,
    pub max_dns_record_key_bytes: u16,
    pub max_event_fields: u16,
    pub max_event_field_name_bytes: u16,
    pub max_event_topics: u16,
    pub max_event_name_bytes: u16,
    pub max_event_topic_bytes: u16,
    pub max_event_capnp_traversal_words: u64,
    pub max_event_capnp_pointer_depth: u16,
    pub max_event_capnp_list_elements: u32,

    pub max_callback_requests_per_output: u32,
    pub max_extra_currencies_per_message: u16,
    pub max_extra_currencies_per_account: u16,
    pub max_code_upgrades_per_bucket: u16,

    pub max_message_execution_fuel: u64,
    pub max_bucket_execution_fuel: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "process-backend-experiment", derive(serde::Serialize, serde::Deserialize))]
pub struct AvmWasmConfig {
    pub memory_limit_bytes: u64,
    pub stack_limit_bytes: u64,
    pub max_tables: u32,
    pub max_table_elements: u32,
    pub max_memories: u32,
    pub max_instances_per_worker: u32,
    pub wasm_profile_id: u32,
    pub wasmtime_profile_hash: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "process-backend-experiment", derive(serde::Serialize, serde::Deserialize))]
pub struct AvmEconomicsConfig {
    pub shell_currency_id: u32,
    pub fuel_per_shell: u64,
    /// Fixed rejection fee in compute FUEL; absent in historical profiles.
    pub pre_wasm_rejection_fee_fuel: Option<std::num::NonZeroU64>,
    pub callback_fuel_fee_shells: u128,
    pub max_batch_min_fuel_fee_shells: u128,
    pub cross_dapp_message_fee_shells: u128,
    pub code_library_publication_fee_shells: u128,
    pub ui_name_reservation_fee_shells: u128,
    pub account_init_fee_shells: u128,
    pub storage_price_per_byte_second: u128,
    pub storage_unpaid_tx_freeze_threshold: u8,
    pub storage_unfreeze_requires_full_due_payment: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "process-backend-experiment", derive(serde::Serialize, serde::Deserialize))]
pub struct AvmCodeAdmissionConfig {
    pub max_code_size: u32,
    pub max_code_descriptor_size: u32,
    pub max_code_selection_record_size: u32,
    pub max_abi_bytes: u32,
    pub max_wasm_imports: u32,
    pub max_wasm_exports: u32,
    pub max_wasm_data_segments: u32,
    pub max_wasm_element_segments: u32,
    pub max_wasm_total_data_bytes: u32,
    pub max_functions: u32,
    pub max_globals: u32,
    pub max_tables: u32,
    pub max_memories: u32,
    pub max_br_table_targets: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "process-backend-experiment", derive(serde::Serialize, serde::Deserialize))]
pub struct AvmSystemConfig {
    pub network_id: [u8; 32],
    pub dns_system_dapp_id: [u8; 32],
    pub dns_name_package_id: [u8; 32],
    pub allow_unattributed_external_messages: bool,
    pub avm_block_proof_profile_id: u32,
    pub event_proof_tree_arity: u8,
    pub account_state_root_profile_id: u32,
    pub system_minters: Vec<SystemMinter>,
    pub owner_multisig: Option<([u8; 32], [u8; 32])>,
}

/// One system minter designation (system-mint-revision.md): the account at
/// `address` mints `currency_id` while it executes `selected_code_id`.
/// `address` is the `AccountAddress` pair `(dapp_id, account_id)`; the derived
/// order is the canonical `(dapp_id, account_id, selected_code_id, currency_id)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "process-backend-experiment", derive(serde::Serialize, serde::Deserialize))]
pub struct SystemMinter {
    pub address: ([u8; 32], [u8; 32]),
    pub selected_code_id: [u8; 32],
    pub currency_id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigSnapshot {
    pub config_hash: [u8; 32],
    pub config: AvmExecutionConfig,
    pub event_schema_profile: EventSchemaProfile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventSchemaProfile {
    pub schema_hash: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigValidationError {
    ZeroLimit(&'static str),
    InconsistentLimit { lower: &'static str, upper: &'static str },
    InvalidFixedValue(&'static str),
    UnsupportedWasmFeature(&'static str),
    InvalidEventSchemaProfile,
}

/// Validates the cross-field invariants required by the base AVM profile.
pub fn validate_config(config: &AvmExecutionConfig) -> Result<(), ConfigValidationError> {
    emit_boundary(VALIDATE_CONFIG_FUNCTION);

    let mut validation_steps = 0;
    macro_rules! require {
        ($condition:expr, $error:expr) => {{
            validation_steps += 1;
            if !$condition {
                return finish_validation(Err($error), validation_steps);
            }
        }};
    }

    require!(config.limits.max_body_size > 0, ConfigValidationError::ZeroLimit("max_body_size"));
    require!(
        config.limits.max_account_data_bytes > 0,
        ConfigValidationError::ZeroLimit("max_account_data_bytes")
    );
    require!(
        config.limits.max_message_execution_fuel > 0,
        ConfigValidationError::ZeroLimit("max_message_execution_fuel")
    );
    require!(
        config.limits.max_bucket_execution_fuel > 0,
        ConfigValidationError::ZeroLimit("max_bucket_execution_fuel")
    );
    require!(
        config.wasm.memory_limit_bytes > 0,
        ConfigValidationError::ZeroLimit("memory_limit_bytes")
    );

    let batch_io_bytes = u64::from(config.limits.max_batch_input_bytes)
        + u64::from(config.limits.max_batch_output_bytes);
    require!(
        batch_io_bytes < config.wasm.memory_limit_bytes,
        ConfigValidationError::InconsistentLimit {
            lower: "max_batch_input_bytes + max_batch_output_bytes",
            upper: "memory_limit_bytes",
        }
    );
    require!(
        u64::from(config.limits.max_message_output_bytes) < config.wasm.memory_limit_bytes,
        ConfigValidationError::InconsistentLimit {
            lower: "max_message_output_bytes",
            upper: "memory_limit_bytes",
        }
    );
    require!(
        u64::from(config.limits.max_event_value_bytes) <= config.limits.max_event_log_bytes,
        ConfigValidationError::InconsistentLimit {
            lower: "max_event_value_bytes",
            upper: "max_event_log_bytes",
        }
    );
    require!(
        config.limits.max_events_per_output <= config.limits.max_event_records,
        ConfigValidationError::InconsistentLimit {
            lower: "max_events_per_output",
            upper: "max_event_records",
        }
    );
    require!(
        config.limits.max_internal_event_ring_depth > 0,
        ConfigValidationError::ZeroLimit("max_internal_event_ring_depth")
    );
    require!(
        config.limits.max_produced_message_thread_slots == 256,
        ConfigValidationError::InvalidFixedValue("max_produced_message_thread_slots")
    );
    require!(
        u64::from(config.limits.max_internal_event_read_result_bytes)
            < config.wasm.memory_limit_bytes,
        ConfigValidationError::InconsistentLimit {
            lower: "max_internal_event_read_result_bytes",
            upper: "memory_limit_bytes",
        }
    );
    require!(
        config.limits.max_full_replace_account_bytes >= config.limits.max_inline_account_bytes,
        ConfigValidationError::InconsistentLimit {
            lower: "max_inline_account_bytes",
            upper: "max_full_replace_account_bytes",
        }
    );
    require!(
        config.code_admission.max_code_size > 0,
        ConfigValidationError::ZeroLimit("max_code_size")
    );
    require!(
        config.code_admission.max_wasm_total_data_bytes <= config.code_admission.max_code_size,
        ConfigValidationError::InconsistentLimit {
            lower: "max_wasm_total_data_bytes",
            upper: "max_code_size",
        }
    );
    require!(
        config.code_admission.max_wasm_element_segments > 0,
        ConfigValidationError::ZeroLimit("max_wasm_element_segments")
    );
    require!(
        config.economics.fuel_per_shell > 0,
        ConfigValidationError::ZeroLimit("fuel_per_shell")
    );
    require!(
        config.economics.storage_price_per_byte_second > 0,
        ConfigValidationError::ZeroLimit("storage_price_per_byte_second")
    );
    require!(
        config.wasm.wasm_profile_id == AVM_CORE_WASM_V2,
        ConfigValidationError::UnsupportedWasmFeature("wasm_profile_id")
    );
    require!(
        config.limits.max_event_value_bytes == 500,
        ConfigValidationError::InvalidFixedValue("max_event_value_bytes")
    );
    require!(
        config.limits.max_internal_event_ring_depth == 5,
        ConfigValidationError::InvalidFixedValue("max_internal_event_ring_depth")
    );
    require!(
        config.economics.shell_currency_id == 2,
        ConfigValidationError::InvalidFixedValue("shell_currency_id")
    );
    // The callback fee is one SHELL: every other fee is in the same unit.
    let fee_unit = config.economics.callback_fuel_fee_shells;
    require!(
        [BARE_CALLBACK_FUEL_FEE, whole_shells(1)].contains(&fee_unit),
        ConfigValidationError::InvalidFixedValue("callback_fuel_fee_shells")
    );
    require!(
        config.economics.cross_dapp_message_fee_shells == fee_unit,
        ConfigValidationError::InvalidFixedValue("cross_dapp_message_fee_shells")
    );
    require!(
        config.economics.code_library_publication_fee_shells == 1_000 * fee_unit,
        ConfigValidationError::InvalidFixedValue("code_library_publication_fee_shells")
    );
    require!(
        config.economics.ui_name_reservation_fee_shells == 10 * fee_unit,
        ConfigValidationError::InvalidFixedValue("ui_name_reservation_fee_shells")
    );
    require!(
        config.economics.storage_unfreeze_requires_full_due_payment,
        ConfigValidationError::InvalidFixedValue("storage_unfreeze_requires_full_due_payment")
    );
    require!(
        config.limits.max_account_chunk_bytes > 0,
        ConfigValidationError::ZeroLimit("max_account_chunk_bytes")
    );
    // avm-config.md step 29: chunk 0 carries the 33-byte image header (flags
    // + `selected_code_id`) in its first range (avm-block.md).
    require!(
        config.limits.max_account_chunk_bytes >= 33,
        ConfigValidationError::InconsistentLimit {
            lower: "CHUNK_ZERO_HEADER_LEN",
            upper: "max_account_chunk_bytes",
        }
    );
    require!(
        config.limits.max_account_chunks_per_account > 0,
        ConfigValidationError::ZeroLimit("max_account_chunks_per_account")
    );
    require!(
        config.economics.account_init_fee_shells == 10 * fee_unit,
        ConfigValidationError::InvalidFixedValue("account_init_fee_shells")
    );
    require!(
        matches!(config.system.account_state_root_profile_id, 1 | 2),
        ConfigValidationError::InvalidFixedValue("account_state_root_profile_id")
    );

    require!(
        ACCOUNT_IMAGE_BASE_BYTES
            + EXTRA_CURRENCY_BYTES * u64::from(config.limits.max_extra_currencies_per_account)
            + 24
            + u64::from(config.limits.max_account_data_bytes)
            <= u64::from(u32::MAX),
        ConfigValidationError::InconsistentLimit {
            lower: "39 + 20 * max_extra_currencies_per_account + 24 + max_account_data_bytes",
            upper: "u32::MAX",
        }
    );

    // The three-phase code deploy predicates of avm-config.md, appended so that
    // every earlier predicate keeps its precedence.
    let limits = &config.limits;
    let max_code_deploy_body_size = u64::from(limits.max_code_deploy_body_size);
    let max_code_deploy_message_bytes = EXTERNAL_MESSAGE_FRAME_BYTES
        + EXTRA_CURRENCY_BYTES * u64::from(limits.max_extra_currencies_per_message)
        + max_code_deploy_body_size;
    require!(
        limits.code_deploy_window_seconds >= 1,
        ConfigValidationError::ZeroLimit("code_deploy_window_seconds")
    );
    require!(
        config.code_admission.max_functions <= MAX_DEPLOY_FUNCTION_COUNT,
        ConfigValidationError::InconsistentLimit {
            lower: "max_functions",
            upper: "AvmDeployBody.function_count u16 range",
        }
    );
    require!(
        config.code_admission.max_br_table_targets <= MAX_COMPILABLE_BR_TABLE_TARGETS,
        ConfigValidationError::InconsistentLimit {
            lower: "max_br_table_targets",
            upper: "65_520 compilable br_table targets",
        }
    );
    require!(
        u64::from(config.code_admission.max_code_size) + DEPLOY_BODY_HEADER_BYTES
            <= max_code_deploy_body_size,
        ConfigValidationError::InconsistentLimit {
            lower: "max_code_size + 288",
            upper: "max_code_deploy_body_size",
        }
    );
    require!(
        MESSAGE_INPUT_FIXED_BYTES
            + EXTRA_CURRENCY_BYTES * u64::from(limits.max_extra_currencies_per_account)
            + max_code_deploy_message_bytes
            <= u64::from(limits.max_code_deploy_input_bytes),
        ConfigValidationError::InconsistentLimit {
            lower: "largest code deploy init MessageInput",
            upper: "max_code_deploy_input_bytes",
        }
    );
    // The account `data` of a `MessageInput` does not count against
    // `max_input_bytes`, so the largest one and its output must fit guest
    // memory together (avm-config.md, account data limit revision).
    require!(
        u64::from(limits.max_input_bytes)
            + u64::from(limits.max_account_data_bytes)
            + u64::from(limits.max_message_output_bytes)
            < config.wasm.memory_limit_bytes,
        ConfigValidationError::InconsistentLimit {
            lower: "max_input_bytes + max_account_data_bytes + max_message_output_bytes",
            upper: "memory_limit_bytes",
        }
    );
    // A one-message `BatchInput` of an account at its data limit fits: the
    // largest batch message is internal, without callback sections or deploy.
    let max_batch_message_bytes = INTERNAL_MESSAGE_HEADER_BYTES
        + 4
        + INTERNAL_EVENT_READ_BYTES * u64::from(limits.max_internal_event_reads)
        + EXTRA_CURRENCY_BYTES * u64::from(limits.max_extra_currencies_per_message)
        + u64::from(limits.max_body_size);
    require!(
        BATCH_INPUT_FIXED_BYTES
            + EXTRA_CURRENCY_BYTES * u64::from(limits.max_extra_currencies_per_account)
            + 4
            + u64::from(limits.max_account_data_bytes)
            + 4
            + 8
            + max_batch_message_bytes
            + 4
            + u64::from(limits.max_internal_event_read_result_bytes)
            <= u64::from(limits.max_batch_input_bytes),
        ConfigValidationError::InconsistentLimit {
            lower: "largest one-message BatchInput",
            upper: "max_batch_input_bytes",
        }
    );
    if let Some((dapp, account)) = config.system.owner_multisig {
        require!(
            config.fee_unit() == whole_shells(1) && dapp != [0; 32] && account != [0; 32],
            ConfigValidationError::InvalidFixedValue("owner_multisig")
        );
    }
    // The designation list is canonical: its `u16` count holds it, and it is
    // strictly ascending, so sorted and unique (system-mint-revision.md).
    let minters = &config.system.system_minters;
    require!(
        minters.len() <= usize::from(u16::MAX) && minters.windows(2).all(|pair| pair[0] < pair[1]),
        ConfigValidationError::InvalidFixedValue("system_minters")
    );
    // The one of an AccountBatch unit runs under at most the message allowance,
    // so it always fits the unit allowance (avm-config.md "Limits").
    require!(
        limits.max_bucket_execution_fuel >= limits.max_message_execution_fuel,
        ConfigValidationError::InconsistentLimit {
            lower: "max_message_execution_fuel",
            upper: "max_bucket_execution_fuel",
        }
    );
    finish_validation(Ok(()), validation_steps)
}

/// Checked canonical CodeDeploy image bound, shared with the account codec.
/// The image uses default rent and the address's ordinary balance collection.
pub fn checked_max_code_deploy_account_image_len(limits: &AvmLimits) -> Option<u64> {
    EXTRA_CURRENCY_BYTES
        .checked_mul(u64::from(limits.max_extra_currencies_per_account))?
        .checked_add(ACCOUNT_IMAGE_BASE_BYTES)?
        .checked_add(max_code_deploy_account_data_bytes(limits))
}

/// Largest `data` of a code deploy account: the 140 fixed `CodeDeployState` bytes and one
/// full envelope of an external code deploy, its largest message with a BM token
/// (`addressing-and-account-state.md`).
pub fn max_code_deploy_account_data_bytes(limits: &AvmLimits) -> u64 {
    CODE_DEPLOY_STATE_FIXED_BYTES
        + EXTERNAL_MESSAGE_FRAME_BYTES
        + EXTRA_CURRENCY_BYTES * u64::from(limits.max_extra_currencies_per_message)
        + u64::from(limits.max_code_deploy_body_size)
        + BM_AUTH_TOKEN_BYTES
}

/// Encodes every configuration and schema-profile field in canonical order.
pub fn canonical_encode_config(
    config: &AvmExecutionConfig,
    event_schema_profile: &EventSchemaProfile,
) -> Vec<u8> {
    emit_boundary(CANONICAL_ENCODE_CONFIG_FUNCTION);

    let rejection_fee = config.economics.pre_wasm_rejection_fee_fuel;
    let minters = &config.system.system_minters;
    let encoded_len = CANONICAL_CONFIG_LEN
        + usize::from(rejection_fee.is_some()) * 8
        + minters.len() * SYSTEM_MINTER_LEN
        + usize::from(config.system.owner_multisig.is_some()) * 64;
    let mut encoded = Vec::with_capacity(encoded_len);
    let limits = &config.limits;

    push_u32(&mut encoded, limits.max_input_bytes);
    push_u32(&mut encoded, limits.max_body_size);
    push_u32(&mut encoded, limits.max_code_deploy_input_bytes);
    push_u32(&mut encoded, limits.max_code_deploy_body_size);
    push_u32(&mut encoded, limits.code_deploy_window_seconds);
    push_u32(&mut encoded, limits.max_account_reads);
    push_u32(&mut encoded, limits.max_dirty_accounts);
    push_u32(&mut encoded, limits.max_account_inbox_messages);
    push_u64(&mut encoded, limits.max_account_inbox_bytes);
    push_u32(&mut encoded, limits.max_account_outbox_messages);
    push_u64(&mut encoded, limits.max_account_outbox_bytes);
    push_u64(&mut encoded, limits.max_account_read_bytes);
    push_u64(&mut encoded, limits.max_account_write_bytes);
    push_u32(&mut encoded, limits.max_inline_account_bytes);
    push_u32(&mut encoded, limits.max_full_replace_account_bytes);
    push_u32(&mut encoded, limits.max_account_chunk_bytes);
    push_u32(&mut encoded, limits.max_account_chunks_per_account);
    push_u32(&mut encoded, limits.max_state_trie_updates);
    push_u32(&mut encoded, limits.max_account_data_bytes);
    push_u16(&mut encoded, limits.max_ui_name_bytes);
    push_u32(&mut encoded, limits.max_batch_input_bytes);
    push_u32(&mut encoded, limits.max_batch_output_bytes);
    push_u32(&mut encoded, limits.max_message_output_bytes);
    push_u32(&mut encoded, limits.max_account_patch_bytes);
    push_u16(&mut encoded, limits.max_account_patch_ranges);
    push_u16(&mut encoded, limits.max_produced_message_thread_slots);
    push_u32(&mut encoded, limits.max_outbound_messages);
    push_u64(&mut encoded, limits.max_outbound_bytes);
    push_u32(&mut encoded, limits.max_event_records);
    push_u64(&mut encoded, limits.max_event_log_bytes);
    push_u32(&mut encoded, limits.max_events_per_output);
    push_u32(&mut encoded, limits.max_event_value_bytes);
    push_u8(&mut encoded, limits.max_internal_event_ring_depth);
    push_u32(&mut encoded, limits.max_internal_event_classes_per_account);
    push_u64(&mut encoded, limits.max_internal_event_ring_bytes_per_account);
    push_u16(&mut encoded, limits.max_internal_event_reads);
    push_u32(&mut encoded, limits.max_internal_event_read_result_bytes);
    push_u16(&mut encoded, limits.max_dns_record_key_bytes);
    push_u16(&mut encoded, limits.max_event_fields);
    push_u16(&mut encoded, limits.max_event_field_name_bytes);
    push_u16(&mut encoded, limits.max_event_topics);
    push_u16(&mut encoded, limits.max_event_name_bytes);
    push_u16(&mut encoded, limits.max_event_topic_bytes);
    push_u64(&mut encoded, limits.max_event_capnp_traversal_words);
    push_u16(&mut encoded, limits.max_event_capnp_pointer_depth);
    push_u32(&mut encoded, limits.max_event_capnp_list_elements);
    push_u32(&mut encoded, limits.max_callback_requests_per_output);
    push_u16(&mut encoded, limits.max_extra_currencies_per_message);
    push_u16(&mut encoded, limits.max_extra_currencies_per_account);
    push_u16(&mut encoded, limits.max_code_upgrades_per_bucket);
    push_u64(&mut encoded, limits.max_message_execution_fuel);
    push_u64(&mut encoded, limits.max_bucket_execution_fuel);

    let wasm = &config.wasm;
    push_u64(&mut encoded, wasm.memory_limit_bytes);
    push_u64(&mut encoded, wasm.stack_limit_bytes);
    push_u32(&mut encoded, wasm.max_tables);
    push_u32(&mut encoded, wasm.max_table_elements);
    push_u32(&mut encoded, wasm.max_memories);
    push_u32(&mut encoded, wasm.max_instances_per_worker);
    push_u32(&mut encoded, wasm.wasm_profile_id);
    encoded.extend_from_slice(&wasm.wasmtime_profile_hash);

    let code_admission = &config.code_admission;
    push_u32(&mut encoded, code_admission.max_code_size);
    push_u32(&mut encoded, code_admission.max_code_descriptor_size);
    push_u32(&mut encoded, code_admission.max_code_selection_record_size);
    push_u32(&mut encoded, code_admission.max_abi_bytes);
    push_u32(&mut encoded, code_admission.max_wasm_imports);
    push_u32(&mut encoded, code_admission.max_wasm_exports);
    push_u32(&mut encoded, code_admission.max_wasm_data_segments);
    push_u32(&mut encoded, code_admission.max_wasm_element_segments);
    push_u32(&mut encoded, code_admission.max_wasm_total_data_bytes);
    push_u32(&mut encoded, code_admission.max_functions);
    push_u32(&mut encoded, code_admission.max_globals);
    push_u32(&mut encoded, code_admission.max_tables);
    push_u32(&mut encoded, code_admission.max_memories);
    push_u32(&mut encoded, code_admission.max_br_table_targets);

    let economics = &config.economics;
    push_u32(&mut encoded, economics.shell_currency_id);
    push_u64(&mut encoded, economics.fuel_per_shell);
    if let Some(fee) = rejection_fee {
        push_u64(&mut encoded, fee.get());
    }
    push_u128(&mut encoded, economics.callback_fuel_fee_shells);
    push_u128(&mut encoded, economics.max_batch_min_fuel_fee_shells);
    push_u128(&mut encoded, economics.cross_dapp_message_fee_shells);
    push_u128(&mut encoded, economics.code_library_publication_fee_shells);
    push_u128(&mut encoded, economics.ui_name_reservation_fee_shells);
    push_u128(&mut encoded, economics.account_init_fee_shells);
    push_u128(&mut encoded, economics.storage_price_per_byte_second);
    push_u8(&mut encoded, economics.storage_unpaid_tx_freeze_threshold);
    push_bool(&mut encoded, economics.storage_unfreeze_requires_full_due_payment);

    let system = &config.system;
    encoded.extend_from_slice(&system.network_id);
    encoded.extend_from_slice(&system.dns_system_dapp_id);
    encoded.extend_from_slice(&system.dns_name_package_id);
    push_bool(&mut encoded, system.allow_unattributed_external_messages);
    push_u32(&mut encoded, system.avm_block_proof_profile_id);
    push_u8(&mut encoded, system.event_proof_tree_arity);
    push_u32(&mut encoded, system.account_state_root_profile_id);
    // `validate_config` bounds the count by `u16`, the precondition of this encoder.
    push_u16(&mut encoded, u16::try_from(minters.len()).unwrap_or(u16::MAX));
    for minter in minters {
        encoded.extend_from_slice(&minter.address.0);
        encoded.extend_from_slice(&minter.address.1);
        encoded.extend_from_slice(&minter.selected_code_id);
        push_u32(&mut encoded, minter.currency_id);
    }

    if let Some((dapp, account)) = system.owner_multisig {
        encoded.extend_from_slice(&dapp);
        encoded.extend_from_slice(&account);
    }
    encoded.extend_from_slice(&event_schema_profile.schema_hash);

    debug_assert_eq!(encoded.len(), encoded_len);
    emit_encoding_counters(encoded.len() as u64);
    encoded
}

/// Hashes the canonical configuration bytes in the config domain.
pub fn config_hash(
    config: &AvmExecutionConfig,
    event_schema_profile: &EventSchemaProfile,
) -> [u8; 32] {
    emit_boundary(CONFIG_HASH_FUNCTION);

    let encoded = canonical_encode_config(config, event_schema_profile);
    avm_canonical::hash_domain(HashDomain::Config, &encoded)
}

/// Validates and freezes one active AVM configuration and event schema profile.
pub fn snapshot(
    config: AvmExecutionConfig,
    event_schema_profile: EventSchemaProfile,
    expected_event_schema_hash: [u8; 32],
) -> Result<ConfigSnapshot, ConfigValidationError> {
    emit_boundary(SNAPSHOT_FUNCTION);

    if let Err(error) = validate_config(&config) {
        emit_error(SNAPSHOT_FUNCTION, &error);
        return Err(error);
    }
    if event_schema_profile.schema_hash != expected_event_schema_hash {
        let error = ConfigValidationError::InvalidEventSchemaProfile;
        emit_error(SNAPSHOT_FUNCTION, &error);
        return Err(error);
    }

    let hash = config_hash(&config, &event_schema_profile);
    Ok(ConfigSnapshot { config_hash: hash, config, event_schema_profile })
}

/// Returns the network execution config: the base profile with the working
/// message and bucket compute FUEL defaults of `fuel-model-revision.md`.
/// The fees are those of the rules 1.0 and 1.1 (`AvmEconomicsConfig::set_fee_unit`).
/// `wasmtime_profile_hash` binds the exact Wasmtime profile the caller loads.
pub fn network_execution_config(wasmtime_profile_hash: [u8; 32]) -> AvmExecutionConfig {
    AvmExecutionConfig {
        legacy_balance_rules: false,
        limits: AvmLimits {
            max_input_bytes: 1_048_576,
            max_body_size: 65_536,
            max_code_deploy_input_bytes: 3_276_800,
            max_code_deploy_body_size: 3_145_728,
            code_deploy_window_seconds: 120,
            max_account_reads: 1_024,
            max_dirty_accounts: 1_024,
            max_account_inbox_messages: 4_096,
            max_account_inbox_bytes: 8_388_608,
            max_account_outbox_messages: 4_096,
            max_account_outbox_bytes: 8_388_608,
            max_account_read_bytes: 16_777_216,
            max_account_write_bytes: 16_777_216,
            max_inline_account_bytes: 16_384,
            max_full_replace_account_bytes: 65_536,
            max_account_chunk_bytes: 65_536,
            max_account_chunks_per_account: 256,
            max_state_trie_updates: 16_384,
            // avm-config.md.
            max_account_data_bytes: 4_194_304,
            max_ui_name_bytes: 128,
            // avm-config.md.
            max_batch_input_bytes: 6_291_456,
            max_batch_output_bytes: 4_194_304,
            max_message_output_bytes: 1_048_576,
            max_account_patch_bytes: 262_144,
            max_account_patch_ranges: 512,
            max_produced_message_thread_slots: 256,
            max_outbound_messages: 1_024,
            max_outbound_bytes: 8_388_608,
            max_event_records: 4_096,
            max_event_log_bytes: 1_048_576,
            max_events_per_output: 256,
            max_event_value_bytes: 500,
            max_internal_event_ring_depth: 5,
            max_internal_event_classes_per_account: 64,
            max_internal_event_ring_bytes_per_account: 262_144,
            max_internal_event_reads: 128,
            max_internal_event_read_result_bytes: 262_144,
            max_dns_record_key_bytes: 256,
            max_event_fields: 32,
            max_event_field_name_bytes: 64,
            max_event_topics: 8,
            max_event_name_bytes: 64,
            max_event_topic_bytes: 64,
            max_event_capnp_traversal_words: 1_048_576,
            max_event_capnp_pointer_depth: 32,
            max_event_capnp_list_elements: 65_536,
            max_callback_requests_per_output: 16,
            max_extra_currencies_per_message: 8,
            max_extra_currencies_per_account: 64,
            max_code_upgrades_per_bucket: 4,
            max_message_execution_fuel: 1_031_871_955,
            max_bucket_execution_fuel: 1_031_871_955,
        },
        wasm: AvmWasmConfig {
            memory_limit_bytes: 33_554_432,
            stack_limit_bytes: 1_048_576,
            max_tables: 1,
            max_table_elements: 65_536,
            max_memories: 1,
            max_instances_per_worker: 64,
            wasm_profile_id: AVM_CORE_WASM_V2,
            wasmtime_profile_hash,
        },
        code_admission: AvmCodeAdmissionConfig {
            max_code_size: 3_145_440,
            max_code_descriptor_size: 8_192,
            max_code_selection_record_size: 4_096,
            max_abi_bytes: 65_536,
            max_wasm_imports: 0,
            max_wasm_exports: 64,
            max_wasm_data_segments: 64,
            max_wasm_element_segments: 16,
            max_wasm_total_data_bytes: 1_048_576,
            max_functions: 20_000,
            max_globals: 1_024,
            max_tables: 1,
            max_memories: 1,
            max_br_table_targets: 65_520,
        },
        economics: AvmEconomicsConfig {
            shell_currency_id: 2,
            fuel_per_shell: 1_000_000,
            pre_wasm_rejection_fee_fuel: std::num::NonZeroU64::new(3_000_000),
            callback_fuel_fee_shells: 1,
            max_batch_min_fuel_fee_shells: 1_000,
            cross_dapp_message_fee_shells: 1,
            code_library_publication_fee_shells: 1_000,
            ui_name_reservation_fee_shells: 10,
            account_init_fee_shells: 10,
            storage_price_per_byte_second: 1,
            storage_unpaid_tx_freeze_threshold: 3,
            storage_unfreeze_requires_full_due_payment: true,
        },
        system: AvmSystemConfig {
            network_id: [0x22; 32],
            dns_system_dapp_id: [0x33; 32],
            dns_name_package_id: [0x44; 32],
            // An external code deploy pays its publication fee from the funding of
            // its address, so it needs no BM token (`avm-config.md`).
            allow_unattributed_external_messages: true,
            avm_block_proof_profile_id: 1,
            event_proof_tree_arity: 16,
            account_state_root_profile_id: 2,
            // No account mints in the launch profile (system-mint-revision.md).
            system_minters: Vec::new(),
            owner_multisig: None,
        },
    }
}

/// Canonical fixtures shared by this crate's executable contract tests.
pub mod fixtures {
    use super::AvmCodeAdmissionConfig;
    use super::AvmEconomicsConfig;
    use super::AvmExecutionConfig;
    use super::AvmLimits;
    use super::AvmSystemConfig;
    use super::AvmWasmConfig;
    use super::EventSchemaProfile;
    use super::AVM_CORE_WASM_V2;

    /// Returns the fully explicit base AVM execution profile.
    pub fn valid_core_profile_minimal() -> AvmExecutionConfig {
        AvmExecutionConfig {
            legacy_balance_rules: false,
            limits: AvmLimits {
                max_input_bytes: 1_048_576,
                max_body_size: 65_536,
                max_code_deploy_input_bytes: 3_276_800,
                max_code_deploy_body_size: 3_145_728,
                code_deploy_window_seconds: 120,
                max_account_reads: 1_024,
                max_dirty_accounts: 1_024,
                max_account_inbox_messages: 4_096,
                max_account_inbox_bytes: 8_388_608,
                max_account_outbox_messages: 4_096,
                max_account_outbox_bytes: 8_388_608,
                max_account_read_bytes: 16_777_216,
                max_account_write_bytes: 16_777_216,
                max_inline_account_bytes: 16_384,
                max_full_replace_account_bytes: 65_536,
                max_account_chunk_bytes: 65_536,
                max_account_chunks_per_account: 256,
                max_state_trie_updates: 16_384,
                max_account_data_bytes: 1_048_576,
                max_ui_name_bytes: 128,
                max_batch_input_bytes: 4_194_304,
                max_batch_output_bytes: 4_194_304,
                max_message_output_bytes: 1_048_576,
                max_account_patch_bytes: 262_144,
                max_account_patch_ranges: 512,
                max_produced_message_thread_slots: 256,
                max_outbound_messages: 1_024,
                max_outbound_bytes: 8_388_608,
                max_event_records: 4_096,
                max_event_log_bytes: 1_048_576,
                max_events_per_output: 256,
                max_event_value_bytes: 500,
                max_internal_event_ring_depth: 5,
                max_internal_event_classes_per_account: 64,
                max_internal_event_ring_bytes_per_account: 262_144,
                max_internal_event_reads: 128,
                max_internal_event_read_result_bytes: 262_144,
                max_dns_record_key_bytes: 256,
                max_event_fields: 32,
                max_event_field_name_bytes: 64,
                max_event_topics: 8,
                max_event_name_bytes: 64,
                max_event_topic_bytes: 64,
                max_event_capnp_traversal_words: 1_048_576,
                max_event_capnp_pointer_depth: 32,
                max_event_capnp_list_elements: 65_536,
                max_callback_requests_per_output: 16,
                max_extra_currencies_per_message: 8,
                max_extra_currencies_per_account: 64,
                max_code_upgrades_per_bucket: 4,
                max_message_execution_fuel: 10_000_000,
                max_bucket_execution_fuel: 100_000_000,
            },
            wasm: AvmWasmConfig {
                memory_limit_bytes: 33_554_432,
                stack_limit_bytes: 1_048_576,
                max_tables: 1,
                max_table_elements: 65_536,
                max_memories: 1,
                max_instances_per_worker: 64,
                wasm_profile_id: AVM_CORE_WASM_V2,
                wasmtime_profile_hash: [0x11; 32],
            },
            code_admission: AvmCodeAdmissionConfig {
                max_code_size: 3_145_440,
                max_code_descriptor_size: 8_192,
                max_code_selection_record_size: 4_096,
                max_abi_bytes: 65_536,
                max_wasm_imports: 0,
                max_wasm_exports: 64,
                max_wasm_data_segments: 64,
                max_wasm_element_segments: 16,
                max_wasm_total_data_bytes: 1_048_576,
                max_functions: 20_000,
                max_globals: 1_024,
                max_tables: 1,
                max_memories: 1,
                max_br_table_targets: 65_520,
            },
            economics: AvmEconomicsConfig {
                shell_currency_id: 2,
                fuel_per_shell: 1_000_000,
                pre_wasm_rejection_fee_fuel: None,
                callback_fuel_fee_shells: 1,
                max_batch_min_fuel_fee_shells: 1_000,
                cross_dapp_message_fee_shells: 1,
                code_library_publication_fee_shells: 1_000,
                ui_name_reservation_fee_shells: 10,
                account_init_fee_shells: 10,
                storage_price_per_byte_second: 1,
                storage_unpaid_tx_freeze_threshold: 3,
                storage_unfreeze_requires_full_due_payment: true,
            },
            system: AvmSystemConfig {
                network_id: [0x22; 32],
                dns_system_dapp_id: [0x33; 32],
                dns_name_package_id: [0x44; 32],
                allow_unattributed_external_messages: false,
                avm_block_proof_profile_id: 1,
                event_proof_tree_arity: 16,
                account_state_root_profile_id: 2,
                system_minters: Vec::new(),
                owner_multisig: None,
            },
        }
    }

    /// Returns the active event schema profile pinned by the protocol authority.
    pub fn active_event_schema_profile() -> EventSchemaProfile {
        EventSchemaProfile {
            schema_hash: [
                0x37, 0x37, 0x12, 0x2b, 0x7e, 0x6b, 0x58, 0xc5, 0x6f, 0x96, 0x22, 0x50, 0x0a, 0xaf,
                0x71, 0xc3, 0xab, 0xe6, 0xb6, 0x43, 0x2e, 0xa7, 0x26, 0xf3, 0x95, 0x8b, 0xfb, 0x4b,
                0x94, 0xff, 0xde, 0x98,
            ],
        }
    }
}

fn finish_validation(
    result: Result<(), ConfigValidationError>,
    validation_steps: u64,
) -> Result<(), ConfigValidationError> {
    emit_validation_counters(validation_steps);
    if let Err(error) = &result {
        emit_error(VALIDATE_CONFIG_FUNCTION, error);
    }
    result
}

#[inline]
fn push_u8(encoded: &mut Vec<u8>, value: u8) {
    encoded.push(value);
}

#[inline]
fn push_u16(encoded: &mut Vec<u8>, value: u16) {
    encoded.extend_from_slice(&value.to_le_bytes());
}

#[inline]
fn push_u32(encoded: &mut Vec<u8>, value: u32) {
    encoded.extend_from_slice(&value.to_le_bytes());
}

#[inline]
fn push_u64(encoded: &mut Vec<u8>, value: u64) {
    encoded.extend_from_slice(&value.to_le_bytes());
}

#[inline]
fn push_u128(encoded: &mut Vec<u8>, value: u128) {
    encoded.extend_from_slice(&value.to_le_bytes());
}

#[inline]
fn push_bool(encoded: &mut Vec<u8>, value: bool) {
    encoded.push(u8::from(value));
}

#[inline]
fn emit_boundary(function_id: &'static str) {
    tracing::event!(
        target: "avm.config",
        tracing::Level::TRACE,
        function_id = function_id
    );
}

#[inline]
fn emit_error(function_id: &'static str, error: &ConfigValidationError) {
    tracing::event!(
        target: "avm.config",
        tracing::Level::ERROR,
        function_id = function_id,
        error_code = error_code(error)
    );
}

#[inline]
fn emit_validation_counters(validation_step_count: u64) {
    tracing::event!(
        target: "avm.config",
        tracing::Level::TRACE,
        function_id = VALIDATE_CONFIG_FUNCTION,
        validation_step_count = validation_step_count,
        allocation_count = 0_u64
    );
}

#[inline]
fn emit_encoding_counters(bytes_encoded: u64) {
    tracing::event!(
        target: "avm.config",
        tracing::Level::TRACE,
        function_id = CANONICAL_ENCODE_CONFIG_FUNCTION,
        bytes_encoded = bytes_encoded,
        allocation_count = 1_u64
    );
}

const fn error_code(error: &ConfigValidationError) -> &'static str {
    match error {
        ConfigValidationError::ZeroLimit(_) => "ZeroLimit",
        ConfigValidationError::InconsistentLimit { .. } => "InconsistentLimit",
        ConfigValidationError::InvalidFixedValue(_) => "InvalidFixedValue",
        ConfigValidationError::UnsupportedWasmFeature(_) => "UnsupportedWasmFeature",
        ConfigValidationError::InvalidEventSchemaProfile => "InvalidEventSchemaProfile",
    }
}
