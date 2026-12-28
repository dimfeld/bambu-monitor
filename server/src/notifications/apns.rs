use anyhow::{Context, Result, ensure};
use chrono::Utc;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Client, RequestBuilder, redirect::Policy};
use serde_json::{Value, json};
use std::time::Duration;

use super::{Delivery, Environment};
use crate::config::{Notifications, read_private_file};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Accepted,
    Retry(i64),
    RemoveToken,
    Discard,
}

pub struct Apns {
    client: Client,
    key: EncodingKey,
    header: Header,
    team: String,
    bundle: String,
    pub environment: Environment,
    cached: Option<(i64, String)>,
}

impl Apns {
    pub fn new(config: &Notifications) -> Result<Self> {
        ensure!(
            [&config.team_id, &config.key_id]
                .into_iter()
                .all(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_alphanumeric())),
            "Check the APNs team and key IDs"
        );
        ensure!(
            !config.bundle_id.is_empty()
                && config
                    .bundle_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
            "Check the APNs bundle identifier"
        );
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(config.key_id.clone());
        let key = EncodingKey::from_ec_pem(&read_private_file(&config.signing_key)?)
            .context("Invalid APNs signing key")?;
        let issued = Utc::now().timestamp();
        let token = encode(&header, &json!({"iss":config.team_id,"iat":issued}), &key)
            .context("APNs requires a P-256 signing key")?;
        let client = Client::builder()
            .https_only(true)
            .http2_prior_knowledge()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .build()?;
        Ok(Self {
            client,
            key,
            header,
            team: config.team_id.clone(),
            bundle: config.bundle_id.clone(),
            environment: config.environment,
            cached: Some((issued, token)),
        })
    }

    fn request(&mut self, item: &Delivery, now: i64) -> Result<RequestBuilder> {
        if self
            .cached
            .as_ref()
            .is_none_or(|(at, _)| !(0..2700).contains(&(now - at)))
        {
            let jwt = encode(&self.header, &json!({"iss":self.team,"iat":now}), &self.key)?;
            self.cached = Some((now, jwt));
        }
        let host = match self.environment {
            Environment::Sandbox => "api.sandbox.push.apple.com",
            Environment::Production => "api.push.apple.com",
        };
        let live = item.kind.starts_with("live_");
        let topic = if live {
            format!("{}.push-type.liveactivity", self.bundle)
        } else {
            self.bundle.clone()
        };
        let url = format!("https://{host}/3/device/{}", item.token);
        Ok(self
            .client
            .post(url)
            .bearer_auth(&self.cached.as_ref().unwrap().1)
            .header("apns-id", &item.apns_id)
            .header("apns-collapse-id", &item.apns_id)
            .header("apns-priority", item.priority.to_string())
            .header("apns-expiration", item.expires.to_string())
            .header("apns-topic", topic)
            .header(
                "apns-push-type",
                if live { "liveactivity" } else { "alert" },
            )
            .json(&item.payload.0))
    }

    pub(super) async fn send(&mut self, item: &Delivery) -> Outcome {
        let Ok(request) = self.request(item, Utc::now().timestamp()) else {
            tracing::error!("Cannot sign APNs provider token");
            return Outcome::Retry(60);
        };
        self.transmit(request).await
    }

    async fn transmit(&mut self, request: RequestBuilder) -> Outcome {
        // A reqwest error or request may contain the token in the URL.
        let Ok(mut response) = request.send().await else {
            return Outcome::Retry(5);
        };
        let status = response.status().as_u16();
        let mut data = Vec::new();
        while let Ok(Some(chunk)) = response.chunk().await {
            if data.len() + chunk.len() > 4096 {
                break;
            }
            data.extend_from_slice(&chunk);
        }
        let value = serde_json::from_slice::<Value>(&data).unwrap_or_default();
        let reason = value["reason"].as_str().unwrap_or_default();
        if reason == "ExpiredProviderToken" {
            self.cached = None;
        }
        classify(status, reason)
    }
}

fn classify(status: u16, reason: &str) -> Outcome {
    match (status, reason) {
        (200, _) => Outcome::Accepted,
        (410, _) | (400, "BadDeviceToken" | "DeviceTokenNotForTopic") => Outcome::RemoveToken,
        (403, "ExpiredProviderToken") => Outcome::Retry(5),
        (429, "TooManyProviderTokenUpdates") => Outcome::Retry(1200),
        (429, _) => Outcome::Retry(60),
        (500..=599, _) => Outcome::Retry(900),
        (408, _) => Outcome::Retry(5),
        _ => Outcome::Discard,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{DecodingKey, Validation, decode, decode_header};
    use sqlx::types::Json;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn interprets_apns_responses_without_retrying_permanent_errors() {
        assert_eq!(classify(200, ""), Outcome::Accepted);
        assert_eq!(classify(410, "Unregistered"), Outcome::RemoveToken);
        assert_eq!(classify(400, "BadDeviceToken"), Outcome::RemoveToken);
        assert_eq!(classify(403, "ExpiredProviderToken"), Outcome::Retry(5));
        assert_eq!(classify(429, "TooManyRequests"), Outcome::Retry(60));
        assert_eq!(classify(503, "Shutdown"), Outcome::Retry(900));
        assert_eq!(classify(413, "PayloadTooLarge"), Outcome::Discard);
    }

    fn signing_config() -> (rcgen::KeyPair, tempfile::NamedTempFile, Notifications) {
        let generated = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let temp = tempfile::NamedTempFile::new().unwrap();
        fs::write(temp.path(), generated.serialize_pem()).unwrap();
        let config = Notifications {
            enabled: true,
            team_id: "DEMO000001".into(),
            key_id: "DEMO000002".into(),
            bundle_id: "org.example.monitor".into(),
            signing_key: temp.path().to_owned(),
            environment: Environment::Sandbox,
        };
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600)).unwrap();
        (generated, temp, config)
    }

    fn sample_delivery() -> Delivery {
        Delivery {
            id: 1,
            device_id: "demo".into(),
            activity_id: None,
            token: "1".repeat(64),
            apns_id: uuid::Uuid::new_v4().to_string(),
            kind: "completed".into(),
            payload: Json(json!({"aps":{"alert":"sample"}})),
            priority: 10,
            expires: 5000,
            attempts: 0,
        }
    }

    #[tokio::test]
    async fn signs_provider_tokens_and_separates_environments() {
        let (generated, temp, config) = signing_config();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Apns::new(&config).is_err());
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let mut apns = Apns::new(&config).unwrap();
        let item = sample_delivery();
        let make =
            |client: &mut Apns, now: i64| client.request(&item, now).unwrap().build().unwrap();
        let first = make(&mut apns, 100);
        assert_eq!(first.url().host_str(), Some("api.sandbox.push.apple.com"));
        assert_eq!(first.headers()["apns-topic"], config.bundle_id);
        let jwt = first.headers()["authorization"]
            .to_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap();
        let header = decode_header(jwt).unwrap();
        assert_eq!(header.alg, Algorithm::ES256);
        assert_eq!(header.kid, Some(config.key_id.clone()));
        let mut validation = Validation::new(Algorithm::ES256);
        validation.required_spec_claims.clear();
        let key = DecodingKey::from_ec_pem(generated.public_key_pem().as_bytes()).unwrap();
        let claims = decode::<Value>(jwt, &key, &validation).unwrap().claims;
        assert_eq!(claims, json!({"iss":config.team_id,"iat":100}));
        assert_eq!(
            first.headers()["authorization"],
            make(&mut apns, 2000).headers()["authorization"]
        );
        assert_ne!(
            first.headers()["authorization"],
            make(&mut apns, 3000).headers()["authorization"]
        );
        let mut prod = Apns::new(&Notifications {
            environment: Environment::Production,
            ..config
        })
        .unwrap();
        assert_eq!(
            make(&mut prod, 200).url().host_str(),
            Some("api.push.apple.com")
        );
        let live = Delivery {
            kind: "live_update".into(),
            ..item
        };
        let request = prod.request(&live, 210).unwrap().build().unwrap();
        assert_eq!(request.headers()["apns-push-type"], "liveactivity");
        assert_eq!(
            request.headers()["apns-topic"],
            "org.example.monitor.push-type.liveactivity"
        );
    }

    #[tokio::test]
    async fn handles_provider_responses_on_a_shared_tls_http2_connection() {
        use axum::http::{Response, Version};
        use rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
        use std::sync::Arc;
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;

        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        let mut tls = ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key.into())
        .unwrap();
        tls.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = Client::builder()
            .https_only(true)
            .http2_prior_knowledge()
            .no_proxy()
            .timeout(Duration::from_secs(4))
            .tls_certs_only([reqwest::Certificate::from_der(cert.cert.der()).unwrap()])
            .build()
            .unwrap();

        let (_key, _temp, config) = signing_config();
        let mut apns = Apns::new(&config).unwrap();
        let item = sample_delivery();
        let (finished, done) = tokio::sync::oneshot::channel();
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let stream = acceptor.accept(socket).await.unwrap();
            let mut conn = h2::server::handshake(stream).await.unwrap();
            for (status, reason) in [
                (403, "ExpiredProviderToken"),
                (200, ""),
                (410, "Unregistered"),
                (503, "Shutdown"),
            ] {
                let (req, mut response) = conn.accept().await.unwrap().unwrap();
                assert_eq!(req.version(), Version::HTTP_2);
                assert_eq!(req.method(), "POST");
                assert_eq!(req.uri().path(), format!("/3/device/{}", item.token));
                assert_eq!(req.headers()["apns-push-type"], "alert");
                assert_eq!(req.headers()["apns-topic"], config.bundle_id);
                assert_eq!(req.headers()["apns-id"], item.apns_id);
                let mut body = req.into_body();
                let mut received = Vec::new();
                // Keep driving the HTTP/2 connection as DATA frames arrive.
                tokio::select! {
                    _ = conn.accept() => panic!("Expected one request at a time"),
                    _ = async {
                        while let Some(chunk) = body.data().await {
                            received.extend_from_slice(&chunk.unwrap());
                        }
                    } => {}
                }
                assert_eq!(
                    serde_json::from_slice::<Value>(&received).unwrap(),
                    item.payload.0
                );
                let headers = Response::builder().status(status).body(()).unwrap();
                let mut stream = response.send_response(headers, reason.is_empty()).unwrap();
                if !reason.is_empty() {
                    let data = json!({"reason":reason}).to_string();
                    stream.send_data(data.into(), true).unwrap();
                }
            }
            // Drive the final response until the client has consumed it.
            // The client can keep its idle HTTP/2 connection in the pool.
            tokio::select! {
                _ = done => {}
                extra = conn.accept() => assert!(extra.is_none()),
            }
        };

        let sender = async {
            for expected in [
                Outcome::Retry(5),
                Outcome::Accepted,
                Outcome::RemoveToken,
                Outcome::Retry(900),
            ] {
                let mut request = apns.request(&item, 100).unwrap().build().unwrap();
                *request.url_mut() = format!("https://{address}{}", request.url().path())
                    .parse()
                    .unwrap();
                let request = RequestBuilder::from_parts(client.clone(), request);
                let outcome = apns.transmit(request).await;
                assert_eq!(outcome, expected);
                assert_eq!(apns.cached.is_none(), expected == Outcome::Retry(5));
            }
            let _ = finished.send(());
        };
        tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(server, sender)
        })
        .await
        .unwrap();
    }
}
