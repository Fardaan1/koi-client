use crate::storage::{now, AuthSession};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::json;
use std::thread;
use std::time::Duration;

// Public Microsoft OAuth client ID used by open-source Minecraft launchers
// (Prism/Freesm); device-code flow enabled on the consumers tenant with no
// secret or Azure subscription required. Override with KOI_MS_CLIENT_ID.
pub fn client_id() -> String {
    std::env::var("KOI_MS_CLIENT_ID")
        .unwrap_or_else(|_| "c36a9fb6-4f2a-41ff-90bd-ae7cc92031eb".to_string())
}

const SCOPE: &str = "XboxLive.SignIn XboxLive.offline_access";
const CONSUMERS: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0";

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
    #[serde(default)]
    pub message: String,
}

fn default_expires() -> u64 { 3600 }

#[derive(Debug, Deserialize)]
struct TokenResponse {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default = "default_expires")]
    expires_in: u64,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct XblResponse {
    Token: String,
    DisplayClaims: XblClaims,
}
#[derive(Debug, Deserialize)]
struct XblClaims {
    xui: Vec<XuiClaim>,
}
#[derive(Debug, Deserialize)]
struct XuiClaim {
    uhs: String,
}

#[derive(Debug, Deserialize)]
struct McProfile {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct Entitlements {
    items: Vec<EntitlementItem>,
}
#[derive(Debug, Deserialize)]
struct EntitlementItem {
    name: String,
}

fn ms_error(err: &str, desc: Option<&str>) -> String {
    match desc {
        Some(d) if !d.is_empty() => format!("Microsoft sign-in error ({err}): {d}"),
        _ => format!("Microsoft sign-in error: {err}"),
    }
}

pub fn start_device_code(client: &Client) -> Result<DeviceCodeResponse, String> {
    let cid = client_id();
    let resp = client
        .post(format!("{CONSUMERS}/devicecode"))
        .header("Accept", "application/json")
        .form(&[("client_id", cid.as_str()), ("scope", SCOPE)])
        .send()
        .map_err(|e| format!("Microsoft connection failed: {e}"))?;
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    if !status.is_success() {
        return Err(format!("Microsoft device code error ({status}): {body}"));
    }
    serde_json::from_str(&body).map_err(|e| format!("Bad device code response: {e}"))
}

pub fn poll_device_code(
    client: &Client,
    device: &DeviceCodeResponse,
    previous_refresh: Option<String>,
) -> Result<AuthSession, String> {
    let deadline = now() + device.expires_in;
    let mut interval = device.interval.max(3);
    loop {
        if now() >= deadline {
            return Err("Sign-in timed out. Try again.".into());
        }
        let cid = client_id();
        let resp = client
            .post(format!("{CONSUMERS}/token"))
            .header("Accept", "application/json")
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", cid.as_str()),
                ("device_code", device.device_code.as_str()),
            ])
            .send()
            .map_err(|e| format!("Token request failed: {e}"))?;
        let body = resp.text().unwrap_or_default();
        if let Ok(tok) = serde_json::from_str::<TokenResponse>(&body) {
            if let Some(err) = tok.error {
                match err.as_str() {
                    "authorization_pending" => {}
                    "slow_down" => interval += 5,
                    "expired_token" => return Err("Device code expired. Try again.".into()),
                    "access_denied" => return Err("Sign-in was cancelled.".into()),
                    other => return Err(ms_error(other, tok.error_description.as_deref())),
                }
            } else if !tok.access_token.is_empty() {
                return complete_from_ms_token(
                    client,
                    &tok.access_token,
                    tok.refresh_token.or(previous_refresh).unwrap_or_default(),
                    now() + tok.expires_in,
                );
            } else {
                return Err(format!("Microsoft sign-in error: {body}"));
            }
        } else if !body.is_empty() {
            // Error payloads from Microsoft sometimes omit the token fields;
            // surface the description instead of silently polling until timeout.
            let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            if let Some(e) = v.get("error").and_then(|x| x.as_str()) {
                if e == "authorization_pending" || e == "slow_down" {
                    if e == "slow_down" { interval += 5; }
                } else if e == "expired_token" {
                    return Err("Device code expired. Try again.".into());
                } else if e == "access_denied" {
                    return Err("Sign-in was cancelled.".into());
                } else {
                    return Err(ms_error(e, v.get("error_description").and_then(|x| x.as_str())));
                }
            }
        }
        thread::sleep(Duration::from_secs(interval));
    }
}

pub fn refresh_session(client: &Client, refresh_token: &str) -> Result<AuthSession, String> {
    let cid = client_id();
    let resp = client
        .post(format!("{CONSUMERS}/token"))
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", cid.as_str()),
            ("refresh_token", refresh_token),
            ("scope", SCOPE),
        ])
        .send()
        .map_err(|e| format!("Refresh failed: {e}"))?;
    let body = resp.text().unwrap_or_default();
    let tok: TokenResponse =
        serde_json::from_str(&body).map_err(|_| format!("Microsoft refresh rejected: {body}"))?;
    if let Some(err) = tok.error {
        return Err(ms_error(&format!("refresh: {err}"), tok.error_description.as_deref()));
    }
    if tok.access_token.is_empty() {
        return Err(format!("Microsoft refresh rejected: {body}"));
    }
    complete_from_ms_token(
        client,
        &tok.access_token,
        tok.refresh_token.unwrap_or_else(|| refresh_token.to_string()),
        now() + tok.expires_in,
    )
}

pub fn complete_from_ms_token(
    client: &Client,
    ms_access_token: &str,
    ms_refresh_token: String,
    _ms_expires_at: u64,
) -> Result<AuthSession, String> {
    // 1. Xbox Live authenticate
    let xbl_resp = client
        .post("https://user.auth.xboxlive.com/user/authenticate")
        .header("x-xbl-contract-version", "1")
        .json(&json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={ms_access_token}")
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT"
        }))
        .send()
        .map_err(|e| format!("Xbox Live auth failed: {e}"))?;
    let xbl_status = xbl_resp.status();
    let xbl_body = xbl_resp.text().unwrap_or_default();
    if !xbl_status.is_success() {
        return Err(format!("Xbox Live rejected sign-in ({xbl_status}): {xbl_body}"));
    }
    let xbl: XblResponse = serde_json::from_str(&xbl_body)
        .map_err(|e| format!("Bad Xbox Live response: {e}"))?;

    let uhs = xbl
        .DisplayClaims
        .xui
        .first()
        .map(|c| c.uhs.clone())
        .ok_or("Missing Xbox user hash")?;

    // 2. XSTS token for Minecraft Services
    let xsts_resp = client
        .post("https://xsts.auth.xboxlive.com/xsts/authorize")
        .header("x-xbl-contract-version", "1")
        .json(&json!({
            "Properties": { "Sandbox": "RETAIL", "UserTokens": [xbl.Token] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        }))
        .send()
        .map_err(|e| format!("XSTS auth failed: {e}"))?;
    let xsts_status = xsts_resp.status();
    let xsts_body = xsts_resp.text().unwrap_or_default();
    if !xsts_status.is_success() {
        let v: serde_json::Value = serde_json::from_str(&xsts_body).unwrap_or_default();
        let code = v.get("XErr").and_then(|x| x.as_i64()).unwrap_or(0);
        let hint = match code {
            2148916233 => "This Microsoft account has no Xbox profile. Sign in once at xbox.com to create one, then try again.",
            2148916238 => "Xbox requires an adult account or a country supported by Xbox Live. Check your Microsoft account settings.",
            2148916235 => "Xbox Live is not available in this country/region.",
            2148916236 => "Xbox requires age verification for this account.",
            _ => "Xbox Live / XSTS rejected this account.",
        };
        return Err(format!("{hint} (XErr {code})"));
    }
    let xsts: XblResponse = serde_json::from_str(&xsts_body)
        .map_err(|e| format!("Bad XSTS response: {e}"))?;

    // 3. Minecraft access token
    let mc: TokenResponse = client
        .post("https://api.minecraftservices.com/authentication/login_with_xbox")
        .json(&json!({ "identityToken": format!("XBL3.0 x={uhs};{}", xsts.Token) }))
        .send()
        .map_err(|e| format!("Minecraft Services failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Minecraft Services rejected this app: {e}"))?
        .json()
        .map_err(|e| format!("Bad Minecraft token response: {e}"))?;

    // 4. Profile + entitlement (ONLINE MODE ONLY: must own Minecraft Java Edition)
    let profile: McProfile = client
        .get("https://api.minecraftservices.com/minecraft/profile")
        .bearer_auth(&mc.access_token)
        .send()
        .map_err(|e| format!("Profile fetch failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Could not load Minecraft profile: {e}"))?
        .json()
        .map_err(|e| format!("Bad profile response: {e}"))?;

    let ent_resp = client
        .get("https://api.minecraftservices.com/entitlements/mcstore")
        .bearer_auth(&mc.access_token)
        .send()
        .map_err(|e| format!("Entitlement check failed: {e}"))?;
    if !ent_resp.status().is_success() {
        return Err("Could not verify Minecraft ownership. Online mode requires Minecraft Java Edition.".into());
    }
    let ent: Entitlements = ent_resp.json().unwrap_or(Entitlements { items: vec![] });
    let owns = ent.items.iter().any(|i| {
        i.name == "product_minecraft" || i.name == "game_minecraft" || i.name.starts_with("product_minecraft")
    });
    if !owns {
        return Err("Minecraft Java Edition is not owned by this account. Sign in with an owning account, or use offline mode.".into());
    }

    Ok(AuthSession {
        mc_token: mc.access_token,
        ms_refresh_token: ms_refresh_token,
        username: profile.name,
        uuid: profile.id.replace('-', ""),
        xuid: uhs,
        expires_at: now() + mc.expires_in.min(3600),
        offline: false,
    })
}
