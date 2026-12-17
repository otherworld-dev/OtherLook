//! The real sync client: `SyncApi` over HTTPS with reqwest.

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Method;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;

use super::api::*;
use super::crypto::Kdf;

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Talks to Otherworld Web Services over HTTPS. Connection errors and timeouts become
/// `SyncError::Offline`.
pub struct HttpSyncApi {
    base: String,
    client: reqwest::Client,
}

impl HttpSyncApi {
    /// A client for the server at `base_url`. Every request times out after 20 s; if a client
    /// with that timeout can't be built (the TLS backend failed to load), this is an error
    /// rather than a client that could wait forever.
    pub fn new(base_url: &str) -> crate::Result<HttpSyncApi> {
        // Android's reqwest has no default TLS provider, so it gets the same rustls config as
        // the mail, DAV and sign-in clients; without it the client can't be built there.
        #[cfg(not(target_os = "android"))]
        let builder = reqwest::Client::builder().tls_backend_native();
        #[cfg(target_os = "android")]
        let builder = reqwest::Client::builder().tls_backend_preconfigured(crate::tls_android::client_config(false));
        let client = builder
            .timeout(TIMEOUT)
            .build()
            .map_err(|e| crate::Error::Invalid(format!("couldn't set up the connection to the sync server: {e}")))?;
        Ok(HttpSyncApi { base: base_url.trim_end_matches('/').to_string(), client })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> Result<Vec<u8>, SyncError> {
        let mut req = self.client.request(method, self.url(path));
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        if let Some(body) = body {
            req = req.header("Content-Type", "application/json").body(body.to_string());
        }
        let resp = req.send().await.map_err(|e| SyncError::Offline(e.without_url().to_string()))?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| SyncError::Offline(e.without_url().to_string()))?;
        if (200..300).contains(&status) {
            Ok(bytes.to_vec())
        } else {
            Err(map_error(status, &bytes))
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> Result<T, SyncError> {
        let bytes = self.send(method, path, token, body).await?;
        serde_json::from_slice(&bytes).map_err(|e| SyncError::Server(200, format!("unreadable reply: {e}")))
    }
}

fn enc(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

fn to_json<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// Turn a non-2xx status and its `{"error", "message"}` body into a `SyncError`.
pub fn map_error(status: u16, body: &[u8]) -> SyncError {
    #[derive(Deserialize, Default)]
    struct ErrBody {
        #[serde(default)]
        error: String,
        #[serde(default)]
        message: String,
    }
    let parsed: ErrBody = serde_json::from_slice(body).unwrap_or_default();
    let code = parsed.error;
    match (status, code.as_str()) {
        (401, "session_invalid") => SyncError::SessionInvalid,
        (401, _) => SyncError::BadCredentials,
        (402, "") => SyncError::Licence("licence_inactive".into()),
        (402, c) => SyncError::Licence(c.to_string()),
        (403, "read_only") => SyncError::ReadOnly,
        (409, _) => SyncError::Exists,
        (413, c) => SyncError::TooLarge(c.to_string()),
        (429, _) => SyncError::RateLimited,
        _ => {
            let msg = if !parsed.message.is_empty() { parsed.message } else { code };
            SyncError::Server(status, msg)
        }
    }
}

#[async_trait]
impl SyncApi for HttpSyncApi {
    async fn prelogin(&self, email_hash: &str) -> Result<Kdf, SyncError> {
        #[derive(Deserialize)]
        struct R {
            kdf: Kdf,
        }
        let r: R = self.call(Method::POST, "/v1/sync/prelogin", None, Some(json!({ "emailHash": email_hash }))).await?;
        Ok(r.kdf)
    }

    async fn create_space(&self, req: &CreateSpace) -> Result<Session, SyncError> {
        self.call(Method::POST, "/v1/sync/spaces", None, Some(to_json(req))).await
    }

    async fn sign_in(&self, email_hash: &str, auth_key: &[u8], device_label: &str) -> Result<SignIn, SyncError> {
        let body = json!({ "emailHash": email_hash, "authKey": enc(auth_key), "deviceLabel": device_label });
        self.call(Method::POST, "/v1/sync/sessions", None, Some(body)).await
    }

    async fn devices(&self, token: &str) -> Result<Vec<DeviceInfo>, SyncError> {
        #[derive(Deserialize)]
        struct R {
            sessions: Vec<DeviceInfo>,
        }
        let r: R = self.call(Method::GET, "/v1/sync/sessions", Some(token), None).await?;
        Ok(r.sessions)
    }

    async fn revoke_device(&self, token: &str, session_id: &str) -> Result<(), SyncError> {
        if !valid_item_id(session_id) {
            return Err(SyncError::Server(400, "bad session id".into()));
        }
        self.send(Method::DELETE, &format!("/v1/sync/sessions/{session_id}"), Some(token), None).await?;
        Ok(())
    }

    async fn recover_start(&self, email_hash: &str, recovery_auth_key: &[u8]) -> Result<RecoverStart, SyncError> {
        let body = json!({ "emailHash": email_hash, "recoveryAuthKey": enc(recovery_auth_key) });
        self.call(Method::POST, "/v1/sync/recover/start", None, Some(body)).await
    }

    async fn recover(&self, req: &Recover) -> Result<Recovered, SyncError> {
        self.call(Method::POST, "/v1/sync/recover", None, Some(to_json(req))).await
    }

    async fn change_passphrase(&self, token: &str, req: &ChangePassphrase) -> Result<(), SyncError> {
        self.send(Method::PUT, "/v1/sync/passphrase", Some(token), Some(to_json(req))).await?;
        Ok(())
    }

    async fn change_recovery(&self, token: &str, req: &ChangeRecovery) -> Result<(), SyncError> {
        self.send(Method::PUT, "/v1/sync/recovery", Some(token), Some(to_json(req))).await?;
        Ok(())
    }

    async fn link_licence(&self, token: &str, licence_key: &str) -> Result<Status, SyncError> {
        self.call(Method::PUT, "/v1/sync/licence", Some(token), Some(json!({ "licenceKey": licence_key }))).await
    }

    async fn unlink_licence(&self, token: &str) -> Result<(), SyncError> {
        self.send(Method::DELETE, "/v1/sync/licence", Some(token), None).await?;
        Ok(())
    }

    async fn status(&self, token: &str) -> Result<Status, SyncError> {
        self.call(Method::GET, "/v1/sync/status", Some(token), None).await
    }

    async fn pull(&self, token: &str, app: &str, since: i64, limit: u32) -> Result<Page, SyncError> {
        if !valid_app(app) {
            return Err(SyncError::Server(400, "bad app name".into()));
        }
        let path = format!("/v1/sync/items/{app}?since={since}&limit={limit}");
        self.call(Method::GET, &path, Some(token), None).await
    }

    async fn push(&self, token: &str, app: &str, changes: Vec<Change>) -> Result<PushResult, SyncError> {
        if !valid_app(app) {
            return Err(SyncError::Server(400, "bad app name".into()));
        }
        let path = format!("/v1/sync/items/{app}");
        self.call(Method::POST, &path, Some(token), Some(json!({ "changes": changes }))).await
    }

    async fn delete_space(&self, token: &str) -> Result<(), SyncError> {
        self.send(Method::DELETE, "/v1/sync/spaces/me", Some(token), None).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_status_and_code_to_errors() {
        assert_eq!(
            map_error(402, br#"{"error":"licence_seats_full","message":"All seats are used"}"#),
            SyncError::Licence("licence_seats_full".into())
        );
        assert_eq!(map_error(401, br#"{"error":"session_invalid"}"#), SyncError::SessionInvalid);
        assert_eq!(map_error(401, br#"{"error":"bad_credentials"}"#), SyncError::BadCredentials);
        assert_eq!(map_error(409, br#"{"error":"exists"}"#), SyncError::Exists);
        assert_eq!(map_error(403, br#"{"error":"read_only"}"#), SyncError::ReadOnly);
        assert_eq!(map_error(413, br#"{"error":"space_full"}"#), SyncError::TooLarge("space_full".into()));
        assert_eq!(map_error(429, br#"{"error":"rate_limited"}"#), SyncError::RateLimited);
        assert_eq!(
            map_error(500, br#"{"error":"oops","message":"Something broke"}"#),
            SyncError::Server(500, "Something broke".into())
        );
        // A body that is not JSON (a proxy error page) still maps by status.
        assert_eq!(map_error(502, b"<html>Bad gateway</html>"), SyncError::Server(502, String::new()));
        assert_eq!(map_error(401, b""), SyncError::BadCredentials);
    }

    #[test]
    fn builds_urls_from_the_base() {
        let api = HttpSyncApi::new("https://sync.example.test/").unwrap();
        assert_eq!(api.url("/v1/sync/status"), "https://sync.example.test/v1/sync/status");
    }

    #[tokio::test]
    async fn bad_names_are_refused_before_any_request() {
        let api = HttpSyncApi::new("http://127.0.0.1:1").unwrap();
        let err = api.pull("t", "Bad/App", 0, 10).await.unwrap_err();
        assert!(matches!(err, SyncError::Server(400, _)));
        let err = api.revoke_device("t", "../x").await.unwrap_err();
        assert!(matches!(err, SyncError::Server(400, _)));
    }

    #[tokio::test]
    async fn an_unreachable_server_is_offline() {
        let api = HttpSyncApi::new("http://127.0.0.1:1").unwrap();
        let err = api.prelogin("hash").await.unwrap_err();
        assert!(matches!(err, SyncError::Offline(_)));
    }
}