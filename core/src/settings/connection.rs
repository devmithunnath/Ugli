//! Credential and transport boundary. Only model metadata and fixed outcomes reach the UI.
use super::{Result, SettingsError, invalid};
use reqwest::{
    Url,
    blocking::Client,
    header::{HeaderMap, HeaderValue},
};
use serde_json::Value;
use std::{error::Error, io::Read, time::Duration};

pub(super) fn endpoint(base: &str) -> Result<Url> {
    let mut url = Url::parse(base.trim()).map_err(|_| invalid("endpoint"))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || local && url.scheme() == "http")
    {
        return Err(invalid("endpoint"));
    }
    let path = format!("{}/models", url.path().trim_end_matches('/'));
    url.set_path(&path);
    Ok(url)
}

fn account(provider: &str, custom_base: &str) -> Result<String> {
    let account = match provider {
        "soniox" | "gemini" | "claude" | "openai" => provider.into(),
        "compatible" => format!("compatible:{}", endpoint(custom_base)?.as_str()),
        _ => return Err(invalid("provider")),
    };
    Ok(account)
}
pub(super) fn credential(provider: &str, base: &str) -> Result<super::session_vault::Credential> {
    use super::session_vault::{self, Credential};
    if session_vault::active() {
        return Ok(Credential::Memory(account(provider, base)?));
    }
    durable_credential(provider, base)
}
pub(super) fn durable_credential(
    provider: &str,
    base: &str,
) -> Result<super::session_vault::Credential> {
    Ok(super::session_vault::Credential::Persistent(account(
        provider, base,
    )?))
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn setup_key_present(provider: String, custom_base: String) -> Result<bool> {
    match credential(&provider, &custom_base)?.get_password() {
        Ok(_) => Ok(true),
        Err(super::session_vault::VaultError::NoEntry) => Ok(false),
        Err(_) => Err(SettingsError::Storage),
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn remove_setup_key(provider: String, custom_base: String) -> Result<()> {
    match credential(&provider, &custom_base)?.delete_credential() {
        Ok(()) | Err(super::session_vault::VaultError::NoEntry) => Ok(()),
        Err(_) => Err(SettingsError::Storage),
    }
}

pub(super) enum Listing {
    Models(Value),
    Failed(&'static str),
}

pub(super) fn list(url: Url, headers: HeaderMap) -> Result<Listing> {
    let client = Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| SettingsError::Storage)?;
    let response = match client.get(url).headers(headers).send() {
        Ok(r) => r,
        Err(e) => {
            let mut cause = e.source();
            while let Some(err) = cause {
                let message = err.to_string().to_lowercase();
                if message.contains("certificate") || message.contains("tls") {
                    return Ok(Listing::Failed("tls"));
                }
                cause = err.source();
            }
            return Ok(Listing::Failed("unverified"));
        }
    };
    match response.status().as_u16() {
        200 => {
            let mut bytes = Vec::new();
            if response.take(2_097_153).read_to_end(&mut bytes).is_err() {
                return Ok(Listing::Failed("unverified"));
            }
            Ok(if bytes.len() <= 2_097_152 {
                serde_json::from_slice(&bytes)
                    .map(Listing::Models)
                    .unwrap_or(Listing::Failed("invalidResponse"))
            } else {
                Listing::Failed("invalidResponse")
            })
        }
        401 | 403 => Ok(Listing::Failed("rejected")),
        404 => Ok(Listing::Failed("wrongAddress")),
        405 | 501 => Ok(Listing::Failed("listingUnsupported")),
        429 => Ok(Listing::Failed("rateLimited")),
        500..=599 => Ok(Listing::Failed("unverified")),
        _ => Ok(Listing::Failed("invalidResponse")),
    }
}

pub(super) fn secret_header(key: &str) -> Result<HeaderValue> {
    let mut value = HeaderValue::from_str(key).map_err(|_| invalid("credential"))?;
    value.set_sensitive(true);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_only_travel_to_valid_endpoints() {
        for bad in [
            "http://example.com",
            "http://localhost.example.org",
            "https://example.org?k=x",
            "file:///tmp/models",
            "https://u@example.org",
            "https://example.org#fragment",
        ] {
            assert!(endpoint(bad).is_err());
        }
        assert_eq!(
            endpoint("http://[::1]:1234/v1/").unwrap().as_str(),
            "http://[::1]:1234/v1/models"
        );
        assert!(secret_header("dummy").unwrap().is_sensitive());
    }
    #[test]
    fn redirects_are_not_followed() {
        use std::{io::Write, net::TcpListener};
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = endpoint(&format!("http://{}", socket.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = socket.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).unwrap();
            s.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: https://example.org\r\nContent-Length: 0\r\n\r\n",
            )
            .unwrap();
        });
        assert!(matches!(
            list(url, HeaderMap::new()).unwrap(),
            Listing::Failed("invalidResponse")
        ));
        server.join().unwrap();
    }
    #[test]
    fn setup_request_contains_only_model_lookup_headers_and_no_media_body() {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = endpoint(&format!("http://{}/v1", socket.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            let (mut client, _) = socket.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "GET /v1/models HTTP/1.1\r\n");
            let mut headers = Vec::new();
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                headers.push(line.trim().to_lowercase());
            }
            assert!(
                headers
                    .iter()
                    .any(|h| h == "authorization: bearer fixture-only")
            );
            assert!(
                !headers
                    .iter()
                    .any(|h| h.starts_with("content-type:") || h.starts_with("transfer-encoding:"))
            );
            assert!(
                headers
                    .iter()
                    .filter(|h| h.starts_with("content-length:"))
                    .all(|h| h == "content-length: 0")
            );
            client
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"data\":[]}")
                .unwrap();
        });
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            secret_header("Bearer fixture-only").unwrap(),
        );
        assert!(matches!(list(url, headers).unwrap(), Listing::Models(_)));
        server.join().unwrap();
    }
}
