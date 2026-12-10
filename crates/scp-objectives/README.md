# scp-objectives

Objectives (SPEC 21) for Rust: the wire types, a typed `ObjectivesClient` over any transport (a broker connection, a hub, or `POST /v1/obj/rpc`), and the `ObjectivesProvider` interface a broker or hub delegates every `obj_*` call to, with the reference HTTP provider of Appendix I.

```rust,no_run
use scp_objectives::{HttpClientOptions, ObjectivesClient, client::ObjItemsQuery};

# async fn run() -> Result<(), scp_core::protocol::RelayError> {
let client = ObjectivesClient::http(HttpClientOptions { base: "https://relay.example".into(), token: Some("token".into()), ..Default::default() });
let page = client.items(&ObjItemsQuery { q: Some("flaky".into()), ..Default::default() }).await?;
println!("{} items", page.items.len());
# Ok(())
# }
```

Licensed under Apache-2.0.
