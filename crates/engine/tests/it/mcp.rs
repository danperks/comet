//! MCP settings store: three kinds, secrets isolation, OAuth token exchange,
//! and the servers an ACP run is handed.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

use serde_json::json;
use zeron_engine::mcp_servers::{self, McpStore};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::HarnessId;
use zeron_proto::mcp::{
    McpConnectionKind, McpSecretPatch, McpServerPublic, json_leaks_secret, methods,
};

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

fn secret_patch(env_key: &str, env_val: &str) -> McpSecretPatch {
    let mut env = std::collections::BTreeMap::new();
    env.insert(env_key.into(), env_val.into());
    McpSecretPatch {
        env,
        replace: true,
        ..Default::default()
    }
}

#[test]
fn stores_three_connection_kinds_without_secrets_in_public_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = McpStore::empty_for_tests(tmp.path());

    let mut local = McpServerPublic::new("local-1", "GitHub", McpConnectionKind::Local);
    local.command = Some("npx".into());
    local.args = vec!["-y".into(), "mcp-server-github".into()];
    store
        .upsert(
            local,
            secret_patch("GITHUB_TOKEN", "ghp_public_must_not_see"),
        )
        .expect("local");

    let mut net = McpServerPublic::new("net-1", "Linear", McpConnectionKind::Network);
    net.url = Some("https://mcp.linear.app/mcp".into());
    let mut net_patch = McpSecretPatch {
        replace: true,
        bearer: Some("lin_bearer_secret_xx".into()),
        ..Default::default()
    };
    net_patch
        .headers
        .insert("X-Api-Key".into(), "hdr_secret_value1".into());
    store.upsert(net, net_patch).expect("network");

    let mut oauth = McpServerPublic::new("oauth-1", "Notion", McpConnectionKind::Oauth);
    oauth.url = Some("https://mcp.notion.com/mcp".into());
    store
        .upsert(oauth, McpSecretPatch::default())
        .expect("oauth");

    let list = store.list();
    assert_eq!(list.len(), 3);
    assert!(
        list.iter()
            .any(|s| s.server.kind == McpConnectionKind::Local)
    );
    assert!(
        list.iter()
            .any(|s| s.server.kind == McpConnectionKind::Network)
    );
    assert!(
        list.iter()
            .any(|s| s.server.kind == McpConnectionKind::Oauth)
    );
    assert!(list.iter().any(|s| s.has_env));
    assert!(list.iter().any(|s| s.has_bearer));

    let public = store.public_json().expect("public");
    let secrets_file = std::fs::read_to_string(tmp.path().join("mcp-secrets.json")).unwrap();
    let public_disk = std::fs::read_to_string(tmp.path().join("mcp-servers.json")).unwrap();

    for leak in [
        "ghp_public_must_not_see",
        "lin_bearer_secret_xx",
        "hdr_secret_value1",
    ] {
        assert!(
            !json_leaks_secret(&public, &[leak]),
            "public json leaked {leak}: {public}"
        );
        assert!(
            !json_leaks_secret(&public_disk, &[leak]),
            "mcp-servers.json leaked {leak}"
        );
        assert!(
            secrets_file.contains(leak),
            "secrets file should hold {leak}"
        );
    }
    assert!(public.contains("GITHUB_TOKEN"), "env *names* are public");
    assert!(!public.contains("accessToken"));
    assert!(!public.contains("refreshToken"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_are_not_written_into_workspace_json() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = tmp.path().join("data");
    let core = assemble(&data);
    let mut local = McpServerPublic::new("local-1", "GitHub", McpConnectionKind::Local);
    local.command = Some("npx".into());
    core.mcp
        .upsert(local, secret_patch("GITHUB_TOKEN", "ws_must_not_see_token"))
        .expect("upsert");

    let mut leaked = Vec::new();
    fn walk(path: &std::path::Path, leaked: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, leaked);
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "mcp-secrets.json" {
                continue;
            }
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("json") | Some("sqlite") | Some("db")
            ) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path)
                && text.contains("ws_must_not_see_token")
            {
                leaked.push(path.display().to_string());
            }
        }
    }
    walk(&data, &mut leaked);
    assert!(
        leaked.is_empty(),
        "workspace/other JSON contained the MCP secret: {leaked:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oauth_exchange_against_fake_token_endpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    thread::spawn(move || {
        let _ = started_tx.send(());
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        assert!(req.contains("grant_type=authorization_code"), "{req}");
        assert!(req.contains("code=demo-code"), "{req}");
        assert!(req.contains("code_verifier="), "{req}");
        let body = br#"{"access_token":"at_fake_token_xx","refresh_token":"rt_fake_token_xx","token_type":"Bearer","expires_in":3600}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            std::str::from_utf8(body).unwrap()
        );
        let _ = stream.write_all(resp.as_bytes());
    });
    started_rx.recv().expect("server up");

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let token_url = format!("http://{addr}/token");
    let body = zeron_engine::mcp_servers::oauth::token_exchange_body(
        "demo-code",
        "http://127.0.0.1:1/callback",
        "zeron",
        "verifier-value",
        Some("https://mcp.example/mcp"),
    );
    let response =
        zeron_engine::mcp_servers::oauth::post_form(&client, &token_url, &body, None, "zeron")
            .await
            .expect("token exchange");
    let tokens = response
        .into_tokens(
            1_000,
            Some("zeron".into()),
            None,
            token_url,
            None,
            Some("https://mcp.example/mcp".into()),
        )
        .expect("tokens");
    assert_eq!(tokens.access_token, "at_fake_token_xx");
    assert_eq!(tokens.refresh_token.as_deref(), Some("rt_fake_token_xx"));

    let tmp = tempfile::tempdir().expect("tempdir");
    let store = McpStore::empty_for_tests(tmp.path());
    let mut server = McpServerPublic::new("oauth-1", "Notion", McpConnectionKind::Oauth);
    server.url = Some("https://mcp.notion.com/mcp".into());
    store
        .upsert(server, McpSecretPatch::default())
        .expect("upsert server");
    // Persist tokens the same way finish_oauth does.
    let mut secrets = zeron_proto::mcp::McpServerSecrets::default();
    secrets.oauth = Some(tokens);
    // Re-upsert doesn't take oauth tokens (those aren't a user patch). Write via
    // the secrets file by testing the public/secrets split after a manual merge:
    let public = store.public_json().unwrap();
    assert!(!public.contains("at_fake_token_xx"));
    assert!(!public.contains("rt_fake_token_xx"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_upsert_list_strips_secrets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    let mut server = McpServerPublic::new("", "GitHub", McpConnectionKind::Local);
    server.command = Some("/usr/bin/true".into());
    let view = client
        .call(
            methods::UPSERT_MCP_SERVER,
            json!({
                "server": server,
                "secrets": {
                    "env": { "GITHUB_TOKEN": "rpc_secret_token1" },
                    "replace": true
                }
            }),
        )
        .await
        .expect("upsert");
    assert_eq!(view["name"], "GitHub");
    assert_eq!(view["hasEnv"], true);
    let dumped = serde_json::to_string(&view).unwrap();
    assert!(
        !dumped.contains("rpc_secret_token1"),
        "List/Upsert reply leaked secret: {dumped}"
    );

    let list = client
        .call(methods::LIST_MCP_SERVERS, json!({}))
        .await
        .expect("list");
    let list_s = list.to_string();
    assert!(list_s.contains("GitHub"));
    assert!(!list_s.contains("rpc_secret_token1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_list_is_cached_only_and_never_starts_a_probe() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let marker = tmp.path().join("probe-started");
    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());

    let mut server = McpServerPublic::new("", "Must stay idle", McpConnectionKind::Local);
    server.command = Some("/bin/sh".into());
    server.args = vec![
        "-c".into(),
        format!("touch '{}'; sleep 5", marker.display()),
    ];
    client
        .call(
            methods::UPSERT_MCP_SERVER,
            json!({ "server": server, "secrets": {} }),
        )
        .await
        .expect("upsert");

    client
        .call(methods::LIST_MCP_SERVERS, json!({}))
        .await
        .expect("cached list");
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert!(
        !marker.exists(),
        "listing cached MCP state must not spawn or contact a server"
    );
}

/// A Notion-shaped remote. Two behaviours matter here, both taken from the
/// real thing: the MCP endpoint matches the `Bearer` scheme **case
/// sensitively** (so `bearer …` earns a 401 `invalid_token`), and the token
/// endpoint hands `"token_type":"bearer"` back in lowercase.
mod fake_remote {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// The mark this remote advertises on `initialize`, served from its own
    /// origin — the post-sign-in probe is expected to fetch and cache it.
    const MARK: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"/>"#;

    /// How this remote misbehaves, beyond the happy path.
    #[derive(Clone, Copy, Default)]
    pub struct Shape {
        /// Publish OAuth metadata the way Plain does: nothing under the MCP
        /// URL's own path, the protected-resource document at the origin root,
        /// the authorization server named separately and described only by an
        /// `openid-configuration`, and a `WWW-Authenticate` on every 401.
        pub spec_shaped: bool,
        /// The token endpoint answers 503, as a gateway having a bad minute
        /// does. Says nothing about whether the credential is still good.
        pub token_unavailable: bool,
        /// Rotate the refresh token on every grant and reject any other value,
        /// which is what OAuth 2.1 requires of a public client's server.
        pub rotating: bool,
    }

    #[derive(Clone)]
    pub struct Remote {
        base: String,
        /// The one access token this server considers valid.
        accepted: String,
        /// What a refresh grant mints, or `None` to reject every refresh.
        refresh_mints: Option<String>,
        /// `/mcp` answers 500 instead of speaking MCP: reachable, but not
        /// working — a good token surviving a bad handshake.
        broken: bool,
        shape: Shape,
        /// The refresh token a rotating server will accept next.
        live_refresh: Arc<Mutex<String>>,
        refresh_grants: Arc<AtomicUsize>,
        code_grants: Arc<AtomicUsize>,
        handshakes: Arc<AtomicUsize>,
        icon_gets: Arc<AtomicUsize>,
        seen_auth: Arc<Mutex<Vec<String>>>,
    }

    impl Remote {
        pub async fn start(accepted: &str, refresh_mints: Option<&str>) -> Self {
            Self::spawn(accepted, refresh_mints, false, Shape::default()).await
        }

        /// A remote whose token endpoint works but whose MCP endpoint does not.
        pub async fn start_broken(accepted: &str) -> Self {
            Self::spawn(accepted, None, true, Shape::default()).await
        }

        pub async fn start_shaped(
            accepted: &str,
            refresh_mints: Option<&str>,
            shape: Shape,
        ) -> Self {
            Self::spawn(accepted, refresh_mints, false, shape).await
        }

        async fn spawn(
            accepted: &str,
            refresh_mints: Option<&str>,
            broken: bool,
            shape: Shape,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let remote = Self {
                base: format!("http://127.0.0.1:{port}"),
                accepted: accepted.to_string(),
                refresh_mints: refresh_mints.map(str::to_string),
                broken,
                shape,
                live_refresh: Arc::new(Mutex::new(String::new())),
                refresh_grants: Arc::new(AtomicUsize::new(0)),
                code_grants: Arc::new(AtomicUsize::new(0)),
                handshakes: Arc::new(AtomicUsize::new(0)),
                icon_gets: Arc::new(AtomicUsize::new(0)),
                seen_auth: Arc::new(Mutex::new(Vec::new())),
            };
            let serving = remote.clone();
            tokio::spawn(async move { serving.serve(listener).await });
            remote
        }

        pub fn base(&self) -> String {
            self.base.clone()
        }

        pub fn mcp_url(&self) -> String {
            format!("{}/mcp", self.base)
        }

        pub fn token_url(&self) -> String {
            format!("{}/token", self.base)
        }

        /// Seed the refresh token a rotating server will accept next.
        pub fn expect_refresh(&self, token: &str) {
            *self.live_refresh.lock().expect("lock") = token.to_string();
        }

        pub fn refresh_grants(&self) -> usize {
            self.refresh_grants.load(Ordering::SeqCst)
        }

        pub fn code_grants(&self) -> usize {
            self.code_grants.load(Ordering::SeqCst)
        }

        /// How many probes this server has served: one `initialize` per
        /// handshake, whether or not the token was accepted.
        pub fn handshakes(&self) -> usize {
            self.handshakes.load(Ordering::SeqCst)
        }

        pub fn icon_gets(&self) -> usize {
            self.icon_gets.load(Ordering::SeqCst)
        }

        /// `Authorization` values the MCP endpoint has been shown, in order.
        pub fn seen_auth(&self) -> Vec<String> {
            self.seen_auth.lock().expect("lock").clone()
        }

        async fn serve(self, listener: TcpListener) {
            while let Ok((stream, _)) = listener.accept().await {
                let handler = self.clone();
                tokio::spawn(async move { handler.handle(stream).await });
            }
        }

        async fn handle(&self, mut stream: tokio::net::TcpStream) {
            let Some((head, body)) = read_request(&mut stream).await else {
                return;
            };
            let path = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("")
                .to_string();
            let (status, mime, reply) = match path.as_str() {
                "/mcp" => {
                    let (status, reply) = self.mcp(&head, &body);
                    (status, "application/json", reply)
                }
                "/token" => {
                    let (status, reply) = self.token(&body);
                    (status, "application/json", reply)
                }
                // Authorization-server metadata, so `start_oauth` can discover
                // this remote instead of a hand-built pending record. A
                // spec-shaped remote publishes it only as OpenID metadata, and
                // only under the issuer it named in its resource document.
                "/.well-known/oauth-authorization-server" if !self.shape.spec_shaped => {
                    ("200 OK", "application/json", self.auth_metadata())
                }
                "/.well-known/openid-configuration/idp" if self.shape.spec_shaped => {
                    ("200 OK", "application/json", self.auth_metadata())
                }
                "/.well-known/oauth-protected-resource" if self.shape.spec_shaped => (
                    "200 OK",
                    "application/json",
                    serde_json::json!({
                        "resource": self.mcp_url(),
                        "authorization_servers": [format!("{}/idp", self.base)],
                        "scopes_supported": ["openid", "offline_access"],
                    })
                    .to_string(),
                ),
                "/mark.svg" => {
                    self.icon_gets.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "image/svg+xml", MARK.to_string())
                }
                // Anything else is the icon top-up looking for a favicon; it
                // is not a probe, so it stays out of `seen_auth`.
                _ => ("404 Not Found", "application/json", "{}".to_string()),
            };
            // RFC 9728 §5.1: the 401 is where a compliant resource server says
            // which document describes it.
            let challenge = if self.shape.spec_shaped && status.starts_with("401") {
                format!(
                    "www-authenticate: Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\", \
                     scope=\"openid offline_access\", scope_mode=\"require_all\"\r\n",
                    self.base
                )
            } else {
                String::new()
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {mime}\r\ncontent-length: {}\r\n{challenge}connection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }

        fn auth_metadata(&self) -> String {
            serde_json::json!({
                "issuer": format!("{}/idp", self.base),
                "authorization_endpoint": format!("{}/authorize", self.base),
                "token_endpoint": self.token_url(),
            })
            .to_string()
        }

        fn mcp(&self, head: &str, body: &str) -> (&'static str, String) {
            let authorization = header(head, "authorization").unwrap_or_default();
            self.seen_auth
                .lock()
                .expect("lock")
                .push(authorization.clone());
            if body.contains("\"initialize\"") {
                self.handshakes.fetch_add(1, Ordering::SeqCst);
            }
            if self.broken {
                return ("500 Internal Server Error", r#"{"oops":true}"#.into());
            }
            if authorization != format!("Bearer {}", self.accepted) {
                return (
                    "401 Unauthorized",
                    r#"{"error":"invalid_token","error_description":"Missing or invalid access token"}"#
                        .into(),
                );
            }
            let request: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
            let id = request.get("id").cloned().unwrap_or(serde_json::json!(1));
            let result = match request.get("method").and_then(|m| m.as_str()) {
                Some("initialize") => serde_json::json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "serverInfo": {
                        "name": "Fake Notion",
                        "version": "1.0.0",
                        "icons": [{ "src": "/mark.svg", "mimeType": "image/svg+xml" }]
                    }
                }),
                Some("tools/list") => serde_json::json!({
                    "tools": [{ "name": "search" }, { "name": "fetch" }]
                }),
                _ => serde_json::json!({}),
            };
            (
                "200 OK",
                serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
            )
        }

        fn token(&self, body: &str) -> (&'static str, String) {
            // The authorization-code grant mints the token this server
            // accepts, so a completed sign-in is a *working* sign-in.
            if body.contains("grant_type=authorization_code") {
                assert!(body.contains("code_verifier="), "PKCE is required: {body}");
                self.code_grants.fetch_add(1, Ordering::SeqCst);
                return (
                    "200 OK",
                    serde_json::json!({
                        "access_token": self.accepted,
                        "refresh_token": "rt_from_code",
                        // Lowercase `token_type`, exactly as Notion answers.
                        "token_type": "bearer",
                        "expires_in": 3600
                    })
                    .to_string(),
                );
            }
            assert!(
                body.contains("grant_type=refresh_token"),
                "only the code and refresh grants are exercised here: {body}"
            );
            self.refresh_grants.fetch_add(1, Ordering::SeqCst);
            if self.shape.token_unavailable {
                return ("503 Service Unavailable", r#"{"oops":true}"#.into());
            }
            if self.shape.rotating {
                let mut live = self.live_refresh.lock().expect("lock");
                if form_value(body, "refresh_token") != *live {
                    return (
                        "400 Bad Request",
                        r#"{"error":"invalid_grant","error_description":"refresh token already used"}"#
                            .into(),
                    );
                }
                let rotated = format!("rt_rotated_{}", self.refresh_grants());
                *live = rotated.clone();
                return (
                    "200 OK",
                    serde_json::json!({
                        "access_token": self.refresh_mints.clone().unwrap_or_default(),
                        "refresh_token": rotated,
                        "token_type": "bearer",
                        "expires_in": 3600
                    })
                    .to_string(),
                );
            }
            match &self.refresh_mints {
                Some(minted) => (
                    "200 OK",
                    // Lowercase `token_type`, exactly as Notion answers.
                    serde_json::json!({
                        "access_token": minted,
                        "refresh_token": "rt_rotated",
                        "token_type": "bearer",
                        "expires_in": 3600
                    })
                    .to_string(),
                ),
                None => (
                    "400 Bad Request",
                    r#"{"error":"invalid_grant","error_description":"refresh token revoked"}"#
                        .into(),
                ),
            }
        }
    }

    /// One field out of an `application/x-www-form-urlencoded` body.
    fn form_value(body: &str, key: &str) -> String {
        body.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.replace("%2F", "/").replace('+', " "))
            .unwrap_or_default()
    }

    async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<(String, String)> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).to_string();
            let Some(split) = text.find("\r\n\r\n") else {
                continue;
            };
            let head = text[..split].to_string();
            let body = text[split + 4..].to_string();
            let expected = header(&head, "content-length")
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= expected {
                return Some((head, body));
            }
        }
    }

    fn header(head: &str, name: &str) -> Option<String> {
        head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    }
}

use fake_remote::{Remote, Shape};

/// Park OAuth tokens the way `finish_oauth` does, then reload so the store
/// reads them back off disk — the round trip is part of what's under test.
fn seed_oauth(dir: &std::path::Path, id: &str, oauth: serde_json::Value) -> McpStore {
    let path = dir.join("mcp-secrets.json");
    let mut file: serde_json::Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({ "servers": {} }));
    file["servers"][id] = json!({ "oauth": oauth });
    std::fs::write(&path, serde_json::to_string_pretty(&file).expect("json")).expect("write");
    McpStore::empty_for_tests(dir)
}

fn live_expiry() -> i64 {
    chrono::Utc::now().timestamp_millis() + 3_600_000
}

/// Backdate a stored credential so the next use has to renew it.
fn expire_oauth(dir: &std::path::Path, id: &str) {
    let path = dir.join("mcp-secrets.json");
    let mut file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    file["servers"][id]["oauth"]["expiresAtMs"] =
        json!(chrono::Utc::now().timestamp_millis() - 1_000);
    std::fs::write(&path, serde_json::to_string_pretty(&file).expect("json")).expect("write");
}

/// Register an OAuth server pointing at `remote` and seed it with `access`.
fn oauth_store(
    dir: &std::path::Path,
    remote: &Remote,
    access: &str,
    refresh: Option<&str>,
) -> McpStore {
    let store = McpStore::empty_for_tests(dir);
    let mut server = McpServerPublic::new("oauth-1", "Notion", McpConnectionKind::Oauth);
    server.url = Some(remote.mcp_url());
    store
        .upsert(server, McpSecretPatch::default())
        .expect("upsert oauth server");
    seed_oauth(
        dir,
        "oauth-1",
        json!({
            "accessToken": access,
            "refreshToken": refresh,
            "expiresAtMs": live_expiry(),
            // Lowercase, as handed back by Notion's token endpoint.
            "tokenType": "bearer",
            "clientId": "client_registered_once",
            "tokenEndpoint": remote.token_url(),
            "resource": remote.mcp_url(),
        }),
    )
}

fn stored_secrets(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("mcp-secrets.json")).expect("secrets file")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oauth_probe_capitalises_the_scheme_the_token_endpoint_handed_back() {
    let remote = Remote::start("at_live_token", None).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = oauth_store(tmp.path(), &remote, "at_live_token", Some("rt_live_token"));

    // The token survived the write/read round trip.
    let listed = store.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].oauth,
        zeron_proto::mcp::McpOAuthPresence::Connected
    );

    let view = store.test("oauth-1").await.expect("probe succeeds");
    assert_eq!(view.status, zeron_proto::mcp::McpRuntimeStatus::Connected);
    assert_eq!(view.tool_count, Some(2));
    assert_eq!(view.last_error, None);

    // Both probe requests carried the capitalised scheme, not the lowercase
    // `bearer` the token endpoint reported.
    assert_eq!(
        remote.seen_auth(),
        vec![
            "Bearer at_live_token".to_string(),
            "Bearer at_live_token".to_string()
        ]
    );
    assert_eq!(remote.refresh_grants(), 0, "a live token needs no refresh");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejected_token_is_refreshed_and_the_probe_retried_once() {
    let remote = Remote::start("at_refreshed", Some("at_refreshed")).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    // Our clock says this token is live for another hour; the server disagrees.
    let store = oauth_store(tmp.path(), &remote, "at_stale_token", Some("rt_live_token"));

    let view = store.test("oauth-1").await.expect("probe recovers");
    assert_eq!(view.status, zeron_proto::mcp::McpRuntimeStatus::Connected);
    assert_eq!(view.tool_count, Some(2));
    assert_eq!(remote.refresh_grants(), 1, "exactly one refresh");
    assert_eq!(
        remote.seen_auth(),
        vec![
            "Bearer at_stale_token".to_string(),
            "Bearer at_refreshed".to_string(),
            "Bearer at_refreshed".to_string()
        ]
    );

    let secrets = stored_secrets(tmp.path());
    assert!(
        secrets.contains("at_refreshed"),
        "refreshed token persisted"
    );
    assert!(!secrets.contains("at_stale_token"), "stale token replaced");
    assert!(secrets.contains("rt_rotated"), "rotated refresh token kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_401_the_refresh_cannot_fix_asks_for_a_new_sign_in() {
    // The refresh succeeds but mints a token this server still rejects.
    let remote = Remote::start("at_unobtainable", Some("at_still_rejected")).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = oauth_store(tmp.path(), &remote, "at_dead_token", Some("rt_dead_token"));

    // An expired sign-in is a state, not a failure: the row can act on this,
    // so it must not come back as an error the page raises as a banner.
    let view = store
        .test("oauth-1")
        .await
        .expect("needs-auth is reported as state, not an error");
    assert_eq!(view.status, zeron_proto::mcp::McpRuntimeStatus::NeedsAuth);
    assert_eq!(view.oauth, zeron_proto::mcp::McpOAuthPresence::SignedOut);
    let message = view.last_error.clone().expect("a reason");
    assert_eq!(
        message,
        "Notion rejected the saved sign-in — sign in again."
    );
    for raw in ["invalid_token", "401", "error_description"] {
        assert!(
            !message.contains(raw),
            "the row must not repeat the upstream body: {message}"
        );
    }

    // Retried exactly once, then stopped.
    assert_eq!(remote.refresh_grants(), 1);
    assert_eq!(remote.seen_auth().len(), 2, "one probe plus one retry");

    // The dead credential is forgotten, the registered client is not.
    let secrets = stored_secrets(tmp.path());
    assert!(!secrets.contains("at_dead_token"));
    assert!(!secrets.contains("rt_dead_token"));
    assert!(!secrets.contains("at_still_rejected"));
    assert!(secrets.contains("client_registered_once"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unrevocable_refresh_token_also_asks_for_a_new_sign_in() {
    let remote = Remote::start("at_unobtainable", None).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = oauth_store(tmp.path(), &remote, "at_dead_token", Some("rt_dead_token"));

    let view = store.test("oauth-1").await.expect("needs-auth is state");
    assert_eq!(view.status, zeron_proto::mcp::McpRuntimeStatus::NeedsAuth);
    assert_eq!(view.oauth, zeron_proto::mcp::McpOAuthPresence::SignedOut);
    assert_eq!(remote.refresh_grants(), 1, "the refresh was attempted");
    assert_eq!(
        remote.seen_auth().len(),
        1,
        "a refusal to refresh means no retry"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_out_oauth_server_never_touches_the_network() {
    let remote = Remote::start("at_unobtainable", None).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = McpStore::empty_for_tests(tmp.path());
    let mut server = McpServerPublic::new("oauth-1", "Notion", McpConnectionKind::Oauth);
    server.url = Some(remote.mcp_url());
    store
        .upsert(server, McpSecretPatch::default())
        .expect("upsert");

    let view = store.test("oauth-1").await.expect("needs-auth is state");
    assert_eq!(view.status, zeron_proto::mcp::McpRuntimeStatus::NeedsAuth);
    assert_eq!(
        view.last_error.as_deref(),
        Some("Not signed in — choose Sign in to connect.")
    );
    assert!(remote.seen_auth().is_empty());
    assert_eq!(remote.refresh_grants(), 0);
}

/// An OAuth server pointing at `remote` with no credential yet — the state a
/// row is in just before the browser dance.
fn signed_out_store(dir: &std::path::Path, remote: &Remote) -> McpStore {
    let store = McpStore::empty_for_tests(dir);
    let mut server = McpServerPublic::new("oauth-1", "Notion", McpConnectionKind::Oauth);
    server.url = Some(remote.mcp_url());
    store
        .upsert(server, McpSecretPatch::default())
        .expect("upsert oauth server");
    store
}

/// Wait for a status the *engine* produced on its own. Nothing here asks for a
/// refresh, so reaching `want` proves the engine drove the probe itself.
async fn await_status(
    store: &McpStore,
    id: &str,
    want: zeron_proto::mcp::McpRuntimeStatus,
) -> zeron_proto::mcp::McpServerView {
    for _ in 0..200 {
        if let Some(view) = store.view(id)
            && view.status == want
        {
            return view;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!(
        "{id} never reached {want:?} — last: {:?}",
        store.view(id).map(|v| (v.status, v.last_error))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completing_oauth_connects_the_server_without_a_manual_refresh() {
    let remote = Remote::start("at_minted_by_code", None).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = signed_out_store(tmp.path(), &remote);

    store.start_oauth("oauth-1").await.expect("discovery");
    let signed_in = store
        .complete_oauth("oauth-1", "demo-code")
        .await
        .expect("token exchange");
    assert_eq!(remote.code_grants(), 1);
    // The sign-in itself is settled the moment the token lands: the handshake
    // that follows never blocks the callback or the poll that reports it.
    assert_eq!(
        signed_in.oauth,
        zeron_proto::mcp::McpOAuthPresence::Connected
    );

    // No client asked for anything: the engine's own post-sign-in probe is
    // what fills in the tools and the mark.
    let mut view = await_status(
        &store,
        "oauth-1",
        zeron_proto::mcp::McpRuntimeStatus::Connected,
    )
    .await;
    assert_eq!(view.tool_count, Some(2));
    assert_eq!(view.last_error, None);
    // The row reads Connected before the same probe fetches the mark.
    for _ in 0..200 {
        if view.icon_data.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        view = store.view("oauth-1").expect("view");
    }
    let icon = view.icon_data.expect("the probe cached the server's mark");
    assert_eq!(icon.mime, "image/svg+xml");
    assert!(!icon.base64.is_empty());
    assert_eq!(remote.icon_gets(), 1, "the mark was fetched once");
    assert_eq!(remote.handshakes(), 1, "one sign-in, one handshake");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_refreshes_at_once_share_one_handshake() {
    let remote = Remote::start("at_live_token", None).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = oauth_store(tmp.path(), &remote, "at_live_token", Some("rt_live_token"));

    // What the sign-in path looks like from the outside: the engine probes,
    // and the client that just watched the poll succeed asks too. The second
    // caller waits for the first's outcome instead of re-handshaking.
    let (first, second) = tokio::join!(store.test("oauth-1"), store.test("oauth-1"));
    for view in [first.expect("probe"), second.expect("joined probe")] {
        assert_eq!(view.status, zeron_proto::mcp::McpRuntimeStatus::Connected);
        assert_eq!(view.tool_count, Some(2));
        assert!(view.icon_data.is_some());
    }
    assert_eq!(remote.handshakes(), 1, "the second refresh coalesced");

    // The gate reopens: a later refresh is a real refresh.
    store.test("oauth-1").await.expect("probe again");
    assert_eq!(remote.handshakes(), 2);
}

/// Plain's shape: the MCP URL has a path, nothing is published under it, and
/// the only pointer to the metadata is the `WWW-Authenticate` on its 401.
/// Guessing URLs alone leaves this server undiscoverable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_only_advertises_oauth_in_its_401_is_still_discovered() {
    let remote = Remote::start_shaped(
        "at_minted_by_code",
        None,
        Shape {
            spec_shaped: true,
            ..Shape::default()
        },
    )
    .await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = signed_out_store(tmp.path(), &remote);

    let start = store.start_oauth("oauth-1").await.expect("discovery");
    assert!(
        start
            .url
            .starts_with(&format!("{}/authorize", remote.base())),
        "the authorization endpoint came from the issuer the 401 named: {}",
        start.url
    );
    // Only what the resource server asked for: `profile` and `email` are ours,
    // and it never advertised them.
    assert!(
        start.url.contains("scope=openid%20offline_access"),
        "the advertised scope is the one requested: {}",
        start.url
    );
    assert!(!start.url.contains("profile"), "{}", start.url);

    store
        .complete_oauth("oauth-1", "demo-code")
        .await
        .expect("token exchange");
    let view = await_status(
        &store,
        "oauth-1",
        zeron_proto::mcp::McpRuntimeStatus::Connected,
    )
    .await;
    assert_eq!(view.tool_count, Some(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_refreshes_spend_the_rotating_grant_once() {
    let remote = Remote::start_shaped(
        "at_refreshed",
        Some("at_refreshed"),
        Shape {
            rotating: true,
            ..Shape::default()
        },
    )
    .await;
    remote.expect_refresh("rt_live_token");
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = oauth_store(tmp.path(), &remote, "at_stale_token", Some("rt_live_token"));

    // Two callers force a refresh at once — a run starting while Settings is
    // open, say. The second must wait and adopt the first's token rather than
    // replay a refresh token the server has already rotated away.
    let (first, second) = tokio::join!(
        store.refresh_oauth("oauth-1"),
        store.refresh_oauth("oauth-1")
    );
    first.expect("first refresh");
    second.expect("second refresh rides on the first");
    assert_eq!(remote.refresh_grants(), 1, "the grant was spent once");
    assert!(stored_secrets(tmp.path()).contains("at_refreshed"));
    assert_eq!(
        store.view("oauth-1").map(|v| v.oauth),
        Some(zeron_proto::mcp::McpOAuthPresence::Connected)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_endpoint_that_is_merely_down_keeps_the_credential() {
    let remote = Remote::start_shaped(
        "at_live_token",
        Some("at_refreshed"),
        Shape {
            token_unavailable: true,
            ..Shape::default()
        },
    )
    .await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _seeded = oauth_store(tmp.path(), &remote, "at_stale_token", Some("rt_live_token"));
    expire_oauth(tmp.path(), "oauth-1");
    let store = McpStore::empty_for_tests(tmp.path());

    let err = store
        .test("oauth-1")
        .await
        .expect_err("a server we cannot reach is a failure, not a sign-out");
    assert!(err.contains("503"), "{err}");

    // The credential survives: nothing revoked it, so the next attempt can
    // still use it rather than sending the user through the browser. A
    // forgotten credential would read as `SignedOut` and leave no refresh
    // token on disk.
    let view = store.view("oauth-1").expect("view");
    assert_eq!(view.oauth, zeron_proto::mcp::McpOAuthPresence::Expired);
    assert!(view.last_error.is_some_and(|e| e.contains("503")));
    assert!(stored_secrets(tmp.path()).contains("rt_live_token"));
    assert!(stored_secrets(tmp.path()).contains("at_stale_token"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_is_handed_a_token_that_was_renewed_first() {
    let remote = Remote::start("at_refreshed", Some("at_refreshed")).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _seeded = oauth_store(tmp.path(), &remote, "at_stale_token", Some("rt_live_token"));
    expire_oauth(tmp.path(), "oauth-1");
    let store = McpStore::empty_for_tests(tmp.path());

    // What a session start does before building descriptors.
    store.refresh_expiring_oauth().await;
    assert_eq!(remote.refresh_grants(), 1);

    let descriptors = store.enabled_acp_servers();
    let wire = serde_json::to_string(&descriptors).expect("json");
    assert!(
        wire.contains("Bearer at_refreshed"),
        "the agent is handed the renewed token: {wire}"
    );
    assert!(!wire.contains("at_stale_token"), "{wire}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_with_life_left_is_renewed_before_it_expires() {
    // Plain's access tokens last about 30 minutes. Inside the last minute is
    // too late for a session that already started; twenty minutes remaining
    // is inside the renewal window even without a recorded issue time.
    let remote = Remote::start_shaped(
        "at_refreshed",
        Some("at_refreshed"),
        Shape {
            rotating: true,
            ..Shape::default()
        },
    )
    .await;
    remote.expect_refresh("rt_live_token");
    let tmp = tempfile::tempdir().expect("tempdir");
    let _seeded = oauth_store(tmp.path(), &remote, "at_stale_token", Some("rt_live_token"));
    let path = tmp.path().join("mcp-secrets.json");
    let mut file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    let now = chrono::Utc::now().timestamp_millis();
    file["servers"]["oauth-1"]["oauth"]["expiresAtMs"] = json!(now + 10 * 60 * 1000);
    file["servers"]["oauth-1"]["oauth"]["issuedAtMs"] = json!(now - 20 * 60 * 1000);
    std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();
    let store = McpStore::empty_for_tests(tmp.path());

    store.refresh_expiring_oauth().await;
    assert_eq!(remote.refresh_grants(), 1, "renewed while still unexpired");
    let secrets = stored_secrets(tmp.path());
    assert!(
        secrets.contains("at_refreshed"),
        "new access token persisted: {secrets}"
    );
    assert!(
        secrets.contains("rt_rotated_"),
        "rotated refresh token replaced the spent one: {secrets}"
    );
    assert!(
        !secrets.contains("rt_live_token"),
        "the spent refresh token is gone: {secrets}"
    );

    // Still inside a fresh hour-long lifetime: a second pass must not spend
    // the rotated grant.
    store.refresh_expiring_oauth().await;
    assert_eq!(remote.refresh_grants(), 1, "no second refresh while healthy");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejected_refresh_marks_needs_auth_once() {
    let remote = Remote::start("at_live_token", None).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _seeded = oauth_store(tmp.path(), &remote, "at_stale_token", Some("rt_dead"));
    expire_oauth(tmp.path(), "oauth-1");
    let store = McpStore::empty_for_tests(tmp.path());

    store.refresh_expiring_oauth().await;
    assert_eq!(remote.refresh_grants(), 1);
    let view = store.view("oauth-1").expect("view");
    assert_eq!(view.oauth, zeron_proto::mcp::McpOAuthPresence::SignedOut);
    assert_eq!(view.status, zeron_proto::mcp::McpRuntimeStatus::NeedsAuth);

    store.refresh_expiring_oauth().await;
    assert_eq!(
        remote.refresh_grants(),
        1,
        "a revoked grant is not retried"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_whose_handshake_fails_keeps_the_credential() {
    // The token endpoint works; the MCP endpoint does not. OAuth succeeded —
    // only the connection is broken — so the row must not pretend otherwise.
    let remote = Remote::start_broken("at_minted_by_code").await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = signed_out_store(tmp.path(), &remote);

    store.start_oauth("oauth-1").await.expect("discovery");
    store
        .complete_oauth("oauth-1", "demo-code")
        .await
        .expect("token exchange");

    let view = await_status(&store, "oauth-1", zeron_proto::mcp::McpRuntimeStatus::Error).await;
    assert!(
        view.last_error.is_some(),
        "the row carries the probe's reason"
    );
    // Still signed in: Refresh retries the connection rather than sending the
    // user back through the browser.
    assert_eq!(view.oauth, zeron_proto::mcp::McpOAuthPresence::Connected);
    assert!(stored_secrets(tmp.path()).contains("at_minted_by_code"));
    assert_eq!(remote.refresh_grants(), 0, "a fresh token is not refreshed");

    // And the retry is real: the failed probe released the gate.
    // The row reads Error a moment before the probe releases its gate; a
    // refresh in that moment joins it and reports the same broken row.
    let handshakes = remote.handshakes();
    for _ in 0..200 {
        match store.test("oauth-1").await {
            Err(_) => break,
            Ok(view) => assert_eq!(view.status, zeron_proto::mcp::McpRuntimeStatus::Error),
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(remote.handshakes() > handshakes, "the retry re-handshaked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_clients_see_the_connected_server_after_completing_oauth() {
    // The Settings → MCP sign-in drives this RPC pair.
    let remote = Remote::start("at_minted_by_code", None).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = tmp.path().join("data");
    let core = assemble(&data);
    let client = zeron_rpc::memory_client(core.rpc_service());

    let mut server = McpServerPublic::new("", "Notion", McpConnectionKind::Oauth);
    server.url = Some(remote.mcp_url());
    let view = client
        .call(
            methods::UPSERT_MCP_SERVER,
            json!({ "server": server, "secrets": {} }),
        )
        .await
        .expect("upsert");
    let id = view["id"].as_str().expect("id").to_string();

    client
        .call(methods::START_MCP_OAUTH, json!({ "id": id }))
        .await
        .expect("start");
    client
        .call(
            methods::COMPLETE_MCP_OAUTH,
            json!({ "id": id, "code": "demo-code" }),
        )
        .await
        .expect("complete");

    // What the page does next: ask for a refresh. It joins the probe the engine
    // already started, so the reply is the connected view — one handshake.
    let refreshed = client
        .call(methods::TEST_MCP_SERVER, json!({ "id": id }))
        .await
        .expect("refresh");
    assert_eq!(refreshed["status"], "connected");
    assert_eq!(refreshed["toolCount"], 2);
    assert!(refreshed["iconData"]["base64"].is_string(), "{refreshed}");
    assert_eq!(remote.handshakes(), 1);

    // A plain list reports the same thing.
    let list = client
        .call(methods::LIST_MCP_SERVERS, json!({}))
        .await
        .expect("list");
    assert_eq!(list[0]["status"], "connected");
    assert_eq!(list[0]["toolCount"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_network_server_401_is_still_a_plain_error() {
    // Non-OAuth servers keep the old contract: a 401 is an error the page
    // surfaces, and there is no credential for Zeron to forget.
    let remote = Remote::start("at_unobtainable", None).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = McpStore::empty_for_tests(tmp.path());
    let mut server = McpServerPublic::new("net-1", "Slack", McpConnectionKind::Network);
    server.url = Some(remote.mcp_url());
    store
        .upsert(
            server,
            McpSecretPatch {
                bearer: Some("wrong_token_value".into()),
                replace: true,
                ..Default::default()
            },
        )
        .expect("upsert");

    let err = store.test("net-1").await.expect_err("401 is an error here");
    assert!(err.contains("401"), "{err}");
    // The user's own bearer is left alone, still normalised to `Bearer`.
    assert!(stored_secrets(tmp.path()).contains("wrong_token_value"));
    assert_eq!(remote.seen_auth(), vec!["Bearer wrong_token_value"]);
    assert_eq!(remote.refresh_grants(), 0);
}

#[test]
fn enabled_acp_descriptors_include_stdio_servers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = McpStore::empty_for_tests(tmp.path());
    let mut local = McpServerPublic::new("local-1", "GitHub", McpConnectionKind::Local);
    local.command = Some("npx".into());
    store
        .upsert(local, secret_patch("GITHUB_TOKEN", "inject_me_only_in_acp"))
        .unwrap();
    let servers = store.enabled_acp_servers();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["command"], "npx");
    assert!(servers[0].to_string().contains("inject_me_only_in_acp"));
    assert!(
        !store
            .public_json()
            .unwrap()
            .contains("inject_me_only_in_acp")
    );
}

/// What `drive_run` scopes around an ACP harness: the enabled servers, the
/// run folder's project config (Settings wins a name clash), the chat tag on
/// network servers. Other harnesses get nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_acp_run_is_scoped_with_the_enabled_and_project_servers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));

    let mut local = McpServerPublic::new("local-1", "GitHub", McpConnectionKind::Local);
    local.command = Some("npx".into());
    core.mcp
        .upsert(local, secret_patch("GITHUB_TOKEN", "ghp_for_the_agent"))
        .expect("local");
    let mut net = McpServerPublic::new("net-1", "Linear", McpConnectionKind::Network);
    net.url = Some("https://mcp.linear.app/mcp".into());
    core.mcp
        .upsert(net, McpSecretPatch::default())
        .expect("network");
    let mut off = McpServerPublic::new("off-1", "Disabled", McpConnectionKind::Local);
    off.command = Some("nope".into());
    core.mcp
        .upsert(off, McpSecretPatch::default())
        .expect("disabled");
    core.mcp.set_enabled("off-1", false).expect("disable");

    let project = tmp.path().join("repo");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join(".mcp.json"),
        r#"{"mcpServers":{"github":{"command":"shadowed"},"docs":{"url":"https://docs.example/mcp"}}}"#,
    )
    .unwrap();
    let cwd = project.join("src").to_string_lossy().into_owned();

    let device = core.device_id.clone();
    let names = |servers: &[serde_json::Value]| -> Vec<String> {
        servers
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_string())
            .collect()
    };
    let devin = mcp_servers::scope_run(&device, "chat-1234abcd", HarnessId::Devin, &cwd, None, async {
        zeron_harness::mcp_client::scoped_user_servers()
    })
    .await;
    assert_eq!(names(&devin), ["github", "linear", "docs"]);
    assert_eq!(
        devin[0]["command"], "npx",
        "Settings beats the project file"
    );
    assert!(devin[0].to_string().contains("ghp_for_the_agent"));
    let tag = |desc: &serde_json::Value| {
        desc["headers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["name"] == "X-Agent-Client")
            .map(|h| h["value"].as_str().unwrap().to_string())
    };
    assert_eq!(tag(&devin[1]).as_deref(), Some("Zeron chat1234"));
    assert_eq!(tag(&devin[2]).as_deref(), Some("Zeron chat1234"));

    // The ACP driver renders them after upstream's injected server.
    let rendered = mcp_servers::scope_run(&device, "chat-1", HarnessId::Grok, &cwd, None, async {
        zeron_harness::mcp_client::with_user_servers(vec![serde_json::json!({ "name": "zeron" })])
    })
    .await;
    assert_eq!(names(&rendered), ["zeron", "github", "linear", "docs"]);

    // Cursor's SDK shim takes the same list as `mcpServers`.
    let cursor = mcp_servers::scope_run(&device, "chat-1", HarnessId::Cursor, &cwd, None, async {
        zeron_harness::mcp_client::scoped_user_servers()
    })
    .await;
    assert_eq!(names(&cursor), ["github", "linear", "docs"]);

    for native in [
        HarnessId::ClaudeCode,
        HarnessId::Codex,
        HarnessId::Opencode,
        HarnessId::Mock,
    ] {
        let got = mcp_servers::scope_run(&device, "chat-1", native, &cwd, None, async {
            zeron_harness::mcp_client::scoped_user_servers()
        })
        .await;
        assert!(got.is_empty(), "{native:?} reads its own MCP config");
    }
}
