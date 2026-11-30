//! Adapter between SideBot's native UI (`ui/sidebot.html` & `ui/appstore.html`)
//! and the `App` engine running inside `rootshell` (`wasm32-wasip1`).

use serde_json::{json, Value as Json};

use crate::app::App;
use crate::{install, state};

fn iso_from_unix(ts: u64) -> String {
    if ts == 0 {
        return String::new();
    }
    // Simple ISO-8601 UTC date string for expiry display (YYYY-MM-DDTHH:MM:SSZ)
    let days = (ts / 86400) as i64;
    let rem = ts % 86400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

pub fn build_state(app: &App) -> Json {
    let snap = app.snapshot();
    let cat = app.catalog();
    let settings = state::settings();
    let setup = &snap["setup"];
    let paired = setup["paired"].as_bool().unwrap_or(false);
    let signed_in = setup["signed_in"].as_bool().unwrap_or(false);
    let apple_id = setup["apple_id"].as_str().unwrap_or("").to_string();
    let udid = setup["udid"].as_str().unwrap_or("").to_string();
    let anisette = settings["anisette"].as_str().unwrap_or("").to_string();
    let lang = settings["lang"].as_str().unwrap_or("uk").to_string();

    let mut apps = Vec::new();
    if let Some(list) = snap["installed"].as_array() {
        for item in list {
            let b = item["bundle_id"].as_str().unwrap_or("");
            let n = item["name"].as_str().unwrap_or(b);
            let v = item["version"].as_str().unwrap_or("");
            let exp = item["expires"].as_u64().unwrap_or(0);
            let icon = item["icon_url"].as_str().unwrap_or("");
            apps.push(json!({
                "b": b,
                "n": n,
                "v": v,
                "e": iso_from_unix(exp),
                "t": apple_id,
                "i": icon,
                "disabled": false
            }));
        }
    }

    let mut srcs = Vec::new();
    if let Some(list) = cat["sources"].as_array() {
        for s in list {
            let url = s["url"].as_str().unwrap_or("");
            let name = s["name"].as_str().unwrap_or(url);
            srcs.push(json!({
                "id": url,
                "n": name,
                "u": url,
                "k": "repo",
                "e": true
            }));
        }
    }

    let mut profiles = Vec::new();
    if signed_in && !apple_id.is_empty() {
        profiles.push(json!({
            "id": "default",
            "label": apple_id,
            "apple_id": apple_id,
            "udid": udid,
            "active": true
        }));
    }

    let ids_arr = snap["app_ids"].as_array().map(|a| a.len()).unwrap_or(0);
    let certs_arr = snap["certs"].as_array().map(|a| a.len()).unwrap_or(0);

    json!({
        "v": 1,
        "minis": true,
        "local_only": true,
        "backend": "rust",
        "uc": { "on": false },
        "cell": false,
        "ntfy_topic": "",
        "cell_delays": { "off": 0, "on": 0 },
        "cell_names": { "off": "TurnOffData", "on": "TurnOnData" },
        "auto": {
            "on": false,
            "days": 5,
            "hours": 1,
            "mins": 60,
            "last": "",
            "n": 0,
            "log": [],
            "apps": []
        },
        "ask": false,
        "ids": {
            "used": ids_arr,
            "left": 10usize.saturating_sub(ids_arr),
            "max": 10,
            "items": snap["app_ids"]
        },
        "cert": {
            "n": certs_arr,
            "a": if certs_arr > 0 { "SideBot" } else { "" }
        },
        "profiles": profiles,
        "current_profile": if signed_in { apple_id } else { String::new() },
        "apps": apps,
        "updates": 0,
        "news": [
            {
                "id": "rootshell-v1",
                "title": "SideBot for rootshell",
                "body": "SideBot працює локально в rootshell (wasm32-wasip1). Підписуй, встановлюй, оновлюй додатки та запускай JIT на iOS 26/27.",
                "url": "https://t.me/+JZvM5URw3rw2N2Yy"
            }
        ],
        "status": {
            "build": "1.0.0-wasm",
            "apps": apps.len(),
            "srcs": srcs.len()
        },
        "lang": lang,
        "langs": ["uk", "en", "ru", "de"],
        "has_pairing": paired,
        "pairing_path": state::path("pairing").to_string_lossy().to_string(),
        "anisette_url": anisette,
        "device_udid": udid,
        "srcs": srcs
    })
}

pub fn job_status(app: &App) -> Json {
    let snap = app.snapshot();
    let task = &snap["task"];
    if task.is_null() {
        return json!({
            "ok": true,
            "status": "done",
            "done": true,
            "msg": "OK",
            "pct": 100
        });
    }
    let title = task["title"].as_str().unwrap_or("");
    let step = task["step"].as_str().unwrap_or("");
    let pct = task["pct"].as_u64().unwrap_or(0);
    let err = task["error"].as_str();
    let done = task["done"].as_bool().unwrap_or(false);
    let ask = &snap["question"];
    let pcode = snap["pairing_code"].as_str().unwrap_or("");
    let base_text = if step.is_empty() { title } else { step };
    let full_text = if !pcode.is_empty() {
        format!("{base_text}\n🔑 PIN: {pcode}")
    } else {
        base_text.to_string()
    };

    if let Some(e) = err {
        let rec = crate::log::recent();
        let tail = if rec.len() > 8 { &rec[rec.len() - 8..] } else { &rec[..] };
        let log_txt = tail.join("\n");
        let full_err = if log_txt.is_empty() { e.to_string() } else { format!("{e}\n\n{log_txt}") };
        return json!({
            "ok": false,
            "status": "error",
            "done": true,
            "error": e,
            "text": full_err,
            "msg": e,
            "logs": log_txt
        });
    }
    if !ask.is_null() {
        let kind = ask["kind"].as_str().unwrap_or("");
        let ask_id = ask["id"].as_u64().unwrap_or(0);
        let msg = ask["message"].as_str().unwrap_or("2FA / Code");
        let status = if kind == "choice" {
            "need_choice"
        } else if kind == "revoke" || kind == "confirm" {
            "need_revoke"
        } else {
            "need_2fa"
        };
        return json!({
            "ok": true,
            "status": status,
            "need_2fa": status == "need_2fa",
            "ask_id": ask_id,
            "options": ask["options"],
            "text": msg,
            "msg": msg,
            "pct": pct
        });
    }
    if done {
        return json!({
            "ok": true,
            "status": "done",
            "done": true,
            "text": full_text,
            "msg": full_text,
            "pct": 100
        });
    }
    json!({
        "ok": true,
        "status": "running",
        "done": false,
        "text": full_text,
        "msg": full_text,
        "pct": pct
    })
}

pub async fn handle_action(app: &App, req: &Json) -> Json {
    let act = req["action"].as_str().unwrap_or("");
    match act {
        "get_state" => json!({ "ok": true, "state": build_state(app) }),
        "set_language" => {
            let lang = req["lang"].as_str().or_else(|| req["language"].as_str()).unwrap_or("uk");
            let mut s = state::settings();
            s["lang"] = json!(lang);
            let _ = state::save_settings(&s);
            json!({ "ok": true, "state": build_state(app) })
        }
        "vpn_check" => {
            match app.check_route().await {
                Ok(()) => json!({ "ok": true, "vpn": true, "text": "✅ Wi-Fi & LocalDevVPN OK" }),
                Err(e) => json!({ "ok": false, "vpn": false, "error": e, "text": e }),
            }
        }
        "pair_wifi" => {
            app.spawn("Pair", None, move |ap| async move {
                ap.pair().await
            });
            json!({ "ok": true, "job": "1", "jid": "1", "async": true })
        }
        "set_udid" => {
            let udid = req["udid"].as_str().unwrap_or("").trim().to_string();
            if udid.is_empty() {
                return json!({ "ok": false, "text": "UDID required" });
            }
            let mut s = state::settings();
            s["udid"] = json!(udid);
            let _ = state::save_settings(&s);
            json!({ "ok": true, "udid": udid, "text": format!("✅ {udid}") })
        }
        "detect_udid" => {
            let snap = app.snapshot();
            let udid = snap["setup"]["udid"].as_str().unwrap_or("").to_string();
            if !udid.is_empty() {
                return json!({ "ok": true, "udid": udid, "text": format!("✅ {udid}") });
            }
            match app.device().await {
                Ok(dev) => json!({ "ok": true, "udid": dev.udid, "text": format!("✅ {}", dev.udid) }),
                Err(e) => json!({ "ok": false, "error": e, "text": e }),
            }
        }
        "provision_start" | "edit_profile" | "set_profile" => {
            let email = req["email"].as_str().or_else(|| req["apple_id"].as_str()).unwrap_or("").to_string();
            let pass = req["password"].as_str().unwrap_or("").to_string();
            let code = req["code"].as_str().unwrap_or("").to_string();
            if !code.is_empty() {
                let snap = app.snapshot();
                if let Some(ask_id) = snap["question"]["id"].as_u64() {
                    app.answer(ask_id, Some(code));
                    return json!({ "ok": true, "job": "1", "jid": "1", "async": true });
                }
            }
            if email.is_empty() || pass.is_empty() {
                return json!({ "ok": false, "error": "Email and password required", "text": "Email and password required" });
            }
            app.spawn("Apple ID", None, move |ap| async move {
                ap.login(email, pass).await
            });
            json!({ "ok": true, "job": "1", "jid": "1", "async": true })
        }
        "logout_profile" => {
            app.sign_out().await;
            json!({ "ok": true, "state": build_state(app) })
        }
        "install_url" | "install_program" | "install" => {
            let url = req["url"].as_str().unwrap_or("").to_string();
            let target = req["target"].as_str().unwrap_or("").to_string();
            if url.is_empty() {
                return json!({ "ok": false, "error": "URL required" });
            }
            app.spawn("Install IPA", None, move |ap| async move {
                ap.step("Downloading IPA…");
                let resp = crate::store::client().get(&url).send().await
                    .and_then(|r| r.error_for_status())
                    .map_err(|e| format!("Download failed: {e}"))?;
                let bytes = resp.bytes().await.map_err(|e| format!("Download read: {e}"))?;
                let dir = state::path("ipas");
                let _ = crate::rootshell::files::make_dirs(&dir);
                let path = dir.join(format!("url-{}.ipa", hex::encode(rand::random::<[u8; 4]>())));
                std::fs::write(&path, &bytes).map_err(|e| format!("Save IPA: {e}"))?;
                let p = path.to_string_lossy().to_string();
                if target.to_lowercase().contains("livecontainer") {
                    ap.lc_install_local(&p).await
                } else {
                    ap.install_local(&p, install::Options::default(), install::Reuse::default()).await
                }
            });
            json!({ "ok": true, "job": "1", "jid": "1", "async": true })
        }
        "refresh_all" => {
            app.spawn("Refresh All", None, |ap| async move {
                ap.refresh_all().await
            });
            json!({ "ok": true, "job": "1", "jid": "1", "async": true })
        }
        "refresh" | "reinstall" => {
            let b = req["bundle"].as_str().or_else(|| req["bundle_id"].as_str()).unwrap_or("").to_string();
            app.spawn("Refresh", None, move |ap| async move {
                ap.refresh_app(&b).await
            });
            json!({ "ok": true, "job": "1", "jid": "1", "async": true })
        }
        "delete_app" => {
            let b = req["bundle"].as_str().or_else(|| req["bundle_id"].as_str()).unwrap_or("").to_string();
            match app.delete_app(&b).await {
                Ok(m) => json!({ "ok": true, "msg": m, "state": build_state(app) }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "installed_apps" => {
            match app.load_device_apps().await {
                Ok(()) => json!({ "ok": true, "state": build_state(app) }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "app_ids" => {
            match app.load_app_ids().await {
                Ok(()) => json!({ "ok": true, "state": build_state(app) }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "certs" => {
            match app.certificates().await {
                Ok(c) => json!({ "ok": true, "certs": c }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "add_source" => {
            let url = req["url"].as_str().unwrap_or("");
            match app.add_source(url) {
                Ok(()) => json!({ "ok": true, "state": build_state(app) }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "remove_source" => {
            let url = req["url"].as_str().or_else(|| req["id"].as_str()).unwrap_or("");
            app.remove_source(url);
            json!({ "ok": true, "state": build_state(app) })
        }
        "set_anisette" => {
            let url = req["url"].as_str().unwrap_or("").to_string();
            match app.set_anisette(&url).await {
                Ok(m) => json!({ "ok": true, "msg": m, "state": build_state(app) }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "tool_jit" => {
            let b = req["bundle"].as_str().or_else(|| req["arg"].as_str()).unwrap_or("").to_string();
            if b.is_empty() {
                return json!({ "ok": false, "text": "Bundle ID required" });
            }
            match app.enable_jit(&b).await {
                Ok(m) => json!({ "ok": true, "text": m }),
                Err(e) => json!({ "ok": false, "text": e }),
            }
        }
        "info" => {
            let what = req["what"].as_str().unwrap_or("");
            if what == "tool_jit" {
                let b = req["bundle"].as_str().or_else(|| req["arg"].as_str()).unwrap_or("").to_string();
                if b.is_empty() {
                    return json!({ "ok": false, "error": "Bundle ID required", "text": "Bundle ID required" });
                }
                app.spawn("JIT", None, move |ap| async move {
                    ap.enable_jit(&b).await
                });
                return json!({ "ok": true, "job": "1", "jid": "1", "async": true });
            }
            json!({ "ok": true, "state": build_state(app) })
        }
        "check_update" => {
            if crate::update::pending_restart() {
                return json!({
                    "ok": true,
                    "has_update": false,
                    "needs_restart": true,
                    "local_version": env!("CARGO_PKG_VERSION"),
                    "text": "🔄 Оновлення вже завантажене! Введи sidebot у rootshell."
                });
            }
            match crate::update::newer_available().await {
                Ok(avail) => json!({
                    "ok": true,
                    "has_update": avail,
                    "local_version": env!("CARGO_PKG_VERSION"),
                    "remote_version": if avail { "new" } else { env!("CARGO_PKG_VERSION") },
                    "text": if avail { "⬆️ Доступне оновлення!" } else { "✅ Актуальна версія" }
                }),
                Err(e) => json!({ "ok": false, "has_update": false, "text": e }),
            }
        }
        "apply_update" => {
            match crate::update::download_and_replace(&|_| {}).await {
                Ok(crate::update::Outcome::Updated(v)) => {
                    let _ = std::fs::write(state::path("restart"), b"1");
                    crate::rt::spawn(async {
                        crate::rt::time::sleep(std::time::Duration::from_millis(400)).await;
                        std::process::exit(0);
                    });
                    json!({ "ok": true, "version": v, "text": "✅ Оновлено! Перезапускаю бота..." })
                }
                Ok(crate::update::Outcome::UpToDate) => {
                    if crate::update::pending_restart() {
                        let _ = std::fs::write(state::path("restart"), b"1");
                        crate::rt::spawn(async {
                            crate::rt::time::sleep(std::time::Duration::from_millis(400)).await;
                            std::process::exit(0);
                        });
                        json!({ "ok": true, "version": env!("CARGO_PKG_VERSION"), "text": "✅ Перезапускаю бота..." })
                    } else {
                        json!({ "ok": true, "version": env!("CARGO_PKG_VERSION"), "text": "✅ Вже актуальна версія" })
                    }
                }
                Err(e) => json!({ "ok": false, "text": e }),
            }
        }
        "resign" => {
            let b = req["bundle"].as_str().or_else(|| req["bundle_id"].as_str()).unwrap_or("").to_string();
            app.spawn("Resign", None, move |ap| async move {
                ap.sign_again(&b).await
            });
            json!({ "ok": true, "job": "1", "jid": "1", "async": true })
        }
        "cert_remove" => {
            let serial = req["serial"].as_str().unwrap_or("");
            match app.revoke_certificate(serial).await {
                Ok(m) => json!({ "ok": true, "text": m, "state": build_state(app) }),
                Err(e) => json!({ "ok": false, "error": e, "text": e }),
            }
        }
        "pairing_delete" => {
            let _ = std::fs::remove_file(state::path("pairing"));
            json!({ "ok": true, "state": build_state(app) })
        }
        "list_programs" | "search_programs" => {
            let q = req["q"].as_str().unwrap_or("").to_lowercase();
            let cat = app.catalog();
            let mut list = Vec::new();
            if let Some(arr) = cat["apps"].as_array() {
                for a in arr {
                    let name = a["name"].as_str().unwrap_or("");
                    let bid = a["bundle_id"].as_str().unwrap_or("");
                    if !q.is_empty() && !name.to_lowercase().contains(&q) && !bid.to_lowercase().contains(&q) {
                        continue;
                    }
                    list.push(a.clone());
                }
            }
            json!({ "ok": true, "programs": list, "apps": list })
        }
        "set_auto" | "toggle_autorefresh" | "set_ext" | "set_ask_signopts" | "sign_opts_set" | "set_cell" | "set_ntfy" => {
            let mut s = state::settings();
            if let Some(v) = req.get("on") { s[act] = v.clone(); }
            if let Some(v) = req.get("days") { s["auto_days"] = v.clone(); }
            if let Some(v) = req.get("hours") { s["auto_hours"] = v.clone(); }
            if let Some(v) = req.get("mins") { s["auto_mins"] = v.clone(); }
            if let Some(v) = req.get("remove_extensions") { s["remove_extensions"] = v.clone(); }
            if let Some(v) = req.get("increased_memory") { s["increased_memory"] = v.clone(); }
            let _ = state::save_settings(&s);
            json!({ "ok": true, "state": build_state(app) })
        }
        "sign_opts_get" => {
            let s = state::settings();
            json!({
                "ok": true,
                "remove_extensions": s["remove_extensions"].as_bool().unwrap_or(false),
                "increased_memory": s["increased_memory"].as_bool().unwrap_or(false)
            })
        }
        "tool_diag" => {
            let snap = app.snapshot();
            let udid = snap["setup"]["udid"].as_str().unwrap_or("—");
            let paired = snap["setup"]["paired"].as_bool().unwrap_or(false);
            let vpn = app.check_route().await.is_ok();
            json!({ "ok": true, "text": format!("UDID: {udid}\nPaired: {paired}\nRoute/VPN: {vpn}") })
        }
        "tool_devmode" => {
            match app.device().await {
                Ok(_) => json!({ "ok": true, "text": "✅ Device tunnel active & Developer Mode OK" }),
                Err(e) => json!({ "ok": false, "text": e }),
            }
        }
        "tool_syslog" | "tool_crashes" => {
            let rep = crate::doctor::report(false).await;
            json!({ "ok": true, "text": rep })
        }
        "tool_screenshot" | "tool_location" => {
            json!({ "ok": false, "text": "Not supported in rootshell WASI sandbox" })
        }
        _ => json!({ "ok": true, "state": build_state(app) }),
    }
}
