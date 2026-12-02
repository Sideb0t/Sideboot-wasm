//! The page: a tiny HTTP/1.1 server under a random path, the page's key
//! (other apps and websites on the device can reach a loopback port, but
//! not guess the path), Host checked against the loopback (no DNS
//! rebinding; rootshell's listener takes connections on every address the
//! device has, so this also keeps the network out). Safari opens it (main.rs
//! `open_page`). A file handed to another app (Install to LiveContainer)
//! has an address of its own, see `Share`. The store quits after three
//! minutes without a tap on the page or a task (`IDLE`): rootshell keeps it
//! running behind other apps for as long as it runs (Location Diary Mode).

use serde_json::{json, Value as Json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::app::App;
use crate::install::Options;
use crate::logf;
use crate::net::{TcpListener, TcpStream};
use crate::rt;

const PAGE: &str = include_str!("../ui/sidebot.html");
const APPSTORE_PAGE: &str = include_str!("../ui/appstore.html");
const LOGO: &[u8] = include_bytes!("../assets/sidebot.svg");
const ICON_PNG: &[u8] = include_bytes!("../assets/sidebot-icon.png");
const LC_ICON_PNG: &[u8] = include_bytes!("../assets/livecontainer-icon.png");
const SS_ICON_PNG: &[u8] = include_bytes!("../assets/sidestore-icon.png");
const AS_ICON_PNG: &[u8] = include_bytes!("../assets/altstore-icon.png");
const FD_ICON_PNG: &[u8] = include_bytes!("../assets/flekdeck-icon.png");
/// A request's head must come this soon (browsers open connections ahead
/// of need and may never use them).
const HEAD_WAIT: Duration = Duration::from_secs(15);
/// An upload that sends nothing for this long has stopped.
const BODY_WAIT: Duration = Duration::from_secs(60);
/// How long the store waits without a tap on its page or a task before it
/// quits.
const IDLE: Duration = Duration::from_secs(180);

/// The page's key: the address's path, kept across restarts (main.rs
/// `Running`).
static KEY: Mutex<String> = Mutex::new(String::new());

pub fn set_key(key: &str) {
    *KEY.lock().unwrap_or_else(|e| e.into_inner()) = key.to_string();
}

/// When the page was last used (a tap, an upload) or a task last ran.
static LAST_USE: Mutex<Option<std::time::Instant>> = Mutex::new(None);

fn used() {
    *LAST_USE.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
}

/// Quits the store once it has been idle for `IDLE`.
async fn quit_when_idle(app: App) {
    used();
    loop {
        rt::time::sleep(Duration::from_secs(5)).await;
        if app.busy() {
            used();
            continue;
        }
        let since = LAST_USE.lock().unwrap_or_else(|e| e.into_inner()).map_or(Duration::ZERO, |t| t.elapsed());
        if since >= IDLE {
            logf!("idle for {} minutes: quitting", IDLE.as_secs() / 60);
            crate::state::end(0);
        }
    }
}

/// Serves the page on `listener`: each connection in a task of its own.
pub async fn serve(app: App, listener: TcpListener) {
    let _ = PORT.set(listener.port());
    loop {
        let Ok(stream) = listener.accept().await else { continue };
        let app = app.clone();
        rt::spawn(async move {
            let _ = handle(stream, app).await;
        });
    }
}

async fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &[u8]) -> std::io::Result<()> {
    respond_cached(stream, status, kind, body, "no-store").await
}

/// One send for head and body: each send is a call to rootshell.
async fn respond_cached(stream: &mut TcpStream, status: &str, kind: &str, body: &[u8], cache: &str)
    -> std::io::Result<()>
{
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n", body.len())
        .into_bytes();
    out.extend_from_slice(body);
    stream.write_all(&out).await?;
    stream.flush().await
}

/// One read, or an error once `wait` passed without anything.
async fn read_some(stream: &mut TcpStream, buf: &mut [u8], wait: Duration) -> std::io::Result<usize> {
    rt::time::timeout(wait, stream.read(buf)).await
        .unwrap_or_else(|_| Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "nothing came")))
}

async fn handle(mut stream: TcpStream, app: App) -> std::io::Result<()> {
    let port = PORT.get().copied().unwrap_or(0);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let n = read_some(&mut stream, &mut chunk, HEAD_WAIT).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        if buf.len() > 64 * 1024 {
            return respond(&mut stream, "431 Too Large", "text/plain", b"").await;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request = lines.next().unwrap_or("");
    let mut parts = request.split(' ');
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let mut host = "";
    let mut length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "host" => host = v.trim(),
                "content-length" => length = v.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return respond(&mut stream, "403 Forbidden", "text/plain", b"").await;
    }
    if let (Some(rest), "GET") = (path.strip_prefix("/share/"), method) {
        return send_share(&mut stream, rest).await;
    }
    // Serve SideBot's native UI and /miniapp-* API directly at root (no key prefix needed on localhost)
    let (route_no_q, _) = path.split_once('?').unwrap_or((path, ""));
    let is_root_sidebot = matches!(
        route_no_q,
        "/" | "/sidebot.html" | "/appstore.html" | "/manifest.json"
            | "/sidebot-icon.png" | "/livecontainer-icon.png"
            | "/sidestore-icon.png" | "/altstore-icon.png" | "/flekdeck-icon.png"
            | "/miniapp-state" | "/miniapp-api" | "/miniapp-api/action"
            | "/miniapp-api/state" | "/miniapp-api/status"
            | "/miniapp-api/2fa" | "/miniapp-api/2fa-choice" | "/miniapp-api/revoke"
            | "/miniapp-pairing-export" | "/miniapp-pairing" | "/miniapp-pairing-push" | "/miniapp-upload" | "/miniapp-botlog"
            | "/pair-pc" | "/pair-mac.command" | "/pair-win.bat" | "/icon"
    ) || route_no_q.starts_with("/appstore-api/") || route_no_q.starts_with("/appicon/")
      || route_no_q.starts_with("/app-clip/") || route_no_q.starts_with("/launch/") || route_no_q.starts_with("/launch-api/");
    let rest = path.strip_prefix('/').unwrap_or(path);
    let (key, route) = if is_root_sidebot {
        ("", path)
    } else {
        let (k, r) = rest.find('/').map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
        let known = { let kv = KEY.lock().unwrap_or_else(|e| e.into_inner()); !kv.is_empty() && *kv == k };
        if !known {
            return respond(&mut stream, "404 Not Found", "text/plain", b"").await;
        }
        (k, r)
    };
    let _ = key;
    if route.is_empty() && !is_root_sidebot {
        // The page's address without its last '/': the page's own
        // addresses are relative to it.
        let head = format!("HTTP/1.1 301 Moved Permanently\r\nLocation: /{key}/\r\nContent-Length: 0\r\n\
                            Connection: close\r\n\r\n");
        return stream.write_all(head.as_bytes()).await;
    }
    if method == "POST" && route.starts_with("/api/upload-icon") {
        // A picture for an app's icon (the page sends it square, 512 px).
        if length > 4 << 20 {
            return respond(&mut stream, "413 Too Large", "text/plain", b"").await;
        }
        let mut body = buf[header_end..].to_vec();
        while body.len() < length {
            let n = read_some(&mut stream, &mut chunk, BODY_WAIT).await?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        let reply = match rt::block_in_place(|| crate::icons::save_custom_icon(&body)) {
            Ok(name) => json!({"ok": true, "icon": name, "url": crate::icons::custom_icon_url(&name)}),
            Err(e) => json!({"ok": false, "message": e}),
        };
        return respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await;
    }
    if method == "POST" && route.starts_with("/api/upload") {
        used();
        let reply = upload(&mut stream, &buf[header_end..], length).await;
        used();
        return respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await;
    }
    if method == "POST" && (route == "/miniapp-upload" || route.starts_with("/miniapp-upload?")) {
        used();
        let reply = miniapp_upload(&app, &mut stream, &buf[header_end..], length, false).await;
        used();
        return respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await;
    }
    if method == "POST" && (route == "/miniapp-pairing" || route.starts_with("/miniapp-pairing?")) {
        used();
        let reply = miniapp_upload(&app, &mut stream, &buf[header_end..], length, true).await;
        used();
        return respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await;
    }
    if method == "POST" && (route == "/miniapp-pairing-push" || route.starts_with("/miniapp-pairing-push?")) {
        used();
        if length == 0 || length > 2 << 20 {
            return respond(&mut stream, "400 Bad Request", "application/json", br#"{"ok":false,"text":"Invalid size"}"#).await;
        }
        let mut raw = buf[header_end..].to_vec();
        while raw.len() < length {
            let mut chunk = [0u8; 8192];
            let Ok(n) = read_some(&mut stream, &mut chunk, BODY_WAIT).await else {
                return respond(&mut stream, "408 Request Timeout", "application/json", br#"{"ok":false,"text":"Timeout"}"#).await;
            };
            if n == 0 { break; }
            raw.extend_from_slice(&chunk[..n]);
        }
        let p = crate::pairing::flow::record_path();
        if let Some(dir) = p.parent() { let _ = crate::rootshell::files::make_dirs(dir); }
        let reply = match crate::state::write_private(&p, &raw) {
            Ok(()) => {
                crate::rootshell::osc::notify("SideBot", "✅ Файл парингу отримано з ПК!");
                json!({ "ok": true, "pairing_path": p.display().to_string(), "text": "✅ Pairing saved!" })
            }
            Err(e) => json!({ "ok": false, "text": format!("Save error: {e}") }),
        };
        return respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await;
    }
    if length > 1 << 20 {
        return respond(&mut stream, "413 Too Large", "text/plain", b"").await;
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < length {
        let n = read_some(&mut stream, &mut chunk, BODY_WAIT).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let (route, query) = route.split_once('?').unwrap_or((route, ""));
    match (method, route) {
        ("GET", "/icon") => {
            let url = query.split('&').find_map(|p| p.strip_prefix("u=")).map(percent_decode).unwrap_or_default();
            let size = query.split('&').find_map(|p| p.strip_prefix("s=")).and_then(|v| v.parse().ok())
                .unwrap_or(crate::icons::ICON);
            match crate::icons::get(&crate::store::client(), &url, size).await {
                Ok(bytes) => respond_cached(&mut stream, "200 OK", crate::icons::kind(&bytes), &bytes,
                                            "private, max-age=604800").await,
                Err(_) => respond(&mut stream, "404 Not Found", "text/plain", b"").await,
            }
        }
        ("GET", r) if r.starts_with("/appicon/") => {
            let bundle = percent_decode(r.trim_start_matches("/appicon/").trim_end_matches(".png"));
            let installed = crate::install::installed();
            let found = installed.iter().find(|i| i.bundle_id == bundle);
            let mut bytes_opt = None;
            if let Some(inst) = found {
                for cand in [inst.icon_url.as_str(), &format!("ipa:{}", inst.ipa_path)] {
                    if !cand.is_empty() {
                        if let Ok(b) = crate::icons::get(&crate::store::client(), cand, crate::icons::ICON).await {
                            bytes_opt = Some(b);
                            break;
                        }
                    }
                }
            }
            match bytes_opt {
                Some(bytes) => respond_cached(&mut stream, "200 OK", crate::icons::kind(&bytes), &bytes, "private, max-age=604800").await,
                None => respond(&mut stream, "404 Not Found", "text/plain", b"").await,
            }
        }
        ("GET", r) | ("POST", r) if r.starts_with("/app-clip/") && r.ends_with(".mobileconfig") => {
            let b_raw = percent_decode(r.trim_start_matches("/app-clip/").trim_end_matches(".mobileconfig"));
            let mut jit = query.split('&').any(|p| p == "jit=1");
            let mut custom_name = query.split('&').find_map(|p| p.strip_prefix("name=")).map(|v| percent_decode(&v.replace('+', " "))).unwrap_or_default();
            let mut custom_icon: Option<Vec<u8>> = None;
            if method == "POST" && !body.is_empty() {
                let form_s = String::from_utf8_lossy(&body);
                for pair in form_s.split('&') {
                    if let Some((k, v)) = pair.split_once('=') {
                        let val = percent_decode(&v.replace('+', " "));
                        match k {
                            "name" => if !val.trim().is_empty() { custom_name = val.trim().to_string(); },
                            "jit" => jit = val == "1",
                            "icon_b64" => {
                                let raw_b64 = val.split_once(',').map(|x| x.1).unwrap_or(&val).trim();
                                if !raw_b64.is_empty() {
                                    use base64::Engine;
                                    if let Ok(dec) = base64::engine::general_purpose::STANDARD.decode(raw_b64) {
                                        custom_icon = Some(dec);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            let installed = crate::install::installed();
            let inst = installed.iter().find(|i| i.bundle_id == b_raw || i.original_id == b_raw);
            let lbl = inst.map(|i| i.name.as_str()).filter(|s| !s.is_empty()).unwrap_or(&b_raw);
            let port = PORT.get().copied().unwrap_or(0);
            let url = format!(
                "http://127.0.0.1:{port}/launch/{}{}",
                percent_encode(&b_raw),
                if jit { "?jit=1" } else { "" }
            );
            let mut ic_bytes: Option<Vec<u8>> = custom_icon;
            if ic_bytes.is_none() {
                if let Some(i) = inst {
                    for cand in [i.icon_url.as_str(), &format!("ipa:{}", i.ipa_path)] {
                        if !cand.is_empty() {
                            if let Ok(b) = crate::icons::get(&crate::store::client(), cand, crate::icons::ICON).await {
                                ic_bytes = Some(b);
                                break;
                            }
                        }
                    }
                }
            }
            let ic = ic_bytes.unwrap_or_else(|| ICON_PNG.to_vec());
            let clean_id: String = b_raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' }).collect();
            let clip_lbl = if !custom_name.trim().is_empty() {
                custom_name.trim().chars().take(40).collect::<String>()
            } else if jit {
                format!("{} ⚡JIT", lbl.chars().take(34).collect::<String>())
            } else {
                format!("{} ✦", lbl.chars().take(38).collect::<String>())
            };
            let mut wc = plist::Dictionary::new();
            wc.insert("FullScreen".into(), plist::Value::Boolean(true));
            wc.insert("IgnoreManifestScope".into(), plist::Value::Boolean(true));
            wc.insert("IsRemovable".into(), plist::Value::Boolean(true));
            wc.insert("Label".into(), plist::Value::String(clip_lbl));
            wc.insert("PayloadDescription".into(), plist::Value::String(lbl.to_string()));
            wc.insert("PayloadDisplayName".into(), plist::Value::String(lbl.to_string()));
            wc.insert("PayloadIdentifier".into(), plist::Value::String(format!("com.sidebot.appclip.{clean_id}")));
            wc.insert("PayloadType".into(), plist::Value::String("com.apple.webClip.managed".into()));
            wc.insert("PayloadUUID".into(), plist::Value::String(uuid::Uuid::new_v4().to_string().to_uppercase()));
            wc.insert("PayloadVersion".into(), plist::Value::Integer(1.into()));
            wc.insert("Precomposed".into(), plist::Value::Boolean(true));
            wc.insert("URL".into(), plist::Value::String(url));
            wc.insert("Icon".into(), plist::Value::Data(ic));
            let mut prof = plist::Dictionary::new();
            prof.insert("PayloadContent".into(), plist::Value::Array(vec![plist::Value::Dictionary(wc)]));
            prof.insert("PayloadDisplayName".into(), plist::Value::String(lbl.to_string()));
            prof.insert("PayloadIdentifier".into(), plist::Value::String(format!("com.sidebot.appclip.prof.{clean_id}")));
            prof.insert("PayloadRemovalDisallowed".into(), plist::Value::Boolean(false));
            prof.insert("PayloadType".into(), plist::Value::String("Configuration".into()));
            prof.insert("PayloadUUID".into(), plist::Value::String(uuid::Uuid::new_v4().to_string().to_uppercase()));
            prof.insert("PayloadVersion".into(), plist::Value::Integer(1.into()));
            let mut out = Vec::new();
            let _ = plist::to_writer_xml(&mut out, &plist::Value::Dictionary(prof));
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-apple-aspen-config\r\nContent-Disposition: attachment; filename=\"{clean_id}.mobileconfig\"\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                out.len()
            );
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(&out).await
        }
        ("GET", r) if r.starts_with("/launch-api/") => {
            let b_raw = percent_decode(r.trim_start_matches("/launch-api/"));
            let job_id = query.split('&').find_map(|p| p.strip_prefix("job=")).map(percent_decode).unwrap_or_default();
            let want_jit = query.split('&').any(|p| p == "jit=1");
            let reply = if !job_id.is_empty() {
                let map = LAUNCH_JOBS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(j) = map.get(&job_id) {
                    json!({ "ok": true, "status": j.status, "pct": j.pct, "text": j.text, "scheme": j.scheme })
                } else {
                    json!({ "ok": true, "status": "failed", "pct": 0, "text": "not found", "scheme": "" })
                }
            } else {
                let installed = crate::install::installed();
                let inst = installed.iter().find(|i| i.bundle_id == b_raw || i.original_id == b_raw).cloned();
                match inst {
                    None => json!({ "ok": false, "text": "App not found" }),
                    Some(inst) => {
                        let dis: Vec<String> = crate::state::settings()["disabled_apps"].as_array().cloned().unwrap_or_default()
                            .into_iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
                        let is_disabled = dis.iter().any(|x| x == &inst.bundle_id || x == &inst.original_id);
                        if !is_disabled && !want_jit {
                            let sch = resolve_url_scheme(&inst.ipa_path);
                            json!({ "ok": true, "status": "done", "pct": 100, "text": "Ready!", "scheme": if sch.is_empty() { "".into() } else { format!("{sch}://") } })
                        } else {
                            let jid = format!("{}", LAUNCH_SEQ.fetch_add(1, Ordering::Relaxed));
                            {
                                let mut map = LAUNCH_JOBS.lock().unwrap_or_else(|e| e.into_inner());
                                map.insert(jid.clone(), LaunchJob { status: "running".into(), pct: 12, text: format!("⏳ {}...", inst.name), scheme: String::new() });
                            }
                            let app2 = app.clone();
                            let jid2 = jid.clone();
                            rt::spawn(async move {
                                launch_worker(app2, inst, is_disabled, want_jit, jid2).await;
                            });
                            json!({ "ok": true, "status": "started", "job": jid })
                        }
                    }
                }
            };
            respond(&mut stream, "200 OK", "application/json; charset=utf-8", reply.to_string().as_bytes()).await
        }
        ("GET", r) if r.starts_with("/launch/") => {
            let b_raw = percent_decode(r.trim_start_matches("/launch/"));
            let jit = query.split('&').any(|p| p == "jit=1");
            let installed = crate::install::installed();
            let inst = installed.iter().find(|i| i.bundle_id == b_raw || i.original_id == b_raw);
            let title = inst.map(|i| i.name.as_str()).filter(|s| !s.is_empty()).unwrap_or(&b_raw);
            let title_esc = html_escape(title);
            let ic_url = format!("/appicon/{}.png", percent_encode(&b_raw));
            let b_json = serde_json::to_string(&b_raw).unwrap_or_else(|_| "\"\"".into());
            let jq = if jit { "\"?jit=1\"" } else { "\"\"" };
            let page = format!(r##"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<title>{title_esc}</title>
<style>
*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;background:#050811;color:#fff;font-family:-apple-system,BlinkMacSystemFont,sans-serif;display:flex;align-items:center;justify-content:center;padding:24px}}
.card{{width:100%;max-width:340px;background:rgba(14,21,38,.92);border:1px solid rgba(56,189,248,.45);border-radius:28px;padding:28px 22px;text-align:center;box-shadow:0 0 38px rgba(14,165,233,.25)}}
.ic{{width:84px;height:84px;border-radius:22px;object-fit:cover;box-shadow:0 8px 28px rgba(0,229,255,.35);margin-bottom:14px;border:1px solid rgba(56,189,248,.5)}}
.nm{{font-size:20px;font-weight:700;margin-bottom:6px}}
.st{{font-size:13px;color:#94a3b8;min-height:20px;margin-bottom:16px}}
.bar{{height:8px;border-radius:999px;background:rgba(255,255,255,.08);overflow:hidden;border:1px solid rgba(56,189,248,.25)}}
.fill{{height:100%;width:12%;background:linear-gradient(90deg,#0ea5e9,#22d3ee,#38bdf8);border-radius:999px;transition:width .35s ease;box-shadow:0 0 14px #22d3ee}}
.btn{{display:none;margin-top:18px;padding:12px 18px;border-radius:14px;background:linear-gradient(135deg,#0284c7,#06b6d4);color:#fff;text-decoration:none;font-weight:700;font-size:14px}}
</style></head><body>
<div class="card">
<img class="ic" src="{ic_url}" onerror="this.src='/sidebot-icon.png'">
<div class="nm">{title_esc}</div>
<div class="st" id="st">SideBot Switch...</div>
<div class="bar"><div class="fill" id="fl"></div></div>
<a class="btn" id="ob" href="#">Open {title_esc}</a>
</div>
<script>
var b={b_json};
var jq={jq};
var st=document.getElementById('st'),fl=document.getElementById('fl'),ob=document.getElementById('ob');
function finish(r){{
  fl.style.width='100%';
  st.textContent=r.text||'Ready!';
  if(r.scheme){{ ob.href=r.scheme; ob.style.display='block'; setTimeout(function(){{ location.href=r.scheme; }},250); }}
}}
fetch('/launch-api/'+encodeURIComponent(b)+jq).then(function(r){{return r.json();}}).then(function(r){{
  if(r.status==='done'){{ finish(r); return; }}
  if(r.status==='started'&&r.job){{
    var tm=setInterval(function(){{
      fetch('/launch-api/'+encodeURIComponent(b)+'?job='+encodeURIComponent(r.job)).then(function(x){{return x.json();}}).then(function(j){{
        if(j.pct) fl.style.width=j.pct+'%';
        if(j.text) st.textContent=j.text;
        if(j.status==='done'){{ clearInterval(tm); finish(j); }}
        else if(j.status==='failed'){{ clearInterval(tm); st.style.color='#f87171'; }}
      }});
    }},700);
  }} else {{ st.textContent=r.text||'Error'; st.style.color='#f87171'; }}
}});
</script></body></html>"##);
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", page.as_bytes()).await
        }
        ("GET", "/") | ("GET", "/sidebot.html") => respond(&mut stream, "200 OK", "text/html; charset=utf-8", PAGE.as_bytes()).await,
        ("GET", "/appstore.html") => respond(&mut stream, "200 OK", "text/html; charset=utf-8", APPSTORE_PAGE.as_bytes()).await,
        ("GET", "/manifest.json") => respond(&mut stream, "200 OK", "application/json", br#"{"name":"SideBot","short_name":"SideBot","display":"standalone","start_url":"/sidebot.html"}"#).await,
        ("GET", "/logo.svg") => respond(&mut stream, "200 OK", "image/svg+xml", LOGO).await,
        ("GET", "/sidebot-icon.png") => respond(&mut stream, "200 OK", "image/png", ICON_PNG).await,
        ("GET", "/livecontainer-icon.png") => respond(&mut stream, "200 OK", "image/png", LC_ICON_PNG).await,
        ("GET", "/sidestore-icon.png") => respond(&mut stream, "200 OK", "image/png", SS_ICON_PNG).await,
        ("GET", "/altstore-icon.png") => respond(&mut stream, "200 OK", "image/png", AS_ICON_PNG).await,
        ("GET", "/flekdeck-icon.png") => respond(&mut stream, "200 OK", "image/png", FD_ICON_PNG).await,
        ("GET", "/miniapp-state") | ("POST", "/miniapp-api/state") => {
            used();
            let s = json!({ "ok": true, "state": crate::sidebot_bridge::build_state(&app) });
            respond(&mut stream, "200 OK", "application/json", s.to_string().as_bytes()).await
        }
        ("POST", "/miniapp-api") | ("POST", "/miniapp-api/action") => {
            used();
            let request: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
            let reply = crate::sidebot_bridge::handle_action(&app, &request).await;
            respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await
        }
        ("GET", "/miniapp-api/status") | ("POST", "/miniapp-api/status") => {
            used();
            let reply = crate::sidebot_bridge::job_status(&app);
            respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await
        }
        ("POST", "/miniapp-api/2fa") | ("POST", "/miniapp-api/2fa-choice") | ("POST", "/miniapp-api/revoke") => {
            used();
            let request: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
            let val = request["choice"].as_str().filter(|s| !s.is_empty())
                .or_else(|| request["code"].as_str().filter(|s| !s.is_empty()))
                .unwrap_or("").to_string();
            let snap = app.snapshot();
            if let Some(ask_id) = snap["question"]["id"].as_u64() {
                app.answer(ask_id, if val.is_empty() { None } else { Some(val) });
            }
            respond(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await
        }
        ("GET", "/pair-pc") => {
            let html = r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>SideBot USB Pairing</title>
<style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#070b14;color:#e2e8f0;font-family:-apple-system,system-ui,sans-serif;padding:20px}
.card{max-width:440px;width:100%;background:rgba(15,23,42,.88);border:1px solid rgba(56,189,248,.35);border-radius:24px;padding:28px;box-shadow:0 20px 50px rgba(0,0,0,.6),0 0 30px rgba(56,189,248,.12);text-align:center}
h1{margin:0 0 8px;font-size:22px;color:#fff}p{margin:0 0 22px;font-size:14px;color:#94a3b8;line-height:1.5}
.btn{display:block;width:100%;box-sizing:border-box;padding:14px 18px;margin-bottom:12px;border-radius:14px;text-decoration:none;font-weight:700;font-size:15px;color:#fff;background:linear-gradient(135deg,#0284c7,#2563eb);box-shadow:0 8px 20px rgba(37,99,235,.35)}
.btn.win{background:rgba(255,255,255,.08);border:1px solid rgba(255,255,255,.16);box-shadow:none}</style></head>
<body><div class="card"><h1>SideBot USB Pairing</h1><p>1. Connect iPhone via USB &amp; tap Trust.<br>2. Download &amp; double-click for your system — pairing will fly straight to your iPhone.</p>
<a class="btn" id="macBtn" href="/pair-mac.command">Download for macOS (.command)</a>
<a class="btn win" id="winBtn" href="/pair-win.bat">Download for Windows (.bat)</a></div>
<script>var h=encodeURIComponent(location.host);document.getElementById('macBtn').href='/pair-mac.command?host='+h;document.getElementById('winBtn').href='/pair-win.bat?host='+h;</script></body></html>"#;
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", html.as_bytes()).await
        }
        ("GET", p) if p.starts_with("/pair-mac.command") => {
            let host = route.split("host=").nth(1).unwrap_or("127.0.0.1:49152").split('&').next().unwrap_or("127.0.0.1:49152").replace("%3A", ":");
            let script = format!("#!/bin/bash\ncurl -fsSL https://raw.githubusercontent.com/Sideb0t/Sideboot-wasm/main/docs/pair.py -o /tmp/sidebot_pair.py && python3 /tmp/sidebot_pair.py http://{host}/miniapp-pairing-push\nread -p 'Press Enter to close...'\n");
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"SideBot-Pair.command\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", script.len());
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(script.as_bytes()).await;
            Ok(())
        }
        ("GET", p) if p.starts_with("/pair-win.bat") => {
            let host = route.split("host=").nth(1).unwrap_or("127.0.0.1:49152").split('&').next().unwrap_or("127.0.0.1:49152").replace("%3A", ":");
            let script = format!("@echo off\r\ncurl -fsSL https://raw.githubusercontent.com/Sideb0t/Sideboot-wasm/main/docs/pair.py -o \"%TEMP%\\sidebot_pair.py\" && python \"%TEMP%\\sidebot_pair.py\" http://{host}/miniapp-pairing-push\r\npause\r\n");
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"SideBot-Pair.bat\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", script.len());
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(script.as_bytes()).await;
            Ok(())
        }
        ("GET", "/miniapp-botlog") => {
            used();
            let rep = crate::doctor::report(false).await;
            respond(&mut stream, "200 OK", "text/plain; charset=utf-8", rep.as_bytes()).await
        }
        ("GET", "/miniapp-pairing-export") => {
            if let Ok(exp) = app.export_pairing() {
                if let Some(b64) = exp["base64"].as_str().or_else(|| exp["data"].as_str()) {
                    if let Ok(raw) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64) {
                        let name = exp["name"].as_str().unwrap_or("SideBot-Pairing.plist");
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/x-plist\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            raw.len()
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        return stream.write_all(&raw).await;
                    }
                }
            }
            respond(&mut stream, "404 Not Found", "text/plain", b"No pairing file").await
        }
        ("POST", r) if r.starts_with("/appstore-api/") => {
            used();
            let ep = r.trim_start_matches("/appstore-api/");
            let request: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
            let reply = crate::sidebot_bridge::handle_appstore(&app, ep, &request).await;
            respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await
        }
        // Another run's check that this store answers (main.rs).
        ("GET", "/api/ping") => {
            let s = json!({"boot": crate::app::boot_id(), "busy": app.busy()}).to_string();
            respond(&mut stream, "200 OK", "application/json", s.as_bytes()).await
        }
        ("GET", "/api/state") => {
            let s = app.snapshot();
            respond(&mut stream, "200 OK", "application/json", s.to_string().as_bytes()).await
        }
        ("GET", "/api/catalog") => {
            let s = app.catalog().to_string();
            respond(&mut stream, "200 OK", "application/json", s.as_bytes()).await
        }
        // A tap or a key on the page (sent at most every 20 s): in use.
        ("POST", "/api/use") => {
            used();
            respond(&mut stream, "200 OK", "application/json", b"{}").await
        }
        ("POST", "/api/action") => {
            let request: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
            let reply = action(&app, &request).await;
            respond(&mut stream, "200 OK", "application/json", reply.to_string().as_bytes()).await
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", b"").await,
    }
}

/// Add IPA: the page sends the file's bytes as the request body. They go
/// straight to ~/.sidebot/ipas/ (never all in memory), 4 MiB at a time,
/// then the app inside is read for the install sheet.
async fn upload(stream: &mut TcpStream, first: &[u8], length: usize) -> Json {
    use std::io::Write;
    const PIECE: usize = 4 << 20;
    let fail = |m: &str| json!({"ok": false, "message": m});
    if length == 0 {
        return fail("The file is empty.");
    }
    let started = std::time::Instant::now();
    let dir = crate::state::path("ipas");
    let _ = crate::rootshell::files::make_dirs(&dir);
    let path = dir.join(format!("added-{}.ipa", hex::encode(rand::random::<[u8; 6]>())));
    let Ok(mut file) = std::fs::File::create(&path) else { return fail("Cannot save the file.") };
    let mut piece = vec![0u8; PIECE];
    let mut filled = first.len().min(length);
    piece[..filled].copy_from_slice(&first[..filled]);
    let mut received = filled;
    let mut saved = true;
    while received < length {
        let want = (PIECE - filled).min(length - received);
        let n = read_some(stream, &mut piece[filled..filled + want], BODY_WAIT).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        filled += n;
        received += n;
        if filled == PIECE {
            saved = rt::block_in_place(|| file.write_all(&piece)).is_ok();
            filled = 0;
            if !saved {
                break;
            }
            // A big upload is use too: before, only its start counted, and
            // one that took longer than `IDLE` quit the store under it.
            used();
        }
    }
    if saved && filled > 0 {
        saved = rt::block_in_place(|| file.write_all(&piece[..filled])).is_ok();
    }
    drop(file);
    if !saved {
        let _ = std::fs::remove_file(&path);
        return fail("Cannot save the file (is the device full?).");
    }
    if received < length {
        let _ = std::fs::remove_file(&path);
        return fail("The upload stopped before the end.");
    }
    let secs = started.elapsed().as_secs_f64();
    match rt::block_in_place(|| crate::sign::bundle::peek(&path)) {
        Ok(info) => {
            logf!("upload: {} {} ({} MB in {secs:.1} s)", info.id, info.version, length / 1_000_000);
            json!({"ok": true, "path": path.to_string_lossy(), "name": info.name, "bundle_id": info.id,
                   "version": info.version, "size": length, "icon_url": crate::icons::ipa_icon_url(&path),
                   "info": {"extensions": info.extensions, "removable": info.removable}})
        }
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            fail(&e)
        }
    }
}

/// The port the page is served on (for the addresses of shared files).
static PORT: OnceLock<u16> = OnceLock::new();

/// What a share has sent: the bytes of its latest request, and whether one
/// request got the whole file.
#[derive(Default)]
struct Sent {
    bytes: AtomicU64,
    whole: AtomicBool,
}

/// Shared files by their random id: the file and its size.
type Shares = Mutex<HashMap<String, (std::path::PathBuf, u64, Arc<Sent>)>>;
static SHARES: std::sync::LazyLock<Shares> = std::sync::LazyLock::new(Default::default);

/// A file handed to another app on this device by address (Install to
/// LiveContainer: LiveContainer downloads it like any other IPA). Served at
/// /share/<128-bit random>/<file name> to whoever asks 127.0.0.1 for it,
/// without the page's token, until dropped.
pub struct Share {
    id: String,
    name: String,
    size: u64,
    sent: Arc<Sent>,
}

impl Share {
    pub fn new(path: &std::path::Path) -> Result<Share, String> {
        let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        let id = hex::encode(rand::random::<[u8; 16]>());
        let sent = Arc::new(Sent::default());
        SHARES.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), (path.to_path_buf(), size, sent.clone()));
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Ok(Share { id, name, size, sent })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/share/{}/{}", PORT.get().copied().unwrap_or(0), self.id, self.name)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn sent(&self) -> u64 {
        self.sent.bytes.load(Ordering::Relaxed)
    }

    pub fn done(&self) -> bool {
        self.sent.whole.load(Ordering::Relaxed)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        SHARES.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

/// Answers a share's address with the file, read a mebibyte at a time.
async fn send_share(stream: &mut TcpStream, rest: &str) -> std::io::Result<()> {
    let id = rest.split('/').next().unwrap_or("");
    let found = SHARES.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned();
    let Some((path, size, sent)) = found else {
        return respond(stream, "404 Not Found", "text/plain", b"").await;
    };
    let mut file = std::fs::File::open(&path)?;
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\n\
                        Cache-Control: no-store\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await?;
    let mut piece = vec![0u8; 1 << 20];
    let mut done = 0u64;
    sent.bytes.store(0, Ordering::Relaxed);
    while done < size {
        let n = rt::block_in_place(|| crate::rootshell::files::read_full(&mut file, &mut piece))?;
        if n == 0 {
            break;
        }
        stream.write_all(&piece[..n]).await?;
        done += n as u64;
        sent.bytes.store(done, Ordering::Relaxed);
        used();
    }
    stream.flush().await?;
    if done == size {
        sent.whole.store(true, Ordering::Relaxed);
    }
    Ok(())
}

/// The install sheet's App ID choice: one picked from the list, or a
/// custom one typed (checked, the team appended).
fn reuse(app: &App, r: &Json) -> Result<crate::install::Reuse, String> {
    let custom = s(r, "custom_id");
    let pick = if custom.trim().is_empty() {
        r.get("reuse_id").and_then(Json::as_str).filter(|s| !s.is_empty()).map(str::to_string)
    } else {
        Some(app.custom_app_id(&custom)?)
    };
    Ok(crate::install::Reuse { pick, extensions: r.get("reuse_extensions").and_then(Json::as_bool).unwrap_or(false) })
}

fn options(r: &Json) -> Options {
    Options {
        remove_extensions: r.get("remove_extensions").and_then(Json::as_bool).unwrap_or(false),
        increased_memory: r.get("increased_memory").and_then(Json::as_bool).unwrap_or(false),
        icon: s(r, "icon"),
    }
}

/// Decodes %XX escapes (as encodeURIComponent writes them).
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(hi), Some(lo)) => {
                out.push(hi << 4 | lo);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A share answers with the whole file while it lives, counts it, and
    /// is gone once dropped (fetched from a thread of the test's own).
    #[test]
    fn shares_a_file_once_asked() {
        let path = crate::state::scratch("share.ipa");
        let data: Vec<u8> = (0..(3 << 20) + 123).map(|i: u32| (i * 7 + i / 991) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let share = Share::new(&path).unwrap();
        assert!(share.url().ends_with(&format!("/share/{}/{}", share.id, share.name)));
        let fetch = |rest: String| rt::block_on(async move {
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let listener = TcpListener::bind(port).unwrap();
            let client = std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
                c.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
                let mut got = Vec::new();
                c.read_to_end(&mut got).unwrap();
                got
            });
            let mut stream = listener.accept().await.unwrap();
            send_share(&mut stream, &rest).await.unwrap();
            drop(stream);
            client.join().unwrap()
        });
        let got = fetch(format!("{}/x.ipa", share.id));
        let end = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8_lossy(&got[..end]);
        assert!(head.starts_with("HTTP/1.1 200") && head.contains(&format!("Content-Length: {}", data.len())), "{head}");
        assert!(got[end..] == data[..]);
        assert!(share.done() && share.sent() == data.len() as u64);
        let id = share.id.clone();
        drop(share);
        assert!(fetch(format!("{id}/x.ipa")).starts_with(b"HTTP/1.1 404"));
        let _ = std::fs::remove_file(&path);
    }

    /// An upload counts as use while its bytes come, not only at its start
    /// (a slow big one let the store quit under it); one that is no IPA is
    /// refused (sent from a thread of the test's own).
    #[test]
    fn a_big_upload_is_use_while_it_comes() {
        let data: Vec<u8> = (0..(9 << 20) + 77).map(|i: u32| (i * 13 + i / 4093) as u8).collect();
        let sent = data.clone();
        *LAST_USE.lock().unwrap() = None;
        let reply = rt::block_on(async move {
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let listener = TcpListener::bind(port).unwrap();
            let client = std::thread::spawn(move || {
                use std::io::Write;
                let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
                c.write_all(&sent).unwrap();
            });
            let mut stream = listener.accept().await.unwrap();
            let reply = upload(&mut stream, &[], data.len()).await;
            client.join().unwrap();
            reply
        });
        assert!(LAST_USE.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_secs(60)));
        // Not an IPA: refused, and its file is gone.
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["message"], "This file is not an IPA.");
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(super::percent_decode("https%3A%2F%2Fa.b%2Fx%20y.png"), "https://a.b/x y.png");
        assert_eq!(super::percent_decode("100%"), "100%");
        assert_eq!(super::percent_decode("%zz%4"), "%zz%4");
    }
}

fn s(v: &Json, k: &str) -> String {
    v.get(k).and_then(Json::as_str).unwrap_or("").to_string()
}

async fn action(app: &App, r: &Json) -> Json {
    let name = s(r, "action");
    let ok = |msg: &str| json!({"ok": true, "message": msg});
    let fail = |msg: String| json!({"ok": false, "message": msg});
    if name != "answer" {
        logf!("page: {name}");
    }
    match name.as_str() {
        "check" => {
            if let Err(e) = app.check_route().await {
                return fail(e);
            }
            if crate::pairing::flow::load_record().is_some() {
                if let Err(e) = app.device().await {
                    return fail(e);
                }
                // What is on the device (whether LiveContainer is, for one).
                app.load_device_apps().await.ok();
            }
            ok("connected")
        }
        "pair" => {
            app.spawn("Pairing", Some(json!({"action": "pair"})), |a| async move { a.pair().await });
            ok("started")
        }
        "login" => {
            let (email, password) = (s(r, "email"), s(r, "password"));
            if email.is_empty() || password.is_empty() {
                return fail("Enter your Apple ID email and password".into());
            }
            app.spawn("Signing in", None, move |a| async move { a.login(email, password).await });
            ok("started")
        }
        "sign_out" => { app.sign_out().await; ok("signed out") }
        "answer" => {
            let id = r.get("id").and_then(Json::as_u64).unwrap_or(0);
            let value = r.get("value").and_then(Json::as_str).map(str::to_string);
            app.answer(id, value);
            ok("")
        }
        "dismiss" => { app.dismiss_task(); ok("") }
        "catalog_refresh" => { app.refresh_catalog(); ok("") }
        "source_add" => match app.add_source(&s(r, "url")) { Ok(()) => ok("added"), Err(e) => fail(e) },
        "source_remove" => { app.remove_source(&s(r, "url")); ok("removed") }
        "install" => {
            let key = s(r, "key");
            let version = r.get("version").and_then(Json::as_u64).unwrap_or(0) as usize;
            let reuse = match reuse(app, r) { Ok(reuse) => reuse, Err(e) => return fail(e) };
            let opts = options(r);
            let title = s(r, "name");
            app.spawn(&format!("Installing {title}"), Some(r.clone()),
                           move |a| async move { a.install_version(&key, version, opts, reuse).await });
            ok("started")
        }
        "install_local" => {
            let path = s(r, "path");
            let reuse = match reuse(app, r) { Ok(reuse) => reuse, Err(e) => return fail(e) };
            let opts = options(r);
            app.spawn(&format!("Installing {}", s(r, "name")), Some(r.clone()),
                           move |a| async move { a.install_local(&path, opts, reuse).await });
            ok("started")
        }
        "lc_install" => {
            let key = s(r, "key");
            let version = r.get("version").and_then(Json::as_u64).unwrap_or(0) as usize;
            app.spawn(&format!("{} to LiveContainer", s(r, "name")), Some(r.clone()),
                      move |a| async move { a.lc_install(&key, version).await });
            ok("started")
        }
        "lc_install_local" => {
            let path = s(r, "path");
            app.spawn(&format!("{} to LiveContainer", s(r, "name")), Some(r.clone()),
                           move |a| async move { a.lc_install_local(&path).await });
            ok("started")
        }
        "app_options" => {
            let (id, name) = (s(r, "bundle_id"), s(r, "name"));
            let memory = r.get("increased_memory").and_then(Json::as_bool).unwrap_or(false);
            let icon = r.get("icon").and_then(Json::as_str);
            match app.set_app_options(&id, memory, icon) {
                Ok(true) => {
                    app.spawn(&format!("Signing {name} again"), Some(json!({"action": "sign_again", "bundle_id": id,
                        "name": name})), move |a| async move { a.sign_again(&id).await });
                    ok("started")
                }
                Ok(false) => ok(&format!("Saved: {name} gets it with its next update. SideBot no longer has its IPA \
                                          and downloads nothing for this.")),
                Err(e) => fail(e),
            }
        }
        "sign_again" => {
            let id = s(r, "bundle_id");
            app.spawn(&format!("Signing {} again", s(r, "name")), Some(r.clone()),
                           move |a| async move { a.sign_again(&id).await });
            ok("started")
        }
        "clear_cache" => ok(&app.clear_cache()),
        "clear_ipas" => ok(&app.clear_ipas()),
        "cache_size" => {
            let (cache, ipas) = app.cache_sizes();
            json!({"ok": true, "cache": cache, "ipas": ipas})
        }
        "refresh" => {
            let id = s(r, "bundle_id");
            app.spawn(&format!("Refreshing {}", s(r, "name")), Some(r.clone()), move |a| async move { a.refresh_app(&id).await });
            ok("started")
        }
        "refresh_all" => { app.spawn("Refreshing all apps", Some(r.clone()), |a| async move { a.refresh_all().await }); ok("started") }
        "delete" => {
            let id = s(r, "bundle_id");
            app.spawn(&format!("Deleting {}", s(r, "name")), Some(r.clone()), move |a| async move { a.delete_app(&id).await });
            ok("started")
        }
        "jit" => {
            let id = s(r, "bundle_id");
            app.spawn(&format!("JIT for {}", s(r, "name")), Some(r.clone()), move |a| async move { a.enable_jit(&id).await });
            ok("started")
        }
        "app_ids" => match app.load_app_ids().await { Ok(()) => ok(""), Err(e) => fail(e) },
        "check_self_update" => match app.check_self_update().await { Ok(()) => ok(""), Err(e) => fail(e) },
        "check_updates" => match app.check_updates().await { Ok(()) => ok(""), Err(e) => fail(e) },
        "ipa_info" => {
            let version = r.get("version").and_then(Json::as_u64).unwrap_or(0) as usize;
            match app.ipa_info(&s(r, "key"), version).await { Ok(info) => json!({"ok": true, "info": info}), Err(e) => fail(e) }
        }
        "set_channel" => match app.set_channel(&s(r, "bundle_id"), &s(r, "channel")) { Ok(m) => ok(&m), Err(e) => fail(e) },
        "anisette" => match app.set_anisette(&s(r, "url")).await { Ok(m) => ok(&m), Err(e) => fail(e) },
        "anisette_add" => match app.add_anisette(&s(r, "url")).await { Ok(m) => ok(&m), Err(e) => fail(e) },
        "anisette_remove" => { app.remove_anisette(&s(r, "url")); ok("removed") }
        "update_app" => {
            let id = s(r, "bundle_id");
            app.spawn(&format!("Updating {}", s(r, "name")), Some(r.clone()), move |a| async move { a.update_app(&id).await });
            ok("started")
        }
        "update_all" => { app.spawn("Updating apps", Some(r.clone()), |a| async move { a.update_all().await }); ok("started") }
        "update" => { app.spawn("Updating SideBot", Some(r.clone()), |a| async move { a.update().await }); ok("started") }
        "place_pairing" => {
            let id = s(r, "bundle_id");
            app.spawn("Pairing file", Some(r.clone()), move |a| async move { a.place_pairing(&id).await });
            ok("started")
        }
        "export_pairing" => match app.export_pairing() { Ok(file) => json!({"ok": true, "file": file}), Err(e) => fail(e) },
        "certificates" => match app.certificates().await { Ok(list) => json!({"ok": true, "list": list}), Err(e) => fail(e) },
        "revoke_certificate" => {
            let serial = s(r, "serial");
            app.spawn("Revoking a certificate", Some(r.clone()), move |a| async move { a.revoke_certificate(&serial).await });
            ok("started")
        }
        "export_certificate" => {
            app.spawn("Exporting the certificate", Some(r.clone()), |a| async move {
                let file = a.export_certificate().await?;
                a.offer_next(json!({"label": "Share the file", "share": file}));
                Ok("SideBot-Certificate.p12 is ready. SideBot on your other device (Certificates › Import) and \
                    other apps that import it ask for this password:".into())
            });
            ok("started")
        }
        "import_certificate" => {
            let (p12, password) = (s(r, "base64"), s(r, "password"));
            app.spawn("Importing a certificate", None, move |a| async move { a.import_certificate(&p12, &password).await });
            ok("started")
        }
        "lc_certificate" => {
            app.spawn("Certificate for LiveContainer", Some(r.clone()), |a| async move { a.lc_certificate().await });
            ok("started")
        }
        "settings" => { crate::state::save_settings(r.get("settings").unwrap_or(&Json::Null)); ok("saved") }
        "log" => ok(&crate::doctor::report(false).await),
        "checks" => ok(&crate::doctor::report(true).await),
        "reset" => { app.reset().await; ok("reset") }
        "quit" => {
            rt::spawn(async {
                rt::time::sleep(Duration::from_millis(300)).await;
                logf!("quit from the page");
                crate::state::end(0)
            });
            ok("bye")
        }
        _ => fail(format!("unknown action {name}")),
    }
}

fn extract_multipart_file(body: &[u8]) -> Result<(String, &[u8]), &'static str> {
    let first_line_end = body.windows(2).position(|w| w == b"\r\n").ok_or("Invalid multipart upload")?;
    let boundary = &body[..first_line_end];
    if boundary.is_empty() {
        return Err("Empty multipart boundary");
    }
    let mut pos = first_line_end + 2;
    while pos < body.len() {
        let Some(rel_hdr_end) = body[pos..].windows(4).position(|w| w == b"\r\n\r\n") else {
            break;
        };
        let hdr_end = pos + rel_hdr_end;
        let head = String::from_utf8_lossy(&body[pos..hdr_end]).to_string();
        let data_start = hdr_end + 4;
        let mut marker = Vec::with_capacity(boundary.len() + 2);
        marker.extend_from_slice(b"\r\n");
        marker.extend_from_slice(boundary);
        let data_end = body[data_start..]
            .windows(marker.len())
            .position(|w| w == marker.as_slice())
            .map(|i| data_start + i)
            .unwrap_or(body.len());
        if head.contains("filename=") || head.contains("name=\"file\"") {
            return Ok((head, &body[data_start..data_end]));
        }
        pos = data_end + marker.len();
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        } else {
            break;
        }
    }
    Err("No file field in upload")
}

async fn miniapp_upload(app: &App, stream: &mut TcpStream, first: &[u8], length: usize, force_pairing: bool) -> Json {
    if length == 0 || length > 300 << 20 {
        return json!({ "ok": false, "text": "Invalid file size" });
    }
    let mut body = first.to_vec();
    let mut chunk = vec![0u8; 64 * 1024];
    while body.len() < length {
        let Ok(n) = read_some(stream, &mut chunk, BODY_WAIT).await else {
            return json!({ "ok": false, "text": "Upload read timeout" });
        };
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let (head, file_bytes) = match extract_multipart_file(&body) {
        Ok(v) => v,
        Err(e) => return json!({ "ok": false, "text": e }),
    };
    let is_pairing = force_pairing
        || head.contains(".mobiledevicepairing")
        || head.contains(".plist")
        || head.contains("name=\"pairing\"")
        || head.contains("pairing_file");
    if is_pairing {
        if file_bytes.is_empty() {
            return json!({ "ok": false, "text": "Pairing file is empty" });
        }
        let p = crate::pairing::flow::record_path();
        if let Some(dir) = p.parent() { let _ = crate::rootshell::files::make_dirs(dir); }
        if let Err(e) = crate::state::write_private(&p, file_bytes) {
            return json!({ "ok": false, "text": format!("Save pairing error ({}): {e}", p.display()) });
        }
        crate::rootshell::osc::notify("SideBot", "✅ Файл парингу збережено!");
        return json!({
            "ok": true,
            "pairing_path": p.display().to_string(),
            "text": format!("✅ Pairing saved: {}", p.display()),
            "state": crate::sidebot_bridge::build_state(app)
        });
    }
    let dir = crate::state::path("ipas");
    let _ = crate::rootshell::files::make_dirs(&dir);
    let path = dir.join(format!("upload-{}.ipa", hex::encode(rand::random::<[u8; 4]>())));
    if let Err(e) = std::fs::write(&path, file_bytes) {
        return json!({ "ok": false, "text": format!("Save IPA error: {e}") });
    }
    let p = path.to_string_lossy().to_string();
    app.spawn("Install IPA", None, move |ap| async move {
        let r = ap.install_local(&p, crate::install::Options::default(), crate::install::Reuse::default()).await;
        match &r {
            Ok(m) => crate::rootshell::osc::notify("SideBot", &format!("✅ Встановлено: {m}")),
            Err(e) => crate::rootshell::osc::notify("SideBot", &format!("❌ Помилка встановлення: {e}")),
        }
        r
    });
    json!({
        "ok": true,
        "job": "1",
        "jid": "1",
        "text": "⏳ Installing IPA..."
    })
}

struct LaunchJob {
    status: String,
    pct: u32,
    text: String,
    scheme: String,
}

static LAUNCH_SEQ: AtomicU64 = AtomicU64::new(1);
static LAUNCH_JOBS: std::sync::LazyLock<Mutex<HashMap<String, LaunchJob>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn set_launch_job(jid: &str, status: &str, pct: u32, text: &str, scheme: &str) {
    let mut map = LAUNCH_JOBS.lock().unwrap_or_else(|e| e.into_inner());
    map.insert(
        jid.to_string(),
        LaunchJob {
            status: status.to_string(),
            pct,
            text: text.to_string(),
            scheme: scheme.to_string(),
        },
    );
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn resolve_url_scheme(ipa_path: &str) -> String {
    if ipa_path.is_empty() {
        return String::new();
    }
    let Ok(f) = std::fs::File::open(ipa_path) else {
        return String::new();
    };
    let Ok(mut z) = zip::ZipArchive::new(f) else {
        return String::new();
    };
    for i in 0..z.len() {
        let Ok(mut entry) = z.by_index(i) else { continue };
        let name = entry.name().to_string();
        if name.starts_with("Payload/") && name.ends_with(".app/Info.plist") && name.matches('/').count() == 2 {
            let mut buf = Vec::new();
            if std::io::Read::read_to_end(&mut entry, &mut buf).is_ok() {
                if let Ok(plist::Value::Dictionary(dict)) = plist::from_bytes(&buf) {
                    if let Some(plist::Value::Array(types)) = dict.get("CFBundleURLTypes") {
                        for t in types {
                            if let plist::Value::Dictionary(td) = t {
                                if let Some(plist::Value::Array(schemes)) = td.get("CFBundleURLSchemes") {
                                    for s in schemes {
                                        if let Some(ss) = s.as_string() {
                                            if !ss.trim().is_empty() {
                                                return ss.trim().to_string();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            break;
        }
    }
    String::new()
}

async fn launch_worker(app: App, inst: crate::install::Installed, is_disabled: bool, want_jit: bool, jid: String) {
    if is_disabled {
        let mut st = crate::state::settings();
        let dis: Vec<String> = st["disabled_apps"].as_array().cloned().unwrap_or_default()
            .into_iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
        let installed = crate::install::installed();
        let active_others: Vec<_> = installed.iter()
            .filter(|x| x.bundle_id != inst.bundle_id && x.original_id != inst.original_id && !dis.iter().any(|d| d == &x.bundle_id || d == &x.original_id))
            .cloned().collect();
        if active_others.len() >= 2 {
            let victim = &active_others[0];
            set_launch_job(&jid, "running", 30, &format!("⏸ Swapping out {}...", victim.name), "");
            match app.device().await {
                Ok(sess) => {
                    if let Err(e) = crate::device::services::uninstall(&sess, &victim.bundle_id).await {
                        set_launch_job(&jid, "failed", 30, &format!("❌ {e}"), "");
                        return;
                    }
                    let mut d2 = st["disabled_apps"].as_array().cloned().unwrap_or_default();
                    if !d2.iter().any(|x| x.as_str() == Some(&victim.bundle_id)) {
                        d2.push(json!(victim.bundle_id));
                    }
                    st["disabled_apps"] = json!(d2);
                    let _ = crate::state::save_settings(&st);
                }
                Err(e) => {
                    set_launch_job(&jid, "failed", 30, &format!("❌ {e}"), "");
                    return;
                }
            }
        }
        set_launch_job(&jid, "running", 60, &format!("⚡ Installing {}...", inst.name), "");
        if let Err(e) = app.refresh_app(&inst.bundle_id).await {
            set_launch_job(&jid, "failed", 60, &format!("❌ {e}"), "");
            return;
        }
        let mut st2 = crate::state::settings();
        let dis2: Vec<Json> = st2["disabled_apps"].as_array().cloned().unwrap_or_default()
            .into_iter().filter(|x| x.as_str() != Some(&inst.bundle_id) && x.as_str() != Some(&inst.original_id)).collect();
        st2["disabled_apps"] = json!(dis2);
        let _ = crate::state::save_settings(&st2);
    }
    if want_jit {
        set_launch_job(&jid, "running", 90, &format!("⚡ Enabling JIT for {}...", inst.name), "");
        if let Err(e) = app.enable_jit(&inst.bundle_id).await {
            set_launch_job(&jid, "failed", 90, &format!("❌ JIT: {e}"), "");
            return;
        }
    }
    let sch = resolve_url_scheme(&inst.ipa_path);
    let scheme = if sch.is_empty() { String::new() } else { format!("{sch}://") };
    set_launch_job(&jid, "done", 100, &format!("✅ {} ready!", inst.name), &scheme);
}
