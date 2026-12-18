//! What an engine needs from the broker or hub around it.
use crate::types::{ObjCaller, ObjEvent, ObjEventType, ObjPrincipalView};
use async_trait::async_trait;
use scp_core::protocol::RelayError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjRef {
    pub space: String,
    pub item: String,
    pub seq: i64,
    #[serde(rename = "type")]
    pub kind: ObjEventType,
}

/// A loud event's inbox message to agents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjDelivery {
    pub actor: String,
    pub to: Vec<String>,
    pub text: String,
    pub via: String,
    pub obj: ObjRef,
}

/// A message to an endpoint as `actor`: an ask, a wake or a chat turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjRequest {
    pub actor: String,
    pub to: String,
    /// `request` or `message`
    pub kind: String,
    pub text: String,
    pub thread: String,
    pub via: Option<String>,
    pub obj: Option<ObjRef>,
    pub strict: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjChatLaunch {
    pub chat: String,
    pub source: String,
    pub endpoint: String,
    pub mode: String,
    pub seed: String,
    pub item: String,
    pub at_seq: i64,
    /// the one-time launch credential the launcher presents with `obj_chat_state`; never stored, only its hash
    pub token: String,
    pub harness: Option<String>,
    pub session: Option<String>,
    pub transcript: Option<String>,
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjChatStop {
    pub chat: String,
    pub endpoint: String,
    pub machine: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjChatMessageOut {
    pub chat: String,
    pub owner: String,
    pub space: String,
    pub message: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjEmitted {
    pub space: String,
    pub seq: i64,
    pub event: ObjEvent,
    /// the item's id
    pub item: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjEndpointStatus {
    pub state: String,
    pub note: String,
}

/// What the host knows of an endpoint for wakes and side chats.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjEndpointState {
    /// `online`, `idle`, `offline` or `hibernated`
    pub presence: String,
    pub status: Option<ObjEndpointStatus>,
    pub status_at: Option<String>,
    pub revivable: bool,
    pub wake: Option<String>,
    pub waking: bool,
    pub declined: Option<String>,
    pub retired: bool,
    /// offline past `LIMITS.handleBoundS` with no way to wake it
    pub stale: bool,
    pub title: Option<String>,
    pub machine: Option<String>,
    pub harness: Option<String>,
    pub session: Option<String>,
    pub transcript: Option<String>,
    pub cwd: Option<String>,
}

/// The agents a human counts as theirs.
#[derive(Clone, Debug, PartialEq)]
pub enum MyAgents {
    All,
    Some(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewPrincipal {
    pub view: ObjPrincipalView,
    pub steward: bool,
    pub retired: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewPlacement {
    pub depth: Option<u32>,
    pub parent_ep: Option<String>,
    pub parent_addr: Option<String>,
    pub complete: bool,
    /// Known endpoint ids through both parent forms, nearest first, even on an incomplete path.
    pub ancestors: Vec<String>,
}

/// Owned directory read barrier, acquired before the engine gate and held through SQL commit.
pub trait ReviewPin: Send + Sync {}

/// All lookups use the pinned directory. Unknown bindings are distinct from failed lookups.
/// Directory writers take the exclusive barrier and reconcile each change in their transaction.
#[async_trait]
pub trait ReviewHost: Send + Sync {
    async fn pin(&self) -> super::Res<Box<dyn ReviewPin>>;
    fn identity_revision(&self) -> super::Res<u64>;
    async fn controller(&self, principal: &str) -> super::Res<Option<String>>;
    /// Includes retained proof for contributor history only.
    async fn contribution_controller(&self, principal: &str) -> super::Res<Option<String>> {
        self.controller(principal).await
    }
    async fn resolve_home(&self, caller: &ObjCaller, input: &str) -> super::Res<Option<String>>;
    async fn principal_facts(&self, id: &str) -> super::Res<Option<ReviewPrincipal>>;
    async fn placement(&self, endpoint: &str) -> super::Res<ReviewPlacement>;
    async fn authority(&self, a: &str, b: &str) -> super::Res<bool>;
    /// None requires a full pass over outstanding rounds.
    async fn descendants(&self, changed: &[String]) -> super::Res<Option<Vec<String>>>;
    /// One scope per retiring controller, in order. Include the controller itself even when
    /// an earlier scope covered its subtree. None calls for a full pass.
    async fn controller_scopes(&self, ids: &[String]) -> super::Res<Vec<Option<Vec<String>>>> {
        let mut scopes = Vec::with_capacity(ids.len());
        for id in ids {
            let root = std::slice::from_ref(id);
            scopes.push(super::Objectives::affected_identities(self, root).await?);
        }
        Ok(scopes)
    }
    async fn human_count(&self) -> super::Res<usize>;
    /// True for enlisted work, false for a checked refusal. An error aborts the transaction.
    async fn deliver_status(&self, one_recipient: ObjDelivery) -> super::Res<bool>;
    async fn request_wake(&self, request: ObjRequest) -> super::Res<bool>;
}

/// What an engine needs from the broker or hub around it. Calls made while the engine holds a transaction run on the engine's
/// task, so a host whose store routes by task (like the broker's) reads within that transaction.
///
/// Lookups must not reenter the engine. With concurrent reads they can overlap other lookups and writes, so keep
/// caller state isolated. `request` and `deliver` run inside the call's transaction. The host enlists them in its
/// transaction or outbox so a rollback sends nothing. `emit`, `start_chat`, `end_chat`, `chat_message` and `purge_thread`
/// run after commit with the engine gate released and may call the engine again.
#[async_trait]
pub trait ObjHost: Send + Sync {
    fn review_host(&self) -> Option<&dyn ReviewHost> {
        None
    }
    fn serve_reviews(&self) -> bool {
        false
    }
    fn sqlite_review_guards(&self) -> bool {
        false
    }
    #[doc(hidden)]
    fn test_only_unguarded_postgres_reviews(&self) -> bool {
        false
    }
    /// `local` on a broker, the org handle on a hub
    fn home(&self) -> String;
    /// whether an address's first segment names this home
    fn is_home(&self, segment: &str) -> bool;
    fn now(&self) -> i64;
    fn hash(&self, value: &str) -> String;
    /// a principal by id, `None` when unknown
    async fn principal(&self, id: &str) -> Option<ObjPrincipalView>;
    /// a principal from an id, an address or `member:<name>`; `me` is resolved before
    async fn resolve(&self, input: &str) -> Option<String>;
    /// spawn ancestors of an agent endpoint, nearest first
    async fn ancestors(&self, endpoint: &str) -> Vec<String>;
    /// whether agent `a` has authority over endpoint `b` (SPEC 10.6)
    async fn authority(&self, a: &str, b: &str) -> bool;
    /// whether a principal is a steward of the home
    async fn steward(&self, principal: &str) -> bool;
    /// the agents a human counts as theirs (`my_agents`)
    async fn my_agents(&self, caller: &ObjCaller) -> MyAgents;
    /// a credential found in text
    fn secret(&self, text: &str) -> Option<String>;
    /// a loud event's inbox message to agents, enlisted in the change's transaction; the host applies its per-recipient
    /// checks and skips a refused recipient. An `Err` means the host could not enlist it: the change fails, never committing
    /// without its message.
    async fn deliver(&self, delivery: ObjDelivery) -> Result<(), RelayError>;
    /// what the host knows of an endpoint for wakes and side chats
    async fn endpoint(&self, id: &str) -> Option<ObjEndpointState>;
    /// a message to an endpoint; `strict` refuses as a send does, otherwise a refused recipient fails too and the engine skips it.
    /// Answers the message id.
    async fn request(&self, request: ObjRequest) -> Result<String, RelayError>;
    /// text with credentials redacted
    fn redact(&self, text: &str) -> String;
    /// starts a side chat's launcher on the source endpoint's machine, after the start commits
    async fn start_chat(&self, chat: ObjChatLaunch) -> Result<(), RelayError>;
    /// a side chat message, streamed to the chat's owner and the space's admins only
    async fn chat_message(&self, message: ObjChatMessageOut) -> Result<(), RelayError>;
    /// deletes the ordinary messages of a thread, and their deliveries
    async fn purge_thread(&self, thread: &str) -> Result<(), RelayError>;
    /// stops an ended side chat's launcher
    async fn end_chat(&self, chat: ObjChatStop) -> Result<(), RelayError>;
    /// an event, for live watchers once its change commits. These publication callbacks acknowledge with `Ok`: an `Err`
    /// leaves the callback at the head of the engine's queue, so a later drain makes it again and nothing after it goes first.
    async fn emit(&self, event: ObjEmitted) -> Result<(), RelayError>;
}
