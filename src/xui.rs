//! Typed HTTP client for the API of a single 3x-ui panel (v3.4.0+).

use std::time::Duration;

use reqwest::{Method, StatusCode, redirect};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::Url;

use crate::{config::PanelConfig, error::PanelError};

type Result<T> = std::result::Result<T, PanelError>;

const TIMEOUT: Duration = Duration::from_secs(15);
const VISION: &str = "xtls-rprx-vision";
/// Protocols whose inbounds hold clients; others (http, mixed, tunnel...) are skipped.
const CLIENT_PROTOCOLS: [&str; 10] = [
    "vless",
    "vmess",
    "trojan",
    "shadowsocks",
    "hysteria",
    "wireguard",
    "amneziawg",
    "mtproto",
    "tuic",
    "masque",
];

/// A client as listed by a panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Client {
    pub email: String,
    #[serde(rename = "subId", default, deserialize_with = "null_default")]
    pub sub_id: String,
    /// Shown as the client's name.
    #[serde(default, deserialize_with = "null_default")]
    pub comment: String,
    #[serde(default, deserialize_with = "null_default")]
    pub enable: bool,
}

/// What is needed to create clients on a panel and link to its subscriptions.
#[derive(Debug, Clone)]
pub struct PanelInfo {
    inbound_ids: Vec<i64>,
    vision: bool,
    sub_base: String,
}

impl PanelInfo {
    pub fn subscription_url(&self, sub_id: &str) -> String {
        format!("{}{sub_id}", self.sub_base)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExternalSubscription {
    pub value: String,
    pub remark: String,
}

#[derive(Deserialize)]
struct Envelope {
    success: bool,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    obj: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboundOption {
    id: i64,
    protocol: String,
    #[serde(default)]
    tls_flow_capable: bool,
}

#[derive(Deserialize)]
struct SubSettings {
    #[serde(rename = "subEnable")]
    enable: bool,
    #[serde(rename = "subURI", default)]
    uri: String,
}

pub struct XuiClient {
    http: reqwest::Client,
    config: PanelConfig,
}

impl XuiClient {
    pub fn new(config: PanelConfig) -> Result<Self> {
        // Following a redirect would turn a POST into a GET, so report it instead.
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(redirect::Policy::none())
            .build()
            .map_err(transport)?;
        Ok(Self { http, config })
    }

    /// Checks that the panel is usable and reads its inbounds and subscription URL.
    pub async fn probe(&self) -> Result<PanelInfo> {
        let inbounds: Vec<InboundOption> = self.get(&["inbounds", "options"]).await?;
        let settings: SubSettings =
            decode(self.post(&["setting", "defaultSettings"], None).await?)?;
        if !settings.enable {
            return Err(PanelError::SubscriptionsDisabled);
        }
        let sub_base = match &self.config.sub_url {
            Some(url) => format!("{}/", url.as_str().trim_end_matches('/')),
            None => settings.uri,
        };
        if !Url::parse(&sub_base).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
            return Err(PanelError::InvalidSubUrl(sub_base));
        }
        let usable: Vec<_> = inbounds
            .into_iter()
            .filter(|i| CLIENT_PROTOCOLS.contains(&i.protocol.as_str()))
            .collect();
        if usable.is_empty() {
            return Err(PanelError::NoInbounds);
        }
        Ok(PanelInfo {
            vision: usable.iter().any(|i| i.tls_flow_capable),
            inbound_ids: usable.into_iter().map(|i| i.id).collect(),
            sub_base,
        })
    }

    pub async fn clients(&self) -> Result<Vec<Client>> {
        self.get(&["clients", "list"]).await
    }

    /// Creates an unlimited client on all inbounds found by [`Self::probe`].
    pub async fn create(
        &self,
        info: &PanelInfo,
        email: &str,
        sub_id: &str,
        comment: &str,
    ) -> Result<()> {
        let mut client = json!({
            "email": email,
            "subId": sub_id,
            "comment": comment,
            "enable": true,
        });
        if info.vision {
            client["flow"] = VISION.into(); // ignored by inbounds that can't use it
        }
        let body = json!({ "client": client, "inboundIds": info.inbound_ids });
        self.post(&["clients", "add"], Some(body)).await.map(drop)
    }

    /// Replaces all external links of a client.
    pub async fn set_external_subscriptions(
        &self,
        email: &str,
        subscriptions: &[ExternalSubscription],
    ) -> Result<()> {
        let links: Vec<_> = subscriptions
            .iter()
            .map(|s| json!({ "kind": "subscription", "value": s.value, "remark": s.remark }))
            .collect();
        self.post(
            &["clients", email, "externalLinks"],
            Some(json!({ "externalLinks": links })),
        )
        .await
        .map(drop)
    }

    /// Deletes the client that has both this email and this subscription ID.
    /// Returns whether it existed.
    pub async fn delete_matching(&self, email: &str, sub_id: &str) -> Result<bool> {
        let clients = self.clients().await?;
        if !clients
            .iter()
            .any(|c| c.email == email && c.sub_id == sub_id)
        {
            return Ok(false);
        }
        self.post(&["clients", "del", email], None).await?;
        Ok(true)
    }

    async fn get<T: DeserializeOwned>(&self, path: &[&str]) -> Result<Vec<T>> {
        // Go encodes an empty list as null.
        let obj = self.request(Method::GET, path, None).await?;
        Ok(decode::<Option<Vec<T>>>(obj)?.unwrap_or_default())
    }

    async fn post(&self, path: &[&str], body: Option<Value>) -> Result<Value> {
        self.request(Method::POST, path, body).await
    }

    async fn request(&self, method: Method, path: &[&str], body: Option<Value>) -> Result<Value> {
        let mut url = self.config.url.clone();
        url.path_segments_mut()
            .expect("config only accepts http(s) URLs")
            .pop_if_empty()
            .extend(["panel", "api"])
            .extend(path);
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(self.config.token.trim());
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(transport)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => return Err(PanelError::Unauthorized),
            StatusCode::FORBIDDEN => return Err(PanelError::Forbidden),
            StatusCode::NOT_FOUND => return Err(PanelError::NotFound),
            status => return Err(PanelError::Status(status.as_u16())),
        }
        let bytes = response.bytes().await.map_err(transport)?;
        let envelope: Envelope =
            serde_json::from_slice(&bytes).map_err(|e| PanelError::Decode(e.to_string()))?;
        if envelope.success {
            Ok(envelope.obj)
        } else {
            Err(PanelError::Rejected(envelope.msg))
        }
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|e| PanelError::Decode(e.to_string()))
}

/// The innermost cause ("connection refused") says more than reqwest's own message.
fn transport(error: reqwest::Error) -> PanelError {
    if error.is_timeout() {
        return PanelError::Transport("timed out".into());
    }
    let mut cause: &dyn std::error::Error = &error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    PanelError::Transport(cause.to_string())
}

fn null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}
