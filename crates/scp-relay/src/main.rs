use clap::{Parser, Subcommand, ValueEnum};
use scp_relay::auth::{AuthChain, Cidr, HeaderMapConfig, NativeAuth, TrustedHeaderAuth};
use scp_relay::{
    admin,
    http::{AppState, Limits, router},
    hub::{JudgeSetup, Review, stored_hold, stored_holds},
    normalize_code, now_ms,
};
use scp_relay_store::{Account, RelayStore, Role, StoreError, connect};
use serde_json::json;
use std::{io::IsTerminal, net::SocketAddr, sync::Arc};

#[derive(Parser)]
#[command(name = "scp-relay", version, about = "Self-hosted SCP relay")]
struct Cli {
    #[arg(
        long,
        global = true,
        env = "SCP_RELAY_STORE",
        default_value = "sqlite://relay.db"
    )]
    store: String,
    #[arg(long, global = true, env = "SCP_RELAY_LOG_FORMAT", value_enum)]
    log_format: Option<LogFormat>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Clone, Copy, ValueEnum)]
enum LogFormat {
    Json,
    Pretty,
}
#[derive(Clone, Copy, ValueEnum)]
enum RoleArg {
    Owner,
    Admin,
    Member,
}
impl From<RoleArg> for Role {
    fn from(v: RoleArg) -> Self {
        match v {
            RoleArg::Owner => Self::Owner,
            RoleArg::Admin => Self::Admin,
            RoleArg::Member => Self::Member,
        }
    }
}
#[derive(Clone, Copy, ValueEnum)]
enum ContactAction {
    Invite,
    Accept,
    Decline,
    Revoke,
    Block,
    Update,
}
#[derive(Clone, Copy, ValueEnum)]
enum ContactDirection {
    In,
    Out,
    Both,
}
#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    Health {
        #[arg(long, env = "SCP_RELAY_LISTEN", default_value = "127.0.0.1:8787")]
        listen: SocketAddr,
    },
    Serve {
        #[arg(long, env = "SCP_RELAY_LISTEN", default_value = "127.0.0.1:8787")]
        listen: SocketAddr,
        #[arg(long, env = "SCP_RELAY_PUBLIC_URL")]
        public_url: Option<String>,
        #[arg(long = "limit", env = "SCP_RELAY_LIMIT", value_delimiter = ',')]
        limits: Vec<String>,
        #[arg(long, env = "SCP_RELAY_CORS_ORIGIN", value_delimiter = ',')]
        cors_origin: Vec<String>,
        #[arg(
            long,
            env = "SCP_RELAY_AUTH",
            value_delimiter = ',',
            default_value = "native"
        )]
        auth: Vec<String>,
        #[arg(long)]
        trusted_proxy: Vec<Cidr>,
        #[arg(long, default_value = "X-Forwarded-User")]
        trusted_header_user: String,
        #[arg(long, default_value = "X-Forwarded-Email")]
        trusted_header_email: String,
        #[arg(long)]
        trusted_header_map: Option<std::path::PathBuf>,
        #[arg(long = "wake")]
        wake: Vec<String>,
        /// Serve no global topics, as a relay from before them
        #[arg(long)]
        no_topics: bool,
        /// Serve no objectives, as a relay from before them; otherwise each account keeps them beside the store
        #[arg(long)]
        no_objectives: bool,
        /// The relay judge's model at its provider; with a key in JUDGE_API_KEY or OPENROUTER_API_KEY,
        /// an account's owners or admins can turn the judge on
        #[arg(long, env = "JUDGE_MODEL")]
        judge_model: Option<String>,
        /// The judge model's provider: openrouter (default), openai or anthropic
        #[arg(long, env = "JUDGE_PROVIDER")]
        judge_provider: Option<String>,
        /// An OpenAI- or Anthropic-shaped API base in place of the provider's, such as
        /// https://llm.example.com/v1; http only to a loopback host
        #[arg(long, env = "JUDGE_BASE_URL")]
        judge_url: Option<String>,
    },
    /// Turn an account's relay judge on or off, or show it
    Judge {
        #[arg(value_enum)]
        state: JudgeState,
        #[arg(long, env = "SCP_RELAY_ACCOUNT")]
        account: String,
    },
    /// Review the messages an account's relay judge held
    Holds {
        #[command(subcommand)]
        command: HoldsCommand,
    },
    Account {
        #[command(subcommand)]
        command: AccountCommand,
    },
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    Contact {
        #[arg(value_enum)]
        action: ContactAction,
        peer: String,
        #[arg(long, env = "SCP_RELAY_ACCOUNT")]
        account: String,
        #[arg(long)]
        allow: Option<String>,
        #[arg(long, value_enum)]
        dir: Option<ContactDirection>,
        #[arg(long)]
        limits: Option<String>,
    },
    Device {
        #[command(subcommand)]
        command: DeviceCommand,
    },
}
#[derive(Clone, Copy, ValueEnum)]
enum JudgeState {
    On,
    Off,
    Status,
}
#[derive(Subcommand)]
enum HoldsCommand {
    /// The account's held messages, newest first, without bodies
    List {
        #[arg(long, env = "SCP_RELAY_ACCOUNT")]
        account: String,
        #[arg(long)]
        state: Option<String>,
    },
    /// Deliver a held message as its sender; the running relay applies it
    Release {
        id: String,
        #[arg(long, env = "SCP_RELAY_ACCOUNT")]
        account: String,
        /// Who reviewed it, as the audit log records
        #[arg(long)]
        by: String,
        /// Release with the judge's redactions applied
        #[arg(long)]
        redacted: bool,
        /// Seconds to wait for the running relay to apply it
        #[arg(long, default_value_t = 15)]
        wait: u64,
    },
    /// Refuse a held message, telling its sender why; the running relay applies it
    Refuse {
        id: String,
        #[arg(long, env = "SCP_RELAY_ACCOUNT")]
        account: String,
        #[arg(long)]
        by: String,
        #[arg(long)]
        reason: String,
        #[arg(long, default_value_t = 15)]
        wait: u64,
    },
}
#[derive(Subcommand)]
enum AccountCommand {
    Create {
        #[arg(env = "SCP_RELAY_ACCOUNT")]
        handle: String,
    },
}
#[derive(Subcommand)]
enum TokenCommand {
    Create {
        #[arg(long, env = "SCP_RELAY_ACCOUNT")]
        account: String,
        #[arg(long, env = "SCP_RELAY_MEMBER")]
        member: String,
        #[arg(long, env = "SCP_RELAY_ROLE", value_enum)]
        role: Option<RoleArg>,
        #[arg(long, env = "SCP_RELAY_DEVICE")]
        device: bool,
        #[arg(long, env = "SCP_RELAY_NAME", default_value = "cli")]
        name: String,
        #[arg(long, env = "SCP_RELAY_EMAIL")]
        email: Option<String>,
        #[arg(long, env = "SCP_RELAY_EXPIRES_IN")]
        expires_in: Option<u64>,
    },
    Revoke {
        #[arg(env = "SCP_RELAY_CREDENTIAL_ID")]
        credential_id: String,
    },
}
#[derive(Subcommand)]
enum DeviceCommand {
    Approve {
        #[arg(env = "SCP_RELAY_USER_CODE")]
        user_code: String,
        #[arg(long, env = "SCP_RELAY_ACCOUNT")]
        account: String,
        #[arg(long, env = "SCP_RELAY_MEMBER")]
        member: String,
    },
    Deny {
        #[arg(env = "SCP_RELAY_USER_CODE")]
        user_code: String,
    },
}
/// The stack of each runtime thread: an objectives call runs a deep tree of futures.
const THREAD_STACK: usize = 16 << 20;
fn main() -> std::process::ExitCode {
    match tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(THREAD_STACK)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(serve_main()),
        Err(e) => {
            eprintln!("scp-relay: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
async fn serve_main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let format = cli.log_format.unwrap_or_else(|| {
        if std::io::stderr().is_terminal() {
            LogFormat::Pretty
        } else {
            LogFormat::Json
        }
    });
    match format {
        LogFormat::Json => tracing_subscriber::fmt()
            .json()
            .with_writer(std::io::stderr)
            .init(),
        LogFormat::Pretty => tracing_subscriber::fmt()
            .pretty()
            .with_writer(std::io::stderr)
            .init(),
    }
    match run(cli).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error=%e,"relay command failed");
            std::process::ExitCode::FAILURE
        }
    }
}
async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    if let Command::Health { listen } = &cli.command {
        return health(*listen).await;
    }
    let store = connect(&cli.store).await?;
    match cli.command {
        Command::Health { .. } => unreachable!(),
        Command::Serve {
            listen,
            public_url,
            limits,
            cors_origin,
            no_topics,
            no_objectives,
            auth,
            trusted_proxy,
            trusted_header_user,
            trusted_header_email,
            trusted_header_map,
            wake,
            judge_model,
            judge_provider,
            judge_url,
        } => {
            let judge = JudgeSetup::new(
                judge_model.as_deref(),
                judge_provider.as_deref(),
                judge_url.as_deref(),
                |name| std::env::var(name).ok(),
            )
            .map_err(std::io::Error::other)?;
            match &judge {
                Some(judge) => tracing::info!(model = judge.model(), "relay judge configured"),
                None if judge_model.is_some() => tracing::warn!(
                    "relay judge off: set its key in JUDGE_API_KEY or OPENROUTER_API_KEY"
                ),
                None => {}
            }
            let mut configured = Limits::default();
            match std::env::var("SCP_LIMITS") {
                Ok(raw) => configured.apply_json(&raw).map_err(std::io::Error::other)?,
                Err(std::env::VarError::NotPresent) => {}
                Err(error) => return Err(error.into()),
            }
            for limit in limits {
                configured.apply(&limit).map_err(std::io::Error::other)?;
            }
            let mut waking = scp_relay::hub::WakeOptions::default();
            for option in wake {
                waking.apply(&option).map_err(std::io::Error::other)?;
            }
            let mut chain = AuthChain::default();
            for method in auth {
                match method.as_str() {
                    "native" => chain.0.push(Arc::new(NativeAuth::new(store.clone()))),
                    "trusted-header" => {
                        let mapping: HeaderMapConfig = trusted_header_map
                            .as_ref()
                            .map(|path| {
                                std::fs::read(path)
                                    .map_err(Box::<dyn std::error::Error>::from)
                                    .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
                            })
                            .transpose()?
                            .unwrap_or_default();
                        chain.0.push(Arc::new(
                            TrustedHeaderAuth::new(
                                store.clone(),
                                trusted_proxy.clone(),
                                &trusted_header_user,
                                &trusted_header_email,
                                mapping,
                            )
                            .map_err(std::io::Error::other)?,
                        ));
                    }
                    _ => {
                        return Err(std::io::Error::other(format!(
                            "unknown auth method: {method}"
                        ))
                        .into());
                    }
                }
            }
            if cors_origin.iter().any(|v| {
                reqwest::Url::parse(v)
                    .map(|url| url.origin().ascii_serialization() != *v)
                    .unwrap_or(true)
            }) {
                return Err(std::io::Error::other(
                    "CORS origins must be explicit URL origins, like https://console.example.com",
                )
                .into());
            }
            let listener = tokio::net::TcpListener::bind(listen).await?;
            let addr = listener.local_addr()?;
            let url = format!("http://{addr}");
            let state = AppState::new(store, public_url.unwrap_or_else(|| url.clone()), configured)
                .with_wake(waking)
                .with_judge(judge)
                .with_topics(!no_topics)
                .with_objectives(if no_objectives {
                    scp_relay::hub::ObjBackend::Off
                } else {
                    scp_relay::hub::ObjBackend::beside(&cli.store)
                })
                .with_auth(chain)
                .with_cors_origins(cors_origin);
            let hub = state.hub.clone();
            let draining = hub.clone();
            let maintenance = tokio::spawn(hub.clone().maintain());
            println!("{}", json!({"event":"listening","url":url}));
            axum::serve(
                listener,
                router(state).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                shutdown_signal().await;
                hub.shutdown();
            })
            .await?;
            let _ = maintenance.await;
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), draining.wait_closed())
                .await;
        }
        Command::Judge { state, account } => {
            let a = known(store.as_ref(), &account).await?;
            match state {
                JudgeState::On => store.set_judge_enabled(&a.id, true, now_ms()).await?,
                JudgeState::Off => store.set_judge_enabled(&a.id, false, now_ms()).await?,
                JudgeState::Status => {}
            }
            let enabled = store.judge_enabled(&a.id).await?;
            println!("{}", json!({"account":a.handle,"enabled":enabled}));
        }
        Command::Holds {
            command: HoldsCommand::List { account, state },
        } => {
            let a = known(store.as_ref(), &account).await?;
            println!(
                "{}",
                stored_holds(store.as_ref(), &a, state.as_deref()).await?
            );
        }
        Command::Holds {
            command:
                HoldsCommand::Release {
                    id,
                    account,
                    by,
                    redacted,
                    wait,
                },
        } => {
            let review =
                Review::new("release", &by, None, redacted).map_err(std::io::Error::other)?;
            review_hold(store.as_ref(), &account, &id, review, wait).await?;
        }
        Command::Holds {
            command:
                HoldsCommand::Refuse {
                    id,
                    account,
                    by,
                    reason,
                    wait,
                },
        } => {
            let review =
                Review::new("refuse", &by, Some(&reason), false).map_err(std::io::Error::other)?;
            review_hold(store.as_ref(), &account, &id, review, wait).await?;
        }
        Command::Account {
            command: AccountCommand::Create { handle },
        } => {
            if scp_core::address::RESERVED_ACCOUNTS.contains(&handle.as_str()) {
                return Err(std::io::Error::other(format!(
                    "account handle {handle} is reserved: it reads as the local user part of an address"
                ))
                .into());
            }
            let a = admin::account(store.as_ref(), &handle).await?;
            println!("{}", json!({"id":a.id,"handle":a.handle}));
        }
        Command::Contact {
            action,
            peer,
            account,
            allow,
            dir,
            limits,
        } => {
            let a = store
                .account(&account)
                .await?
                .ok_or_else(|| std::io::Error::other(format!("unknown account: {account}")))?;
            let b = store
                .account(&peer)
                .await?
                .ok_or_else(|| std::io::Error::other(format!("unknown peer: {peer}")))?;
            let now = now_ms();
            match action {
                ContactAction::Invite => store.contact_invite(&a.id, &b.id, now).await?,
                ContactAction::Accept => store.contact_accept(&a.id, &b.id, now).await?,
                ContactAction::Decline => store.contact_decline(&a.id, &b.id, now).await?,
                ContactAction::Revoke => store.contact_revoke(&a.id, &b.id, now).await?,
                ContactAction::Block => store.contact_block(&a.id, &b.id, now).await?,
                ContactAction::Update => {
                    let mut config = store
                        .contact(&a.id, &b.id)
                        .await?
                        .ok_or(StoreError::NotFound)?
                        .config;
                    if let Some(allow) = allow {
                        config.allow = serde_json::from_str(&allow)?;
                    }
                    if let Some(dir) = dir {
                        config.dir = match dir {
                            ContactDirection::In => "in",
                            ContactDirection::Out => "out",
                            ContactDirection::Both => "both",
                        }
                        .into();
                    }
                    if let Some(limits) = limits {
                        config.limits = serde_json::from_str(&limits)?;
                    }
                    store.contact_update(&a.id, &b.id, config, now).await?;
                }
            }
            let state = store.contact(&a.id, &b.id).await?.map(|c| c.state);
            println!(
                "{}",
                json!({"account":a.handle,"peer":b.handle,"state":state})
            );
        }
        Command::Token {
            command:
                TokenCommand::Create {
                    account,
                    member,
                    role,
                    device,
                    name,
                    email,
                    expires_in,
                },
        } => {
            let (a, m) = admin::member(
                store.as_ref(),
                &account,
                &member,
                email,
                role.map(Into::into),
            )
            .await?;
            let expiry = expires_in
                .map(|s| {
                    i64::try_from(s)
                        .ok()
                        .and_then(|v| v.checked_mul(1000))
                        .and_then(|v| now_ms().checked_add(v))
                        .ok_or(StoreError::Conflict)
                })
                .transpose()?;
            let (secret, c) = admin::credential(&a, &m, device, name, expiry);
            store.create_credential(c.clone()).await?;
            println!(
                "{}",
                json!({"token":secret,"credential_id":c.id,"kind":c.kind,"account":a.handle,"member":m.name})
            );
        }
        Command::Token {
            command: TokenCommand::Revoke { credential_id },
        } => {
            let revoked = store.revoke_credential(&credential_id, now_ms()).await?;
            println!("{}", json!({"revoked":revoked}));
        }
        Command::Device {
            command:
                DeviceCommand::Approve {
                    user_code,
                    account,
                    member,
                },
        } => {
            let (a, m) = admin::member(store.as_ref(), &account, &member, None, None).await?;
            store
                .approve_device(&normalize_code(&user_code), &a.id, &m.id, now_ms())
                .await?;
            println!("{}", json!({"approved":true}));
        }
        Command::Device {
            command: DeviceCommand::Deny { user_code },
        } => {
            store
                .deny_device(&normalize_code(&user_code), now_ms())
                .await?;
            println!("{}", json!({"denied":true}));
        }
    }
    Ok(())
}
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {_ = tokio::signal::ctrl_c()=>{},_=terminate.recv()=>{}}
            }
            Err(e) => {
                tracing::error!(error=%e,"cannot register termination signal");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn health(mut listen: SocketAddr) -> Result<(), Box<dyn std::error::Error>> {
    if listen.ip().is_unspecified() {
        listen.set_ip(match listen {
            SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
            SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
        });
    }
    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .no_proxy()
        .build()?
        .get(format!("http://{listen}/health"))
        .send()
        .await?
        .error_for_status()?
        .json::<serde_json::Value>()
        .await?;
    if response.get("ok") != Some(&serde_json::Value::Bool(true)) {
        return Err(std::io::Error::other("relay is unhealthy").into());
    }
    Ok(())
}

async fn known(
    store: &dyn RelayStore,
    handle: &str,
) -> Result<Account, Box<dyn std::error::Error>> {
    Ok(store
        .account(handle)
        .await?
        .ok_or_else(|| std::io::Error::other(format!("unknown account: {handle}")))?)
}
/// Leaves a review on a held message for the running relay, which delivers or refuses it as a reviewer in the
/// dashboard would, and waits for the outcome.
async fn review_hold(
    store: &dyn RelayStore,
    account: &str,
    id: &str,
    review: Review,
    wait: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let a = known(store, account).await?;
    let missing = || std::io::Error::other(format!("no held message {id}"));
    let mut hold = store.hold(&a.id, id).await?.ok_or_else(missing)?;
    Review::check_hold(&hold).map_err(std::io::Error::other)?;
    let wanted = if review.action == "release" {
        "released"
    } else {
        "refused"
    };
    hold.review = Some(serde_json::to_string(&review)?);
    if !store.update_hold(&a.id, hold, "held").await? {
        return Err(missing().into());
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait);
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let current = store.hold(&a.id, id).await?.ok_or_else(missing)?;
        if current.state == wanted {
            println!("{}", stored_hold(store, &a, id).await?.unwrap_or_default());
            return Ok(());
        }
        if review.action == "release" && current.state == "refused" {
            return Err(std::io::Error::other(format!(
                "hold {id} was refused and the message was not delivered"
            ))
            .into());
        }
        if !matches!(current.state.as_str(), "held" | "releasing") {
            return Err(std::io::Error::other(format!("hold {id} is {}", current.state)).into());
        }
        let failed = current
            .review
            .as_deref()
            .and_then(|r| serde_json::from_str::<Review>(r).ok())
            .and_then(|r| r.failed);
        if let Some(failed) = failed {
            let mut cleared = current;
            cleared.review = None;
            store.update_hold(&a.id, cleared, "held").await?;
            return Err(std::io::Error::other(format!(
                "the relay could not {} hold {id}: {}",
                review.action,
                failed["message"].as_str().unwrap_or("unavailable")
            ))
            .into());
        }
        if std::time::Instant::now() >= deadline {
            return Err(std::io::Error::other(format!(
                "no running relay applied the review of hold {id} within {wait} s; one applies it once it runs"
            ))
            .into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn trusted_header_startup_requires_proxy() {
        let cli = Cli::try_parse_from([
            "scp-relay",
            "--store",
            "sqlite::memory:",
            "serve",
            "--listen",
            "127.0.0.1:0",
            "--auth",
            "trusted-header",
        ])
        .unwrap();
        assert!(
            run(cli)
                .await
                .unwrap_err()
                .to_string()
                .contains("--trusted-proxy")
        );
    }
    #[test]
    fn repeatable_auth_and_cors_flags_preserve_order() {
        let cli = Cli::try_parse_from([
            "scp-relay",
            "serve",
            "--auth",
            "native",
            "--auth",
            "trusted-header",
            "--trusted-proxy",
            "::1/128",
            "--cors-origin",
            "https://a.example.test",
            "--cors-origin",
            "https://b.example.test",
        ])
        .unwrap();
        let Command::Serve {
            auth,
            cors_origin,
            trusted_proxy,
            ..
        } = cli.command
        else {
            panic!("serve")
        };
        assert_eq!(auth, ["native", "trusted-header"]);
        assert_eq!(cors_origin.len(), 2);
        assert_eq!(trusted_proxy.len(), 1);
        assert!(Cli::try_parse_from(["scp-relay", "serve", "--dashboard"]).is_err());
    }
    #[tokio::test]
    async fn cors_startup_rejects_values_that_are_not_exact_origins() {
        for origin in [
            "https://a.example/",
            "https://a.example/path",
            "https://a.example?query",
            "https://a.example#fragment",
            "https://user@a.example",
            "data:text/plain,hello",
            "null",
            "*",
        ] {
            let cli = Cli::try_parse_from([
                "scp-relay",
                "serve",
                "--store",
                "sqlite::memory:",
                "--listen",
                "127.0.0.1:0",
                "--cors-origin",
                origin,
            ])
            .unwrap();
            let error = tokio::time::timeout(std::time::Duration::from_secs(2), run(cli))
                .await
                .unwrap()
                .unwrap_err();
            assert!(error.to_string().contains(
                "CORS origins must be explicit URL origins, like https://console.example.com"
            ));
        }
    }
    #[tokio::test]
    async fn health_checks_response_without_opening_store() {
        for (body, success) in [
            (json!({"ok":true}), true),
            (json!({"ok":false}), false),
            (json!({}), false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                axum::serve(
                    listener,
                    axum::Router::new().route(
                        "/health",
                        axum::routing::get(move || async move { axum::Json(body) }),
                    ),
                )
                .await
                .unwrap();
            });
            let cli = Cli::try_parse_from([
                "scp-relay",
                "--store",
                "invalid://",
                "health",
                "--listen",
                &format!("0.0.0.0:{port}"),
            ])
            .unwrap();
            assert_eq!(run(cli).await.is_ok(), success);
            server.abort();
        }
        assert!(health("127.0.0.1:0".parse().unwrap()).await.is_err());
    }
}
