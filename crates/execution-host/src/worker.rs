//! Outbound-only worker. Each WSS connection owns its ACK clock, credentials
//! and query tasks. Nothing is replayed on the next connection.
use std::{env, fs, time::Duration};

use anyhow::{Result, bail, ensure};
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    task::JoinSet,
    time::{self, Instant, MissedTickBehavior},
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

use self::{
    client::Main,
    identity::{Identity, Storage},
};
use crate::{
    IDLE, INTERVAL, MAX_CLI_REPLY_BYTES, MAX_WORKER_MESSAGE_BYTES, MainFrame, PROTOCOL,
    WorkerFrame, basic, observation, proof, unknown_observation,
};

mod client;
mod identity;
mod native;
mod rpc;
pub(crate) use native::mcp_env;
pub(crate) use rpc::Request;
#[cfg(test)]
mod tests;

const USAGE: &str = "Default storage: ~/.local/share/lvk-worker/ (override with an absolute LVK_INSTANCE_DIR).\n\
    lvk-worker register https://MAIN [--ca trusted.pem]  (read one-time token from stdin)\n\
    lvk-worker run\n\
    lvk-worker --help | --version";

pub(super) async fn run() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    if args == ["--version"] {
        println!(
            "lvk-worker {} (protocol {PROTOCOL})",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let open = || -> Result<_> {
        ensure!(env::var_os("LVK_INSTANCE_DIR").is_some(), "{USAGE}");
        let root = utils::instance::instance_dir_read_only()?;
        Ok((Storage::open(&root)?, root))
    };
    match args.as_slice() {
        [cmd, origin, rest @ ..] if cmd == "register" => {
            let (storage, _) = open()?;
            storage.check_new()?;
            let ca = match rest {
                [] => None,
                [flag, path] if flag == "--ca" => Some(fs::read_to_string(path)?),
                _ => bail!("{USAGE}"),
            };
            let main = Main::new(origin, ca.as_deref())?;
            eprintln!(
                "Only register trusted environments. Team members share this user's permissions and CLI quotas. Agents here have the same LVK access as on Main.\nRegistration token:"
            );
            let mut token = String::new();
            std::io::stdin().read_line(&mut token)?;
            let identity = main.register(token.trim().to_owned(), ca).await?;
            storage.save(&identity)?;
            identity.display();
            Ok(())
        }
        [cmd] if cmd == "run" => {
            let (storage, root) = open()?;
            let identity = storage.load()?;
            identity.display();
            let main = Main::new(&identity.main, identity.ca.as_deref())?;
            native::start(&root)?;
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            let result = tokio::select! {
                result=reconnect(&main,&identity)=>result,
                _=term.recv()=>Ok(()),
                _=tokio::signal::ctrl_c()=>Ok(()),
            };
            crate::scripts::shutdown().await;
            result
        }
        _ => bail!("{USAGE}"),
    }
}

async fn reconnect(main: &Main, identity: &Identity) -> Result<()> {
    let mut delay = 1;
    loop {
        let connect = async {
            let mut socket = main.connect().await?;
            let result = authenticate(&mut socket, identity).await?;
            Ok::<_, anyhow::Error>((socket, result))
        };
        match time::timeout(Duration::from_secs(20), connect).await {
            Ok(Ok((socket, Ok(token)))) => {
                eprintln!("Worker connected");
                delay = 1;
                let _ = serve(
                    socket,
                    Session::new(main, token, identity.host_id),
                    observation,
                )
                .await;
            }
            Ok(Ok((_, Err(reason)))) => bail!("Worker authentication rejected: {reason}"),
            _ => {}
        }
        // Never print frames or transport errors that could include credentials.
        eprintln!("Worker disconnected or Main unavailable. Retrying in {delay}s");
        time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    frame: WorkerFrame,
) -> Result<()> {
    // The limit includes the JSON envelope and any escaped content.
    let mut text = serde_json::to_string(&frame)?;
    if text.len() > MAX_CLI_REPLY_BYTES
        && let WorkerFrame::Reply { id, .. } = &frame
    {
        text = serde_json::to_string(&WorkerFrame::Reply {
            id: *id,
            value: serde_json::json!({"status":"unavailable","reason":"Worker reply exceeds the CLI limit"}),
        })?;
    }
    if text.len() > MAX_WORKER_MESSAGE_BYTES
        && let WorkerFrame::Result { id, .. } = frame
    {
        text = serde_json::to_string(&WorkerFrame::Result {
            id,
            result: Err("Worker response too large".into()),
        })?;
    }
    socket.send(Message::text(text)).await?;
    Ok(())
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Result<MainFrame> {
    while let Some(message) = socket.next().await {
        match message? {
            Message::Text(frame) => return Ok(serde_json::from_str(&frame)?),
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => break,
        }
    }
    bail!("Main closed connection")
}

// Distinguish terminal authentication refusals from transient transport errors.
async fn authenticate<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    identity: &Identity,
) -> Result<Result<String, String>> {
    let host_id = identity.host_id;
    send(
        socket,
        WorkerFrame::Hello {
            host_id,
            protocol: PROTOCOL,
            basic: basic().await,
        },
    )
    .await?;
    let challenge = match receive(socket).await? {
        MainFrame::Challenge {
            challenge,
            protocol: PROTOCOL,
            ..
        } => challenge,
        MainFrame::Challenge {
            protocol, version, ..
        } => {
            return Ok(Err(format!(
                "Main {version} (protocol {protocol}), Worker {} (protocol {PROTOCOL}). Update required.",
                env!("CARGO_PKG_VERSION")
            )));
        }
        MainFrame::Rejected { reason } => return Ok(Err(reason)),
        _ => bail!("Expected challenge"),
    };
    let signature = SigningKey::from_bytes(&identity.key)
        .sign(&proof(PROTOCOL, host_id, &challenge))
        .to_bytes()
        .to_vec();
    send(socket, WorkerFrame::Proof { signature }).await?;
    match receive(socket).await? {
        MainFrame::Ready { bearer } => Ok(Ok(bearer)),
        MainFrame::Rejected { reason } => Ok(Err(reason)),
        _ => bail!("Expected authentication result"),
    }
}

struct Session<'a> {
    main: &'a Main,
    host_id: uuid::Uuid,
    sent: u64,
    acknowledged: u64,
    deadline: Instant,
    bearer: String,
}

impl<'a> Session<'a> {
    fn new(main: &'a Main, bearer: String, host_id: uuid::Uuid) -> Self {
        Self {
            main,
            host_id,
            sent: 0,
            acknowledged: 0,
            deadline: Instant::now() + IDLE,
            bearer,
        }
    }

    fn acknowledge(&mut self, seq: u64, bearer: Option<String>) {
        if seq > self.acknowledged && seq <= self.sent && Instant::now() < self.deadline {
            self.acknowledged = seq;
            self.deadline = Instant::now() + IDLE;
            if let Some(bearer) = bearer {
                self.bearer = bearer;
            }
        }
    }

    #[cfg(test)]
    fn request(&self, method: reqwest::Method, path: &str) -> Result<reqwest::RequestBuilder> {
        ensure!(Instant::now() < self.deadline, "Worker session expired");
        self.main.request(method, path, &self.bearer)
    }
}

async fn serve<
    S: AsyncRead + AsyncWrite + Unpin,
    Sample: Future<Output = Result<serde_json::Value>> + Send + 'static,
>(
    mut socket: WebSocketStream<S>,
    mut session: Session<'_>,
    observe: impl Fn() -> Sample,
) -> Result<()> {
    let mut ticks = time::interval(INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut samples = JoinSet::new();
    let mut replies = JoinSet::new();
    let (events, mut outgoing) = tokio::sync::mpsc::channel(128);
    let (credentials, current) = tokio::sync::watch::channel(session.bearer.clone());
    let mut bridge = native::connect();
    loop {
        ensure!(Instant::now() < session.deadline, "ACK timeout");
        let frame = tokio::select! {
            _ = time::sleep_until(session.deadline) => bail!("ACK timeout"),
            _ = ticks.tick(), if samples.is_empty() => {
                samples.spawn(observe());
                continue;
            }
            Some(sample) = samples.join_next() => {
                session.sent += 1;
                WorkerFrame::Heartbeat {
                    seq: session.sent,
                    observation: sample.ok().and_then(Result::ok).unwrap_or_else(unknown_observation),
                }
            }
            Some(reply) = replies.join_next() => reply?,
            Some(event) = outgoing.recv() => event,
            Some(native) = bridge.next() => native,
            message = receive(&mut socket) => {
                match message? {
                    MainFrame::Ack { seq, bearer } => {
                        let rotate = bearer.is_some();
                        session.acknowledge(seq, bearer);
                        if rotate {
                            credentials.send_replace(session.bearer.clone());
                        }
                    }
                    MainFrame::Call {id, target, method, input} if target.worker_id==session.host_id => {
                        // Accepted work owns its lifetime, including APH startup
                        // and HTTPS file transfers admitted before WSS loss.
                        let request = Request::new(id,target,session.main.clone(),current.clone(),events.clone());
                        tokio::spawn(request.handle(method, input));
                    }
                    MainFrame::NativeReply{id,response} => bridge.complete(id,response),
                    MainFrame::Query { id, query } => {
                        replies.spawn(async move {
                            let value = executors::host_query::query(query).await;
                            WorkerFrame::Reply { id, value }
                        });
                    }
                    _ => bail!("Unexpected Main frame"),
                }
                continue;
            }
        };
        time::timeout_at(session.deadline, send(&mut socket, frame)).await??;
    }
}
