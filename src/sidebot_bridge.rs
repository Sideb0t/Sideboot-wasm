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

fn notify_res(title: &str, res: &Result<String, String>) {
    match res {
        Ok(m) => crate::rootshell::osc::notify(title, m),
        Err(e) => crate::rootshell::osc::notify(&format!("{title} — Помилка"), e),
    }
}

pub fn build_state(app: &App) -> Json {
    let snap = app.snapshot();
    let cat = app.catalog();
    let settings = state::settings();
    let setup = &snap["setup"];
    let paired = setup["paired"].as_bool().unwrap_or(false);
    let signed_in = setup["signed_in"].as_bool().unwrap_or(false);
    let apple_id = setup["email"].as_str().or_else(|| setup["apple_id"].as_str()).unwrap_or("").to_string();
    let udid = setup["udid"].as_str().unwrap_or("").to_string();
    let anisette = settings["anisette"].as_str().unwrap_or("").to_string();
    let lang = settings["lang"].as_str().unwrap_or("uk").to_string();

    let settings = state::settings();
    let dis_arr = settings["disabled_apps"].as_array().cloned().unwrap_or_default();
    let mut apps = Vec::new();
    if let Some(list) = snap["installed"].as_array() {
        for item in list {
            let b = item["bundle_id"].as_str().unwrap_or("");
            let n = item["name"].as_str().unwrap_or(b);
            let v = item["version"].as_str().unwrap_or("");
            let exp = item["expires"].as_u64().unwrap_or(0);
            let raw_icon = item["icon_url"].as_str().unwrap_or("");
            let icon = if raw_icon.is_empty() || raw_icon.starts_with("http://") || raw_icon.starts_with("https://") || raw_icon.starts_with("/icon") {
                raw_icon.to_string()
            } else {
                format!("/icon?u={}", pct_encode(raw_icon))
            };
            let is_dis = dis_arr.iter().any(|x| x.as_str() == Some(b));
            apps.push(json!({
                "b": b,
                "n": n,
                "v": v,
                "e": iso_from_unix(exp),
                "t": apple_id,
                "i": icon,
                "disabled": is_dis
            }));
        }
    }

    let mut srcs = vec![json!({
        "id": "flekstore",
        "n": "FlekStore",
        "u": "https://nestapi.flekstore.com",
        "k": "flekstore",
        "e": true
    })];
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

    let ids_list = snap["app_ids"]["list"].as_array().cloned().unwrap_or_default();
    let ids_used = ids_list.len();
    let ids_max = snap["app_ids"]["max"].as_u64().unwrap_or(10) as usize;
    let ids_left = snap["app_ids"]["left"]
        .as_u64()
        .map(|v| v as usize)
        .unwrap_or_else(|| ids_max.saturating_sub(ids_used));
    let certs_arr = snap["certs"].as_array().map(|a| a.len()).unwrap_or(0);
    let auto_on = settings["set_auto"].as_bool().or_else(|| settings["toggle_autorefresh"].as_bool()).unwrap_or(false);
    let auto_days = settings["auto_days"].as_u64().unwrap_or(5);
    let auto_hours = settings["auto_hours"].as_u64().unwrap_or(1);
    let auto_mins = settings["auto_mins"].as_u64().unwrap_or(60);
    let ask_opts = settings["set_ask_signopts"].as_bool().unwrap_or(false);
    let uc_on = settings["toggle_uc"].as_bool().unwrap_or(false);
    let cell_on = settings["set_cell"].as_bool().unwrap_or(false);
    let ntfy_topic = settings["ntfy_topic"].as_str().unwrap_or("").to_string();
    let auto_last = settings["auto_last"].as_str().unwrap_or("").to_string();
    let auto_n = settings["auto_n"].as_u64().unwrap_or(0);

    let lan_ip = crate::mdns::own_addresses().0.into_iter()
        .find(|ip| *ip != [127, 0, 0, 1] && *ip != [10, 7, 0, 1])
        .map(|ip| format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]))
        .unwrap_or_default();

    let recent_updates: Vec<Json> = {
        let cat = app.catalog();
        let mut with_dt: Vec<(String, Json)> = cat["apps"].as_array().cloned().unwrap_or_default().into_iter().filter_map(|a| {
            let v0 = a["versions"].as_array().and_then(|vs| vs.first()).cloned().unwrap_or(Json::Null);
            let dt = v0["date"].as_str().unwrap_or("").chars().take(10).collect::<String>();
            if dt.is_empty() { return None; }
            let sz = v0["size"].as_u64().unwrap_or(0);
            let sz_mb = if sz > 1024 { format!("{:.1} MB", sz as f64 / 1_048_576.0) } else { String::new() };
            let shots: Vec<String> = a["screenshots"].as_array().map(|s| s.iter().filter_map(|x| x.as_str().map(|u| u.to_string())).take(6).collect()).unwrap_or_default();
            Some((dt.clone(), json!({
                "name": a["name"].as_str().unwrap_or(""),
                "dev": a["developer"].as_str().unwrap_or(""),
                "bundle": a["bundle_id"].as_str().unwrap_or(""),
                "icon": a["icon"].as_str().unwrap_or(""),
                "version": v0["version"].as_str().or_else(|| a["version"].as_str()).unwrap_or(""),
                "date": dt,
                "size": sz_mb,
                "cat": a["category"].as_str().unwrap_or(""),
                "source": a["source"].as_str().unwrap_or("Repo"),
                "desc": a["description"].as_str().or_else(|| a["subtitle"].as_str()).unwrap_or(""),
                "whats_new": v0["notes"].as_str().unwrap_or(""),
                "shots": shots
            })))
        }).collect();
        with_dt.sort_by(|a, b| b.0.cmp(&a.0));
        with_dt.into_iter().take(15).map(|x| x.1).collect()
    };
    json!({
        "v": 1,
        "minis": true,
        "local_only": true,
        "backend": "rust",
        "lan_ip": lan_ip,
        "uc": { "on": uc_on },
        "cell": cell_on,
        "ntfy_topic": ntfy_topic,
        "cell_delays": { "off": 0, "on": 0 },
        "cell_names": { "off": "TurnOffData", "on": "TurnOnData" },
        "auto": {
            "on": auto_on,
            "days": auto_days,
            "hours": auto_hours,
            "mins": auto_mins,
            "last": auto_last,
            "n": auto_n,
            "log": [],
            "apps": []
        },
        "ask": ask_opts,
        "ids": {
            "u": ids_used,
            "n": ids_max,
            "l": ids_left,
            "used": ids_used,
            "left": ids_left,
            "max": ids_max,
            "items": ids_list
        },
        "cert": {
            "n": certs_arr,
            "a": if certs_arr > 0 { "SideBot" } else { "" }
        },
        "profiles": profiles,
        "current_profile": if signed_in { apple_id } else { String::new() },
        "apps": apps,
        "updates": 0,
        "recent_updates": recent_updates,
        "news": [
            {
                "id": "rootshell-v1",
                "title": "SideBot for rootshell",
                "body": "SideBot працює локально в rootshell (wasm32-wasip1). Підписуй, встановлюй, оновлюй додатки та запускай JIT на iOS 26/27.",
                "url": "https://t.me/+JZvM5URw3rw2N2Yy"
            }
        ],
        "status": {
            "build": "Sidebot rootshell 1.0",
            "apps": apps.len(),
            "srcs": srcs.len()
        },
        "lang": lang,
        "langs": ["uk", "en", "ru", "de"],
        "has_pairing": paired,
        "pairing_path": crate::pairing::flow::record_path().to_string_lossy().to_string(),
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
    let err = task["error"].as_str().filter(|s| !s.is_empty());
    let done = task["done"].as_bool().unwrap_or(false);
    let ask = &snap["question"];
    let pcode = snap["pairing_code"].as_str().unwrap_or("");
    let base_text = if step.is_empty() { title } else { step };
    let full_text = if !pcode.is_empty() {
        "Введи цей код у Налаштуваннях iPhone".to_string()
    } else {
        base_text.to_string()
    };

    if let Some(e) = err {
        let rec = crate::log::recent();
        let tail = if rec.len() > 8 { &rec[rec.len() - 8..] } else { &rec[..] };
        let log_txt = tail.join("\n");
        return json!({
            "ok": false,
            "status": "error",
            "done": true,
            "error": e,
            "text": e,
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
        let lang = state::settings()["lang"].as_str().unwrap_or("uk").to_string();
        let translated_msg = if msg.contains("development certificates") && msg.contains("already has") {
            match lang.as_str() {
                "ru" => "⚠️ На твоём Apple ID уже максимум сертификатов разработчика. Отозвать существующий, чтобы SideBot создал свой? Приложения, подписанные им, перестанут открываться до переустановки.".to_string(),
                "de" => "⚠️ Deine Apple-ID hat bereits die maximale Anzahl an Entwicklerzertifikaten. Bestehendes widerrufen, damit SideBot ein eigenes erstellen kann?".to_string(),
                "en" => msg.to_string(),
                _ => "⚠️ На твоєму Apple ID уже максимум сертифікатів розробника. Відкликати існуючий, щоб SideBot створив свій? (Додатки, підписані ним, перестануть відкриватися до перевстановлення.)".to_string(),
            }
        } else if msg.contains("no room for another development certificate") {
            match lang.as_str() {
                "ru" => "⚠️ На Apple ID нет места для ещё одного сертификата (есть сертификат SideBot с другого устройства). Отозвать его или импортировать .p12 с того устройства?".to_string(),
                "de" => "⚠️ Kein Platz für ein weiteres Zertifikat (SideBot-Zertifikat eines anderen Geräts vorhanden). Widerrufen oder .p12 importieren?".to_string(),
                "en" => msg.to_string(),
                _ => "⚠️ На Apple ID немає місця для ще одного сертифіката (є сертифікат SideBot з іншого пристрою). Відкликати його чи імпортувати .p12 з того пристрою?".to_string(),
            }
        } else {
            msg.to_string()
        };
        let opts: Vec<Json> = ask["options"].as_array().map(|arr| {
            arr.iter().map(|item| {
                if let Some(s) = item.as_str() {
                    if let Some((v, l)) = s.split_once('\t') {
                        json!({ "value": v, "label": l })
                    } else if let Some(rest) = s.strip_prefix("Revoke ") {
                        let lbl = match lang.as_str() {
                            "ru" => format!("🗑 Отозвать {rest}"),
                            "de" => format!("🗑 Widerrufen: {rest}"),
                            "en" => format!("🗑 Revoke {rest}"),
                            _ => format!("🗑 Відкликати {rest}"),
                        };
                        json!({ "value": s, "label": lbl, "danger": true })
                    } else if s == "Cancel" {
                        let lbl = match lang.as_str() {
                            "ru" => "Отмена",
                            "de" => "Abbrechen",
                            "en" => "Cancel",
                            _ => "Скасувати",
                        };
                        json!({ "value": s, "label": lbl })
                    } else {
                        json!({ "value": s, "label": s })
                    }
                } else {
                    item.clone()
                }
            }).collect()
        }).unwrap_or_default();
        return json!({
            "ok": true,
            "status": status,
            "need_2fa": status == "need_2fa",
            "ask_id": ask_id,
            "options": opts,
            "text": translated_msg,
            "msg": translated_msg,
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
        "pairing_code": pcode,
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
            let _ = std::fs::remove_file(crate::pairing::flow::record_path());
            let _ = std::fs::remove_file(state::path("host.plist"));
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
        "logout_profile" | "delete_profile" => {
            app.sign_out().await;
            json!({ "ok": true, "state": build_state(app) })
        }
        "install_url" | "install_program" | "install" => {
            let mut url = req["url"].as_str().unwrap_or("").to_string();
            let bundle = req["bundle"].as_str().or_else(|| req["bundle_id"].as_str()).unwrap_or("").to_string();
            let target = req["target"].as_str().or_else(|| req["dest"].as_str()).unwrap_or("").to_string();
            let s = state::settings();
            let sign_opts = req.get("sign_opts");
            let rm_ext = sign_opts.and_then(|o| o["remove_extensions"].as_bool().or_else(|| o["rm_extensions"].as_bool()))
                .or_else(|| s["remove_extensions"].as_bool()).unwrap_or(false);
            let inc_mem = sign_opts.and_then(|o| o["increased_memory"].as_bool())
                .or_else(|| s["increased_memory"].as_bool()).unwrap_or(false);
            let opts = install::Options {
                remove_extensions: rm_ext,
                increased_memory: inc_mem,
                ..install::Options::default()
            };
            if url.is_empty() && !bundle.is_empty() {
                let cat = app.catalog();
                if let Some(arr) = cat["apps"].as_array() {
                    if let Some(found) = arr.iter().find(|a| a["bundle_id"].as_str() == Some(bundle.as_str())) {
                        url = found["download_url"].as_str()
                            .or_else(|| found["versions"].as_array().and_then(|v| v.first()).and_then(|v| v["download_url"].as_str()))
                            .unwrap_or("").to_string();
                    }
                }
                if url.is_empty() {
                    app.spawn("Install App", None, move |ap| async move {
                        let r = if target.to_lowercase().contains("livecontainer") {
                            ap.lc_install(&bundle, 0).await
                        } else {
                            ap.install_version(&bundle, 0, opts, install::Reuse::default()).await
                        };
                        notify_res("SideBot: Встановлення", &r);
                        r
                    });
                    return json!({ "ok": true, "job": "1", "jid": "1", "async": true });
                }
            }
            if url.is_empty() {
                return json!({ "ok": false, "error": "URL or bundle required", "text": "URL or bundle required" });
            }
            app.spawn("Install IPA", None, move |ap| async move {
                ap.step("Завантаження IPA…");
                let resp = crate::store::client().get(&url).send().await
                    .and_then(|r| r.error_for_status())
                    .map_err(|e| format!("Download failed: {e}"))?;
                let bytes = resp.bytes().await.map_err(|e| format!("Download read: {e}"))?;
                let dir = state::path("ipas");
                let _ = crate::rootshell::files::make_dirs(&dir);
                let path = dir.join(format!("url-{}.ipa", hex::encode(rand::random::<[u8; 4]>())));
                std::fs::write(&path, &bytes).map_err(|e| format!("Save IPA: {e}"))?;
                let p = path.to_string_lossy().to_string();
                let r = if target.to_lowercase().contains("livecontainer") {
                    ap.lc_install_local(&p).await
                } else {
                    ap.install_local(&p, opts, install::Reuse::default()).await
                };
                notify_res("SideBot: Встановлення", &r);
                r
            });
            json!({ "ok": true, "job": "1", "jid": "1", "async": true })
        }
        "refresh_all" => {
            app.spawn("Refresh All", None, |ap| async move {
                let r = ap.refresh_all().await;
                notify_res("SideBot: Оновлення додатків", &r);
                r
            });
            json!({ "ok": true, "job": "1", "jid": "1", "async": true })
        }
        "refresh" | "reinstall" => {
            let b = req["bundle"].as_str().or_else(|| req["bundle_id"].as_str()).unwrap_or("").to_string();
            app.spawn("Refresh", None, move |ap| async move {
                let r = ap.refresh_app(&b).await;
                notify_res("SideBot: Оновлення", &r);
                r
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
                Ok(()) => {
                    let snap = app.snapshot();
                    let list = snap["app_ids"]["list"].as_array().cloned().unwrap_or_default();
                    let max = snap["app_ids"]["max"].as_u64().unwrap_or(10);
                    let left = snap["app_ids"]["left"].as_u64().unwrap_or_else(|| max.saturating_sub(list.len() as u64));
                    let lang = state::settings()["lang"].as_str().unwrap_or("uk").to_string();
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
                    let fmt_rem = |exp: u64| -> String {
                        if exp == 0 { return String::new(); }
                        let rem = exp.saturating_sub(now);
                        let d = rem / 86400;
                        let h = (rem % 86400) / 3600;
                        let m = (rem % 3600) / 60;
                        let s = rem % 60;
                        match lang.as_str() {
                            "ru" => if d > 0 { format!("{d} дн {h} ч {m} мин {s} сек") } else { format!("{h} ч {m} мин {s} сек") },
                            "de" => if d > 0 { format!("{d}T {h}Std {m}Min {s}Sek") } else { format!("{h}Std {m}Min {s}Sek") },
                            "en" => if d > 0 { format!("{d}d {h}h {m}m {s}s") } else { format!("{h}h {m}m {s}s") },
                            _ => if d > 0 { format!("{d} дн {h} год {m} хв {s} сек") } else { format!("{h} год {m} хв {s} сек") },
                        }
                    };
                    let installed = crate::install::installed();
                    let mut lines = vec![format!("Використано: {} з {} (залишилось {})", list.len(), max, left)];
                    let mut items = Vec::new();
                    for item in &list {
                        let t = item["title"].as_str().or_else(|| item["app"].as_str()).or_else(|| item["name"].as_str()).unwrap_or("App ID");
                        let bid = item["identifier"].as_str().or_else(|| item["id"].as_str()).unwrap_or("");
                        let exp_ts = item["expires"].as_u64().unwrap_or(0);
                        let exp_s = fmt_rem(exp_ts);
                        let icon = installed.iter().find(|i| !bid.is_empty() && (bid == i.bundle_id || bid.starts_with(&format!("{}.", i.bundle_id)) || (!i.original_id.is_empty() && (bid == i.original_id || bid.starts_with(&format!("{}.", i.original_id))))))
                            .map(|i| format!("/appicon/{}.png", crate::web::percent_encode(&i.bundle_id)))
                            .unwrap_or_default();
                        let mut line = format!("• {t}");
                        if !bid.is_empty() { line.push_str(&format!(" ({bid})")); }
                        if !exp_s.is_empty() { line.push_str(&format!(" — {exp_s}")); }
                        lines.push(line);
                        items.push(json!({ "name": t, "meta": bid, "bundle_id": bid, "exp": exp_s, "exp_ts": exp_ts, "icon": icon }));
                    }
                    json!({ "ok": true, "text": lines.join("\n"), "items": items, "state": build_state(app) })
                }
                Err(e) => json!({ "ok": false, "text": format!("❌ {e}"), "error": e }),
            }
        }
        "show" => {
            let screen = req["screen"].as_str().unwrap_or("");
            if screen == "appids" {
                let _ = app.load_app_ids().await;
                let snap = app.snapshot();
                let list = snap["app_ids"]["list"].as_array().cloned().unwrap_or_default();
                let max = snap["app_ids"]["max"].as_u64().unwrap_or(10);
                let left = snap["app_ids"]["left"].as_u64().unwrap_or_else(|| max.saturating_sub(list.len() as u64));
                let lang = state::settings()["lang"].as_str().unwrap_or("uk").to_string();
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
                let fmt_rem = |exp: u64| -> String {
                    if exp == 0 { return String::new(); }
                    let rem = exp.saturating_sub(now);
                    let d = rem / 86400;
                    let h = (rem % 86400) / 3600;
                    let m = (rem % 3600) / 60;
                    let s = rem % 60;
                    match lang.as_str() {
                        "ru" => if d > 0 { format!("{d} дн {h} ч {m} мин {s} сек") } else { format!("{h} ч {m} мин {s} сек") },
                        "de" => if d > 0 { format!("{d}T {h}Std {m}Min {s}Sek") } else { format!("{h}Std {m}Min {s}Sek") },
                        "en" => if d > 0 { format!("{d}d {h}h {m}m {s}s") } else { format!("{h}h {m}m {s}s") },
                        _ => if d > 0 { format!("{d} дн {h} год {m} хв {s} сек") } else { format!("{h} год {m} хв {s} сек") },
                    }
                };
                let installed = crate::install::installed();
                let mut lines = vec![format!("Використано: {} з {} (залишилось {})", list.len(), max, left)];
                let mut items = Vec::new();
                for item in &list {
                    let t = item["title"].as_str().or_else(|| item["app"].as_str()).or_else(|| item["name"].as_str()).unwrap_or("App ID");
                    let bid = item["identifier"].as_str().or_else(|| item["id"].as_str()).unwrap_or("");
                    let exp_ts = item["expires"].as_u64().unwrap_or(0);
                    let exp_s = fmt_rem(exp_ts);
                    let icon = installed.iter().find(|i| !bid.is_empty() && (bid == i.bundle_id || bid.starts_with(&format!("{}.", i.bundle_id)) || (!i.original_id.is_empty() && (bid == i.original_id || bid.starts_with(&format!("{}.", i.original_id))))))
                        .map(|i| format!("/appicon/{}.png", crate::web::percent_encode(&i.bundle_id)))
                        .unwrap_or_default();
                    let mut line = format!("• {t}");
                    if !bid.is_empty() { line.push_str(&format!(" ({bid})")); }
                    if !exp_s.is_empty() { line.push_str(&format!(" — {exp_s}")); }
                    lines.push(line);
                    items.push(json!({ "name": t, "meta": bid, "bundle_id": bid, "exp": exp_s, "exp_ts": exp_ts, "icon": icon }));
                }
                json!({ "ok": true, "text": lines.join("\n"), "items": items, "state": build_state(app) })
            } else {
                json!({ "ok": true, "state": build_state(app) })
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
            let r = app.enable_jit(&b).await;
            notify_res("SideBot: JIT", &r);
            match r {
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
                    let r = ap.enable_jit(&b).await;
                    notify_res("SideBot: JIT", &r);
                    r
                });
                return json!({ "ok": true, "job": "1", "jid": "1", "async": true });
            }
            json!({ "ok": true, "state": build_state(app) })
        }
        "check_update" => {
            match crate::update::newer_version_info().await {
                Ok((avail, remote)) => json!({
                    "ok": true,
                    "has_update": avail,
                    "local_version": crate::update::BUILD_TAG,
                    "remote_version": remote,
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
                let r = ap.sign_again(&b).await;
                notify_res("SideBot: Перепідпис", &r);
                r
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
            let _ = std::fs::remove_file(crate::pairing::flow::record_path());
            let _ = std::fs::remove_file(state::path("host.plist"));
            let _ = std::fs::remove_file(state::path("pairing"));
            json!({ "ok": true, "state": build_state(app) })
        }
        "list_programs" | "search_programs" => {
            let q = req["q"].as_str().or_else(|| req["query"].as_str()).unwrap_or("").trim().to_string();
            let ql = q.to_lowercase();
            let cat_f = req["category"].as_str().unwrap_or("").trim().to_lowercase();
            let src_f = req["source"].as_str().unwrap_or("").trim().to_lowercase();
            let off = req["offset"].as_u64().unwrap_or(0) as usize;
            let lim = req["limit"].as_u64().unwrap_or(30) as usize;
            let mut cat = app.catalog();
            if cat["apps"].as_array().map(|a| a.is_empty()).unwrap_or(true) {
                app.refresh_catalog();
                crate::rt::time::sleep(std::time::Duration::from_millis(1200)).await;
                cat = app.catalog();
            }
            let mut all_items = Vec::new();
            let mut slist: Vec<String> = Vec::new();
            let flek_url = if q.is_empty() {
                "https://nestapi.flekstore.com/apps?filter=updates&page=0".to_string()
            } else {
                format!("https://nestapi.flekstore.com/apps?filter=updates&page=0&search={}", pct_encode(&q))
            };
            if let Ok(resp) = crate::store::client().get(&flek_url).send().await {
                if let Ok(arr) = resp.json::<Vec<Json>>().await {
                    if !arr.is_empty() { slist.push("FlekStore".into()); }
                    if src_f.is_empty() || src_f == "flekstore" {
                        for e in arr {
                            let name = e["name"].as_str().unwrap_or("").to_string();
                            if name.is_empty() { continue; }
                            let fid = e["id"].as_u64().unwrap_or(0);
                            let icon = e["icon"].as_str().or_else(|| e["iconURL"].as_str()).unwrap_or("").to_string();
                            let ver = e["version"].as_str().unwrap_or("").to_string();
                            let dl = e["ipa"].as_str().or_else(|| e["downloadURL"].as_str()).unwrap_or("").to_string();
                            let desc = e["description"].as_str().or_else(|| e["short_description"].as_str()).unwrap_or("").to_string();
                            all_items.push(json!({
                                "name": name,
                                "bundle": format!("com.flekstore.app.{fid}"),
                                "bundle_id": format!("com.flekstore.app.{fid}"),
                                "version": ver,
                                "icon": icon,
                                "source": "FlekStore",
                                "desc": desc,
                                "shots": [],
                                "url": dl
                            }));
                        }
                    }
                }
            }
            if let Some(arr) = cat["apps"].as_array() {
                for a in arr {
                    let src_n = a["source"].as_str().unwrap_or("Repo");
                    if !src_n.is_empty() && !slist.iter().any(|x| x == src_n) {
                        slist.push(src_n.to_string());
                    }
                    if !src_f.is_empty() && src_n.to_lowercase() != src_f {
                        continue;
                    }
                    let acat = a["category"].as_str().unwrap_or("").to_lowercase();
                    if !cat_f.is_empty() && !acat.contains(&cat_f) {
                        continue;
                    }
                    let name = a["name"].as_str().unwrap_or("");
                    let bid = a["bundle_id"].as_str().unwrap_or("");
                    if !ql.is_empty() && !name.to_lowercase().contains(&ql) && !bid.to_lowercase().contains(&ql) {
                        continue;
                    }
                    let v0 = a["versions"].as_array().and_then(|vs| vs.first()).cloned().unwrap_or(Json::Null);
                    let sz = v0["size"].as_u64().unwrap_or(0);
                    let sz_mb = if sz > 1024 { format!("{:.1} MB", sz as f64 / 1_048_576.0) } else { String::new() };
                    let shots: Vec<String> = a["screenshots"].as_array().map(|s| s.iter().filter_map(|x| x.as_str().map(|u| u.to_string())).take(6).collect()).unwrap_or_default();
                    all_items.push(json!({
                        "name": name,
                        "dev": a["developer"].as_str().unwrap_or(""),
                        "bundle": bid,
                        "bundle_id": bid,
                        "version": v0["version"].as_str().or_else(|| a["version"].as_str()).unwrap_or(""),
                        "date": v0["date"].as_str().unwrap_or("").chars().take(10).collect::<String>(),
                        "size": sz_mb,
                        "cat": acat,
                        "icon": a["icon"].as_str().or_else(|| a["icon_url"].as_str()).unwrap_or(""),
                        "source": src_n,
                        "desc": a["description"].as_str().or_else(|| a["subtitle"].as_str()).unwrap_or(""),
                        "whats_new": v0["notes"].as_str().unwrap_or(""),
                        "shots": shots
                    }));
                }
            }
            let total = all_items.len();
            let slice: Vec<Json> = all_items.into_iter().skip(off).take(lim).collect();
            let more = off + slice.len() < total;
            json!({ "ok": true, "items": slice, "more": more, "sources_list": slist, "programs": slice, "apps": slice })
        }
        "pairing_pull" => {
            let code = req["code"].as_str().unwrap_or("").trim();
            let parts: Vec<&str> = code.split(':').collect();
            if parts.len() != 3 || parts[0] != "SB" {
                return json!({ "ok": false, "text": "❌ Невірний формат коду (має бути SB:...)" });
            }
            let fid = parts[1];
            let k_b64 = parts[2];
            let key = match base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, k_b64) {
                Ok(k) if k.len() == 16 => k,
                _ => return json!({ "ok": false, "text": "❌ Невірний ключ у коді" }),
            };
            let url = format!("https://tmpfiles.org/dl/{fid}/sb.bin");
            let resp = match crate::store::client().get(&url).send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => return json!({ "ok": false, "text": format!("❌ Сервер повернув HTTP {}", r.status()) }),
                Err(e) => return json!({ "ok": false, "text": format!("❌ Помилка завантаження: {e}") }),
            };
            let enc = match resp.bytes().await {
                Ok(b) if b.len() > 16 => b,
                _ => return json!({ "ok": false, "text": "❌ Пошкоджені дані" }),
            };
            let (tag, body) = (&enc[..16], &enc[16..]);
            use hmac::Mac;
            type HmacSha256 = hmac::Hmac<sha2::Sha256>;
            let mut mac = HmacSha256::new_from_slice(&key).unwrap();
            mac.update(body);
            let want = mac.finalize().into_bytes();
            if &want[..16] != tag {
                return json!({ "ok": false, "text": "❌ Невірний код або файл пошкоджено" });
            }
            use sha2::Digest;
            let mut plain = vec![0u8; body.len()];
            let mut pos = 0usize;
            let mut ctr = 0u32;
            while pos < body.len() {
                let mut h = sha2::Sha256::new();
                h.update(&key);
                h.update(&ctr.to_be_bytes());
                let blk = h.finalize();
                let n = (body.len() - pos).min(32);
                for i in 0..n { plain[pos + i] = body[pos + i] ^ blk[i]; }
                pos += n;
                ctr += 1;
            }
            let p = crate::pairing::flow::record_path();
            if let Some(dir) = p.parent() { let _ = crate::rootshell::files::make_dirs(dir); }
            match crate::state::write_private(&p, &plain) {
                Ok(()) => {
                    crate::rootshell::osc::notify("SideBot", "✅ Файл парингу отримано по коду!");
                    json!({ "ok": true, "pairing_path": p.display().to_string(), "text": "✅ Pairing saved!", "state": build_state(app) })
                }
                Err(e) => json!({ "ok": false, "text": format!("Save error: {e}") }),
            }
        }
        "test_ntfy" | "test_cell_notify" => {
            let topic = req["topic"].as_str()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| state::settings()["ntfy_topic"].as_str().map(|s| s.to_string()))
                .unwrap_or_default();
            if topic.is_empty() {
                return json!({ "ok": false, "text": "Вкажи ntfy topic" });
            }
            let url = format!("https://ntfy.sh/{topic}");
            let msg = if act == "test_cell_notify" { "SideBot cell refresh trigger" } else { "SideBot test notification" };
            match crate::store::client().post(&url).body(msg).send().await {
                Ok(r) if r.status().is_success() => json!({ "ok": true, "text": "✅ Тестове сповіщення надіслано" }),
                Ok(r) => json!({ "ok": false, "text": format!("ntfy HTTP {}", r.status()) }),
                Err(e) => json!({ "ok": false, "text": format!("ntfy error: {e}") }),
            }
        }
        "cert_use" => {
            match app.lc_certificate().await {
                Ok(m) => json!({ "ok": true, "text": m }),
                Err(e) => json!({ "ok": false, "error": e, "text": e }),
            }
        }
        "reset_uc" => {
            let mut s = state::settings();
            s["toggle_uc"] = json!(false);
            let _ = state::save_settings(&s);
            json!({ "ok": true, "state": build_state(app) })
        }
        "deactivate_app" => {
            let b = req["bundle"].as_str().or_else(|| req["bundle_id"].as_str()).unwrap_or("").trim().to_string();
            if b.is_empty() {
                return json!({ "ok": false, "text": "❌ Не вказано bundle_id" });
            }
            let ap = app.clone();
            let b2 = b.clone();
            let res = match ap.device().await {
                Ok(s) => crate::device::services::uninstall(&s, &b2).await.map(|_| format!("Вимкнено (слот звільнено): {b2}")),
                Err(e) => Err(e),
            };
            match res {
                Ok(msg) => {
                    let mut st = state::settings();
                    let mut dis = st["disabled_apps"].as_array().cloned().unwrap_or_default();
                    if !dis.iter().any(|x| x.as_str() == Some(&b)) {
                        dis.push(json!(b));
                    }
                    st["disabled_apps"] = json!(dis);
                    let _ = state::save_settings(&st);
                    json!({ "ok": true, "text": msg, "state": build_state(app) })
                }
                Err(e) => json!({ "ok": false, "text": format!("❌ {e}"), "state": build_state(app) }),
            }
        }
        "reactivate_app" => {
            let b = req["bundle"].as_str().or_else(|| req["bundle_id"].as_str()).unwrap_or("").trim().to_string();
            if !b.is_empty() {
                let mut st = state::settings();
                let dis: Vec<String> = st["disabled_apps"].as_array().cloned().unwrap_or_default()
                    .into_iter().filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .filter(|x| x != &b).collect();
                let installed = crate::install::installed();
                let active_others: Vec<_> = installed.iter()
                    .filter(|i| i.bundle_id != b && i.original_id != b && !dis.iter().any(|d| d == &i.bundle_id || d == &i.original_id))
                    .cloned().collect();
                st["disabled_apps"] = json!(dis);
                let _ = state::save_settings(&st);
                let ap2 = app.clone();
                let b2 = b.clone();
                crate::rt::spawn(async move {
                    if active_others.len() >= 2 {
                        if let Ok(sess) = ap2.device().await {
                            let victim = &active_others[0].bundle_id;
                            if crate::device::services::uninstall(&sess, victim).await.is_ok() {
                                let mut s2 = state::settings();
                                let mut d2 = s2["disabled_apps"].as_array().cloned().unwrap_or_default();
                                if !d2.iter().any(|x| x.as_str() == Some(victim)) {
                                    d2.push(json!(victim));
                                }
                                s2["disabled_apps"] = json!(d2);
                                let _ = state::save_settings(&s2);
                            }
                        }
                    }
                    let _ = ap2.refresh_app(&b2).await;
                });
            }
            json!({ "ok": true, "state": build_state(app) })
        }
        "toggle_source" | "set_backend" | "sign_dylib_remove" => {
            json!({ "ok": true, "state": build_state(app) })
        }
        "set_auto" | "toggle_autorefresh" | "set_ext" | "set_ask_signopts" | "sign_opts_set" | "set_cell" | "set_ntfy" | "toggle_uc" | "toggle_ack" => {
            let mut s = state::settings();
            if act == "toggle_autorefresh" {
                let next = req.get("on").and_then(|v| v.as_bool()).unwrap_or_else(|| {
                    !(s["set_auto"].as_bool().or_else(|| s["toggle_autorefresh"].as_bool()).unwrap_or(false))
                });
                s["set_auto"] = json!(next);
                s["toggle_autorefresh"] = json!(next);
                if next && s["auto_last"].as_str().unwrap_or("").is_empty() {
                    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    s["auto_last"] = json!(iso_from_unix(secs));
                }
            } else if let Some(v) = req.get("on").or_else(|| req.get("value")) {
                s[act] = v.clone();
            }
            if let Some(v) = req.get("topic") { s["ntfy_topic"] = v.clone(); }
            if let Some(v) = req.get("days") { s["auto_days"] = v.clone(); }
            if let Some(v) = req.get("hours") { s["auto_hours"] = v.clone(); }
            if let Some(v) = req.get("mins") { s["auto_mins"] = v.clone(); }
            if let Some(so) = req.get("sign_opts") {
                if let Some(v) = so.get("remove_extensions").or_else(|| so.get("rm_extensions")) { s["remove_extensions"] = v.clone(); }
                if let Some(v) = so.get("increased_memory") { s["increased_memory"] = v.clone(); }
            }
            if let Some(v) = req.get("ask") { s["set_ask_signopts"] = v.clone(); }
            if let Some(v) = req.get("remove_extensions") { s["remove_extensions"] = v.clone(); }
            if let Some(v) = req.get("increased_memory") { s["increased_memory"] = v.clone(); }
            let _ = state::save_settings(&s);
            json!({ "ok": true, "state": build_state(app) })
        }
        "sign_opts_get" => {
            let s = state::settings();
            let rm_ext = s["remove_extensions"].as_bool().unwrap_or(false);
            let inc_mem = s["increased_memory"].as_bool().unwrap_or(false);
            json!({
                "ok": true,
                "remove_extensions": rm_ext,
                "increased_memory": inc_mem,
                "sign_opts": {
                    "rm_extensions": rm_ext,
                    "remove_extensions": rm_ext,
                    "increased_memory": inc_mem
                }
            })
        }
        "tool_diag" => {
            let sub = req["sub"].as_str().unwrap_or("info");
            if sub == "reboot" {
                return match app.device().await {
                    Ok(s) => match crate::device::services::reboot_device(&s).await {
                        Ok(()) => json!({ "ok": true, "text": "🔄 Команду перезавантаження надіслано на iPhone" }),
                        Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                    },
                    Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                };
            }
            let snap = app.snapshot();
            let udid = snap["setup"]["udid"].as_str().unwrap_or("—");
            let paired = snap["setup"]["paired"].as_bool().unwrap_or(false);
            let vpn = app.check_route().await.is_ok();
            let mut out = format!("UDID: {udid}\nPaired: {paired}\nRoute/VPN: {vpn}");
            match app.device().await {
                Ok(s) => match crate::device::services::battery_info(&s).await {
                    Ok(b) => out = format!("{b}\n\n{out}"),
                    Err(e) => out = format!("⚠️ Батарея: {e}\n\n{out}"),
                },
                Err(e) => out = format!("⚠️ Пристрій: {e}\n\n{out}"),
            }
            json!({ "ok": true, "text": out })
        }
        "tool_location" => {
            let clear = req["clear"].as_bool().unwrap_or(false);
            if clear {
                match crate::device::dtx::clear_location(app).await {
                    Ok(t) => json!({ "ok": true, "text": t }),
                    Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                }
            } else {
                let lat_s = req["lat"].as_str().unwrap_or("").trim().replace(',', ".");
                let lon_s = req["lon"].as_str().unwrap_or("").trim().replace(',', ".");
                let lat: f64 = match lat_s.parse() {
                    Ok(v) if (-90.0..=90.0).contains(&v) => v,
                    _ => return json!({ "ok": false, "text": "❌ Некоректна широта (lat)" }),
                };
                let lon: f64 = match lon_s.parse() {
                    Ok(v) if (-180.0..=180.0).contains(&v) => v,
                    _ => return json!({ "ok": false, "text": "❌ Некоректна довгота (lon)" }),
                };
                match crate::device::dtx::set_location(app, lat, lon).await {
                    Ok(t) => json!({ "ok": true, "text": t }),
                    Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                }
            }
        }
        "ha_list" => {
            let bundle = req["bundle"].as_str().unwrap_or("").trim();
            let path = req["path"].as_str().unwrap_or("/Documents").trim();
            if bundle.is_empty() { return json!({ "ok": false, "text": "❌ Вкажіть Bundle ID" }); }
            match app.device().await {
                Ok(s) => match crate::device::services::app_container(&s, bundle, true).await {
                    Ok(mut afc) => match afc.read_dir(path).await {
                        Ok(names) => {
                            let mut entries = Vec::new();
                            for name in names {
                                let full = if path == "/" { format!("/{name}") } else { format!("{path}/{name}") };
                                let info = afc.file_info(&full).await.unwrap_or_default();
                                let is_dir = info.get("st_ifmt").map(|v| v == "S_IFDIR").unwrap_or(false);
                                let size: u64 = info.get("st_size").and_then(|v| v.parse().ok()).unwrap_or(0);
                                entries.push(json!({ "name": name, "path": full, "is_dir": is_dir, "size": size }));
                            }
                            entries.sort_by(|a, b| {
                                let da = a["is_dir"].as_bool().unwrap_or(false);
                                let db = b["is_dir"].as_bool().unwrap_or(false);
                                db.cmp(&da).then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
                            });
                            json!({ "ok": true, "path": path, "entries": entries })
                        }
                        Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                    },
                    Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                },
                Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
            }
        }
        "ha_read" => {
            use base64::Engine;
            let bundle = req["bundle"].as_str().unwrap_or("").trim();
            let path = req["path"].as_str().unwrap_or("").trim();
            if bundle.is_empty() || path.is_empty() { return json!({ "ok": false, "text": "❌ Порожні параметри" }); }
            match app.device().await {
                Ok(s) => match crate::device::services::app_container(&s, bundle, true).await {
                    Ok(mut afc) => match afc.read_file(path, 16 << 20).await {
                        Ok(bytes) => json!({
                            "ok": true,
                            "b64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                            "size": bytes.len()
                        }),
                        Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                    },
                    Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                },
                Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
            }
        }
        "ha_write" => {
            use base64::Engine;
            let bundle = req["bundle"].as_str().unwrap_or("").trim();
            let path = req["path"].as_str().unwrap_or("").trim();
            let b64 = req["b64"].as_str().unwrap_or("");
            let bytes = match base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) {
                Ok(v) => v,
                Err(e) => return json!({ "ok": false, "text": format!("❌ base64: {e}") }),
            };
            match app.device().await {
                Ok(s) => match crate::device::services::app_container(&s, bundle, true).await {
                    Ok(mut afc) => {
                        let total = bytes.len() as u64;
                        let mut cur = std::io::Cursor::new(bytes);
                        match afc.write_file(path, &mut cur, total, &mut |_, _| {}).await {
                            Ok(()) => json!({ "ok": true, "text": "✅ Файл записано" }),
                            Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                        }
                    }
                    Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                },
                Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
            }
        }
        "ha_delete" => {
            let bundle = req["bundle"].as_str().unwrap_or("").trim();
            let path = req["path"].as_str().unwrap_or("").trim();
            match app.device().await {
                Ok(s) => match crate::device::services::app_container(&s, bundle, true).await {
                    Ok(mut afc) => match afc.remove(path).await {
                        Ok(()) => json!({ "ok": true, "text": "🗑️ Видалено" }),
                        Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                    },
                    Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
                },
                Err(e) => json!({ "ok": false, "text": format!("❌ {e}") }),
            }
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
        "tool_screenshot" => {
            json!({ "ok": false, "text": "Not supported in rootshell WASI sandbox" })
        }
        _ => json!({ "ok": true, "state": build_state(app) }),
    }
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub async fn handle_appstore(app: &App, ep: &str, req: &Json) -> Json {
    match ep {
        "auth" => {
            let act = req["action"].as_str().unwrap_or("status");
            match act {
                "status" => {
                    let snap = app.snapshot();
                    let signed_in = snap["setup"]["signed_in"].as_bool().unwrap_or(false);
                    let apple_id = snap["setup"]["email"].as_str()
                        .or_else(|| snap["setup"]["apple_id"].as_str())
                        .unwrap_or("");
                    let profs = if signed_in && !apple_id.is_empty() {
                        vec![json!({ "id": "default", "apple_id": apple_id, "label": apple_id, "active": true })]
                    } else {
                        vec![]
                    };
                    json!({
                        "ok": true,
                        "signed_in": signed_in,
                        "apple_id": apple_id,
                        "profiles": profs,
                        "need_2fa": !snap["question"].is_null()
                    })
                }
                "login" | "profile_edit" => {
                    let email = req["email"].as_str().or_else(|| req["apple_id"].as_str()).unwrap_or("").to_string();
                    let pass = req["password"].as_str().unwrap_or("").to_string();
                    if email.is_empty() || pass.is_empty() {
                        return json!({ "ok": false, "error": "Email and password required" });
                    }
                    app.spawn("Apple ID", None, move |ap| async move {
                        ap.login(email, pass).await
                    });
                    json!({ "ok": true, "need_2fa": false, "async": true })
                }
                "code" => {
                    let code = req["code"].as_str().unwrap_or("").to_string();
                    let snap = app.snapshot();
                    if let Some(ask_id) = snap["question"]["id"].as_u64() {
                        app.answer(ask_id, Some(code));
                    }
                    json!({ "ok": true })
                }
                "logout" | "profile_delete" => {
                    app.sign_out().await;
                    json!({ "ok": true, "signed_in": false })
                }
                _ => json!({ "ok": true }),
            }
        }
        "log" => {
            let rec = crate::log::recent();
            json!({ "ok": true, "log": rec.join("\n") })
        }
        "search" | "charts" => {
            let q = req["query"].as_str().unwrap_or("app");
            let country = req["country"].as_str().unwrap_or("us");
            let limit = req["limit"].as_u64().unwrap_or(25);
            let url = format!(
                "https://itunes.apple.com/search?term={}&country={}&entity=software&limit={}",
                pct_encode(q),
                pct_encode(country),
                limit
            );
            match crate::store::client().get(&url).send().await {
                Ok(r) => match r.json::<Json>().await {
                    Ok(j) => {
                        let items = j["results"].as_array().cloned().unwrap_or_default();
                        json!({ "ok": true, "results": items, "apps": items })
                    }
                    Err(e) => json!({ "ok": false, "error": format!("iTunes JSON: {e}") }),
                },
                Err(e) => json!({ "ok": false, "error": format!("iTunes fetch: {e}") }),
            }
        }
        "downloads" => {
            let mut items = Vec::new();
            if let Ok(rd) = std::fs::read_dir(state::path("ipas")) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("ipa") {
                        let name = ent.file_name().to_string_lossy().to_string();
                        let size = ent.metadata().map(|m| m.len()).unwrap_or(0);
                        items.push(json!({ "file": name, "name": name, "size": size }));
                    }
                }
            }
            json!({ "ok": true, "items": items, "downloads": items })
        }
        "versions" => {
            let appid = req["appid"].as_u64().unwrap_or(0);
            let country = req["country"].as_str().unwrap_or("us");
            if appid == 0 {
                return json!({ "ok": true, "versions": [] });
            }
            let url = format!("https://itunes.apple.com/lookup?id={appid}&country={}", pct_encode(country));
            match crate::store::client().get(&url).send().await {
                Ok(r) => match r.json::<Json>().await {
                    Ok(j) => {
                        let ver = j["results"].as_array().and_then(|a| a.first()).and_then(|x| x["version"].as_str()).unwrap_or("");
                        let vers = if ver.is_empty() { vec![] } else { vec![json!({ "version": ver })] };
                        json!({ "ok": true, "appid": appid, "versions": vers })
                    }
                    Err(e) => json!({ "ok": false, "error": format!("iTunes lookup: {e}") }),
                },
                Err(e) => json!({ "ok": false, "error": format!("iTunes lookup: {e}") }),
            }
        }
        _ => json!({ "ok": false, "error": format!("Unsupported endpoint in rootshell: {ep}") }),
    }
}

pub fn start_auto_refresh_loop(app: App) {
    app.refresh_catalog();
    crate::rt::spawn(async move {
        crate::rt::time::sleep(std::time::Duration::from_secs(3)).await;
        if !app.snapshot()["setup"]["email"].as_str().unwrap_or("").is_empty() {
            let _ = app.load_app_ids().await;
        }
        let mut last_run = std::time::Instant::now();
        loop {
            crate::rt::time::sleep(std::time::Duration::from_secs(60)).await;
            let s = state::settings();
            let on = s["set_auto"].as_bool().or_else(|| s["toggle_autorefresh"].as_bool()).unwrap_or(false);
            if !on || app.busy() {
                continue;
            }
            let mins = s["auto_mins"].as_u64().filter(|&m| m > 0)
                .unwrap_or_else(|| s["auto_hours"].as_u64().unwrap_or(1).max(1) * 60);
            if last_run.elapsed() < std::time::Duration::from_secs(mins * 60) {
                continue;
            }
            last_run = std::time::Instant::now();
            let topic = s["ntfy_topic"].as_str().unwrap_or("").trim().to_string();
            let cell = s["set_cell"].as_bool().unwrap_or(false);
            if cell && !topic.is_empty() {
                let _ = crate::store::client().post(format!("https://ntfy.sh/{topic}"))
                    .body("SideBot: auto-refresh started").send().await;
            }
            crate::logf!("auto-refresh: starting scheduled refresh");
            let res = app.refresh_all().await;
            let mut s2 = state::settings();
            let n = s2["auto_n"].as_u64().unwrap_or(0) + 1;
            s2["auto_n"] = json!(n);
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            s2["auto_last"] = json!(iso_from_unix(secs));
            let _ = state::save_settings(&s2);
            match &res {
                Ok(m) => {
                    if !m.contains("No apps to refresh") {
                        crate::rootshell::osc::notify("SideBot Автооновлення", m);
                    }
                    if !topic.is_empty() {
                        let _ = crate::store::client().post(format!("https://ntfy.sh/{topic}"))
                            .body(format!("SideBot auto-refresh OK: {m}")).send().await;
                    }
                }
                Err(e) => {
                    crate::logf!("auto-refresh error: {e}");
                    crate::rootshell::osc::notify("SideBot Автооновлення — Помилка", e);
                }
            }
        }
    });
}
