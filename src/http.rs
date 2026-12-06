// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick

//! Minimal blocking HTTP abstraction so the Last.fm clients can be tested
//! without the network.

use crate::version::{PRODUCT_NAME, display_version};
use std::time::Duration;

/// Timeout for every Last.fm request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// A received HTTP response; non-2xx statuses are responses, not errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Raw body.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Body decoded as UTF-8 (lossy).
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A transport failure (DNS, connect, timeout, broken body).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HttpError(pub String);

/// Blocking HTTP client used by the Last.fm modules.
pub trait HttpClient: Send + Sync {
    /// `GET url?query`.
    ///
    /// # Errors
    /// Transport failures.
    fn get(&self, url: &str, query: &[(&str, &str)]) -> Result<HttpResponse, HttpError>;

    /// `POST url` with an `application/x-www-form-urlencoded` body.
    ///
    /// # Errors
    /// Transport failures.
    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<HttpResponse, HttpError>;
}

/// Generic `User-Agent` sent to Last.fm: product, version and project page only.
#[must_use]
pub fn user_agent() -> String {
    format!(
        "{PRODUCT_NAME}/{} (+https://github.com/marcelpetrick/myRustFmPlayer)",
        display_version()
    )
}

/// [`HttpClient`] backed by `ureq`.
#[derive(Debug, Clone)]
pub struct UreqHttpClient {
    agent: ureq::Agent,
}

impl Default for UreqHttpClient {
    fn default() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .user_agent(user_agent())
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

fn finish(
    result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<HttpResponse, HttpError> {
    let mut response = result.map_err(|error| HttpError(error.to_string()))?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_vec()
        .map_err(|error| HttpError(error.to_string()))?;
    Ok(HttpResponse { status, body })
}

impl HttpClient for UreqHttpClient {
    fn get(&self, url: &str, query: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
        let mut request = self
            .agent
            .get(url)
            .header("Accept", "application/json,text/html;q=0.8,*/*;q=0.5")
            .header("Accept-Language", "en-US,en;q=0.9");
        for (key, value) in query {
            request = request.query(*key, *value);
        }
        finish(request.call())
    }

    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
        finish(self.agent.post(url).send_form(form.iter().copied()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serve(
        responses: Vec<(u16, &'static str)>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.server_addr().to_ip().unwrap());
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, body) in responses {
                let mut request = server.recv().unwrap();
                let mut content = String::new();
                request.as_reader().read_to_string(&mut content).unwrap();
                let agent = request
                    .headers()
                    .iter()
                    .find(|header| header.field.equiv("User-Agent"))
                    .map(|header| header.value.to_string())
                    .unwrap_or_default();
                seen.push(format!(
                    "{} {} {content} {agent}",
                    request.method(),
                    request.url()
                ));
                request
                    .respond(tiny_http::Response::from_string(body).with_status_code(status))
                    .unwrap();
            }
            seen
        });
        (address, handle)
    }

    #[test]
    fn get_and_post_reach_the_server() {
        let (address, handle) = serve(vec![(200, "ok"), (503, "busy"), (200, "posted")]);
        let client = UreqHttpClient::default();
        let response = client
            .get(&format!("{address}/a"), &[("x", "1 2")])
            .unwrap();
        assert_eq!(
            response,
            HttpResponse {
                status: 200,
                body: b"ok".to_vec()
            }
        );
        assert_eq!(response.text(), "ok");
        assert_eq!(
            client.get(&format!("{address}/b"), &[]).unwrap().status,
            503
        );
        let posted = client
            .post_form(&format!("{address}/c"), &[("k", "v&w")])
            .unwrap();
        assert_eq!(posted.text(), "posted");
        let seen = handle.join().unwrap();
        assert!(seen[0].starts_with("GET /a?x=1+2") || seen[0].starts_with("GET /a?x=1%202"));
        assert!(seen[0].contains("myRustFmPlayer/"));
        assert!(seen[2].starts_with("POST /c k=v%26w"));
    }

    #[test]
    fn transport_errors_are_reported() {
        let client = UreqHttpClient::default();
        let error = client.get("http://127.0.0.1:1/", &[]).unwrap_err();
        assert!(!error.to_string().is_empty());
        assert!(client.post_form("http://127.0.0.1:1/", &[]).is_err());
    }

    #[test]
    fn truncated_bodies_are_reported() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort")
                .unwrap();
        });
        let error = UreqHttpClient::default().get(&address, &[]).unwrap_err();
        assert!(!error.to_string().is_empty());
        server.join().unwrap();
    }
}
