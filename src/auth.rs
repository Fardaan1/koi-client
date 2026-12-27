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

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    expires_in: u64,
    #[serde(default)]
    error: Option<String>,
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

pub fn start_device_code(client: &Client) -> Result<DeviceCodeResponse, String> {
    let cid = client_id();
    let resp = client
        .post(format!("{CONSUMERS}/devicecode"))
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
                    "slow_down" => interval += 3,
                    "expired_token" => return Err("Device code expired. Try again.".into()),
                    "access_denied" => return Err("Sign-in was cancelled.".into()),
                    other => return Err(format!("Microsoft sign-in error: {other}")),
                }
            } else {
                return complete_from_ms_token(
                    client,
                    &tok.access_token,
                    tok.refresh_token.or(previous_refresh).unwrap_or_default(),
                    now() + tok.expires_in,
                );
            }
        }
        thread::sleep(Duration::from_secs(interval));
    }
}

pub fn refresh_session(client: &Client, refresh_token: &str) -> Result<AuthSession, String> {
    let cid = client_id();
    let resp = client
        .post(format!("{CONSUMERS}/token"))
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
        return Err(format!("Microsoft refresh error: {err}"));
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
    let xbl: XblResponse = client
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
        .map_err(|e| format!("Xbox Live auth failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Xbox Live rejected sign-in: {e}"))?
        .json()
        .map_err(|e| format!("Bad Xbox Live response: {e}"))?;

    let uhs = xbl
        .DisplayClaims
        .xui
        .first()
        .map(|c| c.uhs.clone())
        .ok_or("Missing Xbox user hash")?;

    // 2. XSTS token for Minecraft Services
    let xsts: XblResponse = client
        .post("https://xsts.auth.xboxlive.com/xsts/authorize")
        .header("x-xbl-contract-version", "1")
        .json(&json!({
            "Properties": { "Sandbox": "RETAIL", "UserTokens": [xbl.Token] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        }))
        .send()
        .map_err(|e| format!("XSTS auth failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("XSTS rejected sign-in (Xbox account may need Minecraft): {e}"))?
        .json()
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
