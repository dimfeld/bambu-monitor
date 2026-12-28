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

    #[tokio::test]
    async fn signs_provider_tokens_and_separates_environments() {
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
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Apns::new(&config).is_err());
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let mut apns = Apns::new(&config).unwrap();
        let item = Delivery {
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
        };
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
}
