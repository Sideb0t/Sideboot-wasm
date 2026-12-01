//! Minimal DTX client for iOS Instruments (`com.apple.instruments.dtservicehub`)
//! supporting `LocationSimulation` (`simulateLocationWithLatitude:longitude:`
//! and `stopLocationSimulation`).

use plist::{Dictionary, Uid, Value};
use std::sync::{Mutex, OnceLock};
use tokio::sync::{mpsc, oneshot};

use super::jit::ensure_ddi;
use super::tcp::TcpConn;
use crate::app::App;

const DTSERVICEHUB: &str = "com.apple.instruments.dtservicehub";
const LOC_CHANNEL: &str = "com.apple.instruments.server.services.LocationSimulation";
const MAGIC: u32 = 0x1F3D5B79;

fn ns_archive(val: Value) -> Result<Vec<u8>, String> {
    let mut top = Dictionary::new();
    top.insert("root".into(), Value::Uid(Uid::new(1)));
    let mut root = Dictionary::new();
    root.insert("$version".into(), Value::Integer(100000.into()));
    root.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
    root.insert("$top".into(), Value::Dictionary(top));
    root.insert(
        "$objects".into(),
        Value::Array(vec![Value::String("$null".into()), val]),
    );
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(root)).map_err(|e| e.to_string())?;
    Ok(out)
}

enum AuxVal {
    Array(Vec<u8>),
    U32(u32),
}

fn encode_aux(vals: &[AuxVal]) -> Vec<u8> {
    let mut payload = Vec::new();
    for v in vals {
        payload.extend_from_slice(&0x0a_u32.to_le_bytes());
        match v {
            AuxVal::Array(bytes) => {
                payload.extend_from_slice(&0x02_u32.to_le_bytes());
                payload.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(bytes);
            }
            AuxVal::U32(u) => {
                payload.extend_from_slice(&0x03_u32.to_le_bytes());
                payload.extend_from_slice(&u.to_le_bytes());
            }
        }
    }
    let mut res = Vec::with_capacity(16 + payload.len());
    res.extend_from_slice(&496_u32.to_le_bytes());
    res.extend_from_slice(&0_u32.to_le_bytes());
    res.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    res.extend_from_slice(&0_u32.to_le_bytes());
    res.extend_from_slice(&payload);
    res
}

fn build_dtx_invoke(
    id: u32,
    channel: i32,
    method: &str,
    args: &[AuxVal],
    expects_reply: bool,
) -> Result<Vec<u8>, String> {
    let aux = if args.is_empty() {
        Vec::new()
    } else {
        encode_aux(args)
    };
    let data = ns_archive(Value::String(method.into()))?;
    let total_len = (aux.len() + data.len()) as u32;
    let msg_len = 16 + total_len;

    let mut out = Vec::with_capacity(32 + msg_len as usize);
    // MessageHeader (32 bytes)
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.extend_from_slice(&32_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // fragment_id
    out.extend_from_slice(&1_u16.to_le_bytes()); // fragment_count
    out.extend_from_slice(&msg_len.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes()); // conversation_index
    out.extend_from_slice(&channel.to_le_bytes());
    out.extend_from_slice(&(if expects_reply { 1_u32 } else { 0_u32 }).to_le_bytes());

    // PayloadHeader (16 bytes)
    out.extend_from_slice(&[2, 0, 0, 0]);
    out.extend_from_slice(&(aux.len() as u32).to_le_bytes());
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());

    out.extend_from_slice(&aux);
    out.extend_from_slice(&data);
    Ok(out)
}

async fn read_dtx_reply(conn: &mut TcpConn, expect_id: u32) -> Result<(), String> {
    for _ in 0..32 {
        let mut hdr = [0u8; 32];
        let buf = conn.read_exact(32).await.map_err(|e| e.to_string())?;
        hdr.copy_from_slice(&buf);
        let magic = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        if magic != MAGIC {
            return Err(format!("bad DTX magic 0x{magic:08x}"));
        }
        let frag_id = u16::from_le_bytes([hdr[8], hdr[9]]);
        let frag_cnt = u16::from_le_bytes([hdr[10], hdr[11]]);
        let length = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
        let id = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
        if frag_cnt > 1 && frag_id == 0 {
            continue;
        }
        if length > 16 << 20 {
            return Err(format!("DTX reply too large: {length}"));
        }
        if length > 0 {
            let _ = conn.read_exact(length).await.map_err(|e| e.to_string())?;
        }
        if id == expect_id && (frag_cnt <= 1 || frag_id == frag_cnt - 1) {
            return Ok(());
        }
    }
    Err("DTX reply not received".into())
}

enum LocCmd {
    Set(f64, f64, oneshot::Sender<Result<String, String>>),
    Clear(oneshot::Sender<Result<String, String>>),
}

static LOC_TX: OnceLock<Mutex<Option<mpsc::UnboundedSender<LocCmd>>>> = OnceLock::new();

fn loc_slot() -> &'static Mutex<Option<mpsc::UnboundedSender<LocCmd>>> {
    LOC_TX.get_or_init(|| Mutex::new(None))
}

async fn connect_location_channel(app: &App) -> Result<(TcpConn, u32), String> {
    let mut s = app.device().await?;
    if ensure_ddi(&s, &|_| {}).await? {
        s = app.device().await?;
    }
    let mut conn = s.connect(&[DTSERVICEHUB]).await?;
    let req_chan = build_dtx_invoke(
        1,
        0,
        "_requestChannelWithCode:identifier:",
        &[
            AuxVal::U32(1),
            AuxVal::Array(ns_archive(Value::String(LOC_CHANNEL.into()))?),
        ],
        true,
    )?;
    conn.write_all(&req_chan).await.map_err(|e| e.to_string())?;
    read_dtx_reply(&mut conn, 1).await?;
    Ok((conn, 2))
}

fn spawn_location_worker(app: App) -> mpsc::UnboundedSender<LocCmd> {
    let (tx, mut rx) = mpsc::unbounded_channel::<LocCmd>();
    crate::rt::spawn(async move {
        let mut state: Option<(TcpConn, u32)> = None;
        while let Some(cmd) = rx.recv().await {
            match cmd {
                LocCmd::Set(lat, lon, reply) => {
                    if state.is_none() {
                        match connect_location_channel(&app).await {
                            Ok(c) => state = Some(c),
                            Err(e) => {
                                let _ = reply.send(Err(e));
                                break;
                            }
                        }
                    }
                    let (conn, next_id) = state.as_mut().unwrap();
                    let id = *next_id;
                    *next_id += 1;
                    let res = async {
                        let msg = build_dtx_invoke(
                            id,
                            1,
                            "simulateLocationWithLatitude:longitude:",
                            &[
                                AuxVal::Array(ns_archive(Value::Real(lat))?),
                                AuxVal::Array(ns_archive(Value::Real(lon))?),
                            ],
                            true,
                        )?;
                        conn.write_all(&msg).await.map_err(|e| e.to_string())?;
                        read_dtx_reply(conn, id).await?;
                        Ok::<String, String>(format!("📍 GPS встановлено: {lat:.6}, {lon:.6}"))
                    }
                    .await;
                    if res.is_err() {
                        state = None;
                    }
                    let _ = reply.send(res);
                }
                LocCmd::Clear(reply) => {
                    if let Some((mut conn, id)) = state.take() {
                        let res = async {
                            let msg = build_dtx_invoke(id, 1, "stopLocationSimulation", &[], true)?;
                            conn.write_all(&msg).await.map_err(|e| e.to_string())?;
                            read_dtx_reply(&mut conn, id).await?;
                            Ok::<String, String>("📍 GPS скинуто на реальну геопозицію".into())
                        }
                        .await;
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Ok("📍 Активна підміна GPS вже скинута".into()));
                    }
                    break;
                }
            }
        }
        if let Ok(mut guard) = loc_slot().lock() {
            *guard = None;
        }
    });
    tx
}

pub async fn set_location(app: &App, lat: f64, lon: f64) -> Result<String, String> {
    let tx = {
        let mut guard = loc_slot().lock().map_err(|_| "lock poisoned".to_string())?;
        if let Some(existing) = guard.as_ref() {
            if !existing.is_closed() {
                existing.clone()
            } else {
                let t = spawn_location_worker(app.clone());
                *guard = Some(t.clone());
                t
            }
        } else {
            let t = spawn_location_worker(app.clone());
            *guard = Some(t.clone());
            t
        }
    };
    let (rtx, rrx) = oneshot::channel();
    if tx.send(LocCmd::Set(lat, lon, rtx)).is_err() {
        let t = spawn_location_worker(app.clone());
        if let Ok(mut guard) = loc_slot().lock() {
            *guard = Some(t.clone());
        }
        let (rtx2, rrx2) = oneshot::channel();
        t.send(LocCmd::Set(lat, lon, rtx2)).map_err(|_| "worker closed".to_string())?;
        return rrx2.await.map_err(|_| "worker dropped".to_string())?;
    }
    rrx.await.map_err(|_| "worker dropped".to_string())?
}

pub async fn clear_location(app: &App) -> Result<String, String> {
    let tx = {
        let guard = loc_slot().lock().map_err(|_| "lock poisoned".to_string())?;
        guard.clone()
    };
    if let Some(t) = tx {
        let (rtx, rrx) = oneshot::channel();
        if t.send(LocCmd::Clear(rtx)).is_ok() {
            return rrx.await.map_err(|_| "worker dropped".to_string())?;
        }
    }
    // Even if our worker wasn't running, try stopping via a fresh connection
    let (mut conn, id) = connect_location_channel(app).await?;
    let msg = build_dtx_invoke(id, 1, "stopLocationSimulation", &[], true)?;
    conn.write_all(&msg).await.map_err(|e| e.to_string())?;
    read_dtx_reply(&mut conn, id).await?;
    Ok("📍 GPS скинуто на реальну геопозицію".into())
}
