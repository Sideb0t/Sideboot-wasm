//! Lockdown-style services reached through RSD ("*.shim.remote"): u32 BE
//! length + XML plist, opened with the RSDCheckin exchange. On top: AFC,
//! installation_proxy, house_arrest and lockdown GetValue.

use plist::{Dictionary, Value};
use super::session::Session;
use super::tcp::TcpConn;

pub const LOCKDOWN: &[&str] = &["com.apple.mobile.lockdown.remote.trusted", "com.apple.mobile.lockdown.remote.untrusted"];
pub const AFC: &[&str] = &["com.apple.afc.shim.remote"];
pub const INSTALL: &[&str] = &["com.apple.mobile.installation_proxy.shim.remote"];
pub const HOUSE_ARREST: &[&str] = &["com.apple.mobile.house_arrest.shim.remote"];
pub const MISAGENT: &[&str] = &["com.apple.misagent.shim.remote"];
pub const DIAGNOSTICS: &[&str] = &["com.apple.mobile.diagnostics_relay.shim.remote"];

fn io(e: std::io::Error) -> String {
    e.to_string()
}

pub struct ServiceConn {
    conn: TcpConn,
}

impl ServiceConn {
    pub async fn open(session: &Session, names: &[&str]) -> Result<ServiceConn, String> {
        let conn = session.connect(names).await?;
        let mut s = ServiceConn { conn };
        let mut checkin = Dictionary::new();
        checkin.insert("Label".into(), Value::String("SideBot".into()));
        checkin.insert("ProtocolVersion".into(), Value::String("2".into()));
        checkin.insert("Request".into(), Value::String("RSDCheckin".into()));
        s.send(&checkin).await?;
        let first = s.recv().await?;
        if first.get("Request").and_then(Value::as_string) != Some("RSDCheckin") {
            return Err(format!("unexpected RSDCheckin answer: {first:?}"));
        }
        let second = s.recv().await?;
        if let Some(e) = second.get("Error") {
            return Err(format!("the device refused {}: {e:?}", names[0]));
        }
        if second.get("Request").and_then(Value::as_string) != Some("StartService") {
            return Err(format!("unexpected StartService answer: {second:?}"));
        }
        Ok(s)
    }

    pub async fn send(&mut self, value: &Dictionary) -> Result<(), String> {
        let mut body = Vec::new();
        plist::to_writer_xml(&mut body, &Value::Dictionary(value.clone())).map_err(|e| e.to_string())?;
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        self.conn.write_all(&frame).await.map_err(io)
    }

    pub async fn recv(&mut self) -> Result<Dictionary, String> {
        let head = self.conn.read_exact(4).await.map_err(io)?;
        let len = u32::from_be_bytes(head.try_into().unwrap()) as usize;
        if len == 0 || len > 64 << 20 {
            return Err(format!("bad plist length {len}"));
        }
        let body = self.conn.read_exact(len).await.map_err(io)?;
        plist::from_bytes::<Value>(&body)
            .map_err(|e| e.to_string())?
            .into_dictionary()
            .ok_or_else(|| "service answered with a non-dictionary".into())
    }

    pub async fn request(&mut self, value: &Dictionary) -> Result<Dictionary, String> {
        self.send(value).await?;
        self.recv().await
    }
}

fn dict(pairs: &[(&str, Value)]) -> Dictionary {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert((*k).into(), v.clone());
    }
    d
}

// --- lockdown --------------------------------------------------------------

/// Some(true/false) for Developer Mode, None when the device does not say.
pub async fn developer_mode(session: &Session) -> Result<Option<bool>, String> {
    let mut s = ServiceConn::open(session, LOCKDOWN).await?;
    let reply = s.request(&dict(&[
        ("Label", Value::String("SideBot".into())),
        ("Request", Value::String("GetValue".into())),
        ("Domain", Value::String("com.apple.security.mac.amfi".into())),
        ("Key", Value::String("DeveloperModeStatus".into())),
    ])).await?;
    Ok(reply.get("Value").and_then(Value::as_boolean))
}

// --- AFC -------------------------------------------------------------------

const AFC_MAGIC: &[u8; 8] = b"CFA6LPAA";
const OP_STATUS: u64 = 0x01;
const OP_DATA: u64 = 0x02;
const OP_READ_DIR: u64 = 0x03;
const OP_REMOVE: u64 = 0x08;
const OP_MKDIR: u64 = 0x09;
const OP_FILE_INFO: u64 = 0x0A;
const OP_OPEN: u64 = 0x0D;
const OP_OPEN_RESULT: u64 = 0x0E;
const OP_READ: u64 = 0x0F;
const OP_WRITE: u64 = 0x10;
const OP_CLOSE: u64 = 0x14;
pub const READ: u64 = 1;
pub const WRITE_TRUNCATE: u64 = 3;

pub struct Afc {
    s: ServiceConn,
    packet: u64,
}

impl Afc {
    pub async fn open(session: &Session) -> Result<Afc, String> {
        Ok(Afc { s: ServiceConn::open(session, AFC).await?, packet: 0 })
    }

    pub fn from_service(s: ServiceConn) -> Afc {
        Afc { s, packet: 0 }
    }

    async fn op(&mut self, op: u64, header_payload: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
        let this = 40 + header_payload.len() as u64;
        let total = this + data.len() as u64;
        let mut out = AFC_MAGIC.to_vec();
        for v in [total, this, self.packet, op] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(header_payload);
        out.extend_from_slice(data);
        self.packet += 1;
        self.s.conn.write_all(&out).await.map_err(io)?;
        let head = self.s.conn.read_exact(40).await.map_err(io)?;
        if &head[..8] != AFC_MAGIC {
            return Err("bad AFC reply".into());
        }
        let entire = u64::from_le_bytes(head[8..16].try_into().unwrap());
        let rop = u64::from_le_bytes(head[32..40].try_into().unwrap());
        if !(40..=(64 << 20)).contains(&entire) {
            return Err(format!("bad AFC length {entire}"));
        }
        let body = if entire > 40 { self.s.conn.read_exact((entire - 40) as usize).await.map_err(io)? } else { Vec::new() };
        match rop {
            OP_STATUS => {
                let code = body.get(..8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).unwrap_or(0);
                if code != 0 {
                    return Err(format!("AFC error {code} (operation 0x{op:X})"));
                }
                Ok(Vec::new())
            }
            OP_DATA | OP_OPEN_RESULT => Ok(body),
            other => Err(format!("unexpected AFC reply 0x{other:X}")),
        }
    }

    fn path(p: &str) -> Vec<u8> {
        let mut v = p.as_bytes().to_vec();
        v.push(0);
        v
    }

    pub async fn read_dir(&mut self, path: &str) -> Result<Vec<String>, String> {
        let body = self.op(OP_READ_DIR, &Self::path(path), &[]).await?;
        Ok(body.split(|&b| b == 0)
            .filter_map(|s| std::str::from_utf8(s).ok())
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
            .map(|s| s.to_string())
            .collect())
    }

    pub async fn file_info(&mut self, path: &str) -> Result<std::collections::BTreeMap<String, String>, String> {
        let body = self.op(OP_FILE_INFO, &Self::path(path), &[]).await?;
        let parts: Vec<&str> = body.split(|&b| b == 0)
            .filter_map(|s| std::str::from_utf8(s).ok())
            .collect();
        let mut map = std::collections::BTreeMap::new();
        for pair in parts.chunks_exact(2) {
            if !pair[0].is_empty() {
                map.insert(pair[0].to_string(), pair[1].to_string());
            }
        }
        Ok(map)
    }

    pub async fn mkdir(&mut self, path: &str) -> Result<(), String> {
        self.op(OP_MKDIR, &Self::path(path), &[]).await.map(|_| ())
    }

    pub async fn remove(&mut self, path: &str) -> Result<(), String> {
        self.op(OP_REMOVE, &Self::path(path), &[]).await.map(|_| ())
    }

    async fn fopen(&mut self, path: &str, mode: u64) -> Result<u64, String> {
        let mut payload = mode.to_le_bytes().to_vec();
        payload.extend_from_slice(&Self::path(path));
        let body = self.op(OP_OPEN, &payload, &[]).await?;
        body.get(..8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).ok_or_else(|| "AFC open without handle".into())
    }

    async fn fclose(&mut self, handle: u64) -> Result<(), String> {
        self.op(OP_CLOSE, &handle.to_le_bytes(), &[]).await.map(|_| ())
    }

    /// Writes `total` bytes from `data` (bytes in memory, or a file read a
    /// piece at a time) to `path`.
    pub async fn write_file(&mut self, path: &str, data: &mut dyn std::io::Read, total: u64,
                            progress: &mut dyn FnMut(u64, u64)) -> Result<(), String> {
        let handle = self.fopen(path, WRITE_TRUNCATE).await?;
        let mut sent = 0;
        // 1 MiB per write, as libimobiledevice's afcclient and idevice use:
        // a whole one (a read of rootshell's brings 32 KB, and each write is
        // a round trip to the device: 1.2.0 sent 32 KB writes).
        let mut chunk = vec![0u8; 1 << 20];
        loop {
            let n = match crate::rootshell::files::read_full(data, &mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    let _ = self.fclose(handle).await;
                    return Err(e.to_string());
                }
            };
            if let Err(e) = self.op(OP_WRITE, &handle.to_le_bytes(), &chunk[..n]).await {
                let _ = self.fclose(handle).await;
                return Err(e);
            }
            sent += n as u64;
            progress(sent, total);
        }
        self.fclose(handle).await
    }

    pub async fn read_file(&mut self, path: &str, limit: usize) -> Result<Vec<u8>, String> {
        let handle = self.fopen(path, READ).await?;
        let mut out = Vec::new();
        while out.len() < limit {
            let mut req = handle.to_le_bytes().to_vec();
            req.extend_from_slice(&(256u64 * 1024).to_le_bytes());
            let block = self.op(OP_READ, &req, &[]).await?;
            if block.is_empty() {
                break;
            }
            out.extend_from_slice(&block);
        }
        let _ = self.fclose(handle).await;
        Ok(out)
    }
}

// --- installation_proxy ----------------------------------------------------

/// Uploads the IPA at `ipa` (read from the file a piece at a time) to
/// /PublicStaging and installs it as a developer package.
pub async fn install(session: &Session, ipa: &std::path::Path, progress: &mut dyn FnMut(&str, u32))
    -> Result<(), String>
{
    let remote = format!("/PublicStaging/sidebot-{}.ipa", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    {
        let started = std::time::Instant::now();
        let mut file = std::fs::File::open(ipa).map_err(|e| e.to_string())?;
        let size = file.metadata().map_err(|e| e.to_string())?.len();
        let mut afc = Afc::open(session).await?;
        let _ = afc.mkdir("/PublicStaging").await;
        afc.write_file(&remote, &mut file, size, &mut |done, total| {
            progress("Uploading", (done * 100 / total.max(1)) as u32);
        }).await?;
        let secs = started.elapsed().as_secs_f64();
        crate::logf!("install: sent {} MB in {secs:.1} s ({:.1} MB/s)", size / 1_000_000,
                     size as f64 / 1e6 / secs.max(0.001));
    }
    let result = async {
        let mut s = ServiceConn::open(session, INSTALL).await?;
        s.send(&dict(&[
            ("Command", Value::String("Install".into())),
            ("ClientOptions", Value::Dictionary(dict(&[("PackageType", Value::String("Developer".into()))]))),
            ("PackagePath", Value::String(remote.clone())),
        ])).await?;
        loop {
            let reply = s.recv().await?;
            if let Some(e) = reply.get("Error") {
                let detail = reply.get("ErrorDescription").and_then(Value::as_string).unwrap_or("");
                return Err(format!("install failed: {} {detail}", e.as_string().unwrap_or("error")));
            }
            let status = reply.get("Status").and_then(Value::as_string).unwrap_or("");
            if status == "Complete" {
                return Ok(());
            }
            let pct = reply.get("PercentComplete").and_then(Value::as_unsigned_integer).unwrap_or(0);
            progress(status, pct as u32);
        }
    }.await;
    if let Ok(mut afc) = Afc::open(session).await {
        let _ = afc.remove(&remote).await;
    }
    result
}

pub async fn uninstall(session: &Session, bundle_id: &str) -> Result<(), String> {
    let mut s = ServiceConn::open(session, INSTALL).await?;
    s.send(&dict(&[
        ("Command", Value::String("Uninstall".into())),
        ("ApplicationIdentifier", Value::String(bundle_id.into())),
    ])).await?;
    loop {
        let reply = s.recv().await?;
        if let Some(e) = reply.get("Error") {
            return Err(format!("uninstall failed: {e:?}"));
        }
        if reply.get("Status").and_then(Value::as_string) == Some("Complete") {
            return Ok(());
        }
    }
}

/// Installs a provisioning profile (misagent, as idevice's MIT client and
/// AltServer/SideStore's refresh use it): an installed app signed with a
/// certificate the profile lists runs until the new profile expires.
pub async fn install_profile(session: &Session, profile: &[u8]) -> Result<(), String> {
    let mut s = ServiceConn::open(session, MISAGENT).await?;
    let reply = s.request(&dict(&[
        ("MessageType", Value::String("Install".into())),
        ("Profile", Value::Data(profile.to_vec())),
        ("ProfileType", Value::String("Provisioning".into())),
    ])).await?;
    match reply.get("Status").and_then(Value::as_unsigned_integer) {
        Some(0) => Ok(()),
        status => Err(format!("the device refused the profile (status {status:?})")),
    }
}

/// User apps: bundle id, names, version, signer.
pub async fn installed_apps(session: &Session) -> Result<Vec<Dictionary>, String> {
    let mut s = ServiceConn::open(session, INSTALL).await?;
    let attrs: Vec<Value> = ["CFBundleIdentifier", "CFBundleDisplayName", "CFBundleName",
        "CFBundleShortVersionString", "CFBundleVersion", "SignerIdentity", "ProfileValidated", "Path"]
        .iter().map(|s| Value::String((*s).into())).collect();
    s.send(&dict(&[
        ("Command", Value::String("Browse".into())),
        ("ClientOptions", Value::Dictionary(dict(&[
            ("ApplicationType", Value::String("User".into())),
            ("ReturnAttributes", Value::Array(attrs)),
        ]))),
    ])).await?;
    let mut apps = Vec::new();
    loop {
        let reply = s.recv().await?;
        if let Some(Value::Array(list)) = reply.get("CurrentList") {
            apps.extend(list.iter().filter_map(|v| v.as_dictionary().cloned()));
        }
        if let Some(e) = reply.get("Error") {
            return Err(format!("listing apps failed: {e:?}"));
        }
        if reply.get("Status").and_then(Value::as_string) == Some("Complete") {
            return Ok(apps);
        }
    }
}

// --- house_arrest ----------------------------------------------------------

/// AFC rooted in an app's container (VendContainer) or Documents (VendDocuments).
pub async fn app_container(session: &Session, bundle_id: &str, documents_only: bool) -> Result<Afc, String> {
    let mut s = ServiceConn::open(session, HOUSE_ARREST).await?;
    let reply = s.request(&dict(&[
        ("Command", Value::String(if documents_only { "VendDocuments" } else { "VendContainer" }.into())),
        ("Identifier", Value::String(bundle_id.into())),
    ])).await?;
    if let Some(e) = reply.get("Error") {
        return Err(format!("cannot open the container of {bundle_id}: {e:?}"));
    }
    Ok(Afc::from_service(s))
}

// --- diagnostics_relay -----------------------------------------------------

fn find_dict_key<'a>(d: &'a Dictionary, key: &str) -> Option<&'a Value> {
    if let Some(v) = d.get(key) {
        return Some(v);
    }
    for (_, v) in d.iter() {
        match v {
            Value::Dictionary(sub) => {
                if let Some(found) = find_dict_key(sub, key) {
                    return Some(found);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    if let Some(sub) = item.as_dictionary() {
                        if let Some(found) = find_dict_key(sub, key) {
                            return Some(found);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn int_val(d: &Dictionary, key: &str) -> Option<i64> {
    find_dict_key(d, key).and_then(|v| v.as_signed_integer().or_else(|| v.as_unsigned_integer().map(|u| u as i64)))
}

pub async fn battery_info(session: &Session) -> Result<String, String> {
    let mut s = ServiceConn::open(session, DIAGNOSTICS).await?;
    let mut reply = s.request(&dict(&[
        ("Request", Value::String("IORegistry".into())),
        ("EntryClass", Value::String("IOPMPowerSource".into())),
    ])).await?;
    if reply.get("Diagnostics").and_then(Value::as_dictionary).map(|d| d.is_empty()).unwrap_or(true) {
        if let Ok(r2) = s.request(&dict(&[
            ("Request", Value::String("IORegistry".into())),
            ("EntryName", Value::String("AppleSmartBattery".into())),
        ])).await {
            if r2.get("Diagnostics").is_some() {
                reply = r2;
            }
        }
    }
    let mut gg = Dictionary::new();
    if let Ok(gr) = s.request(&dict(&[("Request", Value::String("GasGauge".into()))])).await {
        if let Some(d) = gr.get("Diagnostics").and_then(Value::as_dictionary) {
            gg = d.clone();
        }
    }
    let io_dict = reply.get("Diagnostics").and_then(Value::as_dictionary).unwrap_or(&reply);
    let cycles = int_val(io_dict, "CycleCount").or_else(|| int_val(&gg, "CycleCount"));
    let design = int_val(io_dict, "DesignCapacity").or_else(|| int_val(&gg, "DesignCapacity"));
    let nom = int_val(io_dict, "NominalChargeCapacity").or_else(|| int_val(io_dict, "AppleRawMaxCapacity"));
    let cur_pct = int_val(io_dict, "CurrentCapacity");
    let temp = int_val(io_dict, "Temperature");
    let volt = int_val(io_dict, "Voltage");
    let amp = int_val(io_dict, "InstantAmperage");
    let charging = find_dict_key(io_dict, "IsCharging").and_then(Value::as_boolean);
    let ext = find_dict_key(io_dict, "ExternalConnected").and_then(Value::as_boolean);

    let mut lines = Vec::new();
    if let Some(c) = cur_pct {
        let ch = match (charging, ext) {
            (Some(true), _) => " (заряджається ⚡)",
            (_, Some(true)) => " (від кабелю)",
            _ => "",
        };
        lines.push(format!("🔋 Заряд: {c}%{ch}"));
    }
    if let (Some(n), Some(d)) = (nom, design) {
        if d > 0 {
            let pct = (n as f64 / d as f64) * 100.0;
            lines.push(format!("💚 Здоровʼя: {pct:.1}% ({n} / {d} mAh)"));
        }
    }
    if let Some(cy) = cycles {
        lines.push(format!("🔄 Циклів зарядки: {cy}"));
    }
    if let Some(t) = temp {
        lines.push(format!("🌡 Температура: {:.1} °C", (t as f64) / 100.0));
    }
    if let Some(v) = volt {
        lines.push(format!("⚡ Напруга: {:.2} V", (v as f64) / 1000.0));
    }
    if let Some(a) = amp {
        lines.push(format!("🔌 Струм: {a} mA"));
    }
    if lines.is_empty() {
        return Err("diagnostics_relay не повернув даних батареї".into());
    }
    Ok(lines.join("\n"))
}

pub async fn reboot_device(session: &Session) -> Result<(), String> {
    let mut s = ServiceConn::open(session, DIAGNOSTICS).await?;
    let _ = s.request(&dict(&[("Request", Value::String("Restart".into()))])).await?;
    Ok(())
}
