#![forbid(unsafe_code)]

//! Production-owned AVM account metadata and immutable routing views.

mod records;
#[cfg(test)]
use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(test)]
use avm_canonical::multi_map_root;
use avm_canonical::CompactMultiMapSnapshot;
use avm_canonical::MultiMapEntry;
use avm_canonical::MultiMapSnapshot;
use avm_canonical::MultiMapUpdate;
use avm_config::ConfigSnapshot;
#[cfg(feature = "timing")]
use avm_types::receive_timing::Clock as ReceiveClock;
#[cfg(feature = "timing")]
use avm_types::receive_timing::Context as ReceiveContext;
use avm_types::AccountAddress;
use avm_types::AccountHash;
use avm_types::AvmAmount;
use avm_types::SelectedCodeId;
use avm_types::ThreadId;
use imbl::OrdMap;
use records::AccountRecords;

/// Canonical account metadata committed below one account-address key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountInfo {
    pub address: AccountAddress,
    pub account_hash: AccountHash,
    pub last_trans_lt: u64,
    pub selected_code_id: Option<SelectedCodeId>,
    pub flags: u32,
    pub storage_last_paid: u32,
    pub storage_due_payment: u128,
    pub storage_unpaid_tx_count: u8,
}

/// Runtime-only existing-value view paired with an account-index lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeployFundingView<'a> {
    pub extra: &'a [(u32, AvmAmount)],
}

/// One ordered batch of account metadata and matching deploy funding views.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountInfoBatch<'a> {
    pub records: Vec<Option<AccountInfo>>,
    pub deploy_funding: Vec<DeployFundingView<'a>>,
}

/// The three roots that form the AVM state commitment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AvmStateCommitment {
    pub account_state_root: [u8; 32],
    pub code_registry_root: [u8; 32],
    pub internal_event_ring_root: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountInfoOp {
    Set,
    Delete,
    Freeze,
    Unfreeze,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountInfoUpdate {
    pub address: AccountAddress,
    pub op: AccountInfoOp,
    pub previous_account_hash: Option<AccountHash>,
    pub body_delta_index: Option<u32>,
    pub last_trans_lt: u64,
    pub next_info: Option<AccountInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyAccountInfo {
    pub address: AccountAddress,
    pub op: AccountInfoOp,
    pub body_delta_index: Option<u32>,
    pub last_trans_lt: u64,
    pub next_info: Option<AccountInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutingBlockContext {
    pub thread_id: ThreadId,
    pub parent_state_id: [u8; 32],
    pub block_lt: u64,
    pub block_time: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadRouting {
    pub thread_id: ThreadId,
    pub routing_epoch: u64,
}

/// Immutable routing view selected once for one production attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvmRoutingView {
    pub view_id: [u8; 32],
    pub current_thread_id: ThreadId,
    pub routing_epoch: u64,
    routes: RoutingRules,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RoutingRules {
    Dapps(Arc<std::collections::BTreeMap<[u8; 32], ThreadId>>),
    Addresses(Arc<[AddressRoutingRule]>),
}

#[derive(Debug, PartialEq, Eq)]
struct AddressRoutingRule {
    mask: [u64; 8],
    value: [u64; 8],
    thread_id: ThreadId,
}

fn routing_words(bytes: [u8; 64]) -> [u64; 8] {
    std::array::from_fn(|index| {
        u64::from_le_bytes(bytes[index * 8..index * 8 + 8].try_into().expect("fixed routing word"))
    })
}

impl AvmRoutingView {
    /// Retains native rules in first-match order, including the native default.
    /// Each tuple contains meaningful bits, match value and destination thread.
    pub fn from_address_rules(
        view_id: [u8; 32],
        current_thread_id: ThreadId,
        routing_epoch: u64,
        rules: Vec<([u8; 64], [u8; 64], ThreadId)>,
    ) -> Self {
        const FUNCTION: &str = "avm-state-index.from_address_rules";
        avm_types::emit_diagnostic("avm.state_index", FUNCTION, || avm_types::DiagRecord {
            target: "avm.state_index",
            function_id: FUNCTION,
            run_id: None,
            block_id: None,
            stage_id: None,
            worker_id: None,
            account_address: None,
            message_hash: None,
            queue_seq: None,
            code_hash: None,
            error_code: None,
            counter_id: None,
            counter_value: None,
        });
        let rules = rules
            .into_iter()
            .map(|(mask, value, thread_id)| {
                let mask = routing_words(mask);
                let value = routing_words(value);
                AddressRoutingRule {
                    value: std::array::from_fn(|index| value[index] & mask[index]),
                    mask,
                    thread_id,
                }
            })
            .collect();
        Self { view_id, current_thread_id, routing_epoch, routes: RoutingRules::Addresses(rules) }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvmStateSnapshot {
    retained: Arc<RetainedAvmStateSnapshot>,
    block_context: RoutingBlockContext,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RetainedAvmStateSnapshot {
    infos: Arc<AccountRecords<AccountInfo>>,
    funding: Arc<AccountRecords<CommittedFunding>>,
    /// The local code deploy list, with the committed body version at each key.
    /// Successors share unchanged entries so discovery can use the map diff.
    code_deploy: OrdMap<[u8; 64], AccountHash>,
    commitment: AvmStateCommitment,
    routing_view: AvmRoutingView,
    account_state: AccountStateTree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AccountStateTree {
    Legacy(MultiMapSnapshot),
    Compact(CompactMultiMapSnapshot),
}

impl AccountStateTree {
    fn retain_ranges(
        &self,
        ranges: &[([u8; 64], Option<[u8; 64]>)],
    ) -> Result<Self, StateIndexError> {
        match self {
            Self::Legacy(tree) => tree.retain_account_ranges(ranges).map(Self::Legacy),
            Self::Compact(tree) => tree.retain_account_ranges(ranges).map(Self::Compact),
        }
        .map_err(|_| StateIndexError::RootUpdateFailed)
    }

    fn profile_id(&self) -> u32 {
        match self {
            Self::Legacy(_) => 1,
            Self::Compact(_) => 2,
        }
    }

    fn root(&self) -> [u8; 32] {
        match self {
            Self::Legacy(tree) => tree.root(),
            Self::Compact(tree) => tree.root(),
        }
    }

    fn entry_count(&self) -> usize {
        match self {
            Self::Legacy(tree) => tree.entry_count(),
            Self::Compact(tree) => tree.entry_count(),
        }
    }

    fn apply(&self, updates: &[MultiMapUpdate<'_>]) -> Result<Self, StateIndexError> {
        match self {
            Self::Legacy(tree) => tree.apply(updates).map(Self::Legacy),
            Self::Compact(tree) => tree.apply(updates).map(Self::Compact),
        }
        .map_err(|_| StateIndexError::RootUpdateFailed)
    }

    fn edit(&self) -> Result<AccountStateEdit, StateIndexError> {
        match self {
            Self::Legacy(tree) => tree.edit_accounts().map(AccountStateEdit::Legacy),
            Self::Compact(tree) => tree.edit_accounts().map(AccountStateEdit::Compact),
        }
        .map_err(|_| StateIndexError::RootUpdateFailed)
    }
}

enum AccountStateEdit {
    Legacy(avm_canonical::AccountMapEdit<false>),
    Compact(avm_canonical::AccountMapEdit<true>),
}

impl AccountStateEdit {
    fn split_off(&mut self, key: [u8; 64]) -> Result<Self, StateIndexError> {
        match self {
            Self::Legacy(tree) => tree.split_off(key).map(Self::Legacy),
            Self::Compact(tree) => tree.split_off(key).map(Self::Compact),
        }
        .map_err(|_| StateIndexError::UnsortedDirtyAccounts)
    }

    fn append(&mut self, right: Self) -> Result<(), StateIndexError> {
        match (self, right) {
            (Self::Legacy(left), Self::Legacy(right)) => left.append(right),
            (Self::Compact(left), Self::Compact(right)) => left.append(right),
            _ => return Err(StateIndexError::RootUpdateFailed),
        }
        .map_err(|error| match error {
            avm_canonical::CanonicalError::DuplicateKey
            | avm_canonical::CanonicalError::UnsortedKeys => StateIndexError::UnsortedDirtyAccounts,
            _ => StateIndexError::RootUpdateFailed,
        })
    }

    fn push(
        &mut self,
        key: [u8; 64],
        change: Option<Option<&[u8]>>,
    ) -> Result<(), StateIndexError> {
        match self {
            Self::Legacy(tree) => tree.push(key, change),
            Self::Compact(tree) => tree.push(key, change),
        }
        .map_err(|error| match error {
            avm_canonical::CanonicalError::DuplicateKey
            | avm_canonical::CanonicalError::UnsortedKeys => StateIndexError::UnsortedDirtyAccounts,
            _ => StateIndexError::RootUpdateFailed,
        })
    }

    fn finish(self) -> Result<AccountStateTree, StateIndexError> {
        match self {
            Self::Legacy(tree) => tree.finish().map(AccountStateTree::Legacy),
            Self::Compact(tree) => tree.finish().map(AccountStateTree::Compact),
        }
        .map_err(|_| StateIndexError::RootUpdateFailed)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CommittedFunding {
    extra: Vec<(u32, AvmAmount)>,
}

impl TryFrom<(Vec<AccountInfo>, AvmStateCommitment, AvmRoutingView, &ConfigSnapshot)>
    for AvmStateSnapshot
{
    type Error = StateIndexError;

    fn try_from(
        (infos, commitment, routing_view, config): (
            Vec<AccountInfo>,
            AvmStateCommitment,
            AvmRoutingView,
            &ConfigSnapshot,
        ),
    ) -> Result<Self, Self::Error> {
        Self::try_from((infos, Vec::new(), commitment, routing_view, config))
    }
}

impl
    TryFrom<(
        Vec<AccountInfo>,
        Vec<(AccountAddress, Vec<(u32, AvmAmount)>)>,
        AvmStateCommitment,
        AvmRoutingView,
        &ConfigSnapshot,
    )> for AvmStateSnapshot
{
    type Error = StateIndexError;

    fn try_from(
        (infos, funding, commitment, routing_view, config): (
            Vec<AccountInfo>,
            Vec<(AccountAddress, Vec<(u32, AvmAmount)>)>,
            AvmStateCommitment,
            AvmRoutingView,
            &ConfigSnapshot,
        ),
    ) -> Result<Self, Self::Error> {
        Self::from_account_metadata(infos, funding, commitment, routing_view, config)
    }
}

impl AvmStateSnapshot {
    fn from_account_metadata(
        infos: impl IntoIterator<Item = AccountInfo>,
        funding: impl IntoIterator<Item = (AccountAddress, Vec<(u32, AvmAmount)>)>,
        mut commitment: AvmStateCommitment,
        routing_view: AvmRoutingView,
        config: &ConfigSnapshot,
    ) -> Result<Self, StateIndexError> {
        let profile_id = config.config.system.account_state_root_profile_id;
        if !matches!(profile_id, 1 | 2) {
            return Err(StateIndexError::RootUpdateFailed);
        }
        if routing_view.view_id == [0; 32] {
            return Err(StateIndexError::RoutingViewMissing);
        }
        let mut by_address = AccountRecords::new();
        let mut account_count = 0;
        for info in infos {
            validate_account_info(&info)?;
            if by_address.insert(address_key(info.address), info).is_some() {
                return Err(StateIndexError::DuplicateAccountAddress);
            }
            account_count += 1;
        }
        let mut by_funding_address = AccountRecords::new();
        for (address, extra) in funding {
            validate_address(address)?;
            if extra.windows(2).any(|pair| pair[0].0 >= pair[1].0)
                || by_funding_address
                    .insert(address_key(address), CommittedFunding { extra })
                    .is_some()
            {
                return Err(StateIndexError::DuplicateAccountAddress);
            }
        }
        {
            let mut account_keys = by_address.keys();
            for key in by_funding_address.keys() {
                if account_keys.find(|address| *address >= key) != Some(key) {
                    return Err(StateIndexError::InvalidAccountInfoLeaf);
                }
            }
        }
        let account_state = retain_account_state(&by_address, account_count, profile_id)?;
        let computed_root = account_state.root();
        if commitment.account_state_root != [0; 32]
            && commitment.account_state_root != computed_root
        {
            return Err(StateIndexError::MissingStateRoot);
        }
        commitment.account_state_root = computed_root;
        let block_context = RoutingBlockContext {
            thread_id: routing_view.current_thread_id,
            parent_state_id: computed_root,
            block_lt: 0,
            block_time: 0,
        };
        let code_deploy = by_address
            .iter()
            .filter_map(|(key, info)| code_deploy_version(info).map(|hash| (*key, hash)))
            .collect();
        Ok(Self {
            retained: Arc::new(RetainedAvmStateSnapshot {
                infos: Arc::new(by_address),
                funding: Arc::new(by_funding_address),
                code_deploy,
                commitment,
                routing_view,
                account_state,
            }),
            block_context,
        })
    }
}

impl From<(AvmStateSnapshot, RoutingBlockContext)> for AvmStateSnapshot {
    fn from((mut snapshot, block_context): (AvmStateSnapshot, RoutingBlockContext)) -> Self {
        snapshot.block_context = block_context;
        snapshot
    }
}

impl TryFrom<(AvmStateSnapshot, &ConfigSnapshot)> for AvmStateSnapshot {
    type Error = StateIndexError;

    fn try_from(
        (snapshot, config): (AvmStateSnapshot, &ConfigSnapshot),
    ) -> Result<Self, Self::Error> {
        if snapshot.retained.account_state.profile_id()
            != config.config.system.account_state_root_profile_id
        {
            return Err(StateIndexError::RootUpdateFailed);
        }
        Ok(snapshot)
    }
}

impl<'a>
    TryFrom<(AvmStateSnapshot, &'a StateUpdatePlan, Vec<(AccountAddress, Vec<(u32, AvmAmount)>)>)>
    for AvmStateSnapshot
{
    type Error = StateIndexError;

    fn try_from(
        (parent, plan, mut funding): (
            AvmStateSnapshot,
            &'a StateUpdatePlan,
            Vec<(AccountAddress, Vec<(u32, AvmAmount)>)>,
        ),
    ) -> Result<Self, Self::Error> {
        if parent.retained.account_state.profile_id() != plan.account_state.profile_id() {
            return Err(StateIndexError::RootUpdateFailed);
        }
        let commitment = validated_plan_commitment(plan)?;
        if plan.previous_account_state_root != parent.retained.commitment.account_state_root {
            return Err(StateIndexError::PlanRootMismatch);
        }
        funding.sort_unstable_by_key(|(address, ..)| address_key(*address));
        if funding.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(StateIndexError::DuplicateAccountAddress);
        }
        for (address, extra) in &funding {
            validate_address(*address)?;
            if extra.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
                return Err(StateIndexError::DuplicateAccountAddress);
            }
        }
        // Funding is only a projection of admitted accounts. Walk the sorted
        // delta with the supplied rows; ordinary changed accounts need no
        // additional parent lookup or account-body read.
        let mut updates = plan.account_delta.iter().peekable();
        for (address, _) in &funding {
            let key = address_key(*address);
            while updates.peek().is_some_and(|update| address_key(update.address) < key) {
                updates.next();
            }
            let exists = if updates.peek().is_some_and(|update| update.address == *address) {
                // A supplied row for a deleted account is discarded below.
                true
            } else {
                parent.retained.infos.get(&key).is_some()
            };
            if !exists {
                return Err(StateIndexError::InvalidAccountInfoLeaf);
            }
        }
        let mut retained = Arc::unwrap_or_clone(parent.retained);
        let removed_funding = removed_funding(&plan.account_delta);
        let parallel = plan.account_state_root != plan.previous_account_state_root
            && !funding.is_empty()
            && rayon::current_thread_index().is_some()
            && rayon::current_num_threads() > 1;
        let mut update_infos = || {
            if plan.account_state_root != plan.previous_account_state_root {
                // The sealed, sorted delta proves whether every old record is replaced.
                // In that case copying the old map only to overwrite it does no useful work.
                if plan
                    .account_delta
                    .iter()
                    .filter(|update| update.previous_account_hash.is_some())
                    .count()
                    == retained.account_state.entry_count()
                {
                    retained.infos = Arc::new(
                        plan.account_delta
                            .iter()
                            .filter_map(|update| {
                                update.next_info.map(|info| (address_key(update.address), info))
                            })
                            .collect(),
                    );
                } else if parallel && plan.account_delta.len() > 1 {
                    update_snapshot_info_ranges(
                        Arc::make_mut(&mut retained.infos),
                        &plan.account_delta,
                        rayon::current_num_threads(),
                    );
                } else {
                    let infos = Arc::make_mut(&mut retained.infos);
                    let mut cursor = records::ReceivedEditCursor::default();
                    for (position, update) in plan.account_delta.iter().enumerate() {
                        infos.update_received_with_capacity(
                            &mut cursor,
                            address_key(update.address),
                            |last, remaining| {
                                plan.account_delta[position..]
                                    .partition_point(|update| address_key(update.address) <= *last)
                                    .min(remaining)
                            },
                            |_| Some(update.next_info),
                        );
                    }
                    infos.finish_received(&mut cursor);
                }
            }
        };
        let update_funding = || {
            let changed_funding = funding.iter().any(|(address, extra)| {
                retained.funding.get(&address_key(*address)).is_none_or(|old| old.extra != *extra)
            });
            if changed_funding || !removed_funding.is_empty() {
                let replaces_all_funding = funding
                    .iter()
                    .map(|(address, ..)| address_key(*address))
                    .eq(retained.funding.keys().copied());
                if parallel
                    && !replaces_all_funding
                    && funding.len().max(plan.account_delta.len()) > 1
                {
                    update_snapshot_funding_ranges(
                        Arc::make_mut(&mut retained.funding),
                        &mut funding,
                        &removed_funding,
                        rayon::current_num_threads(),
                    );
                    return;
                }
                let mut funding = funding.into_iter();
                if replaces_all_funding {
                    retained.funding = Arc::new(
                        funding
                            .map(|(address, extra)| {
                                (address_key(address), CommittedFunding { extra })
                            })
                            .collect(),
                    );
                } else {
                    let retained_funding = Arc::make_mut(&mut retained.funding);
                    let mut cursor = records::ReceivedEditCursor::default();
                    while let Some((address, extra)) = funding.next() {
                        retained_funding.update_received_with_capacity(
                            &mut cursor,
                            address_key(address),
                            |last, remaining| {
                                (1 + funding.as_slice().partition_point(|(address, ..)| {
                                    address_key(*address) <= *last
                                }))
                                .min(remaining)
                            },
                            |_| Some(Some(CommittedFunding { extra })),
                        );
                    }
                    retained_funding.finish_received(&mut cursor);
                }
                let retained_funding = Arc::make_mut(&mut retained.funding);
                let mut cursor = records::ReceivedEditCursor::default();
                for key in &removed_funding {
                    retained_funding
                        .update_received(&mut cursor, *key, |previous| previous.map(|_| None));
                }
                retained_funding.finish_received(&mut cursor);
            }
        };
        // The validated catalogs are independent; reuse only an installed caller pool.
        if parallel {
            rayon::join(update_infos, update_funding);
        } else {
            update_infos();
            update_funding();
        }
        if plan.account_state_root != plan.previous_account_state_root {
            for update in &plan.account_delta {
                let version = update.next_info.as_ref().and_then(code_deploy_version);
                update_code_deploy(&mut retained.code_deploy, address_key(update.address), version);
            }
        }
        retained.commitment = commitment;
        retained.account_state = plan.account_state.clone();
        let block_context = RoutingBlockContext {
            parent_state_id: commitment.account_state_root,
            ..parent.block_context
        };
        Ok(Self { retained: Arc::new(retained), block_context })
    }
}

fn code_deploy_version(info: &AccountInfo) -> Option<AccountHash> {
    (info.flags == CODE_DEPLOY_FLAG).then_some(info.account_hash)
}

fn update_code_deploy(
    deploys: &mut OrdMap<[u8; 64], AccountHash>,
    key: [u8; 64],
    version: Option<AccountHash>,
) {
    if deploys.get(&key).copied() == version {
        return;
    }
    if let Some(hash) = version {
        deploys.insert(key, hash);
    } else {
        deploys.remove(&key);
    }
}

// Only validated metadata reaches these ranges. The existing outside-pool
// branches above remain the serial reference; no account tree is split here.
fn update_snapshot_info_ranges(
    infos: &mut AccountRecords<AccountInfo>,
    delta: &[AccountInfoUpdate],
    workers: usize,
) {
    let workers = workers.min(delta.len());
    if workers > 1 {
        let middle = delta.len() / 2;
        let mut right = infos.split_off(&address_key(delta[middle].address));
        let (left_delta, right_delta) = delta.split_at(middle);
        rayon::join(
            || update_snapshot_info_ranges(infos, left_delta, workers / 2),
            || update_snapshot_info_ranges(&mut right, right_delta, workers - workers / 2),
        );
        infos.append(right);
        return;
    }
    let mut cursor = records::ReceivedEditCursor::default();
    for (position, update) in delta.iter().enumerate() {
        infos.update_received_with_capacity(
            &mut cursor,
            address_key(update.address),
            |last, remaining| {
                delta[position..]
                    .partition_point(|update| address_key(update.address) <= *last)
                    .min(remaining)
            },
            |_| Some(update.next_info),
        );
    }
    infos.finish_received(&mut cursor);
}

/// Removing an admitted account removes its derived balance projection too.
/// Fee settlement and ordinary Uninit membership belong to the account owner.
fn removed_funding(delta: &[AccountInfoUpdate]) -> Vec<[u8; 64]> {
    delta
        .iter()
        .filter(|update| update.next_info.is_none())
        .map(|update| address_key(update.address))
        .collect()
}

fn update_snapshot_funding_ranges(
    retained_funding: &mut AccountRecords<CommittedFunding>,
    funding: &mut [(AccountAddress, Vec<(u32, AvmAmount)>)],
    removed: &[[u8; 64]],
    workers: usize,
) {
    let workers = workers.min(funding.len().max(removed.len()));
    if workers > 1 {
        // Both sorted inputs participate: a delete may have no supplied funding.
        // Split at the median of the longer input without materializing a union.
        let boundary = if removed.len() >= funding.len() {
            removed[removed.len() / 2]
        } else {
            address_key(funding[funding.len() / 2].0)
        };
        let funding_middle =
            funding.partition_point(|(address, ..)| address_key(*address) < boundary);
        let (left_funding, right_funding) = funding.split_at_mut(funding_middle);
        let removed_middle = removed.partition_point(|key| *key < boundary);
        let (left_removed, right_removed) = removed.split_at(removed_middle);
        let mut right = retained_funding.split_off(&boundary);
        rayon::join(
            || {
                update_snapshot_funding_ranges(
                    retained_funding,
                    left_funding,
                    left_removed,
                    workers / 2,
                )
            },
            || {
                update_snapshot_funding_ranges(
                    &mut right,
                    right_funding,
                    right_removed,
                    workers - workers / 2,
                )
            },
        );
        retained_funding.append(right);
        return;
    }
    let mut cursor = records::ReceivedEditCursor::default();
    for position in 0..funding.len() {
        let (address, extra) = &mut funding[position];
        // Range borrows avoid copying the supplied rows; move each owned extra
        // buffer exactly once into its final record after validation completed.
        let (address, extra) = (*address, std::mem::take(extra));
        retained_funding.update_received_with_capacity(
            &mut cursor,
            address_key(address),
            |last, remaining| {
                (1 + funding[position + 1..]
                    .partition_point(|(address, ..)| address_key(*address) <= *last))
                .min(remaining)
            },
            |_| Some(Some(CommittedFunding { extra })),
        );
    }
    retained_funding.finish_received(&mut cursor);
    let mut cursor = records::ReceivedEditCursor::default();
    for key in removed {
        retained_funding.update_received(&mut cursor, *key, |previous| previous.map(|_| None));
    }
    retained_funding.finish_received(&mut cursor);
}

impl From<&AvmStateSnapshot> for AvmStateCommitment {
    fn from(snapshot: &AvmStateSnapshot) -> Self {
        snapshot.retained.commitment
    }
}

impl AsRef<AvmRoutingView> for AvmStateSnapshot {
    fn as_ref(&self) -> &AvmRoutingView {
        &self.retained.routing_view
    }
}

impl AvmStateSnapshot {
    /// The addresses of the code deploy accounts (flag `0x02`), in key order:
    /// the local list from which a producer writes their records and penalties
    /// without a scan of the state (`execution-pipeline.md`).
    pub fn code_deploy_accounts(&self) -> impl Iterator<Item = &[u8; 64]> + '_ {
        self.retained.code_deploy.keys()
    }

    /// Process-local deployment account versions for background compile discovery.
    pub fn code_deploy_account_versions(&self) -> &OrdMap<[u8; 64], AccountHash> {
        &self.retained.code_deploy
    }

    /// Process-local diagnostic identities only; never persisted or hashed.
    pub fn diagnostic_owner_ids(&self) -> [usize; 3] {
        [
            Arc::as_ptr(&self.retained) as usize,
            Arc::as_ptr(&self.retained.infos) as usize,
            Arc::as_ptr(&self.retained.funding) as usize,
        ]
    }

    pub fn import_account_ranges(
        &self,
        source: &Self,
        ranges: &[([u8; 64], Option<[u8; 64]>)],
        routing_view: AvmRoutingView,
    ) -> Result<Self, StateIndexError> {
        let result = (|| {
            if routing_view.view_id == [0; 32] {
                return Err(StateIndexError::RoutingViewMissing);
            }
            let account_state =
                match (&self.retained.account_state, &source.retained.account_state) {
                    (AccountStateTree::Legacy(destination), AccountStateTree::Legacy(source)) => {
                        destination
                            .join_account_ranges(source, ranges)
                            .map(AccountStateTree::Legacy)
                    }
                    (AccountStateTree::Compact(destination), AccountStateTree::Compact(source)) => {
                        destination
                            .join_account_ranges(source, ranges)
                            .map(AccountStateTree::Compact)
                    }
                    _ => return Err(StateIndexError::RootUpdateFailed),
                }
                .map_err(|error| match error {
                    avm_canonical::CanonicalError::UnsortedKeys => {
                        StateIndexError::UnsortedDirtyAccounts
                    }
                    avm_canonical::CanonicalError::DuplicateKey => {
                        StateIndexError::DuplicateAccountAddress
                    }
                    _ => StateIndexError::RootUpdateFailed,
                })?;
            for (lower, upper) in ranges {
                if self
                    .account_key_at_or_after(*lower)
                    .is_some_and(|key| upper.is_none_or(|upper| key < upper))
                {
                    return Err(StateIndexError::DuplicateAccountAddress);
                }
            }
            let commitment = AvmStateCommitment {
                account_state_root: account_state.root(),
                ..self.retained.commitment
            };
            let block_context = RoutingBlockContext {
                thread_id: routing_view.current_thread_id,
                parent_state_id: commitment.account_state_root,
                block_lt: 0,
                block_time: 0,
            };
            let infos = self.retained.infos.import_ranges(&source.retained.infos, ranges);
            let mut code_deploy = self.retained.code_deploy.clone();
            for (lower, upper) in ranges {
                use std::ops::Bound::Excluded;
                use std::ops::Bound::Included;
                use std::ops::Bound::Unbounded;
                let bounds = (Included(*lower), upper.map_or(Unbounded, Excluded));
                for (&key, &hash) in source.retained.code_deploy.range(bounds) {
                    code_deploy.insert(key, hash);
                }
            }
            Ok(Self {
                retained: Arc::new(RetainedAvmStateSnapshot {
                    infos: Arc::new(infos),
                    funding: Arc::new(
                        self.retained.funding.import_ranges(&source.retained.funding, ranges),
                    ),
                    code_deploy,
                    commitment,
                    routing_view,
                    account_state,
                }),
                block_context,
            })
        })();
        const FUNCTION: &str = "avm-state-index.import_account_ranges";
        let level = avm_types::diagnostics::DiagnosticLevel::for_failure(result.is_err());
        avm_types::emit_diagnostic_at(level, "avm.state_index", FUNCTION, || {
            avm_types::DiagRecord {
                target: "avm.state_index",
                function_id: FUNCTION,
                run_id: None,
                block_id: None,
                stage_id: None,
                worker_id: None,
                account_address: None,
                message_hash: None,
                queue_seq: None,
                code_hash: None,
                error_code: result.as_ref().err().map(|error| match error {
                    StateIndexError::RoutingViewMissing => "RoutingViewMissing",
                    StateIndexError::UnsortedDirtyAccounts => "UnsortedDirtyAccounts",
                    StateIndexError::DuplicateAccountAddress => "DuplicateAccountAddress",
                    _ => "RootUpdateFailed",
                }),
                counter_id: None,
                counter_value: None,
            }
        });
        result
    }

    /// Runtime topology projection; no account leaf is decoded or re-encoded.
    pub fn account_key_at_or_after(&self, key: [u8; 64]) -> Option<[u8; 64]> {
        self.retained
            .infos
            .range_from(key)
            .next()
            .map(|(key, _)| *key)
            .into_iter()
            .chain(self.retained.funding.range_from(key).next().map(|(key, _)| *key))
            .min()
    }

    /// Account leaves, including funded ordinary Uninit account images.
    pub fn account_count(&self) -> usize {
        self.retained.account_state.entry_count()
    }

    /// Borrow complete account leaves in canonical address order for snapshot
    /// export, including funded ordinary Uninit images in the same account tree.
    pub fn account_infos(&self) -> impl Iterator<Item = &AccountInfo> {
        const FUNCTION: &str = "avm-state-index.account_infos";
        avm_types::emit_diagnostic("avm.state_index", FUNCTION, || avm_types::DiagRecord {
            target: "avm.state_index",
            function_id: FUNCTION,
            run_id: None,
            block_id: None,
            stage_id: None,
            worker_id: None,
            account_address: None,
            message_hash: None,
            queue_seq: None,
            code_hash: None,
            error_code: None,
            counter_id: None,
            counter_value: None,
        });
        self.retained.infos.iter().map(|(_, info)| info)
    }

    pub fn retain_account_ranges(
        &self,
        ranges: &[([u8; 64], Option<[u8; 64]>)],
        routing_view: AvmRoutingView,
    ) -> Result<Self, StateIndexError> {
        if routing_view.view_id == [0; 32] {
            return Err(StateIndexError::RoutingViewMissing);
        }
        let account_state = self.retained.account_state.retain_ranges(ranges)?;
        let commitment = AvmStateCommitment {
            account_state_root: account_state.root(),
            ..self.retained.commitment
        };
        let block_context = RoutingBlockContext {
            thread_id: routing_view.current_thread_id,
            parent_state_id: commitment.account_state_root,
            block_lt: 0,
            block_time: 0,
        };
        let infos = self.retained.infos.retain_ranges(ranges);
        let mut code_deploy = self.retained.code_deploy.clone();
        if account_state.entry_count() != self.retained.account_state.entry_count() {
            for key in self.retained.code_deploy.keys() {
                if infos.get(key).is_none() {
                    code_deploy.remove(key);
                }
            }
        }
        Ok(Self {
            retained: Arc::new(RetainedAvmStateSnapshot {
                infos: Arc::new(infos),
                funding: Arc::new(self.retained.funding.retain_ranges(ranges)),
                code_deploy,
                commitment,
                routing_view,
                account_state,
            }),
            block_context,
        })
    }
}

impl From<([u8; 32], ThreadId, u64, Vec<([u8; 32], ThreadId)>)> for AvmRoutingView {
    fn from(
        (view_id, current_thread_id, routing_epoch, routes): (
            [u8; 32],
            ThreadId,
            u64,
            Vec<([u8; 32], ThreadId)>,
        ),
    ) -> Self {
        Self {
            view_id,
            current_thread_id,
            routing_epoch,
            routes: RoutingRules::Dapps(Arc::new(routes.into_iter().collect())),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateUpdatePlan {
    pub previous_account_state_root: [u8; 32],
    pub account_state_root: [u8; 32],
    pub code_registry_root: [u8; 32],
    pub internal_event_ring_root: [u8; 32],
    pub account_delta: Vec<AccountInfoUpdate>,
    validated_account_delta: Arc<[AccountInfoUpdate]>,
    validated_previous_root: [u8; 32],
    validated_profile_id: u32,
    account_state: AccountStateTree,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateIndexError {
    MissingStateRoot,
    DuplicateAccountAddress,
    InvalidAccountInfoLeaf,
    RootUpdateFailed,
    InvalidAccountAddress,
    UnknownThreadId,
    BlockContextMismatch,
    RoutingViewIdMismatch,
    RoutingViewMissing,
    AddressOutsideKnownDapp,
    UnsortedDirtyAccounts,
    InvalidAccountTransition,
    StaleRegistryRoot,
    StaleRingRoot,
    PlanRootMismatch,
}

impl std::fmt::Display for StateIndexError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for StateIndexError {}

/// Installs an ordered stream of final account leaves and optional funding values.
///
/// The caller binds the received block to `parent`, checks body/old-hash and
/// transaction linkage, and supplies the side roots from their owners. This
/// operation validates account transitions, encodes changed leaves with the
/// existing canonical encoder, and returns only the matching RAM successor.
/// No producer plan, account-update copy, body execution, or body hash is built.
/// Input errors take precedence over state-index errors, so a caller can stream
/// fallible body installation without publishing a partial account transition.
/// `None` funding preserves a live account's current value; Delete removes it,
/// except for a code deploy account, whose address keeps it.
type ReceivedAccountUpdate =
    (AccountAddress, AccountInfoOp, Option<AccountInfo>, Option<Vec<(u32, AvmAmount)>>);

pub fn apply_account_state_updates<E: From<StateIndexError>>(
    parent: AvmStateSnapshot,
    updates: impl Iterator<Item = Result<ReceivedAccountUpdate, E>>,
    expected: AvmStateCommitment,
) -> Result<AvmStateSnapshot, E> {
    let mut pending = ReceivedAccountState::new(parent)?;
    for (ordinal, update) in updates.enumerate() {
        let update = update?;
        let key = address_key(update.0);
        pending.install(ordinal, key, update);
    }
    pending.finish(expected).map_err(E::from)
}

/// Invokes each indexed input exactly once, installing final records in the
/// caller's configured pool. No prepared AccountInfo/result vector is retained.
pub fn apply_account_state_updates_indexed<E, T, I, F>(
    parent: AvmStateSnapshot,
    count: usize,
    init: I,
    get: F,
    expected: AvmStateCommitment,
) -> Result<AvmStateSnapshot, E>
where
    E: From<StateIndexError> + Send,
    I: Fn() -> T + Sync + Send,
    F: Fn(&mut T, usize) -> Result<ReceivedAccountUpdate, E> + Sync,
{
    #[cfg(feature = "timing")]
    let detail_new = ReceiveClock::start(22);
    let mut pending = ReceivedAccountState::new(parent)?;
    #[cfg(feature = "timing")]
    detail_new.finish();

    if count == 0 {
        return pending.finish(expected).map_err(E::from);
    }
    let input = ReceivedAccountInput {
        count,
        workers: rayon::current_num_threads().min(count),
        init: &init,
        get: &get,
    };
    let mut partitions = (0..input.workers).map(|_| None).collect::<Vec<_>>();
    // Join once: nested scopes can steal another partition while waiting and
    // retain one large apply frame per partition on a single worker's stack.
    #[cfg(feature = "timing")]
    let detail_context = ReceiveContext::current();
    #[cfg(feature = "timing")]
    let detail_join = ReceiveClock::start(23);
    rayon::in_place_scope(|scope| {
        #[cfg(feature = "timing")]
        let _detail_scope = detail_context.enter();
        input.install(scope, pending.tables, &mut partitions)
    });
    #[cfg(feature = "timing")]
    detail_join.finish();
    #[cfg(feature = "timing")]
    let detail_merge = ReceiveClock::start(24);

    let mut partitions = partitions.into_iter();
    let (tables, mut error) = partitions.next().flatten().expect("first partition completed");
    let mut tables = tables.expect("first partition owns its records");
    for result in partitions {
        let (right, failure) = result.expect("partition completed");
        if let Some(right) = right {
            tables.append(right);
        }
        if let Some((ordinal, failure)) = failure {
            first_received_error(&mut error, ordinal, failure);
        }
    }
    if let Some((_, error)) = error {
        return Err(error);
    }
    pending.tables = tables;
    #[cfg(feature = "timing")]
    detail_merge.finish();
    pending.finish(expected).map_err(E::from)
}

struct ReceivedAccountInput<'a, I, F> {
    count: usize,
    workers: usize,
    init: &'a I,
    get: &'a F,
}

type ReceivedAccountPartition<E> = (Option<ReceivedAccountTables>, Option<(usize, E)>);

impl<I, F> ReceivedAccountInput<'_, I, F> {
    fn install<'scope, E, T>(
        &'scope self,
        scope: &rayon::Scope<'scope>,
        mut tables: ReceivedAccountTables,
        results: &'scope mut [Option<ReceivedAccountPartition<E>>],
    ) where
        E: Send + 'scope,
        I: Fn() -> T + Sync,
        F: Fn(&mut T, usize) -> Result<ReceivedAccountUpdate, E> + Sync,
    {
        let partitions = results.len();
        let (result, left_results) = results.split_last_mut().expect("nonempty partition range");
        let start = (partitions - 1) * self.count / self.workers;
        let mut worker = (self.init)();
        #[cfg(feature = "timing")]
        let _detail_boundary = ReceiveClock::start(39);
        let first = (self.get)(&mut worker, start);
        #[cfg(feature = "timing")]
        _detail_boundary.finish();
        if partitions == 1 {
            *result = Some(self.install_range(
                Some(tables),
                start,
                self.count / self.workers,
                worker,
                first,
            ));
            return;
        }

        // Resolve only the boundary input, then give each task exclusive final
        // ranges. The callback's worker remains on its own thread (T need not Send).
        let right =
            first.as_ref().ok().and_then(|update| match tables.split_off(&address_key(update.0)) {
                Ok(right) => Some(right),
                Err(error) => {
                    first_received_error(&mut tables.order_error, start, error);
                    None
                }
            });
        #[cfg(feature = "timing")]
        let detail_context = ReceiveContext::current();
        scope.spawn(move |scope| {
            #[cfg(feature = "timing")]
            let _detail_scope = detail_context.enter();
            self.install(scope, tables, left_results);
        });
        *result = Some(self.install_range(
            right,
            start,
            partitions * self.count / self.workers,
            worker,
            first,
        ));
    }

    fn install_range<E, T>(
        &self,
        mut tables: Option<ReceivedAccountTables>,
        start: usize,
        end: usize,
        mut worker: T,
        first: Result<ReceivedAccountUpdate, E>,
    ) -> ReceivedAccountPartition<E>
    where
        F: Fn(&mut T, usize) -> Result<ReceivedAccountUpdate, E>,
    {
        #[cfg(feature = "timing")]
        let detail_loop = ReceiveClock::start(25);
        #[cfg(feature = "timing")]
        let detail_context = ReceiveContext::current();
        #[cfg(feature = "timing")]
        let mut callback_ns = 0_u64;
        let mut first = Some(first);
        let mut error = None;
        for ordinal in start..end {
            #[cfg(feature = "timing")]
            let callback_started = detail_context.enabled().then(std::time::Instant::now);
            let result = first.take().unwrap_or_else(|| (self.get)(&mut worker, ordinal));
            #[cfg(feature = "timing")]
            if let Some(started) = callback_started {
                callback_ns += started.elapsed().as_nanos() as u64;
            }
            match result {
                Ok(update) => {
                    // A missing boundary has already failed the whole input. Still
                    // visit every callback, without inventing a range or publishing.
                    let Some(tables) = tables.as_mut() else { continue };
                    let key = address_key(update.0);
                    tables.install(ordinal, key, update);
                }
                Err(failure) => first_received_error(&mut error, ordinal, failure),
            }
        }
        if let Some(tables) = &mut tables {
            tables.finish_edits();
        }
        #[cfg(feature = "timing")]
        detail_loop.finish();
        #[cfg(feature = "timing")]
        detail_context.add_sum(26, callback_ns, (end - start) as u64);
        (tables, error)
    }
}

struct ReceivedAccountState {
    parent: AvmStateSnapshot,
    tables: ReceivedAccountTables,
}

struct ReceivedAccountTables {
    root: AccountStateEdit,
    infos: AccountRecords<AccountInfo>,
    funding: AccountRecords<CommittedFunding>,
    infos_cursor: records::ReceivedEditCursor<AccountInfo>,
    funding_cursor: records::ReceivedEditCursor<CommittedFunding>,
    infos_changed: bool,
    funding_changed: bool,
    /// Changes to the committed body versions of code deploy accounts.
    code_deploy_updates: Vec<([u8; 64], Option<AccountHash>)>,
    order_error: Option<(usize, StateIndexError)>,
    root_error: Option<(usize, StateIndexError)>,
    address_error: Option<(usize, StateIndexError)>,
    transition_error: Option<(usize, StateIndexError)>,
    funding_error: Option<(usize, StateIndexError)>,
}

fn first_received_error<E>(target: &mut Option<(usize, E)>, ordinal: usize, error: E) {
    if target.as_ref().is_none_or(|(first, _)| ordinal < *first) {
        *target = Some((ordinal, error));
    }
}

impl ReceivedAccountTables {
    fn new(parent: &RetainedAvmStateSnapshot) -> Result<Self, StateIndexError> {
        Ok(Self {
            root: parent.account_state.edit()?,
            infos: parent.infos.as_ref().clone(),
            funding: parent.funding.as_ref().clone(),
            infos_cursor: Default::default(),
            funding_cursor: Default::default(),
            infos_changed: false,
            funding_changed: false,
            code_deploy_updates: Vec::new(),
            order_error: None,
            root_error: None,
            address_error: None,
            transition_error: None,
            funding_error: None,
        })
    }

    fn split_off(&mut self, key: &[u8; 64]) -> Result<Self, StateIndexError> {
        #[cfg(feature = "timing")]
        let _detail_split = ReceiveClock::start(40);

        Ok(Self {
            root: self.root.split_off(*key)?,
            infos: self.infos.split_off(key),
            funding: self.funding.split_off(key),
            infos_cursor: Default::default(),
            funding_cursor: Default::default(),
            infos_changed: false,
            funding_changed: false,
            code_deploy_updates: Vec::new(),
            order_error: None,
            root_error: None,
            address_error: None,
            transition_error: None,
            funding_error: None,
        })
    }

    fn append(&mut self, right: Self) {
        if let Err(error) = self.root.append(right.root) {
            let target = if error == StateIndexError::UnsortedDirtyAccounts {
                &mut self.order_error
            } else {
                &mut self.root_error
            };
            first_received_error(target, 0, error);
        }
        self.infos.append(right.infos);
        self.funding.append(right.funding);
        self.infos_cursor = Default::default();
        self.funding_cursor = Default::default();
        self.infos_changed |= right.infos_changed;
        self.funding_changed |= right.funding_changed;
        self.code_deploy_updates.extend(right.code_deploy_updates);
        for (target, source) in [
            (&mut self.order_error, right.order_error),
            (&mut self.root_error, right.root_error),
            (&mut self.address_error, right.address_error),
            (&mut self.transition_error, right.transition_error),
            (&mut self.funding_error, right.funding_error),
        ] {
            if let Some((ordinal, error)) = source {
                first_received_error(target, ordinal, error);
            }
        }
    }

    fn install(&mut self, ordinal: usize, key: [u8; 64], update: ReceivedAccountUpdate) {
        let mut leaf = [0; ACCOUNT_INFO_LEAF_LEN_WITH_SELECTED_CODE_ID];
        let change = self.install_record(ordinal, key, update, &mut leaf);
        let change = change.map(|len| len.map(|len| &leaf[..len]));
        if let Err(error) = self.root.push(key, change) {
            let target = if error == StateIndexError::UnsortedDirtyAccounts {
                &mut self.order_error
            } else {
                &mut self.root_error
            };
            first_received_error(target, ordinal, error);
        }
    }

    fn install_record(
        &mut self,
        ordinal: usize,
        key: [u8; 64],
        (address, op, next, value): ReceivedAccountUpdate,
        leaf: &mut [u8; ACCOUNT_INFO_LEAF_LEN_WITH_SELECTED_CODE_ID],
    ) -> Option<Option<usize>> {
        if let Err(error) = validate_address(address) {
            first_received_error(&mut self.address_error, ordinal, error);
            return None;
        }
        let mut transition_error = None;
        let mut infos_changed = false;
        let mut code_deploy_update = None;
        self.infos.update_received(&mut self.infos_cursor, key, |previous| {
            let validate = || {
                match op {
                    AccountInfoOp::Delete => {
                        if previous.is_none_or(|info| info.flags & 1 != 0)
                            || next.is_some()
                            || value.is_some()
                        {
                            return Err(StateIndexError::InvalidAccountTransition);
                        }
                    }
                    AccountInfoOp::Set | AccountInfoOp::Freeze | AccountInfoOp::Unfreeze => {
                        let next =
                            next.as_ref().ok_or(StateIndexError::InvalidAccountTransition)?;
                        validate_account_info(next)?;
                        if next.address != address {
                            return Err(StateIndexError::InvalidAccountTransition);
                        }
                        validate_frozen_transition(previous, op, next)?;
                    }
                }
                Ok(())
            };
            if let Err(error) = validate() {
                transition_error = Some(error);
                return None;
            }
            if next.as_ref() == previous {
                return None;
            }
            infos_changed = true;
            let version = next.as_ref().and_then(code_deploy_version);
            if previous.and_then(code_deploy_version) != version {
                code_deploy_update = Some(version);
            }
            if let Some(info) = &next {
                write_account_info_leaf(info, leaf);
            }
            Some(next)
        });
        if let Some(version) = code_deploy_update {
            self.code_deploy_updates.push((key, version));
        }
        if let Some(error) = transition_error {
            first_received_error(&mut self.transition_error, ordinal, error);
            return None;
        }
        if infos_changed {
            self.infos_changed = true;
            #[cfg(test)]
            DIRECT_REBUILT_MAPS.with(|work| work.set([1, work.get()[1]]));
        }
        if let Some(extra) = &value {
            if extra.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
                first_received_error(
                    &mut self.funding_error,
                    ordinal,
                    StateIndexError::DuplicateAccountAddress,
                );
            }
        }
        let mut funding_changed = false;
        self.funding.update_received(&mut self.funding_cursor, key, |previous_value| {
            funding_changed = match &value {
                Some(extra) => previous_value.is_none_or(|old| old.extra != *extra),
                None => next.is_none() && previous_value.is_some(),
            };
            funding_changed.then(|| value.map(|extra| CommittedFunding { extra }))
        });
        if funding_changed {
            self.funding_changed = true;
            #[cfg(test)]
            DIRECT_REBUILT_MAPS.with(|work| work.set([work.get()[0], 1]));
        }
        infos_changed.then(|| next.as_ref().map(account_info_leaf_len))
    }

    fn finish_edits(&mut self) {
        #[cfg(feature = "timing")]
        let _detail_finish = ReceiveClock::start(45);

        self.infos.finish_received(&mut self.infos_cursor);
        self.funding.finish_received(&mut self.funding_cursor);
    }
}

impl ReceivedAccountState {
    fn new(parent: AvmStateSnapshot) -> Result<Self, StateIndexError> {
        Ok(Self { tables: ReceivedAccountTables::new(&parent.retained)?, parent })
    }

    fn install(&mut self, ordinal: usize, key: [u8; 64], update: ReceivedAccountUpdate) {
        self.tables.install(ordinal, key, update);
    }

    fn finish(mut self, expected: AvmStateCommitment) -> Result<AvmStateSnapshot, StateIndexError> {
        if let Some((_, error)) = self.tables.order_error {
            return Err(error);
        }
        let old = self.parent.retained.commitment;
        let side_error =
            if expected.code_registry_root == [0; 32] && old.code_registry_root != [0; 32] {
                Some(StateIndexError::StaleRegistryRoot)
            } else if expected.internal_event_ring_root == [0; 32]
                && old.internal_event_ring_root != [0; 32]
            {
                Some(StateIndexError::StaleRingRoot)
            } else {
                None
            };
        if let Some(error) = side_error
            .or(self.tables.address_error.map(|(_, error)| error))
            .or(self.tables.transition_error.map(|(_, error)| error))
            .or(self.tables.funding_error.map(|(_, error)| error))
            .or(self.tables.root_error.map(|(_, error)| error))
        {
            return Err(error);
        }
        #[cfg(feature = "timing")]
        let detail_root = ReceiveClock::start(27);
        self.tables.finish_edits();
        let account_state = if self.tables.infos_changed {
            self.tables.root.finish()?
        } else {
            self.parent.retained.account_state.clone()
        };
        let commitment =
            AvmStateCommitment { account_state_root: account_state.root(), ..expected };
        if commitment != expected {
            return Err(StateIndexError::PlanRootMismatch);
        }
        #[cfg(feature = "timing")]
        detail_root.finish();
        #[cfg(feature = "timing")]
        let _detail_publish = ReceiveClock::start(28);
        let mut retained = Arc::unwrap_or_clone(self.parent.retained);
        if self.tables.infos_changed {
            retained.infos = Arc::new(self.tables.infos);
        }
        for (key, version) in self.tables.code_deploy_updates {
            update_code_deploy(&mut retained.code_deploy, key, version);
        }
        if self.tables.funding_changed {
            retained.funding = Arc::new(self.tables.funding);
        }
        retained.account_state = account_state;
        retained.commitment = commitment;
        let block_context = RoutingBlockContext {
            parent_state_id: commitment.account_state_root,
            ..self.parent.block_context
        };
        Ok(AvmStateSnapshot { retained: Arc::new(retained), block_context })
    }
}

/// A complete authenticated checkpoint replaces the old key set. Reuse
/// unchanged pages and commitment subtrees from a compatible live index.
pub fn restore_checkpoint_accounts<E: From<StateIndexError>>(
    previous: Option<&AvmStateSnapshot>,
    records: impl Iterator<Item = Result<(AccountInfo, Vec<(u32, AvmAmount)>), E>>,
    expected: AvmStateCommitment,
    routing_view: AvmRoutingView,
    config: &ConfigSnapshot,
) -> Result<AvmStateSnapshot, E> {
    let empty;
    let previous = if let Some(previous) = previous {
        previous
    } else {
        empty = AvmStateSnapshot::try_from((
            Vec::new(),
            AvmStateCommitment::default(),
            routing_view.clone(),
            config,
        ))?;
        &empty
    };
    let previous = &previous.retained;
    if previous.account_state.profile_id() != config.config.system.account_state_root_profile_id {
        return Err(StateIndexError::RootUpdateFailed.into());
    }
    if routing_view.view_id == [0; 32] {
        return Err(StateIndexError::RoutingViewMissing.into());
    }
    let mut infos = previous.infos.as_ref().clone();
    let mut funding = previous.funding.as_ref().clone();
    let mut code_deploy = previous.code_deploy.clone();
    let mut root = previous.account_state.edit()?;
    let mut old_infos = previous.infos.iter().peekable();
    let mut old_funding = previous.funding.iter().peekable();
    let mut info_cursor = records::ReceivedEditCursor::default();
    let mut funding_cursor = records::ReceivedEditCursor::default();
    for record in records {
        let (info, extra) = record?;
        validate_account_info(&info)?;
        let key = address_key(info.address);
        while let Some((old, _)) = old_infos.next_if(|(old, _)| **old < key) {
            infos.update_received_with_capacity(&mut info_cursor, *old, |_, _| 0, |_| Some(None));
            code_deploy.remove(old);
            root.push(*old, Some(None))?;
        }
        let same = old_infos.next_if(|(old, _)| **old == key).is_some_and(|(_, old)| *old == info);
        let mut leaf = [0; ACCOUNT_INFO_LEAF_LEN_WITH_SELECTED_CODE_ID];
        root.push(key, (!same).then(|| Some(encode_account_info_leaf(&info, &mut leaf))))?;
        if !same {
            update_code_deploy(&mut code_deploy, key, code_deploy_version(&info));
            // A sparse edit reuses its unchanged prefix and suffix. Reserve
            // one record and let consecutive edits fill the new page.
            infos.update_received_with_capacity(
                &mut info_cursor,
                key,
                |_, _| 1,
                |_| Some(Some(info)),
            );
        }

        if extra.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return Err(StateIndexError::InvalidAccountInfoLeaf.into());
        }
        while let Some((old, _)) = old_funding.next_if(|(old, _)| **old < key) {
            funding.update_received(&mut funding_cursor, *old, |_| Some(None));
        }
        let same_funding =
            old_funding.next_if(|(old, _)| **old == key).is_some_and(|(_, old)| old.extra == extra);
        if !same_funding {
            funding.update_received(&mut funding_cursor, key, |_| {
                Some(Some(CommittedFunding { extra }))
            });
        }
    }
    for (old, _) in old_infos {
        infos.update_received_with_capacity(&mut info_cursor, *old, |_, _| 0, |_| Some(None));
        code_deploy.remove(old);
        root.push(*old, Some(None))?;
    }
    for (old, _) in old_funding {
        funding.update_received(&mut funding_cursor, *old, |_| Some(None));
    }
    infos.finish_received(&mut info_cursor);
    funding.finish_received(&mut funding_cursor);
    let account_state = root.finish()?;
    if expected.account_state_root != account_state.root() {
        return Err(StateIndexError::PlanRootMismatch.into());
    }
    let block_context = RoutingBlockContext {
        thread_id: routing_view.current_thread_id,
        parent_state_id: expected.account_state_root,
        block_lt: 0,
        block_time: 0,
    };
    Ok(AvmStateSnapshot {
        retained: Arc::new(RetainedAvmStateSnapshot {
            infos: Arc::new(infos),
            funding: Arc::new(funding),
            code_deploy,
            commitment: expected,
            routing_view,
            account_state,
        }),
        block_context,
    })
}

/// Encodes an already admitted `AccountInfo` into caller-owned scratch and
/// returns its exact 130/162-byte leaf prefix; no lookup, validation,
/// allocation or hash (modules/avm-state-index.md `encode_account_info_leaf`).
pub fn encode_account_info_leaf<'a>(info: &AccountInfo, scratch: &'a mut [u8; 162]) -> &'a [u8] {
    let len = account_info_leaf_len(info);
    write_account_info_leaf(info, &mut scratch[..len]);
    &scratch[..len]
}

pub fn lookup_account_info(
    address: AccountAddress,
    snapshot: &AvmStateSnapshot,
) -> Result<Option<AccountInfo>, StateIndexError> {
    validate_address(address)?;
    Ok(snapshot.retained.infos.get(&address_key(address)).copied())
}

pub fn lookup_account_infos<'a>(
    addresses: &[AccountAddress],
    snapshot: &'a AvmStateSnapshot,
) -> Result<AccountInfoBatch<'a>, StateIndexError> {
    lookup_account_infos_impl(
        addresses,
        snapshot,
        #[cfg(test)]
        &mut AccountInfoLookupWork::default(),
    )
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AccountInfoLookupWork {
    key_encodings: usize,
    snapshot_read_pairs: usize,
    result_lookups: usize,
    output_positions: usize,
    sort_comparisons: usize,
    key_buffer_bytes: usize,
    tree_index_lookups: usize,
    tree_entries_advanced: usize,
}

enum SortedBatchLookup<'a, V: Clone> {
    Indexed(records::BatchRead<'a, V>),
    Merge(std::iter::Peekable<records::Range<'a, V>>),
}

impl<'a, V: Clone> SortedBatchLookup<'a, V> {
    fn new(map: &'a AccountRecords<V>, unique_count: usize, resident_bound: usize) -> Self {
        // A dense merge visits at most twice as many resident entries as requested keys.
        if resident_bound <= unique_count.saturating_mul(2) {
            Self::Merge(map.range_from([0; 64]).peekable())
        } else {
            Self::Indexed(map.batch_read())
        }
    }

    #[cfg(test)]
    fn starting_at(map: &'a AccountRecords<V>, unique_count: usize, first: [u8; 64]) -> Self {
        if map.len() <= unique_count.saturating_mul(2) {
            Self::Merge(map.range_from(first).peekable())
        } else {
            Self::Indexed(map.batch_read())
        }
    }

    fn get_sorted(
        &mut self,
        key: &[u8; 64],
        #[cfg(test)] work: &mut AccountInfoLookupWork,
    ) -> Option<&'a V> {
        #[cfg(test)]
        SORTED_PARENT_LOOKUPS.with(|count| count.set(count.get() + 1));
        match self {
            Self::Indexed(cursor) => {
                #[cfg(test)]
                {
                    work.tree_index_lookups += 1;
                }
                cursor.get(key)
            }
            Self::Merge(entries) => {
                while entries.peek().is_some_and(|entry| entry.0 < *key) {
                    entries.next();
                    #[cfg(test)]
                    {
                        work.tree_entries_advanced += 1;
                    }
                }
                entries
                    .peek()
                    .copied()
                    .and_then(|(current, value)| (current == key).then_some(value))
            }
        }
    }
}

fn lookup_account_infos_impl<'a>(
    addresses: &[AccountAddress],
    snapshot: &'a AvmStateSnapshot,
    #[cfg(test)] work: &mut AccountInfoLookupWork,
) -> Result<AccountInfoBatch<'a>, StateIndexError> {
    let mut keys = Vec::with_capacity(addresses.len());
    for (index, address) in addresses.iter().enumerate() {
        validate_address(*address)?;
        keys.push((address_key(*address), index));
        #[cfg(test)]
        {
            work.key_encodings += 1;
        }
    }
    keys.sort_unstable_by(|left, right| {
        #[cfg(test)]
        {
            work.sort_comparisons += 1;
        }
        left.0.cmp(&right.0)
    });
    #[cfg(test)]
    {
        work.key_buffer_bytes = keys.capacity() * std::mem::size_of::<([u8; 64], usize)>();
    }
    static EMPTY_EXTRA: [(u32, AvmAmount); 0] = [];
    let empty_funding = DeployFundingView { extra: &EMPTY_EXTRA };
    let mut batch = AccountInfoBatch {
        records: vec![None; addresses.len()],
        deploy_funding: vec![empty_funding; addresses.len()],
    };
    #[cfg(test)]
    BATCH_LOOKUP_MATERIALIZED_BYTES.with(|bytes| {
        bytes.set(
            bytes.get()
                + keys.capacity() * std::mem::size_of::<([u8; 64], usize)>()
                + batch.records.capacity() * std::mem::size_of::<Option<AccountInfo>>()
                + batch.deploy_funding.capacity() * std::mem::size_of::<DeployFundingView<'_>>(),
        );
    });
    let unique_count = usize::from(!keys.is_empty())
        + keys.windows(2).filter(|pair| pair[0].0 != pair[1].0).count();
    let mut infos =
        SortedBatchLookup::new(&snapshot.retained.infos, unique_count, snapshot.account_count());
    let mut funding_values = SortedBatchLookup::new(
        &snapshot.retained.funding,
        unique_count,
        snapshot.retained.funding.len_upper_bound(),
    );
    for group in keys.chunk_by(|left, right| left.0 == right.0) {
        let key = &group[0].0;
        let info = infos
            .get_sorted(
                key,
                #[cfg(test)]
                work,
            )
            .copied();
        let funding = funding_values
            .get_sorted(
                key,
                #[cfg(test)]
                work,
            )
            .map_or(empty_funding, |funding| DeployFundingView { extra: &funding.extra });
        #[cfg(test)]
        {
            work.snapshot_read_pairs += 1;
        }
        for &(_, index) in group {
            batch.records[index] = info;
            batch.deploy_funding[index] = funding;
            #[cfg(test)]
            {
                work.output_positions += 1;
            }
        }
    }
    Ok(batch)
}

pub fn read_routing_view(
    context: &RoutingBlockContext,
    snapshot: &AvmStateSnapshot,
) -> Result<AvmRoutingView, StateIndexError> {
    if *context != snapshot.block_context
        || context.thread_id != snapshot.retained.routing_view.current_thread_id
        || context.parent_state_id != snapshot.retained.commitment.account_state_root
    {
        return Err(StateIndexError::BlockContextMismatch);
    }
    Ok(snapshot.retained.routing_view.clone())
}

/// Resolves an address only through the immutable routing view supplied by the
/// node/stand. No thread slot or fallback route is synthesized here.
pub fn resolve_thread(
    view: &AvmRoutingView,
    address: AccountAddress,
) -> Result<ThreadRouting, StateIndexError> {
    if address.dapp_id == [0; 32] || address.account_id == [0; 32] {
        return Err(StateIndexError::InvalidAccountAddress);
    }
    let thread_id = match &view.routes {
        RoutingRules::Dapps(routes) => routes.get(&address.dapp_id).copied(),
        RoutingRules::Addresses(rules) => {
            let words = routing_words(address_key(address));
            rules
                .iter()
                .find(|rule| {
                    (0..8).all(|index| words[index] & rule.mask[index] == rule.value[index])
                })
                .map(|rule| rule.thread_id)
        }
    }
    .ok_or(StateIndexError::AddressOutsideKnownDapp)?;
    Ok(ThreadRouting { thread_id, routing_epoch: view.routing_epoch })
}

pub fn plan_state_updates(
    dirty_accounts: &[DirtyAccountInfo],
    code_registry_root: [u8; 32],
    event_ring_root: [u8; 32],
    snapshot: &AvmStateSnapshot,
) -> Result<StateUpdatePlan, StateIndexError> {
    plan_state_updates_impl(
        dirty_accounts,
        code_registry_root,
        event_ring_root,
        snapshot,
        #[cfg(test)]
        &mut StatePlanWork::default(),
    )
}

#[cfg(test)]
#[derive(Debug, Default)]
struct StatePlanWork {
    previous_lookup: AccountInfoLookupWork,
    owned_previous_records: usize,
    funding_views: usize,
    address_buffer_bytes: usize,
    leaf_buffer_bytes: usize,
}

fn plan_state_updates_impl(
    dirty_accounts: &[DirtyAccountInfo],
    code_registry_root: [u8; 32],
    event_ring_root: [u8; 32],
    snapshot: &AvmStateSnapshot,
    #[cfg(test)] work: &mut StatePlanWork,
) -> Result<StateUpdatePlan, StateIndexError> {
    if dirty_accounts
        .windows(2)
        .any(|pair| address_key(pair[0].address) >= address_key(pair[1].address))
    {
        return Err(StateIndexError::UnsortedDirtyAccounts);
    }
    if code_registry_root == [0; 32] && snapshot.retained.commitment.code_registry_root != [0; 32] {
        return Err(StateIndexError::StaleRegistryRoot);
    }
    if event_ring_root == [0; 32]
        && snapshot.retained.commitment.internal_event_ring_root != [0; 32]
    {
        return Err(StateIndexError::StaleRingRoot);
    }
    // Preserve batch-read error precedence: every address is checked before any
    // transition. Ordering and uniqueness were already checked above, so the
    // owner can read this batch directly without sorting or expanding it again.
    for dirty in dirty_accounts {
        validate_address(dirty.address)?;
    }
    #[cfg(test)]
    STATE_APPLY_WORK.with(|work| {
        let mut n = work.get();
        n[0] += 1;
        work.set(n);
    });
    let mut previous_infos = SortedBatchLookup::new(
        &snapshot.retained.infos,
        dirty_accounts.len(),
        snapshot.account_count(),
    );
    let mut account_delta = Vec::with_capacity(dirty_accounts.len());
    let mut leaf_metadata = Vec::new();
    let mut leaf_bytes_len = 0usize;
    for dirty in dirty_accounts {
        let key = address_key(dirty.address);
        let previous = previous_infos.get_sorted(
            &key,
            #[cfg(test)]
            &mut work.previous_lookup,
        );
        #[cfg(test)]
        {
            work.previous_lookup.snapshot_read_pairs += 1;
        }
        let next = validate_transition(previous, dirty)?;
        #[cfg(test)]
        STATE_APPLY_WORK.with(|work| {
            let mut n = work.get();
            n[1] += 1;
            work.set(n);
        });
        account_delta.push(AccountInfoUpdate {
            address: dirty.address,
            op: dirty.op,
            previous_account_hash: previous.map(|info| info.account_hash),
            body_delta_index: dirty.body_delta_index,
            last_trans_lt: dirty.last_trans_lt,
            next_info: next,
        });
        if dirty.next_info.as_ref() != previous {
            if leaf_metadata.is_empty() {
                leaf_metadata.reserve_exact(dirty_accounts.len());
            }
            if let Some(info) = &dirty.next_info {
                leaf_bytes_len = leaf_bytes_len.saturating_add(account_info_leaf_len(info));
            }
            leaf_metadata.push((key, dirty.next_info.as_ref()));
        }
    }

    // Only changed leaves need bytes. All transitions have now validated; keep
    // borrowing their metadata until the canonical owner seals the new paths.
    let mut leaf_bytes = Vec::with_capacity(leaf_bytes_len);
    #[cfg(test)]
    {
        work.leaf_buffer_bytes = leaf_bytes.capacity();
    }
    for (_, info) in &leaf_metadata {
        if let Some(info) = info {
            append_account_info_leaf(info, &mut leaf_bytes);
        }
    }
    let mut leaf_offset = 0;
    let leaf_updates = leaf_metadata
        .iter()
        .map(|(key, info)| MultiMapUpdate {
            key,
            value: info.map(|info| {
                let start = leaf_offset;
                leaf_offset += account_info_leaf_len(info);
                &leaf_bytes[start..leaf_offset]
            }),
        })
        .collect::<Vec<_>>();
    let account_state = snapshot.retained.account_state.apply(&leaf_updates)?;
    #[cfg(test)]
    STATE_APPLY_WORK.with(|work| {
        let mut n = work.get();
        n[2] += account_delta.len();
        work.set(n);
    });
    Ok(StateUpdatePlan {
        previous_account_state_root: snapshot.retained.commitment.account_state_root,
        account_state_root: account_state.root(),
        code_registry_root,
        internal_event_ring_root: event_ring_root,
        validated_account_delta: Arc::from(account_delta.as_slice()),
        validated_previous_root: snapshot.retained.commitment.account_state_root,
        validated_profile_id: snapshot.retained.account_state.profile_id(),
        account_delta,
        account_state,
    })
}

pub fn commit_state_update(plan: StateUpdatePlan) -> Result<AvmStateCommitment, StateIndexError> {
    validated_plan_commitment(&plan)
}

fn validated_plan_commitment(
    plan: &StateUpdatePlan,
) -> Result<AvmStateCommitment, StateIndexError> {
    if plan.account_state.profile_id() != plan.validated_profile_id {
        return Err(StateIndexError::RootUpdateFailed);
    }
    #[cfg(test)]
    STATE_APPLY_WORK.with(|work| {
        let mut n = work.get();
        n[3] += plan.account_delta.len();
        work.set(n);
    });
    if plan.account_state_root != plan.account_state.root()
        || plan.previous_account_state_root != plan.validated_previous_root
        || plan.account_delta.as_slice() != plan.validated_account_delta.as_ref()
    {
        return Err(StateIndexError::PlanRootMismatch);
    }
    Ok(AvmStateCommitment {
        account_state_root: plan.account_state_root,
        code_registry_root: plan.code_registry_root,
        internal_event_ring_root: plan.internal_event_ring_root,
    })
}

/// Encodes the three fixed-width roots without an alternate wire format.
pub fn encode_state_commitment(commitment: &AvmStateCommitment) -> [u8; 96] {
    let mut encoded = [0; 96];
    encoded[..32].copy_from_slice(&commitment.account_state_root);
    encoded[32..64].copy_from_slice(&commitment.code_registry_root);
    encoded[64..].copy_from_slice(&commitment.internal_event_ring_root);
    encoded
}

fn validate_transition(
    previous: Option<&AccountInfo>,
    dirty: &DirtyAccountInfo,
) -> Result<Option<AccountInfo>, StateIndexError> {
    // The complete dirty-address batch has already passed validate_address.
    match dirty.op {
        AccountInfoOp::Delete => {
            if previous.is_none_or(|info| info.flags & 1 != 0)
                || dirty.next_info.is_some()
                || dirty.body_delta_index.is_some()
            {
                return Err(StateIndexError::InvalidAccountTransition);
            }
            Ok(None)
        }
        AccountInfoOp::Set | AccountInfoOp::Freeze | AccountInfoOp::Unfreeze => {
            let next = dirty.next_info.ok_or(StateIndexError::InvalidAccountTransition)?;
            validate_account_info(&next)?;
            if next.address != dirty.address || next.last_trans_lt != dirty.last_trans_lt {
                return Err(StateIndexError::InvalidAccountTransition);
            }
            validate_frozen_transition(previous, dirty.op, &next)?;
            Ok(Some(next))
        }
    }
}

fn validate_frozen_transition(
    previous: Option<&AccountInfo>,
    op: AccountInfoOp,
    next: &AccountInfo,
) -> Result<(), StateIndexError> {
    let previous_frozen = previous.map(|info| info.flags & 1 != 0);
    let next_frozen = next.flags & 1 != 0;
    match op {
        AccountInfoOp::Set if previous_frozen.is_some_and(|frozen| frozen || next_frozen) => {
            return Err(StateIndexError::InvalidAccountTransition);
        }
        AccountInfoOp::Freeze if previous_frozen != Some(false) || !next_frozen => {
            return Err(StateIndexError::InvalidAccountTransition);
        }
        AccountInfoOp::Unfreeze if previous_frozen != Some(true) || next_frozen => {
            return Err(StateIndexError::InvalidAccountTransition);
        }
        AccountInfoOp::Set | AccountInfoOp::Freeze | AccountInfoOp::Unfreeze => {}
        AccountInfoOp::Delete => unreachable!("delete is handled above"),
    }
    Ok(())
}

/// `AccountInfo.flags` bit of a code deploy account
/// (`addressing-and-account-state.md`).
const CODE_DEPLOY_FLAG: u32 = 0x02;

/// Check the leaf invariants before hashing a received checkpoint record.
pub fn validate_account_info(info: &AccountInfo) -> Result<(), StateIndexError> {
    validate_address(info.address)?;
    // Bit 0x01 Frozen or 0x02 CodeDeploy, at most one set, and a code deploy
    // account has no selected code (`addressing-and-account-state.md`).
    if info.account_hash == [0; 32]
        || info.flags > 2
        || info.flags == CODE_DEPLOY_FLAG && info.selected_code_id.is_some()
        || info.selected_code_id == Some([0; 32])
    {
        return Err(StateIndexError::InvalidAccountInfoLeaf);
    }
    Ok(())
}

fn validate_address(address: AccountAddress) -> Result<(), StateIndexError> {
    if address.dapp_id == [0; 32] || address.account_id == [0; 32] {
        return Err(StateIndexError::InvalidAccountAddress);
    }
    Ok(())
}

const ACCOUNT_INFO_LEAF_LEN_WITHOUT_SELECTED_CODE_ID: usize = 130;
const ACCOUNT_INFO_LEAF_LEN_WITH_SELECTED_CODE_ID: usize = 162;

#[cfg(test)]
fn account_info_leaf(info: &AccountInfo, leaf: &mut Vec<u8>) -> Result<(), StateIndexError> {
    validate_account_info(info)?;
    append_account_info_leaf(info, leaf);
    Ok(())
}

// Call only after the containing snapshot or complete transition batch validates.
fn append_account_info_leaf(info: &AccountInfo, leaf: &mut Vec<u8>) {
    let start = leaf.len();
    leaf.resize(start + account_info_leaf_len(info), 0);
    write_account_info_leaf(info, &mut leaf[start..]);
}

fn write_account_info_leaf(info: &AccountInfo, leaf: &mut [u8]) {
    #[cfg(test)]
    ROOT_INFO_SOURCES.with_borrow_mut(|sources| {
        if let Some(sources) = sources {
            sources.push(std::ptr::from_ref(info) as usize);
        }
    });
    leaf[..32].copy_from_slice(&info.address.dapp_id);
    leaf[32..64].copy_from_slice(&info.address.account_id);
    leaf[64..96].copy_from_slice(&info.account_hash);
    leaf[96..104].copy_from_slice(&info.last_trans_lt.to_le_bytes());
    let offset = match info.selected_code_id {
        Some(selected_code_id) => {
            leaf[104] = 1;
            leaf[105..137].copy_from_slice(&selected_code_id);
            137
        }
        None => {
            leaf[104] = 0;
            105
        }
    };
    leaf[offset..offset + 4].copy_from_slice(&info.flags.to_le_bytes());
    leaf[offset + 4..offset + 8].copy_from_slice(&info.storage_last_paid.to_le_bytes());
    leaf[offset + 8..offset + 24].copy_from_slice(&info.storage_due_payment.to_le_bytes());
    leaf[offset + 24] = info.storage_unpaid_tx_count;
}

const fn account_info_leaf_len(info: &AccountInfo) -> usize {
    if info.selected_code_id.is_some() {
        ACCOUNT_INFO_LEAF_LEN_WITH_SELECTED_CODE_ID
    } else {
        ACCOUNT_INFO_LEAF_LEN_WITHOUT_SELECTED_CODE_ID
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AccountStateRootWork {
    backing_buffer_allocations: usize,
    encoded_leaves: usize,
    map_records_visited: usize,
    metadata_buffer_allocations: usize,
    metadata_buffer_bytes: usize,
}

#[cfg(test)]
struct AccountStateRootComputation {
    root: [u8; 32],
    #[cfg(test)]
    work: AccountStateRootWork,
}

#[cfg(test)]
std::thread_local! {
    static SORTED_PARENT_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static STATE_APPLY_WORK: std::cell::Cell<[usize; 5]> = const { std::cell::Cell::new([0; 5]) };
    static DIRECT_REBUILT_MAPS: std::cell::Cell<[usize; 2]> = const { std::cell::Cell::new([0; 2]) };
    static DIRECT_COPIED_RECORDS: std::cell::Cell<[usize; 2]> = const { std::cell::Cell::new([0; 2]) };
    static ROOT_INFO_SOURCES: std::cell::RefCell<Option<Vec<usize>>> = const { std::cell::RefCell::new(None) };
    static BATCH_LOOKUP_MATERIALIZED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn retain_account_state(
    infos: &AccountRecords<AccountInfo>,
    account_count: usize,
    profile_id: u32,
) -> Result<AccountStateTree, StateIndexError> {
    #[cfg(test)]
    STATE_APPLY_WORK.with(|work| {
        let mut n = work.get();
        n[4] += 1;
        work.set(n);
    });
    let mut bytes = Vec::with_capacity(
        account_count.saturating_mul(ACCOUNT_INFO_LEAF_LEN_WITH_SELECTED_CODE_ID),
    );
    let mut metadata = Vec::with_capacity(account_count);
    for (key, info) in infos.iter() {
        let start = bytes.len();
        append_account_info_leaf(info, &mut bytes);
        metadata.push((key, start..bytes.len()));
    }
    let entries = metadata
        .iter()
        .map(|(key, range)| MultiMapEntry { key: *key, value: &bytes[range.clone()] })
        .collect::<Vec<_>>();
    match profile_id {
        1 => MultiMapSnapshot::new(&entries, 64).map(AccountStateTree::Legacy),
        2 => CompactMultiMapSnapshot::new(&entries, 64).map(AccountStateTree::Compact),
        _ => return Err(StateIndexError::RootUpdateFailed),
    }
    .map_err(|_| StateIndexError::RootUpdateFailed)
}

#[cfg(test)]
fn account_state_root(infos: &AccountRecords<AccountInfo>) -> Result<[u8; 32], StateIndexError> {
    Ok(compute_account_state_root(infos)?.root)
}

#[cfg(test)]
fn compute_account_state_root(
    infos: &AccountRecords<AccountInfo>,
) -> Result<AccountStateRootComputation, StateIndexError> {
    compute_account_state_root_from_infos(infos.iter().map(|(key, info)| (*key, info)), infos.len())
}

#[cfg(test)]
fn compute_account_state_root_from_infos<'a>(
    infos: impl Iterator<Item = ([u8; 64], &'a AccountInfo)>,
    info_count: usize,
) -> Result<AccountStateRootComputation, StateIndexError> {
    let requested_capacity = info_count.saturating_mul(ACCOUNT_INFO_LEAF_LEN_WITH_SELECTED_CODE_ID);
    let mut leaf_bytes = Vec::with_capacity(requested_capacity);
    let mut leaf_metadata = Vec::with_capacity(info_count);
    #[cfg(test)]
    let mut work = AccountStateRootWork {
        backing_buffer_allocations: usize::from(requested_capacity != 0),
        metadata_buffer_allocations: usize::from(leaf_metadata.capacity() != 0),
        metadata_buffer_bytes: leaf_metadata.capacity() * std::mem::size_of::<([u8; 64], usize)>(),
        ..AccountStateRootWork::default()
    };
    #[cfg(test)]
    let mut observed_capacity = leaf_bytes.capacity();

    for (key, info) in infos {
        let leaf_start = leaf_bytes.len();
        account_info_leaf(info, &mut leaf_bytes)?;
        leaf_metadata.push((key, leaf_start + account_info_leaf_len(info)));
        #[cfg(test)]
        {
            work.encoded_leaves += 1;
            work.map_records_visited += 1;
            if leaf_bytes.capacity() != observed_capacity {
                work.backing_buffer_allocations += 1;
                observed_capacity = leaf_bytes.capacity();
            }
        }
    }

    let mut entries = Vec::with_capacity(info_count);
    let mut leaf_offset = 0;
    for (key, leaf_end) in &leaf_metadata {
        entries.push(MultiMapEntry { key, value: &leaf_bytes[leaf_offset..*leaf_end] });
        leaf_offset = *leaf_end;
    }
    debug_assert_eq!(leaf_offset, leaf_bytes.len());

    let root = multi_map_root(&entries, 64).map_err(|_| StateIndexError::RootUpdateFailed)?;
    Ok(AccountStateRootComputation {
        root,
        #[cfg(test)]
        work,
    })
}

#[cfg(test)]
fn account_state_root_with_work(
    infos: &AccountRecords<AccountInfo>,
) -> Result<([u8; 32], AccountStateRootWork), StateIndexError> {
    let computation = compute_account_state_root(infos)?;
    Ok((computation.root, computation.work))
}

const fn address_key(address: AccountAddress) -> [u8; 64] {
    let mut key = [0; 64];
    let mut index = 0;
    while index < 32 {
        key[index] = address.dapp_id[index];
        key[index + 32] = address.account_id[index];
        index += 1;
    }
    key
}

#[cfg(test)]
mod tests {
    mod batch_focus_tests;
    use super::*;

    mod snapshot_range_partition_tests;

    fn fixture_config(profile_id: u32) -> avm_config::ConfigSnapshot {
        let mut config = avm_config::fixtures::valid_core_profile_minimal();
        config.system.account_state_root_profile_id = profile_id;
        let schema = avm_config::fixtures::active_event_schema_profile();
        avm_config::snapshot(config, schema.clone(), schema.schema_hash).unwrap()
    }

    fn fixture_bytes(tag: u8, value: u32) -> [u8; 32] {
        let mut bytes = [tag; 32];
        bytes[..4].copy_from_slice(&value.to_le_bytes());
        bytes
    }

    fn fixture_account_info(index: u32, with_selected_code_id: bool) -> AccountInfo {
        let address = AccountAddress {
            dapp_id: fixture_bytes(0xd1, index % 97),
            account_id: fixture_bytes(0xa1, index),
        };
        AccountInfo {
            address,
            account_hash: fixture_bytes(0xb1, index.wrapping_mul(17).wrapping_add(3)),
            last_trans_lt: 10_000 + u64::from(index),
            selected_code_id: with_selected_code_id
                .then(|| fixture_bytes(0xc1, index.wrapping_mul(31).wrapping_add(5))),
            flags: u32::from(index.is_multiple_of(7) && index != 0),
            storage_last_paid: index.wrapping_mul(11),
            storage_due_payment: u128::from(index) * 1_000_003,
            storage_unpaid_tx_count: (index % 251) as u8,
        }
    }

    fn fixture_account_infos(
        indexes: impl IntoIterator<Item = u32>,
    ) -> AccountRecords<AccountInfo> {
        indexes
            .into_iter()
            .map(|index| {
                let info = fixture_account_info(index, index % 3 != 0);
                (address_key(info.address), info)
            })
            .collect()
    }

    fn fixture_lookup_snapshot(count: u32) -> AvmStateSnapshot {
        fixture_lookup_snapshot_for_profile(count, 1)
    }

    #[test]
    fn account_infos_borrows_canonical_members_without_funding_only_entries() {
        for profile in [1, 2] {
            for count in [0, 1, 257] {
                let snapshot = fixture_lookup_snapshot_for_profile(count, profile);
                let commitment = AvmStateCommitment::from(&snapshot);
                let mut expected = (0..count)
                    .map(|index| fixture_account_info(index, index % 3 != 0))
                    .collect::<Vec<_>>();
                expected.sort_by_key(|info| address_key(info.address));
                let fork = snapshot.clone();
                for owner in [&snapshot, &fork] {
                    let actual = owner.account_infos().collect::<Vec<_>>();
                    assert_eq!(actual.len(), owner.account_count());
                    assert_eq!(actual.iter().map(|info| **info).collect::<Vec<_>>(), expected);
                    for info in actual {
                        assert!(std::ptr::eq(
                            info,
                            snapshot.retained.infos.get(&address_key(info.address)).unwrap()
                        ));
                    }
                    assert_eq!(AvmStateCommitment::from(owner), commitment);
                }
                let funding_only = fixture_account_info(count, true).address;
                assert!(snapshot.retained.funding.get(&address_key(funding_only)).is_none());
                assert!(!snapshot.account_infos().any(|info| info.address == funding_only));
            }
        }
    }

    #[test]
    fn structural_import_joins_independent_roots_funding_and_keeps_parents() {
        for profile in [1, 2] {
            let parent = fixture_topology_snapshot(1024, profile);
            let keys = parent.retained.infos.keys().copied().collect::<Vec<_>>();
            let source_ranges = [(keys[319], Some(keys[601])), (keys[903], None)];
            let routing = AvmRoutingView::from(([0x81; 32], [0x83; 34], 2, vec![]));
            let source = parent.retain_account_ranges(&source_ranges, routing.clone()).unwrap();
            let destination = parent
                .retain_account_ranges(
                    &[([0; 64], Some(keys[319])), (keys[601], Some(keys[903]))],
                    routing.clone(),
                )
                .unwrap();
            let evolve = |snapshot: AvmStateSnapshot, hash| {
                let mut info = *snapshot.retained.infos.values().next().unwrap();
                info.account_hash = hash;
                info.last_trans_lt += 1;
                let plan = plan_state_updates(
                    &[fixture_dirty(info, AccountInfoOp::Set)],
                    hash,
                    hash,
                    &snapshot,
                )
                .unwrap();
                AvmStateSnapshot::try_from((snapshot, &plan, vec![])).unwrap()
            };
            let source = evolve(source, [0x11; 32]);
            let destination = evolve(destination, [0x22; 32]);
            let before = (source.clone(), destination.clone());
            records::PAGE_EDIT_WORK.with(|work| work.set([0; 2]));
            let joined = destination
                .import_account_ranges(&source, &source_ranges, routing.clone())
                .unwrap();
            assert_eq!(records::PAGE_EDIT_WORK.with(|work| work.get()[0]), 0);
            assert_eq!(joined.account_count(), 1025);
            assert_eq!(joined.retained.commitment.code_registry_root, [0x22; 32]);
            assert_eq!(joined.retained.commitment.internal_event_ring_root, [0x22; 32]);
            assert_eq!(joined.block_context.block_lt, 0);
            assert_eq!(joined.block_context.block_time, 0);
            assert_eq!(
                joined.retained.commitment.account_state_root,
                reference_account_state_root_for_profile(&joined.retained.infos, profile)
            );
            for original in [&source, &destination] {
                for (key, info) in original.retained.infos.iter() {
                    assert!(std::ptr::eq(joined.retained.infos.get(key).unwrap(), info));
                }
                for (key, funding) in original.retained.funding.iter() {
                    assert!(std::ptr::eq(joined.retained.funding.get(key).unwrap(), funding));
                }
            }
            assert_eq!((source.clone(), destination.clone()), before);
            assert_eq!(
                joined.import_account_ranges(&source, &source_ranges, routing.clone()),
                Err(StateIndexError::DuplicateAccountAddress)
            );
            assert_eq!(
                joined.import_account_ranges(&source, &[(keys[2], Some(keys[1]))], routing.clone()),
                Err(StateIndexError::UnsortedDirtyAccounts)
            );
            let other_profile = fixture_lookup_snapshot_for_profile(1, 3 - profile);
            assert_eq!(
                joined.import_account_ranges(&other_profile, &[], routing.clone()),
                Err(StateIndexError::RootUpdateFailed)
            );
            let mut missing = routing.clone();
            missing.view_id = [0; 32];
            assert_eq!(
                joined.import_account_ranges(&other_profile, &[], missing),
                Err(StateIndexError::RoutingViewMissing)
            );
            let funding_only = address_key(fixture_account_info(1024, true).address);
            let upper = joined.retained.infos.keys().copied().find(|key| *key > funding_only);
            assert_eq!(
                joined.import_account_ranges(&source, &[(funding_only, upper)], routing),
                Err(StateIndexError::DuplicateAccountAddress)
            );
        }
    }

    #[test]
    fn structural_crop_preserves_metadata_funding_roots_and_parent() {
        for profile in [1, 2] {
            let parent = fixture_topology_snapshot(1024, profile);
            let before = parent.clone();
            let keys = parent.retained.infos.keys().copied().collect::<Vec<_>>();
            let ranges = [(keys[17], Some(keys[319])), (keys[601], Some(keys[903]))];
            let contains = |key: &[u8; 64]| {
                ranges.iter().any(|(lo, hi)| key >= lo && hi.is_none_or(|hi| *key < hi))
            };
            let routing = AvmRoutingView::from(([0x71; 32], [0x73; 34], 2, vec![]));
            let cropped = parent.retain_account_ranges(&ranges, routing.clone()).unwrap();
            assert_eq!(parent.account_count(), 1025);
            assert_eq!(cropped.account_count(), 604);
            let infos = parent
                .retained
                .infos
                .iter()
                .filter(|(key, _)| contains(key))
                .map(|(_, info)| *info)
                .collect::<Vec<_>>();
            let funding = parent
                .retained
                .funding
                .iter()
                .filter(|(key, _)| contains(key))
                .map(|(key, value)| {
                    (
                        AccountAddress {
                            dapp_id: key[..32].try_into().unwrap(),
                            account_id: key[32..].try_into().unwrap(),
                        },
                        value.extra.clone(),
                    )
                })
                .collect::<Vec<_>>();
            let rebuilt = AvmStateSnapshot::try_from((
                infos,
                funding,
                AvmStateCommitment { account_state_root: [0; 32], ..parent.retained.commitment },
                routing,
                &fixture_config(profile),
            ))
            .unwrap();
            assert_eq!(cropped, rebuilt);
            assert_eq!(parent, before);
            assert!(cropped
                .retained
                .infos
                .iter()
                .all(|(key, info)| std::ptr::eq(info, parent.retained.infos.get(key).unwrap())));
            let mut info = *cropped.retained.infos.iter().next().unwrap().1;
            info.last_trans_lt += 1;
            info.account_hash = [0x37; 32];
            assert_plan_matches_profile_reference(
                &cropped,
                &[fixture_dirty(info, AccountInfoOp::Set)],
                profile,
            );
            assert_eq!(parent, before);
            assert_eq!(parent.account_key_at_or_after(keys[18]), Some(keys[18]));
            let funding_only = address_key(fixture_account_info(1024, true).address);
            assert_eq!(parent.account_key_at_or_after(funding_only), Some(funding_only));
            let next_account = keys.iter().copied().find(|key| *key > funding_only);
            let funded = parent
                .retain_account_ranges(&[(funding_only, next_account)], before.as_ref().clone())
                .unwrap();
            assert_eq!(funded.account_count(), 1);
            assert_eq!(funded.account_key_at_or_after(funding_only), Some(funding_only));
            let empty = parent.retain_account_ranges(&[], before.as_ref().clone()).unwrap();
            assert_eq!(empty.account_count(), 0);
            assert_eq!(parent.account_key_at_or_after([0xff; 64]), None);
            assert!(parent
                .retain_account_ranges(&[(keys[3], Some(keys[2]))], before.as_ref().clone())
                .is_err());
            assert_eq!(parent, before);
        }
    }

    fn fixture_uninit_info(index: u32) -> AccountInfo {
        AccountInfo {
            selected_code_id: None,
            flags: 0,
            storage_last_paid: 0,
            storage_due_payment: 0,
            storage_unpaid_tx_count: 0,
            ..fixture_account_info(index, false)
        }
    }

    fn fixture_topology_snapshot(count: u32, profile: u32) -> AvmStateSnapshot {
        let base = fixture_lookup_snapshot_for_profile(count, profile);
        let info = fixture_uninit_info(count);
        let mut infos = base.account_infos().copied().collect::<Vec<_>>();
        infos.push(info);
        let mut funding = base
            .retained
            .funding
            .iter()
            .map(|(key, value)| {
                (
                    AccountAddress {
                        dapp_id: key[..32].try_into().unwrap(),
                        account_id: key[32..].try_into().unwrap(),
                    },
                    value.extra.clone(),
                )
            })
            .collect::<Vec<_>>();
        funding.push((
            info.address,
            vec![(0, u128::from(count) * 101), (2, u128::from(count)), (7, 0)],
        ));
        AvmStateSnapshot::try_from((
            infos,
            funding,
            AvmStateCommitment::default(),
            <AvmStateSnapshot as AsRef<AvmRoutingView>>::as_ref(&base).clone(),
            &fixture_config(profile),
        ))
        .unwrap()
    }

    fn fixture_lookup_snapshot_for_profile(count: u32, profile_id: u32) -> AvmStateSnapshot {
        fixture_snapshot(count, profile_id, u32::MAX)
    }

    /// The same snapshot without frozen accounts: an update may set or delete each.
    fn fixture_active_snapshot(count: u32, profile_id: u32) -> AvmStateSnapshot {
        fixture_snapshot(count, profile_id, 0)
    }

    fn fixture_snapshot(count: u32, profile_id: u32, flags_mask: u32) -> AvmStateSnapshot {
        let infos = fixture_account_infos(0..count)
            .into_iter()
            .map(|(_, info)| AccountInfo { flags: info.flags & flags_mask, ..info })
            .collect::<Vec<_>>();
        let funding = (0..count)
            .filter(|index| index % 3 == 0)
            .map(|index| {
                let extra = if index % 2 == 0 {
                    vec![(0, u128::from(index) * 101), (2, u128::from(index)), (7, 0)]
                } else {
                    vec![(0, u128::from(index) * 101)]
                };
                (fixture_account_info(index, true).address, extra)
            })
            .collect::<Vec<_>>();
        AvmStateSnapshot::try_from((
            infos,
            funding,
            AvmStateCommitment::default(),
            AvmRoutingView::from(([0x71; 32], [0x72; 34], 1, vec![])),
            &fixture_config(profile_id),
        ))
        .unwrap()
    }

    // Exact two-tree preparation/expansion from c95cdac, retained only as an oracle.
    fn reference_lookup_account_infos<'a>(
        addresses: &[AccountAddress],
        snapshot: &'a AvmStateSnapshot,
    ) -> Result<AccountInfoBatch<'a>, StateIndexError> {
        let mut unique = BTreeSet::new();
        for address in addresses {
            validate_address(*address)?;
            unique.insert(address_key(*address));
        }
        let loaded = unique
            .into_iter()
            .map(|key| {
                (
                    key,
                    (
                        snapshot.retained.infos.get(&key).copied(),
                        snapshot.retained.funding.get(&key),
                    ),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        static EMPTY_EXTRA: [(u32, AvmAmount); 0] = [];
        Ok(AccountInfoBatch {
            records: addresses.iter().map(|address| loaded[&address_key(*address)].0).collect(),
            deploy_funding: addresses
                .iter()
                .map(|address| {
                    loaded[&address_key(*address)]
                        .1
                        .map_or(DeployFundingView { extra: &EMPTY_EXTRA }, |funding| {
                            DeployFundingView { extra: &funding.extra }
                        })
                })
                .collect(),
        })
    }

    #[test]
    fn batch_lookup_groups_once_and_expands_without_result_lookups() {
        let snapshot = fixture_lookup_snapshot(512);
        let commitment = AvmStateCommitment::from(&snapshot);
        let mut sorted =
            (0..514).map(|index| fixture_account_info(index, true).address).collect::<Vec<_>>();
        sorted.sort_unstable_by_key(|address| address_key(*address));
        let mut shuffled = sorted.clone();
        shuffled.reverse();
        shuffled.rotate_left(97);
        let mut duplicates = shuffled.clone();
        duplicates.extend(shuffled.iter().step_by(7).copied());
        for addresses in [vec![], sorted, shuffled, duplicates] {
            let expected = reference_lookup_account_infos(&addresses, &snapshot).unwrap();
            let mut work = AccountInfoLookupWork::default();
            let actual = lookup_account_infos_impl(&addresses, &snapshot, &mut work).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(lookup_account_infos(&addresses, &snapshot).unwrap(), expected);
            let unique =
                addresses.iter().map(|address| address_key(*address)).collect::<BTreeSet<_>>();
            assert_eq!(work.snapshot_read_pairs, unique.len());
            assert_eq!(work.output_positions, addresses.len());
            assert_eq!(work.key_encodings, addresses.len());
            assert_eq!(work.result_lookups, 0);
            assert_eq!(
                work.key_buffer_bytes,
                addresses.len() * std::mem::size_of::<([u8; 64], usize)>()
            );
            for (index, address) in addresses.iter().enumerate() {
                let funding = actual.deploy_funding[index];
                match snapshot.retained.funding.get(&address_key(*address)) {
                    Some(committed) => {
                        assert_eq!(funding.extra, committed.extra);
                        assert_eq!(funding.extra.as_ptr(), committed.extra.as_ptr());
                    }
                    None => {
                        assert!(funding.extra.is_empty());
                    }
                }
            }
        }
        assert_eq!(AvmStateCommitment::from(&snapshot), commitment);
    }

    #[test]
    fn dense_and_sparse_batches_preserve_order_and_borrowed_funding() {
        let snapshot = fixture_lookup_snapshot(256);
        let all =
            (0..258).map(|index| fixture_account_info(index, true).address).collect::<Vec<_>>();
        let sparse = vec![all[255], all[0], all[256], all[257]];
        let mut dense = all.clone();
        dense.reverse();
        dense.rotate_left(79);
        dense.extend_from_slice(&sparse);
        let repeated = sparse.iter().cycle().take(10_000).copied().collect::<Vec<_>>();
        for addresses in [vec![], sparse, dense, repeated] {
            let expected = reference_lookup_account_infos(&addresses, &snapshot).unwrap();
            for retained in [&snapshot, &snapshot.clone()] {
                let actual = lookup_account_infos(&addresses, retained).unwrap();
                assert_eq!(actual, expected);
                for (position, address) in addresses.iter().enumerate() {
                    if let Some(funding) = retained.retained.funding.get(&address_key(*address)) {
                        assert_eq!(
                            actual.deploy_funding[position].extra.as_ptr(),
                            funding.extra.as_ptr()
                        );
                    } else {
                        assert!(actual.deploy_funding[position].extra.is_empty());
                    }
                }
            }
        }
        let uninit = fixture_account_info(6, false);
        let funded = lookup_account_infos(&[uninit.address], &snapshot).unwrap();
        assert_eq!(funded.records, [Some(uninit)]);
        assert_eq!(funded.deploy_funding[0].extra, [(0, 6 * 101), (2, 6), (7, 0)]);
        let absent = lookup_account_infos(&[all[256]], &snapshot).unwrap();
        assert_eq!(absent.records, [None]);
        assert!(absent.deploy_funding[0].extra.is_empty());
    }

    #[test]
    fn partitioned_dense_lookup_does_not_rescan_parent_prefixes() {
        let key = |i: u32| {
            let mut key = [0; 64];
            key[..4].copy_from_slice(&i.to_be_bytes());
            key
        };
        let map = (0..4096).map(|i| (key(i), i)).collect::<AccountRecords<_>>();
        let mut work = AccountInfoLookupWork::default();
        for partition in 0..4 {
            let start = partition * 1024;
            let mut lookup = SortedBatchLookup::starting_at(&map, 4096, key(start));
            for i in start..start + 1024 {
                assert_eq!(lookup.get_sorted(&key(i), &mut work), Some(&i));
            }
        }
        assert_eq!(work.tree_index_lookups, 0);
        assert_eq!(work.tree_entries_advanced, 4096 - 4);
    }

    #[test]
    fn dense_lookup_bounds_tree_work_without_scanning_for_sparse_keys() {
        let snapshot = fixture_lookup_snapshot(256);
        let all =
            (0..258).map(|index| fixture_account_info(index, true).address).collect::<Vec<_>>();
        let mut dense_work = AccountInfoLookupWork::default();
        let dense = lookup_account_infos_impl(&all, &snapshot, &mut dense_work).unwrap();
        assert_eq!(dense, reference_lookup_account_infos(&all, &snapshot).unwrap());
        assert_eq!(dense_work.tree_index_lookups, 0);
        assert!(dense_work.tree_entries_advanced > 0);
        assert!(
            dense_work.tree_entries_advanced
                <= snapshot.retained.infos.len() + snapshot.retained.funding.len()
        );
        assert_eq!(dense_work.snapshot_read_pairs, all.len());

        let sparse = [all[0], all[257]].into_iter().cycle().take(10_000).collect::<Vec<_>>();
        let mut sparse_work = AccountInfoLookupWork::default();
        let batch = lookup_account_infos_impl(&sparse, &snapshot, &mut sparse_work).unwrap();
        assert_eq!(batch, reference_lookup_account_infos(&sparse, &snapshot).unwrap());
        assert_eq!(sparse_work.snapshot_read_pairs, 2);
        assert_eq!(sparse_work.tree_index_lookups, 4);
        assert_eq!(sparse_work.tree_entries_advanced, 0);
    }

    #[test]
    fn batch_lookup_rejects_first_invalid_address_before_any_snapshot_read() {
        let snapshot = fixture_lookup_snapshot(4);
        let info = fixture_account_info(1, true);
        for invalid in [
            AccountInfo { account_hash: [0; 32], ..info },
            AccountInfo { selected_code_id: Some([0; 32]), ..info },
            AccountInfo { flags: 8, ..info },
        ] {
            assert_eq!(
                AvmStateSnapshot::try_from((
                    vec![invalid],
                    AvmStateCommitment::default(),
                    snapshot.as_ref().clone(),
                    &fixture_config(1),
                )),
                Err(StateIndexError::InvalidAccountInfoLeaf)
            );
        }
        let valid = fixture_account_info(1, true).address;
        let zero_dapp = AccountAddress { dapp_id: [0; 32], ..valid };
        let zero_account = AccountAddress { account_id: [0; 32], ..valid };
        for (addresses, validated_prefix) in [
            (vec![zero_dapp, valid, zero_account], 0),
            (vec![valid, valid, zero_account, zero_dapp], 2),
            (vec![valid, zero_dapp, zero_account], 1),
        ] {
            let mut work = AccountInfoLookupWork::default();
            assert_eq!(
                lookup_account_infos_impl(&addresses, &snapshot, &mut work),
                Err(StateIndexError::InvalidAccountAddress)
            );
            assert_eq!(
                lookup_account_infos(&addresses, &snapshot),
                reference_lookup_account_infos(&addresses, &snapshot)
            );
            assert_eq!(work.key_encodings, validated_prefix);
            assert_eq!(work.snapshot_read_pairs, 0);
            assert_eq!(work.result_lookups, 0);
            assert_eq!(work.output_positions, 0);
            assert_eq!(work.sort_comparisons, 0);
        }
    }

    #[test]
    fn batch_lookup_10k_diagnostic_comparison() {
        let snapshot = fixture_lookup_snapshot(10_000);
        let sorted = snapshot.retained.infos.values().map(|info| info.address).collect::<Vec<_>>();
        let mut shuffled = sorted.clone();
        for index in 0..shuffled.len() {
            shuffled.swap(index, (index * 7_919 + 97) % sorted.len());
        }
        let duplicates =
            shuffled.iter().take(1_000).cycle().take(10_000).copied().collect::<Vec<_>>();
        for (shape, addresses) in
            [("sorted", sorted), ("shuffled", shuffled), ("duplicates", duplicates)]
        {
            let unique = addresses
                .iter()
                .map(|address| address_key(*address))
                .collect::<BTreeSet<_>>()
                .len();
            for round in 0..2 {
                let legacy = || {
                    let start = std::time::Instant::now();
                    let batch =
                        reference_lookup_account_infos(std::hint::black_box(&addresses), &snapshot)
                            .unwrap();
                    (batch, start.elapsed())
                };
                let indexed = || {
                    let start = std::time::Instant::now();
                    let batch =
                        lookup_account_infos(std::hint::black_box(&addresses), &snapshot).unwrap();
                    (batch, start.elapsed())
                };
                let ((expected, before), (actual, after)) = if round == 0 {
                    (legacy(), indexed())
                } else {
                    let actual = indexed();
                    (legacy(), actual)
                };
                assert_eq!(actual, expected);
                let mut work = AccountInfoLookupWork::default();
                assert_eq!(
                    lookup_account_infos_impl(&addresses, &snapshot, &mut work).unwrap(),
                    expected
                );
                assert_eq!(work.key_encodings, addresses.len());
                assert_eq!(work.snapshot_read_pairs, unique);
                assert_eq!(work.result_lookups, 0);
                assert_eq!(work.output_positions, addresses.len());
                eprintln!("batch lookup diagnostic (non-gating): {shape} round={round} two_tree={before:?} indexed={after:?} work={work:?}");
            }
        }
    }

    fn reference_account_info_leaf(info: &AccountInfo) -> Vec<u8> {
        let mut leaf = Vec::with_capacity(if info.selected_code_id.is_some() { 162 } else { 130 });
        leaf.extend_from_slice(&info.address.dapp_id);
        leaf.extend_from_slice(&info.address.account_id);
        leaf.extend_from_slice(&info.account_hash);
        leaf.extend_from_slice(&info.last_trans_lt.to_le_bytes());
        match info.selected_code_id {
            Some(selected_code_id) => {
                leaf.push(1);
                leaf.extend_from_slice(&selected_code_id);
            }
            None => leaf.push(0),
        }
        leaf.extend_from_slice(&info.flags.to_le_bytes());
        leaf.extend_from_slice(&info.storage_last_paid.to_le_bytes());
        leaf.extend_from_slice(&info.storage_due_payment.to_le_bytes());
        leaf.push(info.storage_unpaid_tx_count);
        leaf
    }

    fn reference_account_state_root(infos: &AccountRecords<AccountInfo>) -> [u8; 32] {
        reference_account_state_root_for_profile(infos, 1)
    }

    fn reference_account_state_root_for_profile(
        infos: &AccountRecords<AccountInfo>,
        profile_id: u32,
    ) -> [u8; 32] {
        let leaves = infos
            .iter()
            .map(|(key, info)| (*key, reference_account_info_leaf(info)))
            .collect::<Vec<_>>();
        let entries =
            leaves.iter().map(|(key, value)| MultiMapEntry { key, value }).collect::<Vec<_>>();
        match profile_id {
            1 => multi_map_root(&entries, 64).unwrap(),
            2 => reference_compact_account_root(&entries, 0),
            _ => panic!("invalid fixture profile"),
        }
    }

    // Independent fresh rebuild of canonical-encoding.md's Compact V1 preimages.
    // This oracle never uses the retained tree, its cached hashes, or its updates.
    fn reference_compact_account_root(entries: &[MultiMapEntry<'_>], depth: u16) -> [u8; 32] {
        use avm_canonical::hash_domain;
        use avm_canonical::HashDomain;
        let mut payload = 64u16.to_le_bytes().to_vec();
        if entries.is_empty() {
            assert_eq!(depth, 0);
            payload.extend_from_slice(&depth.to_le_bytes());
            return hash_domain(HashDomain::MultiMapCompactEmptyV1, &payload);
        }
        if depth == 128 {
            assert_eq!(entries.len(), 1);
            let entry = &entries[0];
            payload.extend_from_slice(entry.key);
            payload.extend_from_slice(&(entry.value.len() as u32).to_le_bytes());
            payload.extend_from_slice(entry.value);
            return hash_domain(HashDomain::MultiMapCompactLeafV1, &payload);
        }
        let nibble = |key: &[u8], at: u16| {
            let byte = key[usize::from(at / 2)];
            if at.is_multiple_of(2) {
                byte >> 4
            } else {
                byte & 15
            }
        };
        let mut end = depth;
        while end < 128
            && nibble(entries[0].key, end) == nibble(entries[entries.len() - 1].key, end)
        {
            end += 1;
        }
        payload.extend_from_slice(&depth.to_le_bytes());
        if end > depth {
            payload.extend_from_slice(&end.to_le_bytes());
            for at in (depth..end).step_by(2) {
                let low = if at + 1 < end { nibble(entries[0].key, at + 1) } else { 0 };
                payload.push((nibble(entries[0].key, at) << 4) | low);
            }
            payload.extend_from_slice(&reference_compact_account_root(entries, end));
            return hash_domain(HashDomain::MultiMapCompactPathV1, &payload);
        }
        let mut bitmap = 0u16;
        let mut children = Vec::new();
        for group in entries.chunk_by(|a, b| nibble(a.key, depth) == nibble(b.key, depth)) {
            bitmap |= 1 << nibble(group[0].key, depth);
            children.extend_from_slice(&reference_compact_account_root(group, depth + 1));
        }
        assert!(bitmap.count_ones() >= 2);
        payload.extend_from_slice(&bitmap.to_le_bytes());
        payload.extend_from_slice(&children);
        hash_domain(HashDomain::MultiMapCompactBranchV1, &payload)
    }

    fn fixture_dirty(info: AccountInfo, op: AccountInfoOp) -> DirtyAccountInfo {
        DirtyAccountInfo {
            address: info.address,
            op,
            body_delta_index: (op != AccountInfoOp::Delete).then_some(0),
            last_trans_lt: info.last_trans_lt,
            next_info: (op != AccountInfoOp::Delete).then_some(info),
        }
    }

    fn assert_plan_matches_tree_reference(
        snapshot: &AvmStateSnapshot,
        dirty: &[DirtyAccountInfo],
    ) -> StateUpdatePlan {
        assert_plan_matches_profile_reference(snapshot, dirty, 1)
    }

    fn assert_plan_matches_profile_reference(
        snapshot: &AvmStateSnapshot,
        dirty: &[DirtyAccountInfo],
        profile_id: u32,
    ) -> StateUpdatePlan {
        let mut expected = snapshot.retained.infos.as_ref().clone();
        for update in dirty {
            match update.next_info {
                Some(info) => {
                    expected.insert(address_key(update.address), info);
                }
                None => {
                    expected.remove(&address_key(update.address));
                }
            }
        }
        let plan = plan_state_updates(dirty, [0xa1; 32], [0xa2; 32], snapshot).unwrap();
        assert_eq!(
            plan.account_state_root,
            reference_account_state_root_for_profile(&expected, profile_id)
        );
        assert_eq!(
            plan.previous_account_state_root,
            snapshot.retained.commitment.account_state_root
        );
        assert_eq!(plan.code_registry_root, [0xa1; 32]);
        assert_eq!(plan.internal_event_ring_root, [0xa2; 32]);
        assert_eq!(plan.account_delta.len(), dirty.len());
        for (actual, expected) in plan.account_delta.iter().zip(dirty) {
            assert_eq!(actual.address, expected.address);
            assert_eq!(actual.op, expected.op);
            assert_eq!(actual.body_delta_index, expected.body_delta_index);
            assert_eq!(actual.last_trans_lt, expected.last_trans_lt);
            assert_eq!(actual.next_info, expected.next_info);
            assert_eq!(
                actual.previous_account_hash,
                snapshot
                    .retained
                    .infos
                    .get(&address_key(expected.address))
                    .map(|info| info.account_hash)
            );
        }
        plan
    }

    fn mixed_dirty_accounts() -> Vec<DirtyAccountInfo> {
        let mut dirty = vec![fixture_dirty(fixture_account_info(0, false), AccountInfoOp::Delete)];
        for (index, op) in [
            (1, AccountInfoOp::Freeze),
            (3, AccountInfoOp::Set),
            (7, AccountInfoOp::Unfreeze),
            (97, AccountInfoOp::Set),
            (120, AccountInfoOp::Set),
        ] {
            let mut info = fixture_account_info(index, index % 3 != 0);
            info.last_trans_lt += 100;
            info.account_hash = fixture_bytes(0xf1, index);
            info.flags = u32::from(op == AccountInfoOp::Freeze);
            dirty.push(fixture_dirty(info, op));
        }
        dirty.sort_unstable_by_key(|update| address_key(update.address));
        dirty
    }

    #[test]
    fn account_root_profiles_bind_both_constructors_and_only_change_the_account_root() {
        for count in [0, 1, 12] {
            let mut commitments = Vec::new();
            for profile_id in [1, 2] {
                let config = fixture_config(profile_id);
                let snapshot = fixture_lookup_snapshot_for_profile(count, profile_id);
                let commitment = AvmStateCommitment::from(&snapshot);
                assert_eq!(
                    commitment.account_state_root,
                    reference_account_state_root_for_profile(&snapshot.retained.infos, profile_id)
                );
                let mut infos = snapshot.retained.infos.values().copied().collect::<Vec<_>>();
                infos.reverse();
                let reconstructed = AvmStateSnapshot::try_from((
                    infos,
                    commitment,
                    snapshot.as_ref().clone(),
                    &config,
                ))
                .unwrap();
                assert_eq!(AvmStateCommitment::from(&reconstructed), commitment);
                assert_eq!(reconstructed.retained.infos, snapshot.retained.infos);
                assert_eq!(reconstructed.as_ref(), snapshot.as_ref());
                let plan = assert_plan_matches_profile_reference(&snapshot, &[], profile_id);
                commitments.push(encode_state_commitment(&commit_state_update(plan).unwrap()));
            }
            assert_ne!(commitments[0][..32], commitments[1][..32]);
            assert_eq!(commitments[0][32..], commitments[1][32..]);
        }
    }

    #[test]
    fn profile_rebind_is_checked_constant_work_and_preserves_context_and_forks() {
        for profile_id in [1, 2] {
            let config = fixture_config(profile_id);
            let snapshot = fixture_lookup_snapshot_for_profile(512, profile_id);
            let context =
                RoutingBlockContext { block_lt: 42, block_time: 17, ..snapshot.block_context };
            let parent = AvmStateSnapshot::from((snapshot, context));
            let sibling = parent.clone();
            let counts = (
                Arc::strong_count(&parent.retained),
                Arc::strong_count(&parent.retained.infos),
                Arc::strong_count(&parent.retained.funding),
            );
            STATE_APPLY_WORK.with(|work| work.set([0; 5]));
            ROOT_INFO_SOURCES.with_borrow_mut(|sources| *sources = Some(Vec::new()));
            let mut rebound = parent;
            for _ in 0..32 {
                rebound = AvmStateSnapshot::try_from((rebound, &config)).unwrap();
            }
            assert_eq!(STATE_APPLY_WORK.with(std::cell::Cell::get), [0; 5]);
            assert!(ROOT_INFO_SOURCES.with_borrow_mut(Option::take).unwrap().is_empty());
            assert!(Arc::ptr_eq(&rebound.retained, &sibling.retained));
            assert_eq!(
                (
                    Arc::strong_count(&rebound.retained),
                    Arc::strong_count(&rebound.retained.infos),
                    Arc::strong_count(&rebound.retained.funding),
                ),
                counts
            );
            assert_eq!(rebound, sibling);
            assert_eq!(read_routing_view(&context, &rebound).unwrap(), *sibling.as_ref());
            let dirty = mixed_dirty_accounts();
            let plan = assert_plan_matches_profile_reference(&rebound, &dirty, profile_id);
            let successor = AvmStateSnapshot::try_from((rebound.clone(), &plan, vec![])).unwrap();
            let checked = AvmStateSnapshot::try_from((successor.clone(), &config)).unwrap();
            assert!(Arc::ptr_eq(&checked.retained, &successor.retained));
            assert_eq!(rebound, sibling);
        }
    }

    #[test]
    fn subset_successors_preserve_parent_profile_without_reconstruction_or_config() {
        for profile_id in [1, 2] {
            let parent = fixture_active_snapshot(12, profile_id);
            let before = parent.clone();
            let mut forks = Vec::new();
            for half in 0..2 {
                let dirty = parent
                    .retained
                    .infos
                    .values()
                    .skip(half * 6)
                    .take(6)
                    .copied()
                    .map(|info| fixture_dirty(info, AccountInfoOp::Delete))
                    .collect::<Vec<_>>();
                STATE_APPLY_WORK.with(|work| work.set([0; 5]));
                ROOT_INFO_SOURCES.with_borrow_mut(|sources| *sources = Some(Vec::new()));
                let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile_id);
                let fork = AvmStateSnapshot::try_from((parent.clone(), &plan, vec![])).unwrap();
                assert_eq!(STATE_APPLY_WORK.with(std::cell::Cell::get)[4], 0);
                assert!(ROOT_INFO_SOURCES.with_borrow_mut(Option::take).unwrap().is_empty());
                assert_eq!(fork.retained.infos.len(), 6);
                assert_eq!(fork.account_count(), 6);
                assert_eq!(
                    fork.retained.account_state.root(),
                    reference_account_state_root_for_profile(&fork.retained.infos, profile_id)
                );
                let mut next = *fork.retained.infos.values().next().unwrap();
                next.last_trans_lt += 1;
                let dirty = [fixture_dirty(next, AccountInfoOp::Set)];
                let plan = assert_plan_matches_profile_reference(&fork, &dirty, profile_id);
                let expected = AvmStateSnapshot::try_from((fork.clone(), &plan, vec![])).unwrap();
                let received = apply_account_state_updates(
                    fork.clone(),
                    std::iter::once(Ok::<_, StateIndexError>((
                        next.address,
                        AccountInfoOp::Set,
                        Some(next),
                        None,
                    ))),
                    commit_state_update(plan).unwrap(),
                )
                .unwrap();
                assert_eq!(received, expected);
                assert_eq!(parent, before);
                forks.push(fork);
            }
            assert_ne!(AvmStateCommitment::from(&forks[0]), AvmStateCommitment::from(&forks[1]));
            for fork in forks {
                assert_eq!(
                    fork.retained.account_state.root(),
                    reference_account_state_root_for_profile(&fork.retained.infos, profile_id)
                );
            }
            assert_eq!(parent, before);
        }
    }

    #[test]
    fn unknown_and_mismatched_config_profiles_fail_before_effects() {
        for profile_id in [1, 2] {
            let parent = fixture_lookup_snapshot_for_profile(12, profile_id);
            let before = parent.clone();
            for wrong in [0, 3, u32::MAX, 3 - profile_id] {
                let mut config = fixture_config(profile_id);
                config.config.system.account_state_root_profile_id = wrong;
                STATE_APPLY_WORK.with(|work| work.set([0; 5]));
                ROOT_INFO_SOURCES.with_borrow_mut(|sources| *sources = Some(Vec::new()));
                let visits = std::cell::Cell::new(0);
                let checked = || AvmStateSnapshot::try_from((parent.clone(), &config));
                assert_eq!(
                    checked().and_then(|snapshot| plan_state_updates(
                        &[],
                        [1; 32],
                        [2; 32],
                        &snapshot
                    )),
                    Err(StateIndexError::RootUpdateFailed)
                );
                assert_eq!(
                    checked().and_then(|snapshot| apply_account_state_updates(
                        snapshot,
                        std::iter::once_with(|| {
                            visits.set(visits.get() + 1);
                            Err::<ReceivedAccountUpdate, _>(StateIndexError::InvalidAccountAddress)
                        }),
                        AvmStateCommitment::from(&parent),
                    )),
                    Err(StateIndexError::RootUpdateFailed)
                );
                assert_eq!(
                    checked().and_then(|snapshot| apply_account_state_updates_indexed(
                        snapshot,
                        1,
                        || (),
                        |_, _| panic!("profile mismatch must precede received input work"),
                        AvmStateCommitment::from(&parent),
                    )),
                    Err(StateIndexError::RootUpdateFailed)
                );
                if !matches!(wrong, 1 | 2) {
                    let invalid =
                        AccountInfo { account_hash: [0; 32], ..fixture_account_info(1, true) };
                    assert_eq!(
                        AvmStateSnapshot::try_from((
                            vec![invalid],
                            AvmStateCommitment::default(),
                            parent.as_ref().clone(),
                            &config
                        )),
                        Err(StateIndexError::RootUpdateFailed)
                    );
                    assert_eq!(
                        AvmStateSnapshot::try_from((
                            vec![invalid],
                            vec![(invalid.address, vec![(0, 1), (0, 1)])],
                            AvmStateCommitment::default(),
                            parent.as_ref().clone(),
                            &config
                        )),
                        Err(StateIndexError::RootUpdateFailed)
                    );
                }
                assert_eq!(visits.get(), 0);
                assert_eq!(STATE_APPLY_WORK.with(std::cell::Cell::get), [0; 5]);
                assert!(ROOT_INFO_SOURCES.with_borrow_mut(Option::take).unwrap().is_empty());
                assert_eq!(parent, before);
            }
        }
    }

    #[test]
    fn mixed_parent_and_plan_profiles_fail_before_validation_or_mutation() {
        let parents = [
            fixture_lookup_snapshot_for_profile(12, 1),
            fixture_lookup_snapshot_for_profile(12, 2),
        ];
        let dirty = mixed_dirty_accounts();
        let plans = [
            assert_plan_matches_profile_reference(&parents[0], &dirty, 1),
            assert_plan_matches_profile_reference(&parents[1], &dirty, 2),
        ];
        for index in 0..2 {
            let parent = &parents[index];
            let other_plan = &plans[1 - index];
            let before = parent.clone();
            STATE_APPLY_WORK.with(|work| work.set([0; 5]));
            assert_eq!(
                AvmStateSnapshot::try_from((
                    parent.clone(),
                    other_plan,
                    vec![(dirty[0].address, vec![(0, 1), (0, 1)])]
                )),
                Err(StateIndexError::RootUpdateFailed)
            );
            let mut mixed = plans[index].clone();
            mixed.account_state = other_plan.account_state.clone();
            mixed.account_state_root = other_plan.account_state_root;
            assert_eq!(commit_state_update(mixed), Err(StateIndexError::RootUpdateFailed));
            assert_eq!(STATE_APPLY_WORK.with(std::cell::Cell::get), [0; 5]);
            assert_eq!(*parent, before);
            let good = AvmStateSnapshot::try_from((parent.clone(), &plans[index], vec![])).unwrap();
            assert_eq!(
                good.retained.commitment.account_state_root,
                plans[index].account_state_root
            );
        }
    }

    #[test]
    fn ordered_state_plan_matches_empty_mixed_and_delete_all_tree_results() {
        state_plan_matches_empty_mixed_and_delete_all_profile_roots(1);
    }

    #[test]
    fn compact_state_plan_matches_empty_mixed_and_delete_all_tree_results() {
        state_plan_matches_empty_mixed_and_delete_all_profile_roots(2);
    }

    fn state_plan_matches_empty_mixed_and_delete_all_profile_roots(profile_id: u32) {
        let snapshot = fixture_lookup_snapshot_for_profile(12, profile_id);
        let original = snapshot.retained.infos.clone();
        assert_plan_matches_profile_reference(&snapshot, &[], profile_id);
        assert_plan_matches_profile_reference(&snapshot, &mixed_dirty_accounts(), profile_id);
        let active = fixture_active_snapshot(12, profile_id);
        let deletes = active
            .retained
            .infos
            .values()
            .copied()
            .map(|info| fixture_dirty(info, AccountInfoOp::Delete))
            .collect::<Vec<_>>();
        assert_plan_matches_profile_reference(&active, &deletes, profile_id);
        let empty = fixture_lookup_snapshot_for_profile(0, profile_id);
        let creates = fixture_account_infos([0, 1, 97, 120])
            .into_iter()
            .map(|(_, info)| info)
            .map(|info| fixture_dirty(info, AccountInfoOp::Set))
            .collect::<Vec<_>>();
        assert_plan_matches_profile_reference(&empty, &creates, profile_id);
        assert_eq!(snapshot.retained.infos, original);
    }

    #[test]
    fn vm_owned_account_flags_need_one_bit_and_no_selected_code() {
        let mut leaf = Vec::new();
        let placeholder = fixture_account_info(2, false);
        let executable = fixture_account_info(2, true);
        let invalid = Err(StateIndexError::InvalidAccountInfoLeaf);
        // 0x02 CodeDeploy; `flags & 0xFC` must be zero and at most one bit is set
        // (addressing-and-account-state.md), so 0x04 is no flag.
        let code_deploy = AccountInfo { flags: 2, ..placeholder };
        assert_eq!(account_info_leaf(&code_deploy, &mut leaf), Ok(()));
        let selecting = AccountInfo { flags: 2, ..executable };
        assert_eq!(account_info_leaf(&selecting, &mut leaf), invalid);
        for flags in [3, 4, 5, 6, 7, 8] {
            assert_eq!(
                account_info_leaf(&AccountInfo { flags, ..placeholder }, &mut leaf),
                invalid
            );
        }
    }

    #[test]
    fn ordered_state_plan_rejects_invalid_inputs_before_retaining_their_hashes() {
        let snapshot = fixture_lookup_snapshot(12);
        let mut infos = snapshot.retained.infos.values().copied().collect::<Vec<_>>();
        infos[0].flags = 8;
        assert_eq!(
            AvmStateSnapshot::try_from((
                infos,
                AvmStateCommitment::default(),
                snapshot.retained.routing_view.clone(),
                &fixture_config(1),
            ))
            .unwrap_err(),
            StateIndexError::InvalidAccountInfoLeaf
        );
        let mut dirty = vec![fixture_dirty(fixture_account_info(1, true), AccountInfoOp::Set)];
        dirty.push(fixture_dirty(fixture_account_info(50, true), AccountInfoOp::Delete));
        dirty.sort_unstable_by_key(|update| address_key(update.address));
        assert_eq!(
            plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &snapshot).unwrap_err(),
            StateIndexError::InvalidAccountTransition
        );
        dirty.retain(|update| update.op != AccountInfoOp::Delete);
        dirty[0].next_info.as_mut().unwrap().flags = 8;
        assert_eq!(
            plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &snapshot).unwrap_err(),
            StateIndexError::InvalidAccountInfoLeaf
        );
        dirty.push(dirty[0]);
        assert_eq!(
            plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &snapshot).unwrap_err(),
            StateIndexError::UnsortedDirtyAccounts
        );
    }

    /// Only an unfreeze changes a frozen account, in a produced and in a
    /// received block (message-semantics.md "Freeze / unfreeze semantics").
    #[test]
    fn only_an_unfreeze_changes_a_frozen_account() {
        for profile in [1, 2] {
            let initial = fixture_lookup_snapshot_for_profile(12, profile);
            let plan = plan_state_updates(&[], [0xa1; 32], [0xa2; 32], &initial).unwrap();
            let parent = AvmStateSnapshot::try_from((initial, &plan, Vec::new())).unwrap();
            let frozen = fixture_account_info(7, true);
            assert_eq!(parent.retained.infos.get(&address_key(frozen.address)), Some(&frozen));
            assert_eq!(frozen.flags, 1);
            let mut accepted = Vec::new();
            for (op, flags, change) in [
                (AccountInfoOp::Set, 1, 0),
                (AccountInfoOp::Set, 1, 1),
                (AccountInfoOp::Set, 0, 1),
                (AccountInfoOp::Freeze, 1, 1),
                (AccountInfoOp::Delete, 1, 1),
                (AccountInfoOp::Unfreeze, 0, 1),
            ] {
                let mut next = AccountInfo { flags, ..frozen };
                next.last_trans_lt += change;
                next.account_hash[0] ^= u8::try_from(change).unwrap();
                let planned =
                    plan_state_updates(&[fixture_dirty(next, op)], [0xa1; 32], [0xa2; 32], &parent);
                let next = (op != AccountInfoOp::Delete).then_some(next);
                let mut infos = parent.retained.infos.as_ref().clone();
                match next {
                    Some(next) => infos.insert(address_key(frozen.address), next),
                    None => infos.remove(&address_key(frozen.address)),
                };
                let received = apply_account_state_updates(
                    parent.clone(),
                    [Ok::<_, StateIndexError>((frozen.address, op, next, None))].into_iter(),
                    AvmStateCommitment {
                        account_state_root: reference_account_state_root_for_profile(
                            &infos, profile,
                        ),
                        code_registry_root: [0xa1; 32],
                        internal_event_ring_root: [0xa2; 32],
                    },
                );
                let rejected = Err(StateIndexError::InvalidAccountTransition);
                for (step, result) in
                    [("planned", planned.map(drop)), ("received", received.map(drop))]
                {
                    if result != rejected {
                        assert_eq!(result, Ok(()));
                        accepted.push((step, op, flags, change));
                    }
                }
            }
            assert_eq!(
                accepted,
                [
                    ("planned", AccountInfoOp::Unfreeze, 0, 1),
                    ("received", AccountInfoOp::Unfreeze, 0, 1),
                ],
                "profile {profile}"
            );
        }
    }

    /// The operation of an update agrees with the `Frozen` bit of the parent and
    /// with the one of the next record, in a produced and in a received block
    /// (avm-block.md, AccountUpdates). The table has every operation, every
    /// parent (absent, active, frozen, code deploy) and every next value of the
    /// flags. A `Set` that makes a frozen record at an absent address is no
    /// freeze and is not in the table.
    #[test]
    fn every_operation_agrees_with_both_frozen_bits() {
        use AccountInfoOp::Delete;
        use AccountInfoOp::Freeze;
        use AccountInfoOp::Set;
        use AccountInfoOp::Unfreeze;
        let record = |flags: u32, step: u8| {
            let mut info = fixture_account_info(1, flags != CODE_DEPLOY_FLAG);
            info.flags = flags;
            info.last_trans_lt += u64::from(step);
            info.account_hash[0] ^= step;
            info
        };
        let mut accepted = 0;
        for profile in [1, 2] {
            for previous in [None, Some(0), Some(1), Some(2)] {
                let parent = AvmStateSnapshot::try_from((
                    previous.map(|flags| record(flags, 0)).into_iter().collect::<Vec<_>>(),
                    Vec::new(),
                    AvmStateCommitment::default(),
                    AvmRoutingView::from(([0x71; 32], [0x72; 34], 1, vec![])),
                    &fixture_config(profile),
                ))
                .unwrap();
                for (op, flags) in [Set, Delete, Freeze, Unfreeze]
                    .into_iter()
                    .flat_map(|op| [0, 1, 2].map(|flags| (op, flags)))
                {
                    let next_frozen = flags == 1;
                    if op == Set && previous.is_none() && next_frozen {
                        continue;
                    }
                    let agrees = match op {
                        Set => previous != Some(1) && !next_frozen,
                        Delete => previous.is_some_and(|flags| flags != 1),
                        Freeze => previous.is_some_and(|flags| flags != 1) && next_frozen,
                        Unfreeze => previous == Some(1) && !next_frozen,
                    };
                    let info = record(flags, 1);
                    let planned = plan_state_updates(
                        &[fixture_dirty(info, op)],
                        [0xa1; 32],
                        [0xa2; 32],
                        &parent,
                    );
                    let next = (op != Delete).then_some(info);
                    let mut infos = parent.retained.infos.as_ref().clone();
                    match next {
                        Some(next) => infos.insert(address_key(info.address), next),
                        None => infos.remove(&address_key(info.address)),
                    };
                    let received = apply_account_state_updates(
                        parent.clone(),
                        [Ok::<_, StateIndexError>((info.address, op, next, None))].into_iter(),
                        AvmStateCommitment {
                            account_state_root: reference_account_state_root_for_profile(
                                &infos, profile,
                            ),
                            code_registry_root: [0xa1; 32],
                            internal_event_ring_root: [0xa2; 32],
                        },
                    );
                    let expected = if agrees {
                        Ok(())
                    } else {
                        Err(StateIndexError::InvalidAccountTransition)
                    };
                    let case = format!("profile {profile}, {previous:?} to {flags}, {op:?}");
                    assert_eq!(planned.map(drop), expected, "planned, {case}");
                    assert_eq!(received.map(drop), expected, "received, {case}");
                    accepted += usize::from(agrees);
                }
            }
        }
        // Per profile: 6 sets, 6 deletes (the next flags do not matter), 2 freezes
        // and 2 unfreezes.
        assert_eq!(accepted, 32);
    }

    #[test]
    fn ordered_state_plan_encodes_only_changed_delta_leaves_without_a_metadata_copy() {
        let snapshot = fixture_lookup_snapshot(12);
        let dirty = mixed_dirty_accounts();
        ROOT_INFO_SOURCES.with_borrow_mut(|sources| *sources = Some(Vec::new()));
        let plan = plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &snapshot).unwrap();
        let observed = ROOT_INFO_SOURCES.with_borrow_mut(Option::take).unwrap();
        let expected = dirty
            .iter()
            .filter_map(|update| {
                update
                    .next_info
                    .as_ref()
                    .filter(|info| {
                        snapshot.retained.infos.get(&address_key(update.address)) != Some(*info)
                    })
                    .map(|info| std::ptr::from_ref(info) as usize)
            })
            .collect::<Vec<_>>();
        assert_eq!(observed, expected);
        assert_eq!(
            plan.account_state_root,
            assert_plan_matches_tree_reference(&snapshot, &dirty).account_state_root
        );
    }

    #[test]
    fn retained_planning_does_not_reenter_the_materializing_lookup_boundary() {
        let parent = fixture_lookup_snapshot(12);
        let dirty = mixed_dirty_accounts();
        BATCH_LOOKUP_MATERIALIZED_BYTES.with(|bytes| bytes.set(0));
        lookup_account_infos(&[dirty[0].address], &parent).unwrap();
        let before = BATCH_LOOKUP_MATERIALIZED_BYTES.with(std::cell::Cell::get);
        assert!(before > 0, "observe actual buffers at the general lookup boundary");
        let plan = plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &parent).unwrap();
        let after = BATCH_LOOKUP_MATERIALIZED_BYTES.with(std::cell::Cell::get);
        assert_eq!(after, before, "already sorted planning must not materialize a lookup batch");
        assert_eq!(plan, assert_plan_matches_tree_reference(&parent, &dirty));
    }

    #[test]
    fn retained_plan_borrows_sorted_previous_metadata_and_allocates_only_changed_leaf_bytes() {
        let parent = fixture_active_snapshot(10_000, 1);
        let dense = parent
            .retained
            .infos
            .values()
            .map(|old| {
                let mut info = *old;
                info.account_hash[0] ^= 3;
                info.last_trans_lt += 1;
                fixture_dirty(info, AccountInfoOp::Set)
            })
            .collect::<Vec<_>>();
        let sparse = dense.iter().step_by(1299).copied().collect::<Vec<_>>();
        for dirty in [&dense, &sparse] {
            let mut work = StatePlanWork::default();
            let plan =
                plan_state_updates_impl(dirty, [0xa1; 32], [0xa2; 32], &parent, &mut work).unwrap();
            assert_eq!(work.previous_lookup.snapshot_read_pairs, dirty.len());
            assert_eq!(work.owned_previous_records, 0, "planning borrows previous metadata");
            assert_eq!(work.funding_views, 0, "planning does not consume funding");
            assert_eq!(work.address_buffer_bytes, 0, "the input already owns sorted addresses");
            assert_eq!(work.previous_lookup.key_buffer_bytes, 0);
            assert_eq!(work.previous_lookup.sort_comparisons, 0);
            if dirty.len() < dense.len() {
                assert_eq!(work.previous_lookup.tree_entries_advanced, 0);
                assert_eq!(work.previous_lookup.tree_index_lookups, dirty.len());
            }
            let mut expected = parent.retained.infos.as_ref().clone();
            for update in dirty {
                expected.insert(address_key(update.address), update.next_info.unwrap());
            }
            let expected_root = reference_account_state_root(&expected);
            assert_eq!(plan.account_state_root, expected_root);
            let successor = AvmStateSnapshot::try_from((parent.clone(), &plan, vec![])).unwrap();
            let commitment = commit_state_update(plan).unwrap();
            let expected_bytes = [expected_root, [0xa1; 32], [0xa2; 32]].concat();
            assert_eq!(encode_state_commitment(&commitment).as_slice(), expected_bytes);
            assert_eq!(successor.retained.infos.as_ref(), &expected);
            let mut work = StatePlanWork::default();
            let unchanged =
                plan_state_updates_impl(dirty, [0xa1; 32], [0xa2; 32], &successor, &mut work)
                    .unwrap();
            assert_eq!(work.leaf_buffer_bytes, 0, "unchanged leaves need no encoding buffer");
            assert_eq!(unchanged.account_state_root, expected_root);
            assert_eq!(
                AvmStateCommitment::from(&parent).account_state_root,
                reference_account_state_root(&parent.retained.infos)
            );
        }
    }

    #[test]
    fn retained_plan_preserves_batch_address_and_transition_error_precedence() {
        let parent = fixture_lookup_snapshot(12);
        let mut dirty = mixed_dirty_accounts();
        dirty[0].next_info = Some(fixture_account_info(0, false)); // Invalid delete.
        dirty.push(DirtyAccountInfo {
            address: AccountAddress { dapp_id: [0xff; 32], account_id: [0; 32] },
            ..dirty[0]
        });
        assert_eq!(
            plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &parent).unwrap_err(),
            StateIndexError::InvalidAccountAddress,
            "validate the complete address batch before the first transition"
        );
        dirty.pop();
        assert_eq!(
            plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &parent).unwrap_err(),
            StateIndexError::InvalidAccountTransition
        );
        let mut dirty = mixed_dirty_accounts();
        dirty.last_mut().unwrap().next_info.as_mut().unwrap().flags = 8;
        ROOT_INFO_SOURCES.with_borrow_mut(|sources| *sources = Some(Vec::new()));
        let result = plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &parent);
        let encoded = ROOT_INFO_SOURCES.with_borrow_mut(Option::take).unwrap();
        assert_eq!(result.unwrap_err(), StateIndexError::InvalidAccountInfoLeaf);
        assert!(encoded.is_empty(), "all transitions validate before encoding or hashing");
    }

    #[test]
    fn successor_retains_sparse_paths_across_blocks_without_reencoding_the_parent() {
        let parent = fixture_lookup_snapshot(10_000);
        let parent_root = parent.retained.account_state.root();
        let mut next_info = fixture_account_info(1, true);
        next_info.last_trans_lt += 1;
        next_info.account_hash[0] ^= 3;
        let dirty = [fixture_dirty(next_info, AccountInfoOp::Set)];
        ROOT_INFO_SOURCES.with_borrow_mut(|sources| *sources = Some(Vec::new()));
        let plan = plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &parent).unwrap();
        let next = AvmStateSnapshot::try_from((
            parent.clone(),
            &plan,
            vec![(next_info.address, vec![(0, 42), (7, 19)])],
        ))
        .unwrap();
        let no_op = plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &next).unwrap();
        let encoded = ROOT_INFO_SOURCES.with_borrow_mut(Option::take).unwrap();
        assert_eq!(encoded.len(), 1, "one changed leaf across both blocks and promotion");
        assert_eq!(parent.retained.account_state.root(), parent_root);
        assert_ne!(parent_root, next.retained.account_state.root());
        assert_eq!(next.retained.account_state.root(), no_op.account_state_root);
        assert_eq!(no_op.account_state_root, reference_account_state_root(&next.retained.infos));
        let batch = lookup_account_infos(&[next_info.address], &next).unwrap();
        assert_eq!(batch.records, vec![Some(next_info)]);
        assert_eq!(batch.deploy_funding[0], DeployFundingView { extra: &[(0, 42), (7, 19)] });
        assert_ne!(lookup_account_info(next_info.address, &parent).unwrap(), Some(next_info));
    }

    #[test]
    fn successor_rejects_a_mutated_public_plan_or_a_different_parent() {
        let parent = fixture_lookup_snapshot(12);
        let dirty = mixed_dirty_accounts();
        let plan = plan_state_updates(&dirty, [0xa1; 32], [0xa2; 32], &parent).unwrap();
        let mut mutations = Vec::new();
        let mut changed = plan.clone();
        changed.account_delta.pop();
        mutations.push(changed);
        let mut changed = plan.clone();
        changed.account_delta[0].last_trans_lt ^= 1;
        mutations.push(changed);
        let mut changed = plan.clone();
        changed.account_state_root[0] ^= 1;
        mutations.push(changed);
        let mut changed = plan.clone();
        changed.previous_account_state_root[0] ^= 1;
        mutations.push(changed);
        for changed in mutations {
            assert_eq!(
                AvmStateSnapshot::try_from((parent.clone(), &changed, vec![])).unwrap_err(),
                StateIndexError::PlanRootMismatch
            );
        }
        assert_eq!(
            AvmStateSnapshot::try_from((fixture_lookup_snapshot(11), &plan, vec![])).unwrap_err(),
            StateIndexError::PlanRootMismatch
        );
    }

    #[test]
    fn successor_dense_replacement_preserves_insert_delete_and_funding_only_records() {
        let parent = fixture_active_snapshot(12, 1);
        let original = parent.clone();
        let mut dirty = parent
            .retained
            .infos
            .values()
            .enumerate()
            .map(|(index, info)| {
                let mut info = *info;
                info.account_hash[0] ^= 3;
                info.last_trans_lt += 1;
                fixture_dirty(
                    info,
                    if index % 4 == 0 { AccountInfoOp::Delete } else { AccountInfoOp::Set },
                )
            })
            .collect::<Vec<_>>();
        dirty.push(fixture_dirty(fixture_account_info(97, true), AccountInfoOp::Set));
        dirty.sort_unstable_by_key(|update| address_key(update.address));
        let plan = assert_plan_matches_tree_reference(&parent, &dirty);
        for same_funding_keys in [true, false] {
            let mut funding = parent
                .retained
                .funding
                .iter()
                .map(|(key, old)| {
                    let address = AccountAddress {
                        dapp_id: key[..32].try_into().unwrap(),
                        account_id: key[32..].try_into().unwrap(),
                    };
                    (
                        address,
                        vec![
                            (
                                0,
                                old.extra
                                    .iter()
                                    .find(|(id, _)| *id == 0)
                                    .map_or(1, |(_, amount)| amount + 1),
                            ),
                            (7, 42),
                        ],
                    )
                })
                .collect::<Vec<_>>();
            if !same_funding_keys {
                funding.pop();
                funding.push((fixture_account_info(97, true).address, vec![(0, 19)]));
            }
            let mut expected_infos = parent.retained.infos.as_ref().clone();
            let mut expected_funding = parent.retained.funding.as_ref().clone();
            expected_funding.extend(funding.iter().map(|(address, extra)| {
                (address_key(*address), CommittedFunding { extra: extra.clone() })
            }));
            for update in &dirty {
                let key = address_key(update.address);
                if let Some(info) = update.next_info {
                    expected_infos.insert(key, info);
                } else {
                    expected_infos.remove(&key);
                    expected_funding.remove(&key);
                }
            }
            let next = AvmStateSnapshot::try_from((parent.clone(), &plan, funding)).unwrap();
            assert_eq!(next.retained.infos.as_ref(), &expected_infos);
            assert_eq!(next.retained.funding.as_ref(), &expected_funding);
            assert_eq!(
                next.retained.account_state.root(),
                reference_account_state_root(&expected_infos)
            );
            assert_eq!(parent, original);
        }
    }

    #[test]
    fn successor_missing_funding_delete_does_not_repartition_funding() {
        let parent = fixture_lookup_snapshot_for_profile(4096, 2);
        let info = fixture_account_info(1, true);
        assert!(parent.retained.funding.get(&address_key(info.address)).is_none());
        let plan = assert_plan_matches_profile_reference(
            &parent,
            &[fixture_dirty(info, AccountInfoOp::Delete)],
            2,
        );
        records::PAGE_EDIT_WORK.with(|work| work.set([0; 2]));
        let next = AvmStateSnapshot::try_from((parent.clone(), &plan, vec![])).unwrap();
        assert_eq!(records::PAGE_EDIT_WORK.with(std::cell::Cell::get), [0, 1]);
        assert_eq!(next.retained.funding, parent.retained.funding);
        assert!(next.retained.funding.iter().all(|(key, value)| {
            std::ptr::eq(value, parent.retained.funding.get(key).unwrap())
        }));
    }

    #[test]
    fn deleted_code_deploy_account_keeps_its_committed_funding() {
        // Removing VM-owned code-deploy state preserves the exact balances in
        // an ordinary Uninit leaf; it never leaves funding outside the tree.
        for profile_id in [1, 2] {
            let mut infos =
                fixture_account_infos(0..12).into_iter().map(|(_, info)| info).collect::<Vec<_>>();
            let address = |index| fixture_account_info(index, false).address;
            let position = infos.iter().position(|info| info.address == address(3)).unwrap();
            infos[position].flags = CODE_DEPLOY_FLAG;
            let code_deploy = infos[position];
            let ordinary = *infos.iter().find(|info| info.address == address(6)).unwrap();
            assert_eq!((ordinary.flags, ordinary.selected_code_id), (0, None));
            let funding = [0, 1, 3, 6]
                .map(|index: u32| (address(index), vec![(0, u128::from(index) * 101 + 1)]));
            let parent = AvmStateSnapshot::try_from((
                infos,
                funding.to_vec(),
                AvmStateCommitment::default(),
                AvmRoutingView::from(([0x71; 32], [0x72; 34], 1, vec![])),
                &fixture_config(profile_id),
            ))
            .unwrap();
            let set = |index| {
                let mut info =
                    parent.retained.infos.get(&address_key(address(index))).copied().unwrap();
                info.account_hash[0] ^= 5;
                info.last_trans_lt += 1;
                fixture_dirty(info, AccountInfoOp::Set)
            };
            let mut uninit = code_deploy;
            uninit.flags = 0;
            uninit.account_hash[0] ^= 7;
            uninit.last_trans_lt += 1;
            let mut dirty = vec![
                set(1),
                fixture_dirty(uninit, AccountInfoOp::Set),
                set(4),
                fixture_dirty(ordinary, AccountInfoOp::Delete),
            ];
            dirty.sort_unstable_by_key(|update| address_key(update.address));
            let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile_id);
            let row = |update: &DirtyAccountInfo| {
                update.next_info.map(|info| {
                    if info.address == code_deploy.address {
                        parent
                            .retained
                            .funding
                            .get(&address_key(info.address))
                            .unwrap()
                            .extra
                            .clone()
                    } else {
                        vec![(0, u128::from(info.last_trans_lt))]
                    }
                })
            };
            let rows = dirty
                .iter()
                .filter_map(|update| row(update).map(|extra| (update.address, extra)))
                .collect::<Vec<_>>();
            let mut expected = parent.retained.funding.as_ref().clone();
            expected.remove(&address_key(ordinary.address));
            expected.extend(rows.iter().map(|(address, extra)| {
                (address_key(*address), CommittedFunding { extra: extra.clone() })
            }));
            assert!(expected.get(&address_key(code_deploy.address)).is_some());
            for workers in [1, 2] {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap();
                let produced = pool
                    .install(|| AvmStateSnapshot::try_from((parent.clone(), &plan, rows.clone())))
                    .unwrap();
                assert_eq!(*produced.retained.funding, expected);
                assert_eq!(
                    produced.retained.infos.get(&address_key(code_deploy.address)),
                    Some(&uninit)
                );
                assert_ne!(
                    produced.retained.commitment.account_state_root,
                    parent.retained.commitment.account_state_root
                );
                let commitment = AvmStateCommitment::from(&produced);
                let received = pool
                    .install(|| {
                        apply_account_state_updates(
                            parent.clone(),
                            dirty.iter().map(|update| {
                                Ok::<_, StateIndexError>((
                                    update.address,
                                    update.op,
                                    update.next_info,
                                    row(update),
                                ))
                            }),
                            commitment,
                        )
                    })
                    .unwrap();
                assert_eq!(*received.retained.funding, expected);
                assert_eq!(AvmStateCommitment::from(&received), commitment);
            }
        }
    }

    #[test]
    fn code_deploy_accounts_follow_every_snapshot_transition() {
        // execution-pipeline.md: each node keeps a local list of the code
        // deploy accounts of its threads, from the blocks that it applied and the
        // accounts that it imported; a split or collapse moves a code deploy account
        // with its address (avm-contracts.md "Three-Phase Code Deploy").
        for profile_id in [1, 2] {
            let mut infos =
                fixture_account_infos(0..12).into_iter().map(|(_, info)| info).collect::<Vec<_>>();
            let key = |index| address_key(fixture_account_info(index, false).address);
            for info in &mut infos {
                if address_key(info.address) == key(3) {
                    info.flags = CODE_DEPLOY_FLAG;
                }
            }
            let parent = AvmStateSnapshot::try_from((
                infos,
                Vec::new(),
                AvmStateCommitment::default(),
                AvmRoutingView::from(([0x71; 32], [0x72; 34], 1, vec![])),
                &fixture_config(profile_id),
            ))
            .unwrap();
            let list = |snapshot: &AvmStateSnapshot| {
                snapshot.code_deploy_accounts().copied().collect::<Vec<_>>()
            };
            assert_eq!(list(&parent), [key(3)]);
            let info = |index| parent.retained.infos.get(&key(index)).copied().unwrap();
            // The deploy at 3 ends, 9 gets a code deploy account, 6 stays ordinary.
            let mut created = info(9);
            created.flags = CODE_DEPLOY_FLAG;
            created.account_hash[0] ^= 9;
            let mut ordinary = info(6);
            ordinary.account_hash[0] ^= 6;
            let mut dirty = vec![
                fixture_dirty(info(3), AccountInfoOp::Delete),
                fixture_dirty(ordinary, AccountInfoOp::Set),
                fixture_dirty(created, AccountInfoOp::Set),
            ];
            dirty.sort_unstable_by_key(|update| address_key(update.address));
            let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile_id);
            let produced = AvmStateSnapshot::try_from((parent.clone(), &plan, vec![])).unwrap();
            assert_eq!(list(&produced), [key(9)]);
            let received = apply_account_state_updates(
                parent.clone(),
                dirty.iter().map(|update| {
                    Ok::<_, StateIndexError>((update.address, update.op, update.next_info, None))
                }),
                AvmStateCommitment::from(&produced),
            )
            .unwrap();
            assert_eq!(list(&received), [key(9)]);
            // A split keeps the list of its ranges, and a collapse joins them again.
            let routing = AvmRoutingView::from(([0x81; 32], [0x83; 34], 2, vec![]));
            let left = produced
                .retain_account_ranges(&[([0; 64], Some(key(9)))], routing.clone())
                .unwrap();
            let right = produced.retain_account_ranges(&[(key(9), None)], routing.clone()).unwrap();
            assert!(list(&left).is_empty());
            assert_eq!(list(&right), [key(9)]);
            let joined = left.import_account_ranges(&right, &[(key(9), None)], routing).unwrap();
            assert_eq!(list(&joined), [key(9)]);
        }
    }

    #[test]
    fn successor_sparse_edits_share_unchanged_metadata_and_funding() {
        for profile_id in [1, 2] {
            let parent = fixture_active_snapshot(4096, profile_id);
            let before = parent.clone();
            let mut dirty = parent
                .retained
                .infos
                .values()
                .skip(1)
                .step_by(257)
                .map(|info| {
                    let mut info = *info;
                    info.account_hash[0] ^= 3;
                    info.last_trans_lt += 1;
                    fixture_dirty(info, AccountInfoOp::Set)
                })
                .collect::<Vec<_>>();
            let deleted = fixture_account_info(0, true);
            dirty.retain(|update| update.address != deleted.address);
            dirty.push(fixture_dirty(deleted, AccountInfoOp::Delete));
            let inserted = fixture_account_info(4097, true);
            dirty.push(fixture_dirty(inserted, AccountInfoOp::Set));
            dirty.sort_unstable_by_key(|update| address_key(update.address));
            let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile_id);
            let funding = dirty
                .iter()
                .map(|update| (update.address, vec![(0, 73), (7, 42)]))
                .collect::<Vec<_>>();
            let mut expected_infos = parent.retained.infos.as_ref().clone();
            let mut expected_funding = parent.retained.funding.as_ref().clone();
            expected_funding.extend(funding.iter().map(|(address, extra)| {
                (address_key(*address), CommittedFunding { extra: extra.clone() })
            }));
            for update in &dirty {
                let key = address_key(update.address);
                if let Some(info) = update.next_info {
                    expected_infos.insert(key, info);
                } else {
                    expected_infos.remove(&key);
                    expected_funding.remove(&key);
                }
            }
            records::PAGE_EDIT_WORK.with(|work| work.set([0; 2]));
            let next = AvmStateSnapshot::try_from((parent.clone(), &plan, funding)).unwrap();
            let [copies, joins] = records::PAGE_EDIT_WORK.with(std::cell::Cell::get);
            assert_eq!(copies, 0, "unchanged records must stay shared");
            assert!(joins <= 3, "one join per ordered infos/funding/delete batch: {joins}");
            assert_eq!(next.retained.infos.as_ref(), &expected_infos);
            assert_eq!(next.retained.funding.as_ref(), &expected_funding);
            assert_eq!(
                next.retained.account_state.root(),
                reference_account_state_root_for_profile(&expected_infos, profile_id)
            );
            assert_eq!(parent, before);
            let mut info = *next.retained.infos.values().next().unwrap();
            info.last_trans_lt += 1;
            info.account_hash[0] ^= 7;
            assert_plan_matches_profile_reference(
                &next,
                &[fixture_dirty(info, AccountInfoOp::Set)],
                profile_id,
            );
            assert_eq!(parent, before);
        }
    }

    #[test]
    fn successor_parallel_catalogs_match_serial_for_both_root_profiles() {
        for profile_id in [1, 2] {
            let parent = fixture_lookup_snapshot_for_profile(257, profile_id);
            let before = parent.clone();
            let mut changed = fixture_account_info(3, true);
            changed.account_hash = [0x79; 32];
            changed.last_trans_lt += 1;
            let deleted = fixture_account_info(0, true);
            let inserted = fixture_account_info(300, true);
            let dirty = [
                fixture_dirty(deleted, AccountInfoOp::Delete),
                fixture_dirty(changed, AccountInfoOp::Set),
                fixture_dirty(inserted, AccountInfoOp::Set),
            ];
            let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile_id);
            let funding = vec![
                (inserted.address, vec![(0, 300), (7, 10)]),
                (changed.address, vec![(0, 301), (2, 1), (7, 2)]),
                (deleted.address, vec![(0, 302)]),
            ];
            let serial =
                AvmStateSnapshot::try_from((parent.clone(), &plan, funding.clone())).unwrap();
            for capacity in [1, 2, 4] {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(capacity).build().unwrap();
                let next = pool.install(|| {
                    AvmStateSnapshot::try_from((parent.clone(), &plan, funding.clone())).unwrap()
                });
                assert_eq!(next, serial);
                assert_eq!(parent, before);
                assert!(next.retained.funding.get(&address_key(deleted.address)).is_none());
                for (key, info) in next.retained.infos.iter() {
                    if *key != address_key(changed.address) && *key != address_key(inserted.address)
                    {
                        assert!(std::ptr::eq(info, parent.retained.infos.get(key).unwrap()));
                    }
                }
                for (key, value) in next.retained.funding.iter() {
                    if *key != address_key(changed.address) && *key != address_key(inserted.address)
                    {
                        assert!(std::ptr::eq(value, parent.retained.funding.get(key).unwrap()));
                    }
                }
            }
        }
    }

    #[test]
    fn ordered_state_plan_dense_10k_preserves_root_and_metadata() {
        let snapshot = fixture_active_snapshot(10_000, 1);
        let dirty = snapshot
            .retained
            .infos
            .values()
            .map(|previous| {
                let mut next = *previous;
                next.last_trans_lt += 100;
                next.storage_last_paid += 1;
                next.account_hash[0] ^= 0x5a;
                fixture_dirty(next, AccountInfoOp::Set)
            })
            .collect::<Vec<_>>();
        assert_plan_matches_tree_reference(&snapshot, &dirty);
    }

    #[test]
    fn routing_uses_only_the_supplied_immutable_map() {
        let dapp = [1; 32];
        let thread = [2; 34];
        let view = AvmRoutingView::from(([3; 32], thread, 7, vec![(dapp, thread)]));
        let address = AccountAddress { dapp_id: dapp, account_id: [4; 32] };
        assert_eq!(
            resolve_thread(&view, address),
            Ok(ThreadRouting { thread_id: thread, routing_epoch: 7 })
        );
        assert_eq!(
            resolve_thread(&view, AccountAddress { dapp_id: [9; 32], account_id: [4; 32] }),
            Err(StateIndexError::AddressOutsideKnownDapp)
        );
    }

    #[test]
    fn full_address_routes_preserve_priority_and_parent_view() {
        let original = [2; 34];
        let child = [5; 34];
        let shadowed = [6; 34];
        let parent = AvmRoutingView::from(([3; 32], original, 7, vec![([1; 32], original)]));
        let mut mask = [0; 64];
        mask[0] = 1;
        mask[63] = 4;
        let mut value = [0xff; 64];
        value[63] = 4;
        let view = AvmRoutingView::from_address_rules(
            [3; 32],
            original,
            8,
            vec![(mask, value, child), (mask, value, shadowed), ([0; 64], [0xff; 64], original)],
        );
        for last in 0..=255 {
            let mut address = AccountAddress { dapp_id: [1; 32], account_id: [9; 32] };
            address.account_id[31] = last;
            assert_eq!(
                resolve_thread(&view, address).unwrap(),
                ThreadRouting {
                    thread_id: if last & 4 == 4 { child } else { original },
                    routing_epoch: 8,
                }
            );
            assert_eq!(resolve_thread(&parent, address).unwrap().thread_id, original);
            address.dapp_id[0] = 2;
            assert_eq!(resolve_thread(&view, address).unwrap().thread_id, original);
        }
        let cloned = view.clone();
        assert_eq!(cloned, view);
        let (RoutingRules::Addresses(original_rules), RoutingRules::Addresses(shared_rules)) =
            (&view.routes, &cloned.routes)
        else {
            panic!("full-address rules must remain shared");
        };
        assert!(Arc::ptr_eq(original_rules, shared_rules));
        assert_eq!(
            resolve_thread(&view, AccountAddress { dapp_id: [1; 32], account_id: [0; 32] }),
            Err(StateIndexError::InvalidAccountAddress)
        );
        let absent = AvmRoutingView::from_address_rules([3; 32], original, 8, vec![]);
        assert_eq!(
            resolve_thread(&absent, AccountAddress { dapp_id: [1; 32], account_id: [9; 32] }),
            Err(StateIndexError::AddressOutsideKnownDapp)
        );
    }

    #[test]
    fn state_commitment_encoding_is_exactly_three_roots() {
        let commitment = AvmStateCommitment {
            account_state_root: [1; 32],
            code_registry_root: [2; 32],
            internal_event_ring_root: [3; 32],
        };
        let encoded = encode_state_commitment(&commitment);
        assert_eq!(&encoded[..32], &[1; 32]);
        assert_eq!(&encoded[32..64], &[2; 32]);
        assert_eq!(&encoded[64..], &[3; 32]);
    }

    #[test]
    fn batch_lookup_preserves_order_missing_values_and_funding() {
        let first = AccountAddress { dapp_id: [0x11; 32], account_id: [0x12; 32] };
        let missing = AccountAddress { dapp_id: [0x13; 32], account_id: [0x14; 32] };
        let info = AccountInfo {
            address: first,
            account_hash: [0x15; 32],
            last_trans_lt: 8,
            selected_code_id: Some([0x16; 32]),
            flags: 0,
            storage_last_paid: 7,
            storage_due_payment: 0,
            storage_unpaid_tx_count: 0,
        };
        let routing = AvmRoutingView::from((
            [0x17; 32],
            [0x18; 34],
            1,
            vec![(first.dapp_id, [0x18; 34]), (missing.dapp_id, [0x18; 34])],
        ));
        let snapshot = AvmStateSnapshot::try_from((
            vec![info],
            vec![(first, vec![(0, 99), (7, 11)])],
            AvmStateCommitment::default(),
            routing,
            &fixture_config(1),
        ))
        .unwrap();

        let batch = lookup_account_infos(&[missing, first, missing], &snapshot).unwrap();
        assert_eq!(batch.records, vec![None, Some(info), None]);
        assert!(batch.deploy_funding[0].extra.is_empty());

        assert_eq!(batch.deploy_funding[1].extra, &[(0, 99), (7, 11)]);
    }

    #[test]
    fn block_context_rebind_reuses_the_validated_snapshot_index() {
        let address = AccountAddress { dapp_id: [0x19; 32], account_id: [0x1a; 32] };
        let info = AccountInfo {
            address,
            account_hash: [0x1b; 32],
            last_trans_lt: 9,
            selected_code_id: Some([0x1c; 32]),
            flags: 0,
            storage_last_paid: 8,
            storage_due_payment: 0,
            storage_unpaid_tx_count: 0,
        };
        let thread_id = [0x1d; 34];
        let snapshot = AvmStateSnapshot::try_from((
            vec![info],
            vec![(address, vec![(0, 101), (7, 12)])],
            AvmStateCommitment::default(),
            AvmRoutingView::from(([0x1e; 32], thread_id, 2, vec![(address.dapp_id, thread_id)])),
            &fixture_config(1),
        ))
        .unwrap();
        let context = RoutingBlockContext {
            thread_id,
            parent_state_id: AvmStateCommitment::from(&snapshot).account_state_root,
            block_lt: 10,
            block_time: 11,
        };

        let rebound = AvmStateSnapshot::from((snapshot.clone(), context));

        assert!(Arc::ptr_eq(&snapshot.retained, &rebound.retained));
        assert_eq!(lookup_account_info(address, &rebound), Ok(Some(info)));
        assert_eq!(read_routing_view(&context, &rebound), Ok(snapshot.as_ref().clone()));
    }

    #[test]
    fn state_update_plan_binds_previous_leaf_and_next_commitment() {
        let address = AccountAddress { dapp_id: [0x21; 32], account_id: [0x22; 32] };
        let previous = AccountInfo {
            address,
            account_hash: [0x23; 32],
            last_trans_lt: 3,
            selected_code_id: Some([0x24; 32]),
            flags: 0,
            storage_last_paid: 2,
            storage_due_payment: 0,
            storage_unpaid_tx_count: 0,
        };
        let next = AccountInfo { account_hash: [0x25; 32], last_trans_lt: 4, ..previous };
        let routing =
            AvmRoutingView::from(([0x26; 32], [0x27; 34], 1, vec![(address.dapp_id, [0x27; 34])]));
        let snapshot = AvmStateSnapshot::try_from((
            vec![previous],
            AvmStateCommitment::default(),
            routing,
            &fixture_config(1),
        ))
        .unwrap();
        let dirty = DirtyAccountInfo {
            address,
            op: AccountInfoOp::Set,
            body_delta_index: Some(0),
            last_trans_lt: 4,
            next_info: Some(next),
        };

        let plan = plan_state_updates(&[dirty], [0x29; 32], [0x2a; 32], &snapshot).unwrap();
        assert_eq!(plan.account_delta[0].previous_account_hash, Some(previous.account_hash));
        assert_ne!(plan.account_state_root, plan.previous_account_state_root);
        let account_state_root = plan.account_state_root;
        assert_eq!(
            commit_state_update(plan),
            Ok(AvmStateCommitment {
                account_state_root,
                code_registry_root: [0x29; 32],
                internal_event_ring_root: [0x2a; 32],
            })
        );
    }

    #[test]
    fn account_info_leaf_encoding_matches_both_canonical_layouts() {
        for (index, expected_len, selected_code_id_present) in [(41, 130, 0), (42, 162, 1)] {
            let info = fixture_account_info(index, selected_code_id_present == 1);
            let expected = reference_account_info_leaf(&info);
            let mut actual = Vec::new();
            account_info_leaf(&info, &mut actual).unwrap();

            assert_eq!(actual, expected);
            assert_eq!(actual.len(), expected_len);
            assert_eq!(actual[104], selected_code_id_present);
        }
    }

    #[test]
    fn account_state_root_matches_legacy_encoding_for_empty_and_mixed_maps() {
        let empty = AccountRecords::new();
        assert_eq!(account_state_root(&empty).unwrap(), reference_account_state_root(&empty));
        assert_eq!(
            account_state_root_with_work(&empty).unwrap().1,
            AccountStateRootWork::default()
        );

        let mixed = fixture_account_infos([7, 3, 11, 6, 2]);
        assert!(mixed.values().any(|info| info.selected_code_id.is_some()));
        assert!(mixed.values().any(|info| info.selected_code_id.is_none()));
        assert_eq!(account_state_root(&mixed).unwrap(), reference_account_state_root(&mixed));
    }

    #[test]
    fn account_state_root_is_independent_of_insertion_order() {
        let forward = fixture_account_infos(0..512);
        let reverse = fixture_account_infos((0..512).rev());

        assert_eq!(forward, reverse);
        assert_eq!(account_state_root(&forward).unwrap(), account_state_root(&reverse).unwrap());
        assert_eq!(account_state_root(&forward).unwrap(), reference_account_state_root(&forward));
    }

    #[test]
    fn account_state_root_preserves_leaf_validation_order() {
        let mut first = fixture_account_info(1, true);
        let mut second = fixture_account_info(2, false);
        first.account_hash = [0; 32];
        second.address.dapp_id = [0; 32];
        let mut infos =
            [([1; 64], first), ([2; 64], second)].into_iter().collect::<AccountRecords<_>>();

        assert_eq!(account_state_root(&infos), Err(StateIndexError::InvalidAccountInfoLeaf));
        infos.insert([1; 64], fixture_account_info(1, true));
        assert_eq!(account_state_root(&infos), Err(StateIndexError::InvalidAccountAddress));
    }

    #[test]
    fn account_state_root_uses_one_backing_allocation_for_10k_leaves() {
        let infos = fixture_account_infos(0..10_000);
        let expected = reference_account_state_root(&infos);
        let started = std::time::Instant::now();
        let (actual, work) = account_state_root_with_work(&infos).unwrap();
        let elapsed = started.elapsed();
        eprintln!("account root unit smoke (non-gating): elapsed={elapsed:?} work={work:?}");

        assert_eq!(actual, expected);
        assert_eq!(work.encoded_leaves, 10_000);
        assert_eq!(work.backing_buffer_allocations, 1);
        assert_eq!(work.map_records_visited, 10_000);
        assert_eq!(work.metadata_buffer_allocations, 1);
        assert_eq!(work.metadata_buffer_bytes, 10_000 * std::mem::size_of::<([u8; 64], usize)>());
    }

    #[test]
    fn direct_received_successor_installs_exact_metadata_funding_once_and_repeats() {
        received_successor_installs_exact_metadata_funding_once_and_repeats(1);
    }

    #[test]
    fn compact_received_successor_installs_exact_metadata_funding_once_and_repeats() {
        received_successor_installs_exact_metadata_funding_once_and_repeats(2);
    }

    fn received_successor_installs_exact_metadata_funding_once_and_repeats(profile_id: u32) {
        let parent = fixture_lookup_snapshot_for_profile(12, profile_id);
        let sibling = parent.clone();
        let before = parent.clone();
        let dirty = mixed_dirty_accounts();
        let funding = dirty
            .iter()
            .filter_map(|u| {
                u.next_info.map(|info| {
                    (info.address, vec![(0, u128::from(info.last_trans_lt)), (2, 0), (7, 123)])
                })
            })
            .collect::<Vec<_>>();
        let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile_id);
        let expected =
            AvmStateSnapshot::try_from((parent.clone(), &plan, funding.clone())).unwrap();
        let commitment = AvmStateCommitment::from(&expected);
        let visits = std::cell::Cell::new(0);
        STATE_APPLY_WORK.with(|work| work.set([0; 5]));
        ROOT_INFO_SOURCES.with_borrow_mut(|sources| *sources = Some(Vec::new()));
        let actual = apply_account_state_updates(
            parent.clone(),
            dirty.iter().map(|update| {
                visits.set(visits.get() + 1);
                Ok::<_, StateIndexError>((
                    update.address,
                    update.op,
                    update.next_info,
                    update
                        .next_info
                        .map(|info| vec![(0, u128::from(info.last_trans_lt)), (2, 0), (7, 123)]),
                ))
            }),
            commitment,
        )
        .unwrap();
        assert_eq!(visits.get(), dirty.len(), "consume each received record once");
        assert_eq!(STATE_APPLY_WORK.with(std::cell::Cell::get), [0; 5],
            "no producer plans, AccountInfoUpdate records, shadow copies/checks, or parent tree builds");
        assert_eq!(
            ROOT_INFO_SOURCES.with_borrow_mut(Option::take).unwrap().len(),
            funding.len(),
            "one existing canonical encoding per changed live leaf"
        );
        assert_eq!(actual, expected);
        assert_eq!(parent, before);
        assert_eq!(sibling, before);
        let addresses = dirty.iter().map(|u| u.address).collect::<Vec<_>>();
        let batch = lookup_account_infos(&addresses, &actual).unwrap();
        for (i, update) in dirty.iter().enumerate() {
            assert_eq!(batch.records[i], update.next_info);
            let value = batch.deploy_funding[i];
            if let Some(info) = update.next_info {
                assert_eq!(
                    value.extra,
                    [(0, u128::from(info.last_trans_lt)), (2, 0), (7, 123)],
                    "preserve explicit zero currencies"
                );
            } else {
                assert_eq!(value, DeployFundingView { extra: &[] });
            }
        }
        let repeated = dirty
            .iter()
            .filter_map(|u| u.next_info)
            .map(|mut info| {
                let op = match info.flags {
                    1 => AccountInfoOp::Unfreeze,
                    _ => AccountInfoOp::Set,
                };
                info.flags = 0;
                info.last_trans_lt += 1;
                info.storage_last_paid += 1;
                info.storage_due_payment += 7;
                info.storage_unpaid_tx_count = 3;
                fixture_dirty(info, op)
            })
            .collect::<Vec<_>>();
        let plan = assert_plan_matches_profile_reference(&actual, &repeated, profile_id);
        let repeated_funding = repeated.iter().map(|u| (u.address, Vec::new())).collect();
        let expected_next =
            AvmStateSnapshot::try_from((actual.clone(), &plan, repeated_funding)).unwrap();
        let next = apply_account_state_updates(
            actual.clone(),
            repeated.iter().map(|u| {
                Ok::<_, StateIndexError>((u.address, u.op, u.next_info, Some(Vec::new())))
            }),
            AvmStateCommitment::from(&expected_next),
        )
        .unwrap();
        assert_eq!(next, expected_next);
        assert_eq!(actual, expected);
        let empty = apply_account_state_updates(
            next.clone(),
            std::iter::empty::<Result<_, StateIndexError>>(),
            AvmStateCommitment::from(&next),
        )
        .unwrap();
        assert_eq!(empty, next);
        assert!(Arc::ptr_eq(&empty.retained.infos, &next.retained.infos));
        assert!(Arc::ptr_eq(&empty.retained.funding, &next.retained.funding));
    }

    #[test]
    fn direct_received_successor_keeps_unchanged_maps_for_nonempty_updates() {
        received_successor_keeps_unchanged_maps_for_nonempty_updates(1);
    }

    #[test]
    fn compact_received_successor_keeps_unchanged_maps_for_nonempty_updates() {
        received_successor_keeps_unchanged_maps_for_nonempty_updates(2);
    }

    #[test]
    fn received_compaction_keeps_order_checks_for_discarded_leaves() {
        for profile in [1, 2] {
            let parent = fixture_lookup_snapshot_for_profile(6, profile);
            let before = parent.clone();
            let infos = parent.retained.infos.values().copied().collect::<Vec<_>>();
            for changed in [0_u8, 0b10_1010, 0b11_1111] {
                let dirty = infos
                    .iter()
                    .enumerate()
                    .map(|(ordinal, info)| {
                        let mut next = *info;
                        next.last_trans_lt += u64::from(changed & (1 << ordinal) != 0);
                        fixture_dirty(next, AccountInfoOp::Set)
                    })
                    .collect::<Vec<_>>();
                let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile);
                let expected =
                    AvmStateSnapshot::try_from((parent.clone(), &plan, Vec::new())).unwrap();
                let updates = dirty
                    .iter()
                    .map(|update| (update.address, update.op, update.next_info, None))
                    .collect::<Vec<_>>();
                for workers in [1, 2, 4] {
                    let pool =
                        rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap();
                    let run = |input: &[ReceivedAccountUpdate], commitment| {
                        pool.install(|| {
                            apply_account_state_updates_indexed(
                                parent.clone(),
                                input.len(),
                                || (),
                                |_, ordinal| Ok::<_, StateIndexError>(input[ordinal].clone()),
                                commitment,
                            )
                        })
                    };
                    assert_eq!(
                        run(&updates, AvmStateCommitment::from(&expected)).unwrap(),
                        expected
                    );
                    assert_eq!(run(&[], AvmStateCommitment::from(&parent)).unwrap(), parent);
                    let mut invalid_side_root = AvmStateCommitment::from(&expected);
                    invalid_side_root.code_registry_root = [0; 32];
                    for duplicate in [false, true] {
                        let mut bad = updates.clone();
                        if duplicate {
                            bad[1] = bad[0].clone();
                        } else {
                            bad.swap(0, 1);
                        }
                        assert_eq!(
                            run(&bad, invalid_side_root).unwrap_err(),
                            StateIndexError::UnsortedDirtyAccounts,
                        );
                        assert_eq!(parent, before);
                    }
                }
            }
        }
    }

    fn received_successor_keeps_unchanged_maps_for_nonempty_updates(profile_id: u32) {
        let parent = fixture_active_snapshot(12, profile_id);
        let before = parent.clone();
        let unchanged = parent.retained.infos.values().map(|info| {
            let funding = parent
                .retained
                .funding
                .get(&address_key(info.address))
                .map(|value| value.extra.clone());
            Ok::<_, StateIndexError>((info.address, AccountInfoOp::Set, Some(*info), funding))
        });
        DIRECT_REBUILT_MAPS.with(|work| work.set([0; 2]));
        DIRECT_COPIED_RECORDS.with(|work| work.set([0; 2]));
        let same = apply_account_state_updates(
            parent.clone(),
            unchanged,
            AvmStateCommitment::from(&parent),
        )
        .unwrap();
        assert_eq!(same, parent);
        assert_eq!(DIRECT_REBUILT_MAPS.with(std::cell::Cell::get), [0, 0]);
        assert_eq!(DIRECT_COPIED_RECORDS.with(std::cell::Cell::get), [0, 0]);
        assert!(Arc::ptr_eq(&same.retained.infos, &parent.retained.infos));
        assert!(Arc::ptr_eq(&same.retained.funding, &parent.retained.funding));

        let mut changed = *parent.retained.infos.values().next_back().unwrap();
        changed.last_trans_lt += 1;
        let plan = assert_plan_matches_profile_reference(
            &parent,
            &[fixture_dirty(changed, AccountInfoOp::Set)],
            profile_id,
        );
        let expected = AvmStateSnapshot::try_from((parent.clone(), &plan, Vec::new())).unwrap();
        let funding = parent
            .retained
            .funding
            .get(&address_key(changed.address))
            .map(|value| value.extra.clone());
        DIRECT_REBUILT_MAPS.with(|work| work.set([0; 2]));
        DIRECT_COPIED_RECORDS.with(|work| work.set([0; 2]));
        let actual = apply_account_state_updates(
            parent.clone(),
            std::iter::once(Ok::<_, StateIndexError>((
                changed.address,
                AccountInfoOp::Set,
                Some(changed),
                funding,
            ))),
            AvmStateCommitment::from(&expected),
        )
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(DIRECT_REBUILT_MAPS.with(std::cell::Cell::get), [1, 0]);
        assert_eq!(DIRECT_COPIED_RECORDS.with(std::cell::Cell::get), [0, 0]);
        assert!(Arc::ptr_eq(&actual.retained.funding, &parent.retained.funding));
        assert_eq!(parent, before);
        assert_eq!(same, before);

        let changed_all = parent
            .retained
            .infos
            .values()
            .map(|info| {
                let mut next = *info;
                next.last_trans_lt += 1;
                fixture_dirty(next, AccountInfoOp::Set)
            })
            .collect::<Vec<_>>();
        let plan = assert_plan_matches_profile_reference(&parent, &changed_all, profile_id);
        DIRECT_COPIED_RECORDS.with(|work| work.set([0; 2]));
        let all = apply_account_state_updates(
            parent.clone(),
            changed_all.iter().map(|update| {
                let funding = parent
                    .retained
                    .funding
                    .get(&address_key(update.address))
                    .map(|value| value.extra.clone());
                Ok::<_, StateIndexError>((update.address, update.op, update.next_info, funding))
            }),
            commit_state_update(plan).unwrap(),
        )
        .unwrap();
        assert_eq!(DIRECT_COPIED_RECORDS.with(std::cell::Cell::get), [0, 0]);
        assert!(Arc::ptr_eq(&all.retained.funding, &parent.retained.funding));
        assert_eq!(parent, before);
    }

    #[test]
    fn direct_received_successor_rejects_late_failure_order_shape_and_wrong_root_atomically() {
        received_successor_rejects_late_failure_order_shape_and_wrong_root_atomically(1);
    }

    #[test]
    fn compact_received_successor_rejects_late_failure_order_shape_and_wrong_root_atomically() {
        received_successor_rejects_late_failure_order_shape_and_wrong_root_atomically(2);
    }

    fn received_successor_rejects_late_failure_order_shape_and_wrong_root_atomically(
        profile_id: u32,
    ) {
        let initial = fixture_lookup_snapshot_for_profile(12, profile_id);
        let side_roots = plan_state_updates(&[], [0xa1; 32], [0xa2; 32], &initial).unwrap();
        let parent = AvmStateSnapshot::try_from((initial, &side_roots, Vec::new())).unwrap();
        let sibling = parent.clone();
        let before = parent.clone();
        let dirty = mixed_dirty_accounts();
        let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile_id);
        let expected = commit_state_update(plan).unwrap();
        let good = dirty
            .iter()
            .map(|u| {
                (u.address, u.op, u.next_info, u.next_info.map(|_| vec![(0, 17), (2, 0), (9, 2)]))
            })
            .collect::<Vec<_>>();
        let reject = |updates: Vec<_>, commitment, error| {
            let result = apply_account_state_updates(
                parent.clone(),
                updates.into_iter().map(Ok::<_, StateIndexError>),
                commitment,
            );
            assert_eq!(result.unwrap_err(), error);
            assert_eq!(parent, before);
            assert_eq!(sibling, before);
        };
        let mut wrong_root = expected;
        wrong_root.account_state_root[0] ^= 1;
        reject(good.clone(), wrong_root, StateIndexError::PlanRootMismatch);
        let mut wrong_registry = expected;
        wrong_registry.code_registry_root = [0; 32];
        reject(good.clone(), wrong_registry, StateIndexError::StaleRegistryRoot);
        let mut wrong_ring = expected;
        wrong_ring.internal_event_ring_root = [0; 32];
        reject(good.clone(), wrong_ring, StateIndexError::StaleRingRoot);
        let mut unordered = good.clone();
        unordered.swap(0, 1);
        reject(unordered, expected, StateIndexError::UnsortedDirtyAccounts);
        let mut duplicate = good.clone();
        duplicate.push(good.last().unwrap().clone());
        reject(duplicate, expected, StateIndexError::UnsortedDirtyAccounts);
        for case in 0..6 {
            let mut bad = good.clone();
            let u = bad.last_mut().unwrap();
            match case {
                0 => u.2.as_mut().unwrap().address.account_id = [0; 32],
                1 => u.2.as_mut().unwrap().account_hash = [0; 32],
                2 => u.2.as_mut().unwrap().flags = 8,
                3 => u.2.as_mut().unwrap().selected_code_id = Some([0; 32]),
                4 => u.2 = None,
                5 => {
                    u.1 = AccountInfoOp::Delete;
                }
                _ => unreachable!(),
            }
            assert!(apply_account_state_updates(
                parent.clone(),
                bad.into_iter().map(Ok::<_, StateIndexError>),
                expected
            )
            .is_err());
            assert_eq!(parent, before);
            assert_eq!(sibling, before);
        }
        for extra in [vec![(2, 1), (2, 2)], vec![(9, 2), (2, 1)], vec![(0, 1), (0, 2)]] {
            let mut bad = good.clone();
            bad.last_mut().unwrap().3 = Some(extra);
            reject(bad, expected, StateIndexError::DuplicateAccountAddress);
        }
        let visits = std::cell::Cell::new(0);
        let mut with_late_error =
            good.into_iter().map(Ok::<_, StateIndexError>).collect::<Vec<_>>();
        with_late_error.push(Err(StateIndexError::RootUpdateFailed));
        let count = with_late_error.len();
        let result = apply_account_state_updates(
            parent.clone(),
            with_late_error.into_iter().inspect(|_| visits.set(visits.get() + 1)),
            expected,
        );
        assert_eq!(result.unwrap_err(), StateIndexError::RootUpdateFailed);
        assert_eq!(visits.get(), count);
        assert_eq!(parent, before);
        assert_eq!(sibling, before);
        let wrong_parent = fixture_lookup_snapshot_for_profile(13, profile_id);
        assert_eq!(
            apply_account_state_updates(
                wrong_parent,
                dirty
                    .iter()
                    .map(|u| { Ok::<_, StateIndexError>((u.address, u.op, u.next_info, None)) }),
                expected
            )
            .unwrap_err(),
            StateIndexError::PlanRootMismatch
        );
    }

    #[test]
    fn received_install_reuses_edit_positions_without_separate_parent_lookups() {
        for profile in [1, 2] {
            let parent = fixture_active_snapshot(129, profile);
            let before = parent.clone();
            let dirty = parent
                .retained
                .infos
                .values()
                .map(|info| {
                    let mut next = *info;
                    next.last_trans_lt += 1;
                    fixture_dirty(next, AccountInfoOp::Set)
                })
                .collect::<Vec<_>>();
            let expected = commit_state_update(assert_plan_matches_profile_reference(
                &parent, &dirty, profile,
            ))
            .unwrap();
            let updates = dirty
                .iter()
                .map(|update| {
                    (update.address, update.op, update.next_info, Some(vec![(0, 17), (2, 23)]))
                })
                .collect::<Vec<_>>();
            SORTED_PARENT_LOOKUPS.set(0);
            let reference = apply_account_state_updates(
                parent.clone(),
                updates.iter().cloned().map(Ok::<_, StateIndexError>),
                expected,
            )
            .unwrap();
            assert_eq!(SORTED_PARENT_LOOKUPS.get(), 0);
            for info in &dirty {
                let funding = reference.retained.funding.get(&address_key(info.address)).unwrap();
                assert_eq!(funding.extra, [(0, 17), (2, 23)]);
            }
            for workers in [1, 2, 4] {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap();
                let actual = pool
                    .install(|| {
                        apply_account_state_updates_indexed(
                            parent.clone(),
                            updates.len(),
                            || SORTED_PARENT_LOOKUPS.set(0),
                            |_, index| {
                                assert_eq!(SORTED_PARENT_LOOKUPS.get(), 0);
                                Ok::<_, StateIndexError>(updates[index].clone())
                            },
                            expected,
                        )
                    })
                    .unwrap();
                assert_eq!(actual, reference);
                assert_eq!(parent, before);
            }
        }
    }

    #[test]
    fn indexed_received_install_visits_each_input_once_and_preserves_parent_and_errors() {
        indexed_received_install_preserves_profile_parent_and_errors(1);
    }

    #[test]
    fn compact_indexed_received_install_visits_each_input_once_and_preserves_parent_and_errors() {
        indexed_received_install_preserves_profile_parent_and_errors(2);
    }

    fn indexed_received_install_preserves_profile_parent_and_errors(profile_id: u32) {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        let parent = fixture_lookup_snapshot_for_profile(12, profile_id);
        let before = parent.clone();
        let dirty = mixed_dirty_accounts();
        let expected =
            commit_state_update(assert_plan_matches_profile_reference(&parent, &dirty, profile_id))
                .unwrap();
        let updates = dirty
            .iter()
            .map(|u| {
                (u.address, u.op, u.next_info, u.next_info.map(|_| vec![(0, 17), (2, 0), (9, 2)]))
            })
            .collect::<Vec<_>>();
        let reference = apply_account_state_updates(
            parent.clone(),
            updates.iter().cloned().map(Ok::<_, StateIndexError>),
            expected,
        )
        .unwrap();
        for workers in [1, 2, 4] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap();
            let visits = (0..updates.len()).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
            let actual = pool
                .install(|| {
                    apply_account_state_updates_indexed(
                        parent.clone(),
                        updates.len(),
                        || (),
                        |_, index| {
                            visits[index].fetch_add(1, Ordering::Relaxed);
                            Ok::<_, StateIndexError>(updates[index].clone())
                        },
                        expected,
                    )
                })
                .unwrap();
            assert!(visits.iter().all(|count| count.load(Ordering::Relaxed) == 1));
            assert_eq!(actual, reference);
            assert_eq!(parent, before);
            for bad in [1, updates.len() - 1] {
                let rejected = pool.install(|| {
                    apply_account_state_updates_indexed(
                        parent.clone(),
                        updates.len(),
                        || (),
                        |_, index| {
                            if index == bad {
                                return Err(StateIndexError::InvalidAccountAddress);
                            }
                            Ok(updates[index].clone())
                        },
                        expected,
                    )
                });
                assert_eq!(rejected.unwrap_err(), StateIndexError::InvalidAccountAddress);
                assert_eq!(parent, before);
                assert_eq!(actual, reference);
            }
        }
    }

    #[test]
    fn partition_boundaries_keep_non_send_workers_and_first_input_error() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        for profile in [1, 2] {
            let parent = fixture_active_snapshot(96, profile);
            let before = parent.clone();
            let updates = parent
                .retained
                .infos
                .values()
                .map(|info| (info.address, AccountInfoOp::Set, Some(*info), None))
                .collect::<Vec<_>>();
            for workers in [1, 2, 4] {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap();
                for bad in [None, Some(0), Some(updates.len() / 4), Some(updates.len() - 1)] {
                    let visits =
                        (0..updates.len()).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
                    let result = pool.install(|| {
                        apply_account_state_updates_indexed(
                            parent.clone(),
                            updates.len(),
                            || std::rc::Rc::new(std::cell::Cell::new(None)),
                            |worker, ordinal| {
                                let thread = std::thread::current().id();
                                if let Some(previous) = worker.replace(Some(thread)) {
                                    assert_eq!(previous, thread);
                                }
                                visits[ordinal].fetch_add(1, Ordering::Relaxed);
                                if bad == Some(ordinal) {
                                    Err(StateIndexError::RootUpdateFailed)
                                } else if bad.is_some_and(|first| ordinal > first) {
                                    Err(StateIndexError::InvalidAccountAddress)
                                } else {
                                    Ok(updates[ordinal].clone())
                                }
                            },
                            AvmStateCommitment::from(&parent),
                        )
                    });
                    if bad.is_some() {
                        assert_eq!(result.unwrap_err(), StateIndexError::RootUpdateFailed);
                    } else {
                        let same = result.unwrap();
                        assert_eq!(same, before);
                        assert!(Arc::ptr_eq(&same.retained.infos, &parent.retained.infos));
                        assert!(Arc::ptr_eq(&same.retained.funding, &parent.retained.funding));
                    }
                    assert!(visits.iter().all(|n| n.load(Ordering::Relaxed) == 1));
                    assert_eq!(parent, before);
                }
            }
        }
    }

    #[test]
    fn indexed_received_install_many_partitions_have_bounded_stack() {
        const CHILD: &str = "AVM_STATE_INDEX_PARTITION_STACK_CHILD";
        const TEST: &str = "tests::indexed_received_install_many_partitions_have_bounded_stack";
        const WORKERS: usize = 64;
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "partition stack child failed: {}\n{}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            return;
        }

        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(WORKERS)
            .stack_size(2 * 1024 * 1024)
            .build()
            .unwrap();
        // Leave one worker available so it must drain all queued partitions.
        // Dropping these senders releases the other workers, including on panic.
        let (ready, waiting) = std::sync::mpsc::channel();
        let mut blockers = Vec::with_capacity(WORKERS - 1);
        for _ in 1..WORKERS {
            let (release, blocked) = std::sync::mpsc::sync_channel::<()>(0);
            blockers.push(release);
            let ready = ready.clone();
            pool.spawn(move || {
                ready.send(()).unwrap();
                let _ = blocked.recv();
            });
        }
        for _ in 1..WORKERS {
            waiting.recv().unwrap();
        }

        for profile in [1, 2] {
            let parent = fixture_active_snapshot(512, profile);
            let before = parent.clone();
            let dirty = parent
                .retained
                .infos
                .values()
                .map(|info| {
                    let mut next = *info;
                    next.last_trans_lt += 1;
                    next.storage_last_paid += 1;
                    fixture_dirty(next, AccountInfoOp::Set)
                })
                .collect::<Vec<_>>();
            let expected = commit_state_update(assert_plan_matches_profile_reference(
                &parent, &dirty, profile,
            ))
            .unwrap();
            let updates = dirty
                .iter()
                .map(|u| (u.address, u.op, u.next_info, Some(vec![(0, 17), (2, 0), (9, 2)])))
                .collect::<Vec<_>>();
            let reference = apply_account_state_updates(
                parent.clone(),
                updates.iter().cloned().map(Ok::<_, StateIndexError>),
                expected,
            )
            .unwrap();
            for reject in [false, true] {
                let visits = (0..updates.len()).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
                let actual = pool.install(|| {
                    apply_account_state_updates_indexed(
                        parent.clone(),
                        updates.len(),
                        || {
                            (
                                std::rc::Rc::new(std::cell::Cell::new(std::thread::current().id())),
                                [0u8; 32 * 1024],
                            )
                        },
                        |worker, ordinal| {
                            assert_eq!(worker.0.get(), std::thread::current().id());
                            std::hint::black_box(&worker.1);
                            visits[ordinal].fetch_add(1, Ordering::Relaxed);
                            if reject && ordinal == 8 {
                                Err(StateIndexError::RootUpdateFailed)
                            } else if reject && ordinal == 256 {
                                Err(StateIndexError::InvalidAccountAddress)
                            } else {
                                Ok(updates[ordinal].clone())
                            }
                        },
                        expected,
                    )
                });
                if reject {
                    assert_eq!(actual.unwrap_err(), StateIndexError::RootUpdateFailed);
                } else {
                    assert_eq!(actual.unwrap(), reference);
                }
                assert!(visits.iter().all(|count| count.load(Ordering::Relaxed) == 1));
                assert_eq!(parent, before);
            }
        }
        drop(blockers);
    }

    #[test]
    fn indexed_cursor_edits_match_profile_roots_and_keep_error_priority_across_pages() {
        for profile in [1, 2] {
            let parent = fixture_active_snapshot(192, profile);
            let before = parent.clone();
            let mut dirty = parent
                .retained
                .infos
                .values()
                .enumerate()
                .map(|(ordinal, info)| {
                    let mut next = *info;
                    next.last_trans_lt += 1;
                    let op =
                        if ordinal % 5 == 0 { AccountInfoOp::Delete } else { AccountInfoOp::Set };
                    fixture_dirty(next, op)
                })
                .collect::<Vec<_>>();
            for index in [192, 193] {
                dirty.push(fixture_dirty(fixture_account_info(index, true), AccountInfoOp::Set));
            }
            dirty.sort_unstable_by_key(|update| address_key(update.address));
            let plan = assert_plan_matches_profile_reference(&parent, &dirty, profile);
            let funding = dirty
                .iter()
                .filter_map(|update| update.next_info)
                .map(|info| (info.address, vec![(0, 17), (2, 0), (9, 2)]))
                .collect();
            let expected = AvmStateSnapshot::try_from((parent.clone(), &plan, funding)).unwrap();
            let commitment = AvmStateCommitment::from(&expected);
            let updates = dirty
                .iter()
                .map(|update| {
                    (
                        update.address,
                        update.op,
                        update.next_info,
                        update.next_info.map(|_| vec![(0, 17), (2, 0), (9, 2)]),
                    )
                })
                .collect::<Vec<_>>();
            for workers in [1, 3, 4] {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap();
                let run = |input: &[ReceivedAccountUpdate], fail_at: Option<usize>| {
                    pool.install(|| {
                        apply_account_state_updates_indexed(
                            parent.clone(),
                            input.len(),
                            || std::rc::Rc::new(()),
                            |_, ordinal| {
                                if fail_at == Some(ordinal) {
                                    Err(StateIndexError::RootUpdateFailed)
                                } else {
                                    Ok(input[ordinal].clone())
                                }
                            },
                            commitment,
                        )
                    })
                };
                assert_eq!(run(&updates, None).unwrap(), expected);
                let mut bad = updates.clone();
                let live = bad.iter().rposition(|update| update.2.is_some()).unwrap();
                bad[live].3 = Some(vec![(0, 17), (2, 0), (2, 1)]);
                assert_eq!(run(&bad, None).unwrap_err(), StateIndexError::DuplicateAccountAddress);
                bad.swap(63, 64);
                assert_eq!(run(&bad, None).unwrap_err(), StateIndexError::UnsortedDirtyAccounts);
                assert_eq!(
                    run(&bad, Some(bad.len() - 1)).unwrap_err(),
                    StateIndexError::RootUpdateFailed
                );
                let mut duplicate = updates.clone();
                duplicate[64] = duplicate[63].clone();
                assert_eq!(
                    run(&duplicate, None).unwrap_err(),
                    StateIndexError::UnsortedDirtyAccounts
                );
                assert_eq!(parent, before);
            }
        }
    }
}
