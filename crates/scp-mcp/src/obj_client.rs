//! The objectives client over a broker connection: [`ObjectivesClient`]'s calls go out on the connection's own thread, and a
//! refusal or a lost connection comes back as the [`CallError`] the connection gave.
use crate::client::CallError;
use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{ObjTransport, ObjectivesClient};
use serde_json::{Map, Value, json};
use std::future::Future;
use tokio::sync::{mpsc, oneshot};

/// the detail key that carries the connection's own error through a [`RelayError`]
const CALL_ERROR: &str = "call_error";

struct Ask {
    method: String,
    params: Map<String, Value>,
    reply: oneshot::Sender<Result<Value, RelayError>>,
}

/// a transport whose calls the [`with_objectives`] that made it sends
struct BrokerTransport {
    asks: mpsc::UnboundedSender<Ask>,
}

#[async_trait]
impl ObjTransport for BrokerTransport {
    async fn call(&self, method: &str, params: Map<String, Value>) -> Result<Value, RelayError> {
        let gone = || {
            relay_error(CallError::Io(
                "the objectives client outlived its broker connection".into(),
            ))
        };
        let (reply, answer) = oneshot::channel();
        self.asks
            .send(Ask {
                method: method.to_owned(),
                params,
                reply,
            })
            .map_err(|_| gone())?;
        answer.await.unwrap_or_else(|_| Err(gone()))
    }
}

/// `work` with an objectives client whose calls `ask` sends on this thread's broker connection, one at a time
pub async fn with_objectives<A, AF, W, WF, T>(ask: A, work: W) -> T
where
    A: Fn(String, Value) -> AF,
    AF: Future<Output = Result<Value, CallError>>,
    W: FnOnce(ObjectivesClient) -> WF,
    WF: Future<Output = T>,
{
    let (asks, mut asked) = mpsc::unbounded_channel();
    let transport = Box::new(BrokerTransport { asks }) as Box<dyn ObjTransport>;
    let work = work(ObjectivesClient::new(transport));
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            done = &mut work => return done,
            Some(Ask { method, params, mut reply }) = asked.recv() => {
                if reply.is_closed() {
                    continue;
                }
                let answer = ask(method, Value::Object(params));
                tokio::pin!(answer);
                tokio::select! {
                    biased;
                    done = &mut work => return done,
                    _ = reply.closed() => {}
                    answer = &mut answer => {
                        let _ = reply.send(answer.map_err(relay_error));
                    }
                }
            }
        }
    }
}

fn relay_error(error: CallError) -> RelayError {
    let (code, message, retry_after_s) = match error {
        CallError::Relay {
            code,
            message,
            retry_after_s,
        } => (Some(code), message, retry_after_s),
        CallError::Io(message) => (None, message, None),
    };
    let mut detail = Map::new();
    detail.insert(
        CALL_ERROR.into(),
        json!({ "code": code, "retry_after_s": retry_after_s }),
    );
    RelayError {
        code: code
            .as_deref()
            .and_then(|code| code.parse().ok())
            .unwrap_or(ErrorCode::Unavailable),
        message,
        retry_after_s: retry_after_s.map(|s| s.max(0.0).ceil() as u64),
        detail: Some(detail),
    }
}

/// the connection's own error behind an objectives client's refusal; one the client made itself keeps its code
pub fn call_error(error: RelayError) -> CallError {
    let Some(original) = error.detail.as_ref().and_then(|d| d.get(CALL_ERROR)) else {
        return CallError::Relay {
            code: error.code.as_str().into(),
            message: error.message,
            retry_after_s: error.retry_after_s.map(|s| s as f64),
        };
    };
    match original.get("code").and_then(Value::as_str) {
        Some(code) => CallError::Relay {
            code: code.into(),
            message: error.message,
            retry_after_s: original.get("retry_after_s").and_then(Value::as_f64),
        },
        None => CallError::Io(error.message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, future)
    }

    #[test]
    fn calls_go_out_as_written_and_answer_what_the_connection_answered() {
        let sent = RefCell::new(Vec::new());
        let result = block_on(with_objectives(
            |method, params| {
                sent.borrow_mut().push((method, params));
                async { Ok(json!({ "z": 1, "a": [true] })) }
            },
            |client| async move {
                let mut params = Map::new();
                params.insert("item".into(), "SCP-1".into());
                params.insert("include".into(), json!(["links"]));
                client.call_raw("obj_get", params).await
            },
        ));
        assert_eq!(result, Ok(json!({ "z": 1, "a": [true] })));
        assert_eq!(
            sent.into_inner(),
            vec![(
                "obj_get".to_owned(),
                json!({ "item": "SCP-1", "include": ["links"] })
            )]
        );
    }

    #[test]
    fn a_refusal_or_a_lost_connection_comes_back_as_the_connection_gave_it() {
        let errors = [
            CallError::Relay {
                code: "conflict".into(),
                message: "the item changed".into(),
                retry_after_s: None,
            },
            CallError::Relay {
                code: "a_code_this_build_does_not_know".into(),
                message: "newer broker".into(),
                retry_after_s: Some(1.5),
            },
            CallError::Io("the relay broker closed the connection".into()),
        ];
        for error in errors {
            let given = error.clone();
            let back = block_on(with_objectives(
                |_, _| {
                    let given = given.clone();
                    async move { Err(given) }
                },
                |client| async move { client.call_raw("obj_items", Map::new()).await },
            ));
            assert_eq!(back.map_err(call_error), Err(error));
        }
    }

    #[test]
    fn work_that_stops_waiting_ends_while_the_connection_is_silent() {
        let ended = block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                with_objectives(
                    |_, _| std::future::pending::<Result<Value, CallError>>(),
                    |client| async move {
                        tokio::time::timeout(
                            std::time::Duration::from_millis(50),
                            client.call_raw("obj_items", Map::new()),
                        )
                        .await
                        .is_err()
                    },
                ),
            )
            .await
        });
        assert_eq!(ended, Ok(true));
    }

    #[test]
    fn a_call_after_one_given_up_on_is_answered() {
        let calls = std::cell::Cell::new(0);
        let second = block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                with_objectives(
                    |_, _| {
                        calls.set(calls.get() + 1);
                        let first = calls.get() == 1;
                        async move {
                            if first {
                                std::future::pending::<()>().await;
                            }
                            Ok(json!({ "items": [] }))
                        }
                    },
                    |client| async move {
                        let given_up = tokio::time::timeout(
                            std::time::Duration::from_millis(50),
                            client.call_raw("obj_items", Map::new()),
                        )
                        .await;
                        assert!(given_up.is_err());
                        client.call_raw("obj_items", Map::new()).await
                    },
                ),
            )
            .await
        });
        assert_eq!(second, Ok(Ok(json!({ "items": [] }))));
    }

    #[test]
    fn a_refusal_the_client_makes_itself_keeps_its_code() {
        let error =
            call_error(RelayError::new(ErrorCode::InvalidParams, "bad shape").with_retry(2));
        assert_eq!(
            error,
            CallError::Relay {
                code: "invalid_params".into(),
                message: "bad shape".into(),
                retry_after_s: Some(2.0),
            }
        );
    }
}
