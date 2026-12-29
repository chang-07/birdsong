//! Load test: N Macs (hubs) and N phones on one relay.
//!
//! ```text
//! ulimit -n 65536
//! cargo run --release -p birdsong-relay --example relay_load -- --pairs 500
//! cargo run --release -p birdsong-relay --example relay_load -- --pairs 500 --url ws://127.0.0.1:8443
//! ```
//!
//! Without `--url` it starts a relay in this process (SQLite file in a temp folder,
//! per-device limits at their defaults, per-IP limits raised because every client
//! comes from 127.0.0.1). With `--url` the target relay needs the per-IP limits
//! raised the same way (see docs/relay.md, "Load test").
//!
//! Phases: connect and log in all devices; pair each hub with its phone through a
//! pairing slot and a grant; take `--offline` of the phones offline; every hub sends
//! `--frames` frames of `--size` bytes at `--rate` frames per second; online phones
//! receive and ack (end-to-end latency measured); offline phones then reconnect and
//! drain their mailboxes.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use birdsong_sync::crypto::{SecretKey, sha256};
use birdsong_sync::frame::{FrameHeader, FrameKind, seal_frame};
use birdsong_sync::relay_proto::{ClientMsg, ServerMsg, auth_message, split_delivery};
use birdsong_sync::Identity;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Args {
    pairs: usize,
    frames: usize,
    size: usize,
    rate: f64,
    offline: f64,
    url: Option<String>,
    metrics_token: Option<String>,
}

fn args() -> Args {
    let mut a = Args { pairs: 500, frames: 50, size: 2048, rate: 10.0, offline: 0.2, url: None, metrics_token: None };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().unwrap_or_else(|| panic!("{k} needs a value"));
        match k.as_str() {
            "--pairs" => a.pairs = v().parse().unwrap(),
            "--frames" => a.frames = v().parse().unwrap(),
            "--size" => a.size = v().parse().unwrap(),
            "--rate" => a.rate = v().parse().unwrap(),
            "--offline" => a.offline = v().parse().unwrap(),
            "--url" => a.url = Some(v()),
            "--metrics-token" => a.metrics_token = Some(v()),
            other => panic!("unknown argument {other}"),
        }
    }
    a
}

fn micros_now() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros()).unwrap()
}

async fn send(ws: &mut Ws, msg: &ClientMsg) {
    ws.send(Message::Text(serde_json::to_string(msg).unwrap().into())).await.unwrap();
}

async fn next_server_msg(ws: &mut Ws) -> ServerMsg {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => return serde_json::from_str(t.as_str()).unwrap(),
            Some(Ok(_)) => continue,
            other => panic!("connection ended: {other:?}"),
        }
    }
}

/// Connects and logs in. Returns the socket and the time it took.
async fn login(url: &str, id: &Identity) -> Result<(Ws, Duration), String> {
    let t0 = Instant::now();
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("{url}/v1/ws")).await.map_err(|e| e.to_string())?;
    let ServerMsg::Challenge { nonce, .. } = next_server_msg(&mut ws).await else { return Err("no challenge".into()) };
    let device = id.device_id();
    let auth = ClientMsg::Auth {
        proto: 1,
        device,
        public_key: id.public().sign,
        signature: id.sign(&auth_message(&nonce, &device)).to_vec(),
    };
    send(&mut ws, &auth).await;
    match next_server_msg(&mut ws).await {
        ServerMsg::Ready { .. } => Ok((ws, t0.elapsed())),
        other => Err(format!("login: {other:?}")),
    }
}

/// Sends a ping and returns the error messages received before the pong.
async fn sync_point(ws: &mut Ws) -> Vec<String> {
    send(ws, &ClientMsg::Ping).await;
    let mut errors = Vec::new();
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => match serde_json::from_str(t.as_str()).unwrap() {
                ServerMsg::Pong => return errors,
                ServerMsg::Error { message, .. } => errors.push(message),
                _ => {}
            },
            Some(Ok(_)) => {}
            other => panic!("connection ended: {other:?}"),
        }
    }
}

async fn pair(hub: &mut Ws, hub_id: &Identity, phone: &mut Ws, phone_id: &Identity) {
    let token: [u8; 32] = birdsong_sync::crypto::random_bytes().unwrap();
    let expires_at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 600;
    send(hub, &ClientMsg::PairOpen { token_hash: sha256(&[&token]), expires_at }).await;
    assert!(sync_point(hub).await.is_empty());
    let key = SecretKey([7; 32]);
    let req = seal_frame(&key, FrameKind::PairRequest, phone_id.device_id(), hub_id.device_id(), 0, b"pair").unwrap();
    send(phone, &ClientMsg::PairPost { token, frame: req }).await;
    let errs = sync_point(phone).await;
    assert!(errs.is_empty(), "pair post: {errs:?}");
    // The hub gets the pair request as a delivery, acks it and grants.
    let id = loop {
        match hub.next().await {
            Some(Ok(Message::Binary(b))) => break split_delivery(&b).unwrap().0,
            Some(Ok(_)) => {}
            other => panic!("hub ended: {other:?}"),
        }
    };
    send(hub, &ClientMsg::Ack { ids: vec![id] }).await;
    send(hub, &ClientMsg::Grant { peer: phone_id.device_id() }).await;
    let errs = sync_point(hub).await;
    assert!(errs.is_empty(), "grant: {errs:?}");
}

/// Receives `n` frames, acking every 16. Returns end-to-end latencies in µs.
async fn receive(ws: &mut Ws, n: usize) -> Vec<u64> {
    let mut lat = Vec::with_capacity(n);
    let mut pending = Vec::new();
    while lat.len() < n {
        match tokio::time::timeout(Duration::from_secs(60), ws.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => {
                let (id, frame) = split_delivery(&b).unwrap();
                let h = FrameHeader::parse(frame).unwrap();
                lat.push(micros_now().saturating_sub(h.counter));
                pending.push(id);
                if pending.len() >= 16 {
                    send(ws, &ClientMsg::Ack { ids: std::mem::take(&mut pending) }).await;
                }
            }
            Ok(Some(Ok(_))) => {}
            other => panic!("phone receive ended after {} of {n}: {other:?}", lat.len()),
        }
    }
    if !pending.is_empty() {
        send(ws, &ClientMsg::Ack { ids: pending }).await;
    }
    let _ = sync_point(ws).await;
    lat
}

fn pct(sorted: &[u64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    #[allow(clippy::cast_precision_loss)]
    let v = sorted[i] as f64;
    v / 1000.0
}

fn summary(name: &str, mut us: Vec<u64>) {
    us.sort_unstable();
    println!(
        "  {name:<28} n={:<6} p50={:>8.1} ms  p95={:>8.1} ms  p99={:>8.1} ms  max={:>8.1} ms",
        us.len(),
        pct(&us, 0.50),
        pct(&us, 0.95),
        pct(&us, 0.99),
        pct(&us, 1.0)
    );
}

fn us(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

#[tokio::main]
async fn main() {
    let a = args();
    let mut _dir = None;
    let mut local = None;
    let url = match &a.url {
        Some(u) => u.trim_end_matches('/').to_string(),
        None => {
            let dir = tempfile::tempdir().unwrap();
            let cfg = birdsong_relay::Config {
                db_path: dir.path().join("relay.sqlite"),
                connects_per_minute: 1_000_000,
                registrations_per_hour: 1_000_000,
                max_connections_per_ip: 1_000_000,
                max_pending: 100_000,
                ..birdsong_relay::Config::default()
            };
            let state = birdsong_relay::build_state(cfg, Arc::new(birdsong_relay::push::NoopNotifier)).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(birdsong_relay::serve_plain(state.clone(), listener));
            _dir = Some(dir);
            local = Some(state);
            format!("ws://{addr}")
        }
    };
    let n = a.pairs;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
    let n_offline = ((n as f64) * a.offline).round() as usize;
    println!(
        "relay load test: {n} pairs ({} devices), {} frames x {} B per hub at {}/s, {n_offline} phones offline, target {url}",
        2 * n,
        a.frames,
        a.size,
        a.rate
    );

    // 1. Connect and log in.
    let ids: Vec<(Identity, Identity)> = (0..n).map(|_| (Identity::generate().unwrap(), Identity::generate().unwrap())).collect();
    let gate = Arc::new(Semaphore::new(256));
    let t = Instant::now();
    let mut tasks = Vec::new();
    for (h, p) in &ids {
        let (h, p, url, gate) = (h.clone(), p.clone(), url.clone(), gate.clone());
        tasks.push(tokio::spawn(async move {
            let _g = gate.acquire().await.unwrap();
            let hub = login(&url, &h).await;
            let phone = login(&url, &p).await;
            (hub, phone)
        }));
    }
    let mut socks = Vec::new();
    let mut login_lat = Vec::new();
    let mut login_err = 0;
    for task in tasks {
        match task.await.unwrap() {
            (Ok((hw, hl)), Ok((pw, pl))) => {
                login_lat.push(us(hl));
                login_lat.push(us(pl));
                socks.push((hw, pw));
            }
            (h, p) => {
                login_err += 1;
                eprintln!("login failed: {:?} {:?}", h.err(), p.err());
            }
        }
    }
    let connect_time = t.elapsed();
    assert_eq!(login_err, 0, "all devices must log in");

    // 2. Pair.
    let t = Instant::now();
    let mut tasks = Vec::new();
    for ((hw, pw), (h, p)) in socks.into_iter().zip(ids.iter().cloned()) {
        tasks.push(tokio::spawn(async move {
            let (mut hw, mut pw) = (hw, pw);
            pair(&mut hw, &h, &mut pw, &p).await;
            (hw, pw)
        }));
    }
    let mut socks = Vec::new();
    for task in tasks {
        socks.push(task.await.unwrap());
    }
    let pair_time = t.elapsed();

    // 3. Some phones go offline.
    let mut phones: Vec<Option<Ws>> = Vec::new();
    let mut hubs = Vec::new();
    for (i, (hw, mut pw)) in socks.into_iter().enumerate() {
        hubs.push(hw);
        if i < n_offline {
            let _ = pw.close(None).await;
            phones.push(None);
        } else {
            phones.push(Some(pw));
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    // 4. Send. Online phones receive concurrently.
    let refused = Arc::new(Mutex::new(Vec::<String>::new()));
    let t = Instant::now();
    let mut recv_tasks = Vec::new();
    for pw in phones.iter_mut() {
        if let Some(ws) = pw.take() {
            let frames = a.frames;
            recv_tasks.push(tokio::spawn(async move {
                let mut ws = ws;
                let lat = receive(&mut ws, frames).await;
                (ws, lat)
            }));
        }
    }
    let mut send_tasks = Vec::new();
    for (hw, (h, p)) in hubs.into_iter().zip(ids.iter().cloned()) {
        let (frames, size, rate, refused) = (a.frames, a.size, a.rate, refused.clone());
        send_tasks.push(tokio::spawn(async move {
            let mut hw = hw;
            let key = SecretKey([9; 32]);
            let payload = vec![0x5a; size];
            // Spread the hubs over one tick so they do not all send at the same instant.
            let period = Duration::from_secs_f64(1.0 / rate);
            let r: [u8; 4] = birdsong_sync::crypto::random_bytes().unwrap();
            let offset = period.mul_f64(f64::from(u32::from_le_bytes(r)) / f64::from(u32::MAX));
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + offset, period);
            for _ in 0..frames {
                tick.tick().await;
                let f = seal_frame(&key, FrameKind::Data, h.device_id(), p.device_id(), micros_now(), &payload).unwrap();
                hw.send(Message::Binary(f.into())).await.unwrap();
            }
            let errs = sync_point(&mut hw).await;
            refused.lock().extend(errs);
            hw
        }));
    }
    let mut hubs = Vec::new();
    for task in send_tasks {
        hubs.push(task.await.unwrap());
    }
    let send_time = t.elapsed();
    let mut online_lat = Vec::new();
    let mut online_phones = Vec::new();
    for task in recv_tasks {
        let (ws, lat) = task.await.unwrap();
        online_lat.extend(lat);
        online_phones.push(ws);
    }
    let deliver_time = t.elapsed();

    // 5. Offline phones come back and drain.
    let t = Instant::now();
    let mut drain_tasks = Vec::new();
    for (_, p) in ids.iter().take(n_offline) {
        let (p, url, frames, gate) = (p.clone(), url.clone(), a.frames, gate.clone());
        drain_tasks.push(tokio::spawn(async move {
            let _g = gate.acquire().await.unwrap();
            let t0 = Instant::now();
            let (mut ws, _) = login(&url, &p).await.unwrap();
            let _ = receive(&mut ws, frames).await;
            (ws, us(t0.elapsed()))
        }));
    }
    let mut drain_lat = Vec::new();
    let mut drained = Vec::new();
    for task in drain_tasks {
        let (ws, d) = task.await.unwrap();
        drain_lat.push(d);
        drained.push(ws);
    }
    let drain_time = t.elapsed();

    let total_frames = n * a.frames;
    #[allow(clippy::cast_precision_loss)]
    let fps = total_frames as f64 / send_time.as_secs_f64();
    #[allow(clippy::cast_precision_loss)]
    let mbps = (total_frames * a.size) as f64 / send_time.as_secs_f64() / 1_048_576.0;
    let refused = refused.lock().clone();
    println!("results:");
    println!("  connect + log in {} devices   {:.2} s", 2 * n, connect_time.as_secs_f64());
    summary("login (connect+auth)", login_lat);
    println!("  pair {n} hub/phone pairs        {:.2} s", pair_time.as_secs_f64());
    println!(
        "  send {total_frames} frames          {:.2} s ({fps:.0} frames/s, {mbps:.1} MiB/s accepted), all online phones done after {:.2} s",
        send_time.as_secs_f64(),
        deliver_time.as_secs_f64()
    );
    summary("delivery latency (online)", online_lat);
    println!("  {n_offline} offline phones drained in {:.2} s", drain_time.as_secs_f64());
    summary("reconnect + drain per phone", drain_lat);
    println!("  frames refused by the relay     {}", refused.len());
    if let Some(first) = refused.first() {
        println!("    first refusal: {first}");
    }

    let m = match (&local, &a.metrics_token) {
        (Some(state), _) => state.render_metrics(),
        (None, Some(token)) => fetch_metrics(&url, token).await,
        (None, None) => String::new(),
    };
    if !m.is_empty() {
        println!("relay metrics:");
        for k in [
            "sessions",
            "frames_in_total",
            "frames_out_total",
            "frames_acked_total",
            "mailbox_frames",
            "rejected_rate_limited_total",
            "connections_refused_total",
        ] {
            if let Some(l) = m.lines().find(|l| l.starts_with(&format!("birdsong_relay_{k} "))) {
                println!("  {l}");
            }
        }
    }
    drop((hubs, online_phones, drained));
}

/// `GET /metrics` over plain HTTP (for `--url ws://...` targets).
async fn fetch_metrics(url: &str, token: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let host = url.trim_start_matches("ws://").trim_start_matches("wss://");
    let Ok(mut s) = TcpStream::connect(host).await else { return String::new() };
    let req = format!("GET /metrics HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out).await;
    out
}
