use super::{Result, SettingsError, connection::*, invalid};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    name: String,
    key_page: Option<String>,
    base: Option<String>,
    #[serde(default)]
    regions: BTreeMap<String, String>,
    header: String,
    #[serde(default)]
    extra: BTreeMap<String, String>,
    recommended: Vec<String>,
    hide: Vec<String>,
}
static PROVIDERS: LazyLock<BTreeMap<String, Provider>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("providers.json")).expect("shipped provider configuration")
});

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SetupProvider {
    pub id: String,
    pub name: String,
    pub key_page: Option<String>,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn setup_providers() -> Vec<SetupProvider> {
    PROVIDERS
        .iter()
        .map(|(id, p)| SetupProvider {
            id: id.clone(),
            name: p.name.clone(),
            key_page: p.key_page.clone(),
        })
        .collect()
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SetupConnection {
    /// No response bodies or key bytes cross this boundary.
    pub status: String,
    pub models: Vec<String>,
    pub selected: Option<String>,
    pub has_key: bool,
}

fn models(provider: &str, config: &Provider, value: &Value) -> Vec<String> {
    let items = value["models"]
        .as_array()
        .or_else(|| value["data"].as_array());
    let mut rows = Vec::new();
    for row in items.into_iter().flatten() {
        if provider == "soniox"
            && (row["transcription_mode"] != "async" || row["aliased_model_id"].is_string())
        {
            continue;
        }
        if provider == "gemini"
            && !row["supportedGenerationMethods"]
                .as_array()
                .is_some_and(|m| m.iter().any(|v| v == "generateContent"))
        {
            continue;
        }
        let Some(id) = row["id"].as_str().or_else(|| row["name"].as_str()) else {
            continue;
        };
        let id = id.trim_start_matches("models/");
        if provider == "openai"
            && !(id.starts_with("gpt-")
                || ["o1", "o3", "o4"]
                    .iter()
                    .any(|prefix| id.starts_with(prefix)))
        {
            continue;
        }
        if id.is_empty()
            || id.len() > 256
            || id.chars().any(char::is_control)
            || config.hide.iter().any(|x| id.contains(x))
        {
            continue;
        }
        let created = row["created_at"]
            .as_str()
            .or_else(|| row["release_date"].as_str())
            .unwrap_or_default();
        let revision = id
            .rsplit("-v")
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0);
        rows.push((
            created.to_owned(),
            row["created"].as_i64().unwrap_or(0),
            revision,
            id.to_owned(),
        ));
    }
    rows.sort_unstable_by(|a, b| b.cmp(a));
    let newest = rows.first().map(|r| r.3.clone());
    let mut ids: Vec<_> = rows.into_iter().map(|r| r.3).collect();
    ids.sort();
    ids.dedup();
    let preferred = if provider == "soniox" {
        newest
    } else {
        config
            .recommended
            .iter()
            .find(|n| ids.contains(n))
            .cloned()
            .or(newest)
    };
    if let Some(id) = preferred {
        ids.retain(|v| v != &id);
        ids.insert(0, id);
    }
    ids
}

/// A blank candidate rechecks the saved credential. Compatible local endpoints may be keyless.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn check_setup_connection(
    provider: String,
    region: String,
    custom_base: String,
    candidate: Option<String>,
) -> Result<SetupConnection> {
    let config = PROVIDERS
        .get(&provider)
        .ok_or_else(|| invalid("provider"))?;
    let base = if provider == "compatible" {
        &custom_base
    } else if provider == "soniox" {
        config
            .regions
            .get(&region)
            .ok_or_else(|| invalid("region"))?
    } else {
        config.base.as_ref().ok_or_else(|| invalid("provider"))?
    };
    check_account(
        &provider,
        config,
        endpoint(base)?,
        credential(&provider, &custom_base)?,
        candidate,
    )
}

/// Test key accepted for Gemini before a real Google AI Studio key is added.
pub(crate) const DUMMY_GEMINI_KEY: &str = "dummy-gemini-key";

pub(crate) fn is_dummy_gemini_key(provider: &str, key: &str) -> bool {
    provider == "gemini" && key.trim().eq_ignore_ascii_case(DUMMY_GEMINI_KEY)
}

fn check_account(
    provider: &str,
    config: &Provider,
    url: reqwest::Url,
    entry: super::session_vault::Credential,
    candidate: Option<String>,
) -> Result<SetupConnection> {
    let candidate = candidate.map(SecretString::from);
    let saved = if candidate.is_none() {
        match entry.get_password() {
            Ok(v) => Some(SecretString::from(v)),
            Err(super::session_vault::VaultError::NoEntry) => None,
            Err(_) => return Err(SettingsError::Storage),
        }
    } else {
        None
    };
    let key = candidate
        .as_ref()
        .or(saved.as_ref())
        .map(|k| k.expose_secret().trim())
        .unwrap_or("");
    if key.is_empty() && provider != "compatible" {
        return Err(invalid("credential"));
    }
    if is_dummy_gemini_key(provider, key) {
        if candidate.is_some() {
            entry
                .set_password(key)
                .map_err(|_| SettingsError::Storage)?;
        }
        return Ok(SetupConnection {
            status: "connected".into(),
            selected: config.recommended.first().cloned(),
            models: config.recommended.clone(),
            has_key: true,
        });
    }
    let headers = auth_headers(config, key)?;
    let (status, options) = match list(url, headers)? {
        Listing::Models(data) => {
            let available = models(provider, config, &data);
            (
                if available.is_empty() {
                    "noModels"
                } else {
                    "connected"
                },
                available,
            )
        }
        Listing::Failed("listingUnsupported") if provider == "compatible" => {
            ("manualModel", vec![])
        }
        Listing::Failed(reason) => (
            reason,
            if ["rateLimited", "unverified"].contains(&reason) {
                config.recommended.iter().take(1).cloned().collect()
            } else {
                vec![]
            },
        ),
    };
    let accepted = matches!(
        status,
        "connected" | "unverified" | "rateLimited" | "manualModel"
    );
    if accepted && candidate.is_some() && !key.is_empty() {
        entry
            .set_password(key)
            .map_err(|_| SettingsError::Storage)?;
    }
    Ok(SetupConnection {
        status: status.into(),
        selected: options.first().cloned(),
        models: options,
        has_key: accepted && !key.is_empty(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn soniox_uses_requested_region_and_latest_async_release() {
        let p = &PROVIDERS["soniox"];
        assert_eq!(
            endpoint(&p.regions["eu"]).unwrap().host_str(),
            Some("api.eu.soniox.com")
        );
        let fixture = json!({"models":[{"id":"stt-rt-v11","transcription_mode":"real_time"},
           {"id":"stt-async-v10","transcription_mode":"async"},{"id":"stt-async-v9","transcription_mode":"async"},
           {"id":"stt-async-v12","transcription_mode":"async","aliased_model_id":"stt-async-v9"}]});
        assert_eq!(
            models("soniox", p, &fixture),
            vec!["stt-async-v10", "stt-async-v9"]
        );
    }
    #[test]
    fn assistant_lists_match_account_capabilities_and_recommendations() {
        let data = json!({"models":[{"name":"models/gemini-3.1-flash-lite","supportedGenerationMethods":["generateContent"]},
          {"name":"models/embedding-v3","supportedGenerationMethods":["generateContent"]},
          {"name":"models/future","supportedGenerationMethods":["countTokens"]}]});
        assert_eq!(
            models("gemini", &PROVIDERS["gemini"], &data),
            vec!["gemini-3.1-flash-lite"]
        );
        let data = json!({"data":[{"id":"gpt-a","created":2},{"id":"gpt-b","created":4},{"id":"gpt-audio","created":8}]});
        assert_eq!(
            models("openai", &PROVIDERS["openai"], &data),
            vec!["gpt-b", "gpt-a"]
        );
        assert!(models("compatible", &PROVIDERS["compatible"], &json!({"data":[]})).is_empty());
    }
}

#[cfg(test)]
mod transport_acceptance {
    use super::*;
    use crate::settings::session_vault::Credential;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    fn check(
        provider: &str,
        status: u16,
        body: &str,
        account: &str,
        key: Option<&str>,
    ) -> SetupConnection {
        let expected = key.map(str::trim).map(str::to_string);
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = endpoint(&format!("http://{}/v1", socket.local_addr().unwrap())).unwrap();
        let body = body.to_owned();
        let header = PROVIDERS[provider].header.clone();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = socket.accept().unwrap();
            let mut lines = BufReader::new(&stream).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "GET /v1/models HTTP/1.1");
            let headers: Vec<_> = lines
                .map(|s| s.unwrap())
                .take_while(|s| !s.is_empty())
                .collect();
            if let Some(key) = expected.as_deref().filter(|k| !k.is_empty()) {
                assert!(
                    headers
                        .iter()
                        .any(|s| s.to_lowercase().starts_with(&header) && s.ends_with(key))
                );
            }
            write!(stream,"HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        });
        let result = check_account(
            provider,
            &PROVIDERS[provider],
            url,
            Credential::Memory(account.into()),
            key.map(str::to_owned),
        )
        .unwrap();
        handle.join().unwrap();
        result
    }
    #[test]
    fn dummy_gemini_key_connects_without_network_and_selects_recommended_model() {
        let acct = format!("ugli-test-dummy-{}", uuid::Uuid::now_v7());
        let config = &PROVIDERS["gemini"];
        let conn = check_account(
            "gemini",
            config,
            endpoint(config.base.as_ref().unwrap()).unwrap(),
            Credential::Memory(acct.clone()),
            Some(DUMMY_GEMINI_KEY.into()),
        )
        .unwrap();
        assert_eq!(conn.status, "connected");
        assert!(conn.has_key);
        assert_eq!(conn.selected.as_deref(), Some("gemini-4-neon"));
        assert_eq!(
            Credential::Memory(acct).get_password().unwrap(),
            DUMMY_GEMINI_KEY
        );
    }

    #[test]
    fn hosted_metadata_and_keyless_compatible_use_real_http_and_vault_outcomes() {
        let fixtures = [
            (
                "gemini",
                r#"{"models":[{"name":"models/gemini-example","supportedGenerationMethods":["generateContent"]}]}"#,
                "gemini-example",
            ),
            (
                "claude",
                r#"{"data":[{"id":"claude-example"}]}"#,
                "claude-example",
            ),
            (
                "openai",
                r#"{"data":[{"id":"gpt-example"}]}"#,
                "gpt-example",
            ),
            (
                "soniox",
                r#"{"models":[{"id":"stt-async-v6","transcription_mode":"async"}]}"#,
                "stt-async-v6",
            ),
            (
                "compatible",
                r#"{"data":[{"id":"qwen-example"}]}"#,
                "qwen-example",
            ),
        ];
        for (provider, body, model) in fixtures {
            let account = uuid::Uuid::now_v7().to_string();
            let key = if provider == "compatible" {
                ""
            } else {
                "  fixture-credential  "
            };
            let connected = check(provider, 200, body, &account, Some(key));
            assert_eq!(connected.status, "connected");
            assert_eq!(connected.selected.as_deref(), Some(model));
            assert_eq!(connected.has_key, !key.is_empty());
            let entry = Credential::Memory(account.clone());
            if key.is_empty() {
                assert_eq!(
                    check(provider, 405, "", &account, Some("")).status,
                    "manualModel"
                );
            } else {
                assert_eq!(
                    check(provider, 401, "", &account, Some("replacement")).status,
                    "rejected"
                );
                assert_eq!(entry.get_password().unwrap(), "fixture-credential");
                assert_eq!(
                    check(
                        provider,
                        200,
                        r#"{"data":[]}"#,
                        &account,
                        Some("replacement")
                    )
                    .status,
                    "noModels"
                );
                assert_eq!(entry.get_password().unwrap(), "fixture-credential");
                assert_eq!(
                    check(provider, 429, "", &account, Some("limited")).status,
                    "rateLimited"
                );
                assert_eq!(
                    check(provider, 503, "", &account, Some("offline")).status,
                    "unverified"
                );
                assert_eq!(entry.get_password().unwrap(), "offline");
                entry.delete_credential().unwrap();
            }
        }
    }
}

fn auth_headers(config: &Provider, key: &str) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    if !key.is_empty() {
        let value = if config.header == "authorization" {
            secret_header(&format!("Bearer {key}"))?
        } else {
            secret_header(key)?
        };
        headers.insert(
            HeaderName::from_bytes(config.header.as_bytes()).map_err(|_| invalid("provider"))?,
            value,
        );
    }
    for (k, v) in &config.extra {
        headers.insert(
            HeaderName::from_bytes(k.as_bytes()).map_err(|_| invalid("provider"))?,
            HeaderValue::from_str(v).map_err(|_| invalid("provider"))?,
        );
    }
    Ok(headers)
}
pub(super) fn job_account(provider: &str, custom: &str) -> Result<(reqwest::Url, HeaderMap)> {
    let config = PROVIDERS.get(provider).ok_or_else(|| invalid("provider"))?;
    let base = if provider == "compatible" {
        custom
    } else {
        config.base.as_deref().ok_or_else(|| invalid("provider"))?
    };
    let key = match credential(provider, custom)?.get_password() {
        Ok(s) => SecretString::from(s),
        Err(super::session_vault::VaultError::NoEntry) if provider == "compatible" => {
            SecretString::from(String::new())
        }
        _ => return Err(invalid("credential")),
    };
    Ok((endpoint(base)?, auth_headers(config, key.expose_secret())?))
}

/// Regional speech jobs share the same registry and credential as connection checks.
pub(crate) fn speech_account(region: &str) -> Result<(String, HeaderMap)> {
    let config = &PROVIDERS["soniox"];
    let base = config
        .regions
        .get(region)
        .ok_or_else(|| invalid("region"))?;
    let key = SecretString::from(
        credential("soniox", "")?
            .get_password()
            .map_err(|_| invalid("credential"))?,
    );
    if key.expose_secret().is_empty() {
        return Err(invalid("credential"));
    }
    Ok((base.clone(), auth_headers(config, key.expose_secret())?))
}
