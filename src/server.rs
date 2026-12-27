//! Koi Client cloud sync & share backend.
//! Run `koi-server` locally or deploy it on your own VPS; set backend_url in Koi Client Settings.
//! Auth is bound to a verified Microsoft/Minecraft session (online mode only).

#[path = "storage.rs"]
mod storage;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tiny_http::{Header, Response, Server};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VerifiedUser {
    uuid: String,
    username: String,
    premium: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredShare {
    #[serde(default)]
    token: String,
    #[serde(default)]
    owner_uuid: String,
    #[serde(default)]
    owner_name: String,
    instance_name: String,
    mc_version: String,
    loader: crate::storage::Loader,
    loader_version: Option<String>,
    mod_count: usize,
    created_at: u64,
    settings_profile_name: String,
    keybind_count: usize,
    shader_pack: Option<String>,
    resource_pack_count: usize,
    mods: Vec<crate::storage::ModEntry>,
    settings: crate::storage::SettingsProfile,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Db {
    sessions: HashMap<String, VerifiedUser>,
    manifests: HashMap<String, serde_json::Value>,
    shares: HashMap<String, StoredShare>,
}

fn data_dir() -> PathBuf {
    let p = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into()))
        .join("KoiClient").join("server_data");
    let _ = fs::create_dir_all(&p);
    p
}

fn load_db() -> Db {
    let path = data_dir().join("db.json");
    if let Ok(s) = fs::read_to_string(&path) {
        if let Ok(db) = serde_json::from_str::<Db>(&s) { return db; }
    }
    Db { sessions: HashMap::new(), manifests: HashMap::new(), shares: HashMap::new() }
}

fn save_db(db: &Db) {
    if let Ok(s) = serde_json::to_string_pretty(db) {
        let _ = fs::write(data_dir().join("db.json"), s);
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn json_response(code: u16, body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let bytes = body.as_bytes().to_vec();
    let mut r = Response::from_data(bytes).with_status_code(code);
    if let Ok(h) = Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]) {
        r.add_header(h);
    }
    if let Ok(h) = Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]) {
        r.add_header(h);
    }
    r
}

fn err(code: u16, msg: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    json_response(code, &serde_json::json!({ "error": msg }).to_string())
}

fn bearer(req: &tiny_http::Request) -> Option<String> {
    req.headers().iter()
        .find(|h| h.field.equiv("Authorization"))
        .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
        .map(|s| s.trim().to_string())
}

fn verify_minecraft(uuid: &str, mc_token: &str, username: &str) -> Result<bool, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build().map_err(|e| e.to_string())?;
    let resp = client.get("https://api.minecraftservices.com/minecraft/profile")
        .bearer_auth(mc_token).send().map_err(|e| format!("Minecraft verification failed: {e}"))?;
    if !resp.status().is_success() {
        return Err("Invalid Minecraft access token".into());
    }
    let profile: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    let real_uuid = profile.get("id").and_then(|v| v.as_str()).unwrap_or("").replace('-', "");
    if real_uuid != uuid.replace('-', "") {
        return Err("Session UUID does not match Minecraft profile".into());
    }
    let ent = client.get("https://api.minecraftservices.com/entitlements/mcstore")
        .bearer_auth(mc_token).send().map_err(|e| e.to_string())?;
    if !ent.status().is_success() {
        return Err("Could not verify Minecraft ownership".into());
    }
    let ent_json: serde_json::Value = ent.json().unwrap_or_default();
    let owns = ent_json.get("items").and_then(|v| v.as_array())
        .map(|items| items.iter().any(|i| i.get("name").and_then(|n| n.as_str())
            .map(|n| n == "product_minecraft" || n == "game_minecraft" || n.starts_with("product_minecraft"))
            .unwrap_or(false)))
        .unwrap_or(false);
    if !owns {
        return Err("Minecraft Java Edition is not owned by this account".into());
    }
    let premium = match std::env::var("KOI_PREMIUM_UUIDS") {
        Ok(list) if !list.trim().is_empty() => list.split(',').any(|u| u.trim().eq_ignore_ascii_case(&real_uuid)),
        _ => true, // Verified online-mode owners get cloud sync by default on self-hosted backend
    };
    let _ = username;
    Ok(premium)
}

fn main() {
    let port: u16 = std::env::var("KOI_SERVER_PORT")
        .ok().and_then(|s| s.parse().ok()).unwrap_or(7610);
    let addr = format!("0.0.0.0:{port}");
    let server = Server::http(&addr).expect("Failed to bind sync server");
    println!("Koi Client sync server listening on {addr}");
    let db = Arc::new(Mutex::new(load_db()));

    for mut req in server.incoming_requests() {
        let path = req.url().split('?').next().unwrap_or("").to_string();
        let method = req.method().as_str().to_string();
        let response = match (method.as_str(), path.as_str()) {
            ("GET", "/api/health") => json_response(200, r#"{"ok":true,"service":"koi-sync"}"#),
            ("OPTIONS", _) => {
                let mut r = Response::from_string("").with_status_code(204);
                if let Ok(h) = Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]) { r.add_header(h); }
                if let Ok(h) = Header::from_bytes(&b"Access-Control-Allow-Headers"[..], &b"Authorization, Content-Type"[..]) { r.add_header(h); }
                if let Ok(h) = Header::from_bytes(&b"Access-Control-Allow-Methods"[..], &b"GET, POST, PUT, DELETE, OPTIONS"[..]) { r.add_header(h); }
                r
            }
            ("POST", "/api/auth") => {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                #[derive(Deserialize)]
                struct AuthReq { uuid: String, mc_token: String, username: String }
                match serde_json::from_str::<AuthReq>(&body) {
                    Ok(a) => match verify_minecraft(&a.uuid, &a.mc_token, &a.username) {
                        Ok(premium) => {
                            let uuid = a.uuid.replace('-', "");
                            // One stable session key per UUID (self-hosted convenience)
                            let token = {
                                use sha2::{Digest, Sha256};
                                hex::encode(Sha256::digest(format!("koi:{uuid}:{}", now() / 86400)))
                            };
                            let mut d = db.lock().unwrap();
                            d.sessions.insert(token.clone(), VerifiedUser {
                                uuid: uuid.clone(),
                                username: a.username.clone(),
                                premium,
                            });
                            save_db(&d);
                            let msg: String = if premium { "Premium cloud sync active".into() } else { "Online mode verified".into() };
                            json_response(200, &serde_json::json!({ "token": token, "premium": premium, "message": msg }).to_string())
                        }
                        Err(e) => err(401, &e),
                    },
                    Err(e) => err(400, &format!("Bad auth payload: {e}")),
                }
            }
            ("GET", "/api/manifest") => {
                let key = bearer(&req);
                let d = db.lock().unwrap();
                match key.and_then(|k| d.sessions.get(&k).cloned()) {
                    Some(_user) => match d.manifests.get(&_user.uuid) {
                        Some(m) => json_response(200, &m.to_string()),
                        None => json_response(200, "null"),
                    },
                    None => err(401, "Unauthorized"),
                }
            }
            ("PUT", "/api/manifest") => {
                let key = bearer(&req);
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let mut d = db.lock().unwrap();
                match key.and_then(|k| d.sessions.get(&k).cloned()) {
                    Some(user) if user.premium => match serde_json::from_str::<serde_json::Value>(&body) {
                        Ok(mut val) => {
                            if let Some(obj) = val.as_object_mut() {
                                obj.insert("owner_uuid".into(), serde_json::json!(user.uuid));
                                obj.insert("updated_at".into(), serde_json::json!(now()));
                            }
                            d.manifests.insert(user.uuid.clone(), val.clone());
                            save_db(&d);
                            json_response(200, &serde_json::json!({ "ok": true }).to_string())
                        }
                        Err(e) => err(400, &format!("Bad manifest: {e}")),
                    },
                    Some(_) => err(403, "Premium required for cloud sync"),
                    None => err(401, "Unauthorized"),
                }
            }
            ("POST", "/api/shares") => {
                let key = bearer(&req);
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let mut d = db.lock().unwrap();
                match key.and_then(|k| d.sessions.get(&k).cloned()) {
                    Some(user) if user.premium => match serde_json::from_str::<StoredShare>(&body) {
                        Ok(mut share) => {
                            let token = uuid::Uuid::new_v4().simple().to_string();
                            share.token = token.clone();
                            share.owner_uuid = user.uuid.clone();
                            share.owner_name = user.username.clone();
                            share.created_at = now();
                            let link = format!("koiclient://share/{token}");
                            d.shares.insert(token, share);
                            save_db(&d);
                            json_response(200, &serde_json::json!({ "link": link }).to_string())
                        }
                        Err(e) => err(400, &format!("Bad share payload: {e}")),
                    },
                    Some(_) => err(403, "Premium required to create invite links"),
                    None => err(401, "Unauthorized"),
                }
            }
            (_, _) if path.starts_with("/api/shares/") => {
                let token = path.trim_start_matches("/api/shares/").trim_end_matches("/clone");
                let d = db.lock().unwrap();
                match d.shares.get(token) {
                    Some(share) => json_response(200, &serde_json::to_string(share).unwrap_or_default()),
                    None => err(404, "Invite link expired or unknown"),
                }
            }
            _ => err(404, "Not found"),
        };
        let _ = req.respond(response);
    }
}
