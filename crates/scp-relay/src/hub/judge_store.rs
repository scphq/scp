use scp_relay_store::*;
use std::collections::HashMap;

pub(super) struct LegacyStore(pub(super) SqliteStore);

macro_rules! delegate {
    ($($method:ident($($arg:ident: $ty:ty),*) -> $out:ty;)*) => {
        #[async_trait::async_trait]
        impl RelayStore for LegacyStore {
            fn grant_store(&self) -> Option<&dyn GrantStore> {
                self.0.grant_store()
            }

            async fn due_holds(&self, a: &str, now: i64) -> Result<Vec<Hold>> {
                let mut due = self.0.due_holds(a, now).await?;
                due.retain(|hold| hold.state == "held");
                Ok(due)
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
    member(a: &str, name: &str) -> Option<Member>;
    members(a: &str) -> Vec<Member>;
    credential_counts(a: &str, now: i64) -> (u64, u64);
    contact(a: &str, peer: &str) -> Option<Contact>;
    contacts(a: &str) -> Vec<Contact>;
    contact_invite(a: &str, peer: &str, now: i64) -> ();
    contact_accept(a: &str, peer: &str, now: i64) -> ();
    contact_decline(a: &str, peer: &str, now: i64) -> ();
    contact_revoke(a: &str, peer: &str, now: i64) -> ();
    contact_block(a: &str, peer: &str, now: i64) -> ();
    contact_update(a: &str, peer: &str, config: ContactConfig, now: i64) -> ();
    xinbox(a: &str) -> Vec<XInbox>;
    xinsert(a: &str, message: Message, inbox: XInbox) -> (XInbox, bool);
    xinbox_meta(a: &str) -> Vec<XInbox>;
    local_unread_counts(a: &str, endpoints: &[String], now: i64) -> HashMap<String, i64>;
    xinsert_many(a: &str, message: Message, inboxes: Vec<XInbox>) -> Vec<(XInbox, bool)>;
    xack(a: &str, endpoints: &[String], seqs: &[i64], now: i64) -> usize;
    acknowledge(a: &str, changes: HubWrite, endpoints: &[String], seqs: &[i64], now: i64) -> usize;
    xprune(a: &str) -> u64;
    create_credential(credential: Credential) -> ();
    credential_by_hash(hash: &str, now: i64) -> CredentialLookup;
    credential_by_id(id: &str, now: i64) -> CredentialLookup;
    touch_credential(id: &str, now: i64) -> ();
    revoked_bindings() -> Vec<(String, Machine)>;
    release_machine(a: &str, name: &str, token: &str, tombstone: Tombstone) -> bool;
    revoke_credential(id: &str, now: i64) -> bool;
    purge_device_codes(now: i64) -> u64;
    create_device_code(code: DeviceCode) -> ();
    device_code(user_code: &str) -> Option<DeviceCode>;
    approve_device(user_code: &str, a: &str, member_id: &str, now: i64) -> ();
    deny_device(user_code: &str, now: i64) -> ();
    poll_device(hash: &str, now: i64, interval_ms: i64) -> DevicePoll;
    redeem_device(hash: &str, credential: Credential, now: i64) -> ();
    put_machine(a: &str, machine: Machine) -> ();
    machines(a: &str) -> Vec<Machine>;
    remove_machine(a: &str, name: &str, tombstone: Option<Tombstone>) -> ();
    tombstones(a: &str) -> Vec<Tombstone>;
    remove_tombstone(a: &str, name: &str) -> bool;
    put_endpoint(a: &str, endpoint: Endpoint) -> ();
    claim_member(a: &str, endpoint: &str) -> Option<String>;
    endpoints(a: &str, machine: Option<&str>) -> Vec<Endpoint>;
    endpoints_waking(a: &str, machine: Option<&str>) -> Vec<Endpoint>;
    endpoints_named(a: &str, machine: &str, handles: &[String]) -> Vec<Endpoint>;
    remove_endpoint(a: &str, id: &str) -> bool;
    hub_write(a: &str, changes: HubWrite) -> ();
    store_message(
        a: &str,
        message: Message,
        deliveries: Vec<NewDelivery>,
        idempotency: Option<Idempotency>
    ) -> Vec<Delivery>;
    route_message(
        a: &str,
        message: Message,
        deliveries: Vec<NewDelivery>,
        idempotency: Option<Idempotency>,
        changes: HubWrite
    ) -> Vec<Delivery>;
    add_deliveries(
        a: &str,
        message_id: &str,
        deliveries: Vec<NewDelivery>,
        changes: HubWrite
    ) -> Vec<Delivery>;
    add_deliveries_many(
        a: &str,
        deliveries: Vec<(String, Vec<NewDelivery>)>,
        changes: HubWrite
    ) -> Vec<Delivery>;
    message(a: &str, id: &str) -> Option<Message>;
    sent_count(a: &str, since: i64) -> i64;
    messages(a: &str, thread: Option<&str>, since: i64, limit: usize) -> Vec<Message>;
    machine_busy(a: &str, machine: &str, now: i64) -> bool;
    pending_machine(a: &str, machine: &str, after: i64, now: i64, limit: usize) -> Vec<Delivery>;
    pending_machine_x(
        a: &str,
        machine: &str,
        after: i64,
        xafter: i64,
        now: i64,
        limit: usize
    ) -> Vec<Delivery>;
    thread_member(a: &str, thread: &str, endpoint: &str) -> bool;
    member_messages(a: &str, endpoint: &str, reference: &str) -> Vec<Message>;
    sent_messages(a: &str, endpoint: &str, reference: &str) -> Vec<Message>;
    reference_deliveries(a: &str, endpoint: &str, reference: &str, now: i64) -> Vec<Delivery>;
    message_deliveries(a: &str, message: &str) -> Vec<Delivery>;
    deliveries(a: &str, endpoint: &str, after: i64) -> Vec<Delivery>;
    open_deliveries(a: &str, endpoint: &str, after: i64, now: i64, limit: usize) -> Vec<Delivery>;
    open_delivery_count(a: &str, endpoint: &str, now: i64) -> i64;
    open_delivery_counts(a: &str, endpoints: &[String], now: i64) -> HashMap<String, i64>;
    reply_delivery(a: &str, endpoint: &str, request: &str, now: i64) -> Option<Delivery>;
    update_delivery(a: &str, delivery: Delivery) -> ();
    idempotency(a: &str, from: &str, client_id: &str) -> Option<Idempotency>;
    delete_thread(a: &str, thread: &str) -> u64;
    purge_messages(a: &str, now: i64, idempotency_before: i64) -> u64;
    stored_bytes(a: &str) -> u64;
    state(a: &str, key: &str) -> Option<String>;
    states(a: &str, keys: &[String]) -> HashMap<String, String>;
    put_state(a: &str, key: &str, value: Option<&str>) -> ();
    append_pair(a: &str, event: PairEvent, local: bool) -> ();
    pairs(a: &str, from: Option<&str>, to: Option<&str>, since: i64, local: bool) -> Vec<PairEvent>;
    tree_counts(
        a: &str,
        machine: &str,
        root: &str,
        now: i64,
        retired_prefix: Option<&str>
    ) -> (usize, usize);
    append_event(a: &str, log: EventLog, event: Event) -> i64;
    judge_enabled(a: &str) -> bool;
    set_judge_enabled(a: &str, enabled: bool, now: i64) -> ();
    mark_hub_credential(a: &str, credential_id: &str, now: i64) -> ();
    hub_credential(a: &str, credential_id: &str) -> bool;
    put_hold(a: &str, hold: Hold) -> ();
    hold(a: &str, id: &str) -> Option<Hold>;
    holds(a: &str, state: Option<&str>, limit: i64) -> Vec<Hold>;
    waiting_hold(a: &str, from: &str, client_id: &str) -> Option<Hold>;
    update_hold(a: &str, hold: Hold, expect: &str) -> bool;
    hold_accounts(now: i64) -> Vec<Account>;
    purge_holds(a: &str, resolved_before: i64, sent_before: i64) -> ();
    judge_sent(a: &str, from: &str, client_id: &str, since: i64) -> Option<(String, String)>;
    put_judge_sent(
        a: &str,
        from: &str,
        client_id: &str,
        fingerprint: &str,
        result: &str,
        now: i64
    ) -> ();
    events(a: &str, log: EventLog, after: i64) -> Vec<Event>;
    purge_events(a: &str, before: i64) -> ();
    topics(a: &str) -> Vec<TopicRecord>;
    topic(a: &str, name: &str) -> Option<TopicRecord>;
    topic_members(a: &str, topic: &str) -> Vec<(String, bool)>;
    topic_subs(a: &str, topic: &str) -> Vec<TopicSub>;
    topic_xsubs(a: &str, topic: &str) -> Vec<TopicXSub>;
    topic_retained(a: &str, topic: &str) -> Vec<(i64, String)>;
}
