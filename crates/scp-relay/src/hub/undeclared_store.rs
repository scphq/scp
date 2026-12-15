//! SQLite wrapper using the default objectives mail contract.
use scp_relay_store::*;
use std::{collections::HashMap, sync::Arc};

pub(super) struct UndeclaredStore(pub(super) Arc<dyn RelayStore>);

macro_rules! delegate {
    ($($method:ident($($arg:ident: $ty:ty),*) -> $out:ty;)*) => {
        #[async_trait::async_trait]
        impl RelayStore for UndeclaredStore {
            fn grant_store(&self) -> Option<&dyn GrantStore> {
                self.0.grant_store()
            }

            $(
                async fn $method(&self, $($arg: $ty),*) -> Result<$out> {
                    self.0.$method($($arg),*).await
                }
            )*
        }
    };
}

delegate! {
    create_account(account: Account) -> Account;
    account(handle: &str) -> Option<Account>;
    accounts() -> Vec<Account>;
    wake_accounts() -> Vec<Account>;
    hub_accounts() -> Vec<Account>;
    create_member(member: Member) -> ();
    ensure_member(member: Member, automatic_role: bool) -> Member;
    member(account_id: &str, name: &str) -> Option<Member>;
    members(account_id: &str) -> Vec<Member>;
    credential_counts(account_id: &str, now: i64) -> (u64, u64);
    contact(account_id: &str, peer_id: &str) -> Option<Contact>;
    contacts(account_id: &str) -> Vec<Contact>;
    contact_invite(account_id: &str, peer_id: &str, now: i64) -> ();
    contact_accept(account_id: &str, peer_id: &str, now: i64) -> ();
    contact_decline(account_id: &str, peer_id: &str, now: i64) -> ();
    contact_revoke(account_id: &str, peer_id: &str, now: i64) -> ();
    contact_block(account_id: &str, peer_id: &str, now: i64) -> ();
    contact_update(account_id: &str, peer_id: &str, config: ContactConfig, now: i64) -> ();
    xinbox(account_id: &str) -> Vec<XInbox>;
    xinsert(account_id: &str, message: Message, inbox: XInbox) -> (XInbox, bool);
    xinbox_meta(account_id: &str) -> Vec<XInbox>;
    local_unread_counts(account_id: &str, endpoints: &[String], now: i64) -> HashMap<String, i64>;
    xinsert_many(account_id: &str, message: Message, inboxes: Vec<XInbox>) -> Vec<(XInbox, bool)>;
    xack(account_id: &str, endpoints: &[String], seqs: &[i64], now: i64) -> usize;
    acknowledge(account_id: &str, changes: HubWrite, endpoints: &[String], seqs: &[i64], now: i64) -> usize;
    xprune(account_id: &str) -> u64;
    create_credential(credential: Credential) -> ();
    credential_by_hash(hash: &str, now: i64) -> CredentialLookup;
    credential_by_id(id: &str, now: i64) -> CredentialLookup;
    touch_credential(id: &str, now: i64) -> ();
    revoked_bindings() -> Vec<(String, Machine)>;
    release_machine(account_id: &str, name: &str, token: &str, tombstone: Tombstone) -> bool;
    revoke_credential(id: &str, now: i64) -> bool;
    purge_device_codes(now: i64) -> u64;
    create_device_code(code: DeviceCode) -> ();
    device_code(user_code: &str) -> Option<DeviceCode>;
    approve_device(user_code: &str, account_id: &str, member_id: &str, now: i64) -> ();
    deny_device(user_code: &str, now: i64) -> ();
    poll_device(hash: &str, now: i64, interval_ms: i64) -> DevicePoll;
    redeem_device(hash: &str, credential: Credential, now: i64) -> ();
    put_machine(account_id: &str, machine: Machine) -> ();
    machines(account_id: &str) -> Vec<Machine>;
    remove_machine(account_id: &str, name: &str, tombstone: Option<Tombstone>) -> ();
    tombstones(account_id: &str) -> Vec<Tombstone>;
    remove_tombstone(account_id: &str, name: &str) -> bool;
    put_endpoint(account_id: &str, endpoint: Endpoint) -> ();
    claim_member(account_id: &str, endpoint: &str) -> Option<String>;
    endpoints(account_id: &str, machine: Option<&str>) -> Vec<Endpoint>;
    endpoints_waking(account_id: &str, machine: Option<&str>) -> Vec<Endpoint>;
    endpoints_named(account_id: &str, machine: &str, handles: &[String]) -> Vec<Endpoint>;
    remove_endpoint(account_id: &str, id: &str) -> bool;
    hub_write(account_id: &str, changes: HubWrite) -> ();
    store_message(account_id: &str, message: Message, deliveries: Vec<NewDelivery>, idempotency: Option<Idempotency>) -> Vec<Delivery>;
    route_message(account_id: &str, message: Message, deliveries: Vec<NewDelivery>, idempotency: Option<Idempotency>, changes: HubWrite) -> Vec<Delivery>;
    add_deliveries(account_id: &str, message_id: &str, deliveries: Vec<NewDelivery>, changes: HubWrite) -> Vec<Delivery>;
    add_deliveries_many(account_id: &str, deliveries: Vec<(String, Vec<NewDelivery>)>, changes: HubWrite) -> Vec<Delivery>;
    message(account_id: &str, id: &str) -> Option<Message>;
    sent_count(account_id: &str, since: i64) -> i64;
    messages(account_id: &str, thread: Option<&str>, since: i64, limit: usize) -> Vec<Message>;
    machine_busy(account_id: &str, machine: &str, now: i64) -> bool;
    pending_machine(account_id: &str, machine: &str, after: i64, now: i64, limit: usize) -> Vec<Delivery>;
    pending_machine_x(account_id: &str, machine: &str, after: i64, xafter: i64, now: i64, limit: usize) -> Vec<Delivery>;
    thread_member(account_id: &str, thread: &str, endpoint: &str) -> bool;
    member_messages(account_id: &str, endpoint: &str, reference: &str) -> Vec<Message>;
    sent_messages(account_id: &str, endpoint: &str, reference: &str) -> Vec<Message>;
    reference_deliveries(account_id: &str, endpoint: &str, reference: &str, now: i64) -> Vec<Delivery>;
    message_deliveries(account_id: &str, message: &str) -> Vec<Delivery>;
    deliveries(account_id: &str, endpoint: &str, after: i64) -> Vec<Delivery>;
    open_deliveries(account_id: &str, endpoint: &str, after: i64, now: i64, limit: usize) -> Vec<Delivery>;
    open_delivery_count(account_id: &str, endpoint: &str, now: i64) -> i64;
    open_delivery_counts(account_id: &str, endpoints: &[String], now: i64) -> HashMap<String, i64>;
    reply_delivery(account_id: &str, endpoint: &str, request: &str, now: i64) -> Option<Delivery>;
    update_delivery(account_id: &str, delivery: Delivery) -> ();
    idempotency(account_id: &str, from_ep: &str, client_id: &str) -> Option<Idempotency>;
    delete_thread(account_id: &str, thread: &str) -> u64;
    purge_messages(account_id: &str, now: i64, idempotency_before: i64) -> u64;
    stored_bytes(account_id: &str) -> u64;
    state(account_id: &str, key: &str) -> Option<String>;
    states(account_id: &str, keys: &[String]) -> HashMap<String, String>;
    put_state(account_id: &str, key: &str, value: Option<&str>) -> ();
    append_pair(account_id: &str, event: PairEvent, local: bool) -> ();
    pairs(account_id: &str, from: Option<&str>, to: Option<&str>, since: i64, local: bool) -> Vec<PairEvent>;
    tree_counts(account_id: &str, machine: &str, root: &str, now: i64, retired_prefix: Option<&str>) -> (usize, usize);
    append_event(account_id: &str, log: EventLog, event: Event) -> i64;
    judge_enabled(account_id: &str) -> bool;
    set_judge_enabled(account_id: &str, enabled: bool, now: i64) -> ();
    mark_hub_credential(account_id: &str, credential_id: &str, now: i64) -> ();
    hub_credential(account_id: &str, credential_id: &str) -> bool;
    put_hold(account_id: &str, hold: Hold) -> ();
    hold(account_id: &str, id: &str) -> Option<Hold>;
    holds(account_id: &str, state: Option<&str>, limit: i64) -> Vec<Hold>;
    waiting_hold(account_id: &str, from_ep: &str, client_id: &str) -> Option<Hold>;
    due_holds(account_id: &str, now: i64) -> Vec<Hold>;
    update_hold(account_id: &str, hold: Hold, expect: &str) -> bool;
    hold_accounts(now: i64) -> Vec<Account>;
    purge_holds(account_id: &str, resolved_before: i64, sent_before: i64) -> ();
    judge_sent(account_id: &str, from_ep: &str, client_id: &str, since: i64) -> Option<(String, String)>;
    put_judge_sent(account_id: &str, from_ep: &str, client_id: &str, fingerprint: &str, result: &str, now: i64) -> ();
    events(account_id: &str, log: EventLog, after: i64) -> Vec<Event>;
    purge_events(account_id: &str, before: i64) -> ();
    topics(account_id: &str) -> Vec<TopicRecord>;
    topic(account_id: &str, name: &str) -> Option<TopicRecord>;
    topic_members(account_id: &str, topic: &str) -> Vec<(String, bool)>;
    topic_subs(account_id: &str, topic: &str) -> Vec<TopicSub>;
    topic_xsubs(account_id: &str, topic: &str) -> Vec<TopicXSub>;
    topic_retained(account_id: &str, topic: &str) -> Vec<(i64, String)>;
}
