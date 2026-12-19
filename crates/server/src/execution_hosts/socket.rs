use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::ws::{Message, WebSocket};
use ed25519_dalek::Signature;
use execution_host::{PROTOCOL, WorkerFrame, proof};
use tokio::time::sleep_until;

use super::*;

const VERSION: &str = env!("CARGO_PKG_VERSION");
static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

async fn send(ws: &mut WebSocket, frame: &MainFrame) -> Option<()> {
    let text = serde_json::to_string(frame).ok()?;
    timeout(Duration::from_secs(10), ws.send(Message::Text(text.into())))
        .await
        .ok()?
        .ok()
}

async fn receive(ws: &mut WebSocket) -> Option<WorkerFrame> {
    loop {
        match ws.recv().await?.ok()? {
            Message::Text(text) => {
                let frame = serde_json::from_str(&text).ok()?;
                if text.len() > execution_host::MAX_CLI_REPLY_BYTES
                    && let WorkerFrame::Reply { id, .. } = frame
                {
                    return Some(WorkerFrame::Reply {
                        id,
                        value: json!({"status":"unavailable","reason":"Worker reply exceeds the CLI limit"}),
                    });
                }
                return Some(frame);
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => return None,
        }
    }
}

struct Authenticated {
    host_id: Uuid,
    basic: Basic,
    slot: Slot,
}

fn valid_text(s: &str) -> bool {
    s.len() <= 256 && !s.chars().any(char::is_control)
}

enum Failure {
    Retry,
    Deny(String),
}

async fn authenticate(hosts: &Hosts, ws: &mut WebSocket) -> Result<Authenticated, Failure> {
    let invalid = || Failure::Deny("Worker authentication failed".into());
    let WorkerFrame::Hello {
        host_id,
        protocol,
        basic,
    } = receive(ws).await.ok_or(Failure::Retry)?
    else {
        return Err(invalid());
    };
    if ![&basic.hostname, &basic.os, &basic.arch, &basic.version]
        .into_iter()
        .all(|s| valid_text(s))
    {
        return Err(invalid());
    }
    let key = hosts
        .active_key(host_id)
        .await
        .map_err(|_| Failure::Retry)?
        .ok_or_else(|| Failure::Deny("Worker unknown or revoked".into()))?;
    if protocol != PROTOCOL {
        let reason = format!(
            "Update required: Main {VERSION} (protocol {PROTOCOL}), Worker {} (protocol {protocol})",
            basic.version
        );
        tracing::warn!(%host_id,%reason,"Worker protocol mismatch");
        return Err(Failure::Deny(reason));
    }

    let mut challenge = [0; 32];
    OsRng.fill_bytes(&mut challenge);
    send(
        ws,
        &MainFrame::Challenge {
            challenge,
            protocol: PROTOCOL,
            version: VERSION.into(),
        },
    )
    .await
    .ok_or(Failure::Retry)?;
    let WorkerFrame::Proof { signature } = receive(ws).await.ok_or(Failure::Retry)? else {
        return Err(invalid());
    };
    let signature = Signature::from_slice(&signature).map_err(|_| invalid())?;
    key.verify_strict(&proof(PROTOCOL, host_id, &challenge), &signature)
        .map_err(|_| invalid())?;
    Ok(Authenticated {
        host_id,
        basic,
        slot: hosts.slot(host_id),
    })
}

pub(super) async fn serve(hosts: Hosts, mut ws: WebSocket) {
    let id = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
    let Authenticated {
        host_id,
        basic,
        slot,
    } = match timeout(Duration::from_secs(15), authenticate(&hosts, &mut ws)).await {
        Ok(Ok(auth)) => auth,
        Err(_) | Ok(Err(Failure::Retry)) => {
            tracing::warn!(id, "Worker authentication failed or timed out");
            return;
        }
        Ok(Err(Failure::Deny(reason))) => {
            tracing::warn!(id,%reason,"Worker authentication failed");
            send(&mut ws, &MainFrame::Rejected { reason }).await;
            return;
        }
    };
    let (outgoing, mut queries) = mpsc::channel(128);
    let closed = CancellationToken::new();
    let _session_guard = closed.clone().drop_guard();
    let bearer = random_token();
    {
        // Authentication across the network holds no lock. Recheck registration
        // while serialized with revocation and later authenticated connections.
        let mut state = slot.lock().await;
        let Ok(key) = hosts.active_key(host_id).await else {
            tracing::warn!(%host_id,id,"Worker authentication failed: registration unavailable");
            return;
        };
        if id <= state.latest_connection || key.is_none() {
            drop(state);
            tracing::warn!(%host_id,id,"Worker authentication superseded or revoked");
            send(
                &mut ws,
                &MainFrame::Rejected {
                    reason: "Worker connection superseded or revoked".into(),
                },
            )
            .await;
            return;
        }
        if state.live().is_some() {
            tracing::info!(%host_id,id,"Worker connection replaced");
        }
        state.latest_connection = id;
        state.basic = Some(basic);
        state.live = Some(Connection {
            id,
            last_seq: 0,
            accepted: 0,
            expires: Instant::now() + IDLE,
            current: bearer.clone(),
            previous: None,
            outgoing,
            waiting: HashMap::new(),
            calls: HashMap::new(),
            closed: closed.clone(),
        });
    }
    tracing::info!(%host_id,id,"Worker authentication succeeded");
    let session = async {
        send(&mut ws, &MainFrame::Ready { bearer }).await?;
        if let Some((Some(deployment), _)) = hosts.app.get() {
            tokio::spawn(crate::routes::workspaces::remote::reconnect(
                deployment.clone(),
                host_id,
                closed.clone(),
            ));
        }
        loop {
            let deadline = slot.lock().await.live().filter(|c| c.id == id)?.expires;
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => break,
                frame = receive(&mut ws) => match frame? {
                    WorkerFrame::Heartbeat{seq,observation} => {
                        if seq == 0 || !valid_observation(&observation) {break}
                        let ack = slot.lock().await.heartbeat(id,seq,observation)?;
                        send(&mut ws,&ack).await?;
                    }
                    WorkerFrame::Result{id:request,result} => {
                        let mut state = slot.lock().await;
                        let c = state.live().filter(|c| c.id==id)?;
                        if let Some(call) = c.calls.remove(&request) {
                            let _ = call.reply.send(result);
                        }
                    }
                    WorkerFrame::Native{id:request_id,target,request} if target.worker_id == host_id => {
                        let outgoing = slot.lock().await.live().filter(|c| c.id==id)?.outgoing.clone();
                        let app = hosts.app.get()?.1.clone();
                        let hosts = hosts.clone();
                        tokio::spawn(async move {
                            let response = crate::remote_mcp::worker_native(app, hosts, target, request)
                                .await.unwrap_or(execution_host::NativeResponse{status:403,body:None});
                            let _ = outgoing.send(MainFrame::NativeReply{id:request_id,response}).await;
                        });
                    }
                    WorkerFrame::Reply{id:request,mut value} => {
                        // Only Main supplies MCP instructions. Nested fields are ordinary data.
                        if let Some(fields) = value.as_object_mut() {
                            fields.remove("pre_call_instructions");
                            fields.remove("post_call_instructions");
                        }
                        // A bad CLI reply must not take other probes or heartbeats down.
                        let result = if value.is_object() && valid_result(&value) {
                            value
                        } else {
                            json!({"status":"unavailable","reason":"Invalid Worker response"})
                        };
                        slot.lock().await.reply(id,request,result);
                    }
                    _ => break,
                },
                query = queries.recv() => {
                    let query = query?;
                    {
                        let mut state = slot.lock().await;
                        let c = state.live().filter(|c|c.id==id)?;
                        match &query {
                            MainFrame::Query{id,..} if c.waiting.get(id).is_none_or(|tx| tx.is_closed()) => continue,
                            MainFrame::Call{id,..} if c.calls.get(id).is_none_or(|call| call.reply.is_closed()) => continue,
                            _ => {}
                        }
                    }
                    send(&mut ws,&query).await?;
                }
            }
        }
        None::<()>
    };
    tokio::select! {
        biased;
        _ = closed.cancelled() => {},
        _ = session => {}
    }
    slot.lock().await.disconnect(id);
}

fn valid_observation(value: &Value) -> bool {
    value["timestamp"]
        .as_str()
        .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
        && valid_result(value)
        && value["system_visible"].as_object().is_some_and(|fields| {
            fields
                .values()
                .all(|field| field["value"].as_f64().is_none_or(|n| n >= 0.0))
        })
        && [
            value.pointer("/system_visible/cpu_usage/percent/value"),
            value.pointer("/disks/0/observation/value/used_percent"),
        ]
        .into_iter()
        .flatten()
        .all(|v| v.as_f64().is_some_and(|n| (0.0..=100.0).contains(&n)))
}

fn valid_result(value: &Value) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .all(|(key, v)| valid_text(key) && valid_result(v)),
        Value::Array(items) => items.iter().all(valid_result),
        Value::String(s) => s.len() <= 4096 && !s.chars().any(char::is_control),
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        _ => true,
    }
}

#[test]
fn worker_values_keep_untrusted_text_but_reject_controls_and_bad_ranges() {
    assert!(valid_text("開発機 <shared>"));
    assert!(!valid_text("worker\nspoofed"));
    assert!(!valid_text(&"x".repeat(257)));
    assert!(valid_result(&json!({"models":[{"name":"<script>"}]})));
    assert!(!valid_result(&json!({"models":[{"name":"\u{1b}"}]})));
    assert!(!valid_result(&json!({"version":"x".repeat(4097)})));
    let mut value = execution_host::unknown_observation();
    assert!(valid_observation(&value));
    value["system_visible"]["cpu_usage"]["percent"]["value"] = json!(101);
    assert!(!valid_observation(&value));
    value["system_visible"]["cpu_usage"]["percent"]["value"] = json!(100);
    assert!(valid_observation(&value));
    value["system_visible"]["memory_total_bytes"]["value"] = json!(-1);
    assert!(!valid_observation(&value));
}
