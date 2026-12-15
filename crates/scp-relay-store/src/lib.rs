//! Persistence for a single relay process. The relay serializes hub operations per
//! account; different accounts may call concurrently. Each method is atomic and
//! compound writes commit together. Backends never read the clock: all times are
//! caller-supplied Unix milliseconds. Lists have the ordering documented below.
//! Missing optional reads return `None`; missing mutations return `NotFound`,
//! unless documented otherwise. Constraint violations return `Conflict`; all
//! other failures return `Backend`. Failed writes leave no partial changes.

mod contacts;
mod sql;
use async_trait::async_trait;
pub use contacts::*;
use serde::{Deserialize, Serialize};
pub use sql::{PostgresStore, SqliteStore, connect};
use std::{collections::BTreeMap, sync::Arc};

/// A constraint conflict, absent row, or backend failure. Implementations must not panic.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A unique key, foreign key, state transition, or other constraint failed.
    #[error("conflict")]
    Conflict,
    /// A bounded store collection is full.
    #[error("capacity")]
    Capacity,
    /// The requested row does not exist.
    #[error("not found")]
    NotFound,
    /// An operational failure; callers must not expose its text to clients.
    #[error("backend: {0}")]
    Backend(String),
}
/// A store operation's result.
pub type Result<T> = std::result::Result<T, StoreError>;

const OPEN_HOLD_KEYS_UNAVAILABLE: &str = "open hold keys unavailable";

/// An account, addressed by its globally unique handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub handle: String,
    pub created_at: i64,
}
/// A member of one account. Names are unique within that account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub account_id: String,
    pub name: String,
    pub email: Option<String>,
    pub role: Role,
    pub created_at: i64,
}
/// A member's account role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Admin,
    Member,
}
/// Credential kind. Tokens carry forced endpoint labels; devices are full logins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CredentialKind {
    Device,
    Token,
}
/// A credential. Only a SHA-256 digest is persisted, never the bearer secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    pub id: String,
    pub account_id: String,
    pub member_id: String,
    pub kind: CredentialKind,
    pub name: String,
    pub secret_hash: String,
    pub labels: BTreeMap<String, String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub last_used_at: Option<i64>,
}
/// A resolved credential, including its account and current member role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub credential: Credential,
    pub account: Account,
    pub member: Member,
}
/// Lookup outcome. Revocation takes precedence over expiration at `now`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialLookup {
    Invalid,
    Revoked,
    Expired,
    Active(Box<Identity>),
}
/// The persisted device login state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceState {
    Pending,
    Approved,
    Denied,
    Redeemed,
}
/// A hashed device code. Approval records the account/member; redemption records
/// the credential id. No bearer secret is stored in this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCode {
    pub device_code_hash: String,
    pub user_code: String,
    pub label: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_poll_at: Option<i64>,
    pub state: DeviceState,
    pub account_id: Option<String>,
    pub member_id: Option<String>,
    pub credential_id: Option<String>,
}
/// Atomic poll outcome. Polls inside `interval_ms` return SlowDown and still
/// advance last_poll_at. Terminal states take precedence over throttling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicePoll {
    Invalid,
    Denied,
    Expired,
    SlowDown,
    Pending,
    Approved(DeviceCode),
}
/// A machine binding. `token_id` is a host credential id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub name: String,
    pub token_id: String,
    pub actor_id: String,
    pub user_id: String,
    /// Stable across reconnects, absent on machines bound by older relays.
    #[serde(default)]
    pub binding: Option<String>,
    pub kind: String,
    pub created_at: i64,
    pub last_seen: Option<i64>,
}
/// A topic of an account (SPEC section 20). `recent` is the JSON list of its publish times within the last minute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicRecord {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub access: String,
    pub publish: String,
    pub retain: i64,
    pub seq: i64,
    pub created_at: i64,
    pub last_at: Option<i64>,
    pub recent: String,
}
/// One endpoint's subscription to a topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicSub {
    pub endpoint: String,
    pub cursor: i64,
    pub muted: bool,
    pub at: i64,
}
/// A contact account's endpoint's subscription, keyed by that account and the endpoint's id on its own hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicXSub {
    pub peer_account: String,
    pub peer: String,
    pub address: String,
    pub cursor: i64,
    pub muted: bool,
    pub at: i64,
}
/// A revoked machine binding that restricts who may reclaim its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub name: String,
    pub actor_id: Option<String>,
    pub user_id: Option<String>,
    pub at: i64,
}
/// A mirrored or directly claimed endpoint. `fields` preserves the remaining
/// broker columns (rules, labels, status, lineage and hook metadata) as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub id: String,
    pub machine: String,
    pub handle: String,
    pub kind: String,
    pub token_hash: Option<String>,
    pub last_seen: Option<i64>,
    pub created_at: i64,
    pub fields: String,
}
/// The holder prefix of a mirror incarnation survives changes to the scope epoch.
pub fn mirror_holder(fields: &serde_json::Value) -> Option<&str> {
    fields["incarnation"]
        .as_str()?
        .split_once('.')
        .map(|(h, _)| h)
}
/// Only two known members can establish a change of controller.
pub fn claim_changed(claim: Option<&str>, bridge: Option<&str>) -> bool {
    let known = |id: &&str| !id.is_empty() && *id != "0";
    claim
        .filter(known)
        .zip(bridge.filter(known))
        .is_some_and(|(before, after)| before != after)
}
/// A missing bridge binding or a changed controller prevents adoption of objectives mail.
pub fn bridge_must_drop_objective_mail(claim: Option<&str>, bridge: Option<&str>) -> bool {
    bridge.is_none() || claim_changed(claim, bridge)
}
/// Unknown members can share objectives mail only on the same live binding.
pub fn same_controller(claim: Option<&str>, member: Option<&str>, same_binding: bool) -> bool {
    let known = |id: &&str| !id.is_empty() && *id != "0";
    claim
        .filter(known)
        .zip(member.filter(known))
        .map_or(same_binding, |(before, after)| before == after)
}
/// A stored message. `envelope` is complete JSON text including body/attachments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub thread: String,
    pub reply_to: Option<String>,
    pub kind: String,
    pub from_ep: String,
    pub to_addr: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub envelope: String,
}
/// A delivery. Sequence numbers increase globally and survive deletion; gaps are
/// allowed. Reject and ack state are independent nullable caller timestamps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub seq: i64,
    pub message_id: String,
    pub endpoint: String,
    pub expires_at: i64,
    pub acked_at: Option<i64>,
    pub rejected_at: Option<i64>,
    pub rejection: Option<String>,
    pub state: String,
}
/// Delivery input; sequence allocation belongs to the backend transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDelivery {
    pub endpoint: String,
    pub expires_at: i64,
    pub state: String,
}
/// A replay result keyed by sender and client id, with its payload digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Idempotency {
    pub from_ep: String,
    pub client_id: String,
    pub payload_hash: String,
    pub result: String,
    pub created_at: i64,
}
/// A local or routed pair event used for rate accounting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairEvent {
    pub from_ep: String,
    pub to_ep: String,
    pub at: i64,
}
/// An append-only activity or audit entry. `detail` is JSON text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub at: i64,
    pub kind: String,
    pub endpoint: Option<String>,
    pub reference: Option<String>,
    pub detail: String,
}
/// Selects the append-only event log.
#[derive(Debug, Clone, Copy)]
pub enum EventLog {
    Activity,
    Audit,
}

/// A message the account's judge held for review. `params`, `origin` and `verdict` are JSON text; once
/// resolved, `params` keeps the body's size and hash in place of the body. `review` is a reviewer's
/// request the hub has yet to apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: String,
    pub from_ep: String,
    pub client_id: Option<String>,
    pub params: String,
    pub origin: String,
    pub verdict: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub state: String,
    pub by: Option<String>,
    pub resolved_at: Option<i64>,
    pub review: Option<String>,
}

/// A purged hold and its retry result, including any pending contact deliveries.
#[derive(Debug, Clone)]
pub struct HoldRelease {
    pub hold: Hold,
    pub fingerprint: String,
    pub result: serde_json::Value,
}

/// Holder evidence for a release. Presence and other activity are irrelevant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectiveRecipient {
    pub endpoint: String,
    /// Machine and handle, absent if the endpoint is gone.
    pub address: Option<(String, String)>,
    /// The binding with last_seen cleared.
    pub binding: Option<Machine>,
    /// Binding member, unknown on a direct claim without a matching recorded member.
    pub member: Option<String>,
    /// Latest creation, revocation or recorded holder change for legacy sends.
    pub changed_at: Option<i64>,
}

/// Clear a bridge's topics flag. Drop unread topic mail and subscriptions if
/// the flag was true or the binding checked in `require_bindings` was a client.
/// Append the event with the machine and counts only if any rows were dropped.
#[derive(Debug, Clone)]
pub struct TopicMailDrop {
    pub state_key: String,
    pub machine: String,
    pub event: (EventLog, Event),
}

/// One atomic account-state update. A change of holder discards objectives deliveries
/// and audits the count. Endpoint removals discard all deliveries without this audit.
#[derive(Debug, Clone, Default)]
pub struct HubWrite {
    /// Machines that must still be bound, each to this credential when one is given;
    /// otherwise the write is a Conflict and changes nothing. Checked first, under the
    /// account's write lock, so a write built from an earlier read cannot bring back a
    /// binding, its rows or its wake state that another relay process released since.
    pub require_machines: Vec<(String, Option<String>)>,
    /// Machines this credential may bind: each must be unbound or bound to it, else
    /// the write is a Conflict and changes nothing.
    pub own_machines: Vec<(String, String)>,
    /// Machine binding ids a write must still see, even if a name and credential were reused.
    pub require_bindings: Vec<(String, Option<String>)>,
    /// Endpoints, by id, that must still sit on this machine under this handle, else
    /// the write is a Conflict and changes nothing.
    pub require_endpoints: Vec<(String, String, String)>,
    /// State keys that must still hold this value (None: be absent), else the write is
    /// a Conflict and changes nothing.
    pub require_states: Vec<(String, Option<String>)>,
    /// Clear all hub data for this account before applying other changes.
    pub purge: bool,
    /// Prune expired hub data at this caller-supplied time.
    pub sweep_at: Option<i64>,
    /// Remove denial timestamps at or before this boundary.
    pub denied_before: Option<i64>,
    /// Endpoint rows to upsert after removals.
    pub endpoints: Vec<Endpoint>,
    /// Endpoint and member ids for newly issued direct claims only.
    pub claim_members: Vec<(String, String)>,
    /// Endpoint ids to delete together with all their deliveries.
    pub remove_endpoints: Vec<String>,
    /// Delete every delivery for these endpoints. A mirror holder change also clears
    /// the inbox and records a mirror_reset even when omitted here.
    pub clear_inboxes: Vec<String>,
    /// Delete the unacknowledged deliveries of these endpoints, then each of their
    /// messages that is no request, has no delivery left and no reply. Acknowledged
    /// deliveries and the rows stay.
    pub drop_unread: Vec<String>,
    /// Delete the cross-account inbox rows (and with them their reply grants) of these
    /// endpoints, given by id, read or not.
    pub drop_xinbox: Vec<String>,
    /// Machine bindings to upsert, clearing their tombstones.
    pub machines: Vec<Machine>,
    /// Bindings to delete together with their tombstones and wake state.
    pub remove_machines: Vec<String>,
    /// Time of a holder change for audit and sends stored without a recipient snapshot.
    /// Defaults to the affected row's last_seen or created_at. Never gates cleanup.
    pub holder_at: Option<i64>,
    /// Tombstones to upsert after binding changes.
    pub tombstones: Vec<Tombstone>,
    /// Delivery states to update, preserving their identity.
    pub deliveries: Vec<Delivery>,
    /// Direct claims a bridge adopts (endpoint, expected token hash, now). Compare the
    /// old claim with the new binding before replacing the endpoint. A token still
    /// held also renews the remaining deliveries.
    pub adopt_claims: Vec<(String, Option<String>, i64)>,
    /// Renew unacknowledged, unexpired deliveries of these endpoints with fresh
    /// sequences, preserving message order. Each tuple supplies endpoint and now.
    pub renew_deliveries: Vec<(String, i64)>,
    /// Pair events to append; true selects the local traffic log.
    pub pairs: Vec<(PairEvent, bool)>,
    /// State keys to upsert or remove for None.
    pub states: Vec<(String, Option<String>)>,
    /// Events to append, ignoring their input ids.
    pub events: Vec<(EventLog, Event)>,
    /// Topic rows to write: a new one with None, else an update applied only while the row's sequence is still the given one,
    /// otherwise the write is a Conflict and changes nothing.
    pub topics: Vec<(TopicRecord, Option<i64>)>,
    /// Topics to delete with their members, subscriptions and retained message references.
    pub remove_topics: Vec<String>,
    /// Members to upsert, by topic and endpoint, with whether each may publish; None removes one.
    pub topic_members: Vec<(String, String, Option<bool>)>,
    /// Subscriptions to upsert by topic; None removes the endpoint's.
    pub topic_subs: Vec<(String, String, Option<TopicSub>)>,
    /// Contact subscriptions to upsert by topic, peer account and peer id; None removes one.
    pub topic_xsubs: Vec<(String, String, String, Option<TopicXSub>)>,
    /// Cursors to set: topic, cursor, and the subscribed endpoints it moves for.
    pub topic_cursors: Vec<(String, i64, Vec<String>)>,
    /// Retained message references to add: topic, sequence, message id.
    pub topic_retained: Vec<(String, i64, String)>,
    /// Retained references to drop at or below each topic's sequence floor.
    pub topic_retain_floor: Vec<(String, i64)>,
    /// A bridge hello without topics, applied under the account's write lock.
    pub drop_topic_unread: Option<TopicMailDrop>,
    /// Move every unmuted contact subscription of these topics to this sequence.
    pub topic_xcursors: Vec<(String, i64)>,
    /// Publish results to settle as (sender, client id, result JSON). Each result must have
    /// a string `id` or the write fails with `Conflict`. Only replace an idempotency result
    /// matching all three of sender, client id and message id. On a match, also replace the
    /// `judge_sent` result if it matches the same three values.
    pub idempotency_results: Vec<(String, String, String)>,
    /// Original input fingerprint for the keyed result written by route_message.
    pub judge_fingerprint: Option<String>,
    /// Release only a still held, unexpired message, or roll back the entire write.
    pub release: Option<Box<HoldRelease>>,
    /// Require the same holder evidence under the account lock. A refused release
    /// commits a carry drop and its retry result with the sender's status message.
    pub require_objective_recipient: Option<Box<ObjectiveRecipient>>,
}

/// The relay rows used to authorize one bridge grant, including cross-machine ancestors.
pub struct GrantSnapshot {
    pub machines: Vec<Machine>,
    pub members: Vec<Member>,
    pub endpoints: Vec<Endpoint>,
    pub objective_machines: std::collections::HashSet<String>,
    /// External authentication can supply a grant without a stored credential.
    pub credential: Option<Credential>,
    pub denied_at: Option<i64>,
}

/// Held until the objectives transaction finishes. Dropping it must release the locks.
#[async_trait]
pub trait GrantGuard: Send {
    async fn release(self: Box<Self>) -> Result<()>;
}

/// Keeps the snapshot stable across processes, including newly placed ancestors.
#[async_trait]
pub trait GrantStore: Send + Sync {
    async fn lock_grant(
        &self,
        account_id: &str,
        token_id: &str,
    ) -> Result<(GrantSnapshot, Box<dyn GrantGuard>)>;
}

/// Backend contract for host authentication and per-account hub state.
/// Every method is atomic; no backend reads wall time or panics on bad input.
/// Hub methods must scope every read and write by `account_id`. A missing account
/// is a constraint conflict for inserts. JSON inputs must be valid JSON text.
///
/// # Host accounts, members and credentials
/// Account handles and account/member names are unique. Authentication reads
/// preserve revoked and expired outcomes. Member creation can select the first
/// owner atomically. Only credential digests are stored.
///
/// # Host device login
/// Pending codes move once to approved or denied; approved codes move once to
/// redeemed. Poll and redeem are distinct atomic operations. Redeem inserts the
/// credential in the same transaction as consuming its approval.
///
/// # Hub machines and endpoints
/// All keys are account-local. Machine binding also clears its tombstone and idle
/// state. Endpoint JSON round-trips unchanged. Holder checks inspect `auth` and
/// `incarnation` before replacing a row.
///
/// # Hub messages and deliveries
/// Message insertion, delivery allocation and idempotency insertion commit as a
/// unit. Delivery sequences increase; callers must tolerate gaps. Expiration is
/// explicit, with purge boundaries supplied by the caller.
///
/// # Hub state and logs
/// State values and log details are JSON text. Activity, audit and pair events
/// append without deduplication. Only explicit purge methods remove old entries.
#[async_trait]
pub trait RelayStore: Send + Sync + 'static {
    /// Only stores with a cross-process authority guard can serve bridge grants.
    fn grant_store(&self) -> Option<&dyn GrantStore> {
        None
    }

    /// Opt in only if every holder change atomically drops and audits stale objectives
    /// deliveries, including release after revocation and rebinding. This also covers
    /// the backlog retained while the relay withheld tagged mail at delivery and replay.
    /// For legacy sends, retain the latest change time in milliseconds in hub state
    /// under `obj_holder:<endpoint>` or `obj_binding:<machine>` even with no deliveries,
    /// unless the machine creation time or revocation tombstone already records it.
    fn supports_objective_mail(&self) -> bool {
        false
    }

    // Host accounts and members.
    /// Insert an account, or return the existing handle's row atomically.
    async fn create_account(&self, account: Account) -> Result<Account>;
    /// Read an account by handle, returning None when absent.
    async fn account(&self, handle: &str) -> Result<Option<Account>>;
    /// All host accounts, including those without hub data, in no particular order.
    async fn accounts(&self) -> Result<Vec<Account>>;
    /// Accounts with persisted machine wake state, for resuming maintenance.
    async fn wake_accounts(&self) -> Result<Vec<Account>>;
    /// Accounts holding any hub data (endpoints, machines, tombstones, messages, state
    /// or judge holds), so maintenance reaches every one after a restart.
    async fn hub_accounts(&self) -> Result<Vec<Account>>;
    /// Insert a member. Duplicate id or account/name is Conflict.
    async fn create_member(&self, member: Member) -> Result<()>;
    /// Return an existing account/name or insert the supplied member atomically.
    /// With automatic_role, choose Owner for the first member, Member otherwise;
    /// without it, honor the supplied role. Existing members are never changed.
    async fn ensure_member(&self, member: Member, automatic_role: bool) -> Result<Member>;
    /// Read a member by account and name.
    async fn member(&self, account_id: &str, name: &str) -> Result<Option<Member>>;
    /// List members ordered by creation time, then id.
    async fn members(&self, account_id: &str) -> Result<Vec<Member>>;
    /// Count live devices and tokens for an account at the supplied time.
    async fn credential_counts(&self, account_id: &str, now: i64) -> Result<(u64, u64)>;
    /// Read this side of a contact, including non-active states.
    async fn contact(&self, account_id: &str, peer_id: &str) -> Result<Option<Contact>>;
    /// Active contacts ordered by peer handle, then id.
    async fn contacts(&self, account_id: &str) -> Result<Vec<Contact>>;
    /// Invite atomically on both accounts; crossed invites activate both.
    async fn contact_invite(&self, account_id: &str, peer_id: &str, now: i64) -> Result<()>;
    /// Accept an incoming invitation, activating both with default permissions.
    async fn contact_accept(&self, account_id: &str, peer_id: &str, now: i64) -> Result<()>;
    /// Delete only this side's incoming invitation.
    async fn contact_decline(&self, account_id: &str, peer_id: &str, now: i64) -> Result<()>;
    /// Delete both sides except blocked rows.
    async fn contact_revoke(&self, account_id: &str, peer_id: &str, now: i64) -> Result<()>;
    /// Block here and delete the peer's row atomically.
    async fn contact_block(&self, account_id: &str, peer_id: &str, now: i64) -> Result<()>;
    /// Replace this active contact's permissions, validating bounds.
    async fn contact_update(
        &self,
        account_id: &str,
        peer_id: &str,
        config: ContactConfig,
        now: i64,
    ) -> Result<()>;
    /// All retained cross-account inbox rows, ordered by sequence.
    async fn xinbox(&self, account_id: &str) -> Result<Vec<XInbox>>;
    /// Insert message, delivery and inbox metadata atomically, or return its duplicate.
    async fn xinsert(
        &self,
        account_id: &str,
        message: Message,
        inbox: XInbox,
    ) -> Result<(XInbox, bool)>;
    /// `xinbox` with an empty `message` in each row, as admission reads it.
    async fn xinbox_meta(&self, account_id: &str) -> Result<Vec<XInbox>>;
    /// Count each of these endpoints' unread, unexpired deliveries that are not cross-account; missing endpoints have none.
    async fn local_unread_counts(
        &self,
        account_id: &str,
        endpoints: &[String],
        now: i64,
    ) -> Result<std::collections::HashMap<String, i64>>;
    /// `xinsert` of one message for several endpoints, all in ONE transaction, in order, each with whether it is a duplicate. The
    /// message may be stored already from the same sender to the same address; any other message under its id is a conflict.
    async fn xinsert_many(
        &self,
        account_id: &str,
        message: Message,
        inboxes: Vec<XInbox>,
    ) -> Result<Vec<(XInbox, bool)>>;
    /// Advance each endpoint's cross-account cursor over the leading requested run.
    async fn xack(
        &self,
        account_id: &str,
        endpoints: &[String],
        seqs: &[i64],
        now: i64,
    ) -> Result<usize>;
    /// Apply local receipts and advance cross-account cursors in one transaction.
    async fn acknowledge(
        &self,
        account_id: &str,
        changes: HubWrite,
        endpoints: &[String],
        seqs: &[i64],
        now: i64,
    ) -> Result<usize>;
    /// Delete inbox messages from accounts that are no longer inbound contacts.
    async fn xprune(&self, account_id: &str) -> Result<u64>;
    // Host credentials.
    /// Insert a credential. Duplicate hash/id or live token name is Conflict.
    async fn create_credential(&self, credential: Credential) -> Result<()>;
    /// Resolve a digest at now; expired and revoked rows remain distinguishable.
    async fn credential_by_hash(&self, hash: &str, now: i64) -> Result<CredentialLookup>;
    /// Resolve an id at now, with the same semantics as digest lookup.
    async fn credential_by_id(&self, id: &str, now: i64) -> Result<CredentialLookup>;
    /// Set last_used_at to now only when it advances; missing id is NotFound.
    async fn touch_credential(&self, id: &str, now: i64) -> Result<()>;
    /// Machines still bound to a revoked credential, with their account id, at most 500.
    async fn revoked_bindings(&self) -> Result<Vec<(String, Machine)>>;
    /// Remove a binding only while `token` still holds it, creating its tombstone and
    /// dropping its wake registration and objectives deliveries atomically. False when it is
    /// gone or another credential holds it.
    async fn release_machine(
        &self,
        account_id: &str,
        name: &str,
        token: &str,
        tombstone: Tombstone,
    ) -> Result<bool>;
    /// Revoke once at now. Return false for missing or already revoked ids.
    /// The hub releases affected machines in a separate transaction.
    async fn revoke_credential(&self, id: &str, now: i64) -> Result<bool>;
    // Host device login.
    /// Delete expired or redeemed device codes; a denied code stays until it
    /// expires so its poll answers access_denied. Return the deleted count.
    async fn purge_device_codes(&self, now: i64) -> Result<u64>;
    /// Insert a pending code, pruning at created_at. Duplicate digest/user code
    /// is Conflict; 1000 unexpired pending codes globally is Capacity.
    async fn create_device_code(&self, code: DeviceCode) -> Result<()>;
    /// Read by normalized user code; this read does not change polling state.
    async fn device_code(&self, user_code: &str) -> Result<Option<DeviceCode>>;
    /// Atomically approve an unexpired pending code for an existing member.
    /// Missing code is NotFound; expired or decided code is Conflict.
    async fn approve_device(
        &self,
        user_code: &str,
        account_id: &str,
        member_id: &str,
        now: i64,
    ) -> Result<()>;
    /// Atomically deny an unexpired pending code with the same error semantics.
    async fn deny_device(&self, user_code: &str, now: i64) -> Result<()>;
    /// Atomically record a poll and return its state at now; interval is in ms.
    async fn poll_device(&self, hash: &str, now: i64, interval_ms: i64) -> Result<DevicePoll>;
    /// Atomically insert a matching device credential and consume an approved,
    /// unexpired code. Concurrent redemption has exactly one winner; all losers
    /// return Conflict. A missing hash is NotFound. Failure inserts nothing.
    async fn redeem_device(&self, hash: &str, credential: Credential, now: i64) -> Result<()>;
    // Hub machines and endpoints.
    /// Upsert a binding and remove its tombstone and idle_since state together.
    async fn put_machine(&self, account_id: &str, machine: Machine) -> Result<()>;
    /// List machines ordered by name.
    async fn machines(&self, account_id: &str) -> Result<Vec<Machine>>;
    /// Remove a binding and optionally create its tombstone atomically.
    /// A missing binding is NotFound. Endpoint/message purges are separate.
    async fn remove_machine(
        &self,
        account_id: &str,
        name: &str,
        tombstone: Option<Tombstone>,
    ) -> Result<()>;
    /// List machine tombstones ordered by name.
    async fn tombstones(&self, account_id: &str) -> Result<Vec<Tombstone>>;
    /// Delete a tombstone, returning false when absent.
    async fn remove_tombstone(&self, account_id: &str, name: &str) -> Result<bool>;
    /// Upsert one endpoint, enforcing unique machine/handle and token digest.
    async fn put_endpoint(&self, account_id: &str, endpoint: Endpoint) -> Result<()>;
    /// The original direct claim's member, if recorded, independent of the current binding.
    async fn claim_member(&self, account_id: &str, endpoint: &str) -> Result<Option<String>>;
    /// List endpoints, optionally for one machine, ordered by machine/handle/id.
    async fn endpoints(&self, account_id: &str, machine: Option<&str>) -> Result<Vec<Endpoint>>;
    /// The endpoints, optionally of one machine, whose fields text holds a numeric `waking_until` at any
    /// depth, a superset the caller narrows to the top-level field, ordered by
    /// machine/handle/id: what a wake that ends has to clear, read without the account's other rows.
    async fn endpoints_waking(
        &self,
        account_id: &str,
        machine: Option<&str>,
    ) -> Result<Vec<Endpoint>>;
    /// The endpoints of one machine under these handles, by the machine/handle index, ordered by
    /// handle; a handle no row holds is skipped.
    async fn endpoints_named(
        &self,
        account_id: &str,
        machine: &str,
        handles: &[String],
    ) -> Result<Vec<Endpoint>>;
    /// Delete an endpoint row only, returning false when absent. Reuse of the id clears objectives mail.
    async fn remove_endpoint(&self, account_id: &str, id: &str) -> Result<bool>;
    /// Apply every supplied change in one transaction, scoped to this account.
    /// Missing removals are no-ops. Invalid JSON or a conflict rolls back all
    /// changes. Machine removal clears its wake state and tombstone. Delivery
    /// updates retain identity and fail with NotFound when absent.
    /// [`HubWrite::idempotency_results`] settles matching idempotency and `judge_sent`
    /// records by message id. A result without a string `id` fails with `Conflict`.
    async fn hub_write(&self, account_id: &str, changes: HubWrite) -> Result<()>;
    // Hub messaging.
    /// Insert a message, all deliveries and optional idempotency row in ONE
    /// transaction. Any conflict rolls everything back. Return deliveries in
    /// input order with allocated sequences. All JSON is validated before commit.
    async fn store_message(
        &self,
        account_id: &str,
        message: Message,
        deliveries: Vec<NewDelivery>,
        idempotency: Option<Idempotency>,
    ) -> Result<Vec<Delivery>>;
    /// Store a message and apply admission effects in the same transaction.
    /// Delivery sequence values are inserted into the idempotency result's
    /// deliveries array, when present, before it is saved. All other guarantees
    /// of store_message and hub_write apply to the complete transaction.
    async fn route_message(
        &self,
        account_id: &str,
        message: Message,
        deliveries: Vec<NewDelivery>,
        idempotency: Option<Idempotency>,
        changes: HubWrite,
    ) -> Result<Vec<Delivery>>;
    /// Add deliveries of a stored message and apply `changes`, all in ONE transaction. Return the deliveries with their sequences.
    async fn add_deliveries(
        &self,
        account_id: &str,
        message_id: &str,
        deliveries: Vec<NewDelivery>,
        changes: HubWrite,
    ) -> Result<Vec<Delivery>>;
    /// `add_deliveries` for several stored messages, all in ONE transaction with `changes`.
    async fn add_deliveries_many(
        &self,
        account_id: &str,
        deliveries: Vec<(String, Vec<NewDelivery>)>,
        changes: HubWrite,
    ) -> Result<Vec<Delivery>>;
    /// Read a message by account/id.
    async fn message(&self, account_id: &str, id: &str) -> Result<Option<Message>>;
    /// Count messages created at or after since, excluding the relay's stable
    /// system sender id. Expired messages count until retention removes them.
    async fn sent_count(&self, account_id: &str, since: i64) -> Result<i64>;
    /// List at most limit messages created at or after since, optionally in one
    /// thread, ordered by created_at/id. Limit is clamped to 1..=2001.
    async fn messages(
        &self,
        account_id: &str,
        thread: Option<&str>,
        since: i64,
        limit: usize,
    ) -> Result<Vec<Message>>;
    /// Whether this machine has an unexpired unacknowledged delivery or an
    /// unexpired outgoing request with no reply. Missing machines return false.
    async fn machine_busy(&self, account_id: &str, machine: &str, now: i64) -> Result<bool>;
    /// List a machine's unacknowledged, unexpired mirrored deliveries after the
    /// cursor, ordered by sequence. Limit is clamped to 1..=200. Now is supplied
    /// by the caller. Direct-client rows and other accounts are excluded.
    async fn pending_machine(
        &self,
        account_id: &str,
        machine: &str,
        after: i64,
        now: i64,
        limit: usize,
    ) -> Result<Vec<Delivery>>;
    /// Pending deliveries with an independent cross-account replay cursor.
    async fn pending_machine_x(
        &self,
        account_id: &str,
        machine: &str,
        after: i64,
        xafter: i64,
        now: i64,
        limit: usize,
    ) -> Result<Vec<Delivery>>;
    /// Whether the endpoint sent or received any message in this thread.
    async fn thread_member(&self, account_id: &str, thread: &str, endpoint: &str) -> Result<bool>;
    /// Find at most two member messages whose id equals reference or ends in it.
    /// Suffixes shorter than four characters match nothing. Exact matches take
    /// precedence. Results are ordered newest first by created_at/id.
    async fn member_messages(
        &self,
        account_id: &str,
        endpoint: &str,
        reference: &str,
    ) -> Result<Vec<Message>>;
    /// Messages this endpoint sent: for `last` its newest one, else the one whose
    /// id equals reference, else at most six whose id ends in it (four or more
    /// characters), newest first by created_at/id.
    async fn sent_messages(
        &self,
        account_id: &str,
        endpoint: &str,
        reference: &str,
    ) -> Result<Vec<Message>>;
    /// Unexpired deliveries to this endpoint that a message reference can name,
    /// newest first, at most 50: every one for `last`, else those whose message id
    /// equals reference or ends in it (four or more characters) or whose seq it is.
    async fn reference_deliveries(
        &self,
        account_id: &str,
        endpoint: &str,
        reference: &str,
        now: i64,
    ) -> Result<Vec<Delivery>>;
    /// List all deliveries of one account's message, ordered by sequence,
    /// including acknowledged, rejected and expired rows. Missing is empty.
    async fn message_deliveries(&self, account_id: &str, message: &str) -> Result<Vec<Delivery>>;
    /// List deliveries for an endpoint with seq > after, in ascending sequence.
    /// Include acknowledged/rejected/expired rows; the caller filters at its now.
    async fn deliveries(
        &self,
        account_id: &str,
        endpoint: &str,
        after: i64,
    ) -> Result<Vec<Delivery>>;
    /// List open, unexpired deliveries after the cursor, ordered by sequence.
    /// Limit is clamped to 1..=200.
    async fn open_deliveries(
        &self,
        account_id: &str,
        endpoint: &str,
        after: i64,
        now: i64,
        limit: usize,
    ) -> Result<Vec<Delivery>>;
    /// Count open, unexpired deliveries for one endpoint.
    async fn open_delivery_count(&self, account_id: &str, endpoint: &str, now: i64) -> Result<i64>;
    /// Count open, unexpired deliveries for each of these endpoints, as `open_delivery_count` does; missing endpoints have none.
    async fn open_delivery_counts(
        &self,
        account_id: &str,
        endpoints: &[String],
        now: i64,
    ) -> Result<std::collections::HashMap<String, i64>>;
    /// First unexpired reply delivery to this request's sender from an addressed
    /// recipient. Include acknowledged replies; requests without deliveries
    /// accept any sender. Missing or foreign requests return None.
    async fn reply_delivery(
        &self,
        account_id: &str,
        endpoint: &str,
        request: &str,
        now: i64,
    ) -> Result<Option<Delivery>>;
    /// Replace a delivery's ack/reject/state fields atomically, retaining identity.
    async fn update_delivery(&self, account_id: &str, delivery: Delivery) -> Result<()>;
    /// Read an idempotency result by account, sender and client id.
    async fn idempotency(
        &self,
        account_id: &str,
        from_ep: &str,
        client_id: &str,
    ) -> Result<Option<Idempotency>>;
    /// Delete every message of a thread and their deliveries together, as a purged side chat's are. Return the deleted message
    /// count.
    async fn delete_thread(&self, account_id: &str, thread: &str) -> Result<u64>;
    /// Delete messages expired at now, their deliveries, and idempotency rows
    /// created before idempotency_before together. Return deleted message count.
    async fn purge_messages(
        &self,
        account_id: &str,
        now: i64,
        idempotency_before: i64,
    ) -> Result<u64>;
    // Hub limits.
    /// UTF-8 bytes of all retained local message bodies plus the stored
    /// cross-account inbox messages, including acknowledged and expired ones
    /// until retention removes them. Missing accounts hold zero.
    async fn stored_bytes(&self, account_id: &str) -> Result<u64>;

    // Hub key/value state and event logs.
    /// Read a JSON state value by key.
    async fn state(&self, account_id: &str, key: &str) -> Result<Option<String>>;
    /// The state values held under any of these keys.
    async fn states(
        &self,
        account_id: &str,
        keys: &[String],
    ) -> Result<std::collections::HashMap<String, String>>;
    /// Upsert a JSON state value, or remove it for None (missing is a no-op).
    async fn put_state(&self, account_id: &str, key: &str, value: Option<&str>) -> Result<()>;
    /// Append a local or routed pair event. Duplicate events are allowed.
    async fn append_pair(&self, account_id: &str, event: PairEvent, local: bool) -> Result<()>;
    /// List pair events at or after since, ordered by at/from/to. None selects
    /// all senders or recipients. `local` selects local_events or pair_events.
    async fn pairs(
        &self,
        account_id: &str,
        from: Option<&str>,
        to: Option<&str>,
        since: i64,
        local: bool,
    ) -> Result<Vec<PairEvent>>;
    /// Routed deliveries to non-humans in the last minute and hour, by the sender's
    /// machine and tree at send time. Older events use current membership, excluding
    /// retired recipients when the caller's endpoint list omits that handle prefix.
    async fn tree_counts(
        &self,
        account_id: &str,
        machine: &str,
        root: &str,
        now: i64,
        retired_prefix: Option<&str>,
    ) -> Result<(usize, usize)>;
    /// Append activity/audit, ignoring input id and returning a monotonic id.
    async fn append_event(&self, account_id: &str, log: EventLog, event: Event) -> Result<i64>;
    /// Whether the account turned its relay judge on; off when never set.
    async fn judge_enabled(&self, account_id: &str) -> Result<bool>;
    /// Turn the account's relay judge on or off. Kept across hub purges.
    async fn set_judge_enabled(&self, account_id: &str, enabled: bool, now: i64) -> Result<()>;
    /// Record that a credential connected to the account's hub. Kept across hub purges.
    async fn mark_hub_credential(
        &self,
        account_id: &str,
        credential_id: &str,
        now: i64,
    ) -> Result<()>;
    /// Whether a credential ever connected to the account's hub.
    async fn hub_credential(&self, account_id: &str, credential_id: &str) -> Result<bool>;
    /// Whether route_message saves HubWrite::judge_fingerprint and its result atomically
    /// for judge_sent. By default the relay refuses new keyed sends that need judging.
    fn atomic_judge_fingerprint(&self) -> bool {
        false
    }
    /// Whether route_message and hub_write commit HubWrite::release with the retry result
    /// and any deliveries. By default the relay refuses releases before delivery.
    fn atomic_hold_release(&self) -> bool {
        false
    }
    /// Override only if hub_write and route_message check require_objective_recipient
    /// and honor a refused HoldRelease atomically. Otherwise withhold objectives releases.
    async fn objective_recipient(
        &self,
        _account_id: &str,
        _endpoint: &str,
    ) -> Result<ObjectiveRecipient> {
        Err(StoreError::Backend("objectives release unavailable".into()))
    }
    /// Insert a hold; a repeated id is a conflict.
    async fn put_hold(&self, account_id: &str, hold: Hold) -> Result<()>;
    async fn hold(&self, account_id: &str, id: &str) -> Result<Option<Hold>>;
    /// Holds newest first, optionally in one state.
    async fn holds(&self, account_id: &str, state: Option<&str>, limit: i64) -> Result<Vec<Hold>>;
    /// The sender's newest `held` or `releasing` hold under a client id. For equal
    /// `created_at` timestamps, return the hold with the highest `id`.
    async fn waiting_hold(
        &self,
        account_id: &str,
        from_ep: &str,
        client_id: &str,
    ) -> Result<Option<Hold>>;
    /// Return true when overriding `waiting_hold_keys` to list all open keys for a sender.
    /// The relay then relies on `due_holds` alone to find expired releases.
    fn lists_waiting_hold_keys(&self) -> bool {
        false
    }
    /// All raw held or releasing keys for the sender, newest first. Override
    /// `lists_waiting_hold_keys` alongside this method. The default fails while any
    /// hold is open in the account because a partial list could miss a retry.
    async fn waiting_hold_keys(&self, account_id: &str, _from_ep: &str) -> Result<Vec<String>> {
        for state in ["held", "releasing"] {
            if !self.holds(account_id, Some(state), 1).await?.is_empty() {
                return Err(StoreError::Backend(OPEN_HOLD_KEYS_UNAVAILABLE.into()));
            }
        }
        Ok(Vec::new())
    }
    /// Return `held` and `releasing` holds with `expires_at <= now`, plus `held` holds
    /// with a review request, oldest first. The relay leaves unconfirmed releases in
    /// `releasing` across restarts until they expire.
    async fn due_holds(&self, account_id: &str, now: i64) -> Result<Vec<Hold>>;
    /// Replace a hold's mutable fields while it is in state `expect`; false when it is not.
    async fn update_hold(&self, account_id: &str, hold: Hold, expect: &str) -> Result<bool>;
    /// Only accounts with work for [`RelayStore::due_holds`] at `now`. A `releasing`
    /// hold qualifies only once it expires, even if it has a review request.
    async fn hold_accounts(&self, now: i64) -> Result<Vec<Account>>;
    /// Drop resolved holds at or before one boundary and judged-send records at or before another.
    async fn purge_holds(
        &self,
        account_id: &str,
        resolved_before: i64,
        sent_before: i64,
    ) -> Result<()>;
    /// A judged send's fingerprint and result under its client id, recorded after `since`.
    async fn judge_sent(
        &self,
        account_id: &str,
        from_ep: &str,
        client_id: &str,
        since: i64,
    ) -> Result<Option<(String, String)>>;
    /// Record or replace a judged send's fingerprint and result.
    async fn put_judge_sent(
        &self,
        account_id: &str,
        from_ep: &str,
        client_id: &str,
        fingerprint: &str,
        result: &str,
        now: i64,
    ) -> Result<()>;
    /// List activity/audit after id, ascending by id.
    async fn events(&self, account_id: &str, log: EventLog, after: i64) -> Result<Vec<Event>>;
    /// Delete pair events and activity/audit older than before atomically.
    /// Caller enforces retention policy; the backend never reads wall time.
    async fn purge_events(&self, account_id: &str, before: i64) -> Result<()>;
    // Topics.
    /// Every topic of the account, by name.
    async fn topics(&self, account_id: &str) -> Result<Vec<TopicRecord>>;
    /// The topic of that name.
    async fn topic(&self, account_id: &str, name: &str) -> Result<Option<TopicRecord>>;
    /// A topic's members: endpoint and whether it may publish.
    async fn topic_members(&self, account_id: &str, topic: &str) -> Result<Vec<(String, bool)>>;
    /// A topic's subscriptions, oldest first.
    async fn topic_subs(&self, account_id: &str, topic: &str) -> Result<Vec<TopicSub>>;
    /// A topic's contact subscriptions, oldest first.
    async fn topic_xsubs(&self, account_id: &str, topic: &str) -> Result<Vec<TopicXSub>>;
    /// A topic's retained message references, oldest first: sequence and message id.
    async fn topic_retained(&self, account_id: &str, topic: &str) -> Result<Vec<(i64, String)>>;
}

#[cfg(any(test, feature = "testsuite"))]
pub mod testsuite;
