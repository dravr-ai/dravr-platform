// ABOUTME: Axum HTTP testing utilities for integration tests
// ABOUTME: Provides helpers to test Axum routes without running a full server
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::{
    body::Body,
    http::{header, HeaderMap, Method, Request, Response, StatusCode},
    routing::post,
    Router,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::time::Duration;
use tokio::time::timeout;
use tower::ServiceExt;

/// Helper to build and execute HTTP requests against Axum routers
pub(crate) struct AxumTestRequest {
    method: Method,
    uri: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

impl AxumTestRequest {
    /// Create a new GET request
    pub(crate) fn get(uri: &str) -> Self {
        Self {
            method: Method::GET,
            uri: uri.to_owned(),
            headers: Vec::new(),
            body: None,
        }
    }

    /// Create a new POST request
    pub(crate) fn post(uri: &str) -> Self {
        Self {
            method: Method::POST,
            uri: uri.to_owned(),
            headers: Vec::new(),
            body: None,
        }
    }

    /// Create a new DELETE request
    /// Note: Used by `routes_api_keys_http_test.rs`, but not all tests use it
    #[allow(dead_code)]
    pub(crate) fn delete(uri: &str) -> Self {
        Self {
            method: Method::DELETE,
            uri: uri.to_owned(),
            headers: Vec::new(),
            body: None,
        }
    }

    /// Create a new PUT request
    /// Note: Used by configuration and fitness tests, but not all tests use it
    #[allow(dead_code)]
    pub(crate) fn put(uri: &str) -> Self {
        Self {
            method: Method::PUT,
            uri: uri.to_owned(),
            headers: Vec::new(),
            body: None,
        }
    }

    /// Create a new PATCH request
    /// Note: Used by `data_access_requests_route_test.rs`; the other test
    /// binaries that include this helper do not use it
    #[allow(dead_code)]
    pub(crate) fn patch(uri: &str) -> Self {
        Self {
            method: Method::PATCH,
            uri: uri.to_owned(),
            headers: Vec::new(),
            body: None,
        }
    }

    /// Add a header to the request
    pub(crate) fn header(mut self, key: &str, value: &str) -> Self {
        self.headers.push((key.to_owned(), value.to_owned()));
        self
    }

    /// Add JSON body to the request
    pub(crate) fn json<T: Serialize>(mut self, data: &T) -> Self {
        self.body = Some(serde_json::to_string(data).expect("Failed to serialize JSON"));
        self.headers.push((
            header::CONTENT_TYPE.as_str().to_owned(),
            "application/json".to_owned(),
        ));
        self
    }

    /// Add plain text body to the request with `text/plain` content type
    #[allow(dead_code)]
    pub(crate) fn text(mut self, body: &str) -> Self {
        self.body = Some(body.to_owned());
        self.headers.push((
            header::CONTENT_TYPE.as_str().to_owned(),
            "text/plain".to_owned(),
        ));
        self
    }

    /// Add URL-encoded form body to the request (`OAuth2` token and login forms)
    /// Note: not every test uses it
    #[allow(dead_code)]
    pub(crate) fn form<T: Serialize>(mut self, data: &T) -> Self {
        self.body = Some(serde_urlencoded::to_string(data).expect("Failed to serialize form"));
        self.headers.push((
            header::CONTENT_TYPE.as_str().to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        ));
        self
    }

    /// Execute the request against an Axum router
    pub(crate) async fn send(self, app: Router) -> AxumTestResponse {
        let mut builder = Request::builder().method(self.method).uri(self.uri);

        for (key, value) in self.headers {
            builder = builder.header(key, value);
        }

        let body = self.body.unwrap_or_default();
        let request = builder
            .body(Body::from(body))
            .expect("Failed to build request");

        let response = app
            .oneshot(request)
            .await
            .expect("Failed to execute request");

        AxumTestResponse::from_response(response).await
    }

    /// Execute the request, following the redirect a hosted connect page
    /// answers its first open with: the page burns the link-token, stores the
    /// connect session cookie and redirects to itself without the token
    /// (carnet#1881). The follow-up GET carries the request's headers and that
    /// cookie, as the browser would. Any other response is returned as is.
    #[allow(dead_code)]
    pub(crate) async fn send_opening_link(self, app: Router) -> AxumTestResponse {
        let headers = self.headers.clone();
        let first = self.send(app.clone()).await;
        let session_cookie = first
            .header_all("set-cookie")
            .into_iter()
            .find(|cookie| cookie.starts_with("dravr_connect_"))
            .and_then(|cookie| cookie.split(';').next())
            .map(str::to_owned);
        let (Some(cookie), Some(location)) = (session_cookie, first.header("location")) else {
            return first;
        };
        assert_eq!(first.status(), 303, "a connect link's open redirects");
        assert!(
            !location.contains("token="),
            "the redirect after a connect link's open carries no token: {location}"
        );
        // A browser sends one `Cookie` header: the session joins the cookies
        // the request already carried.
        let mut jar = vec![cookie];
        let mut follow = Self::get(location);
        for (key, value) in headers {
            if key.eq_ignore_ascii_case("cookie") {
                jar.insert(0, value);
            } else {
                follow = follow.header(&key, &value);
            }
        }
        follow.header("cookie", &jar.join("; ")).send(app).await
    }

    /// Execute request for SSE endpoints - only reads headers, not streaming body
    ///
    /// SSE endpoints return infinite streams, so we can't read the full body.
    /// This method validates connection establishment and initial response headers only.
    #[allow(dead_code)]
    pub(crate) async fn send_sse(self, app: Router) -> AxumTestResponse {
        let mut builder = Request::builder().method(self.method).uri(self.uri);

        for (key, value) in self.headers {
            builder = builder.header(key, value);
        }

        let body = self.body.unwrap_or_default();
        let request = builder
            .body(Body::from(body))
            .expect("Failed to build request");

        let response = app
            .oneshot(request)
            .await
            .expect("Failed to execute request");

        // For SSE, only extract status code and headers - don't read the body stream
        AxumTestResponse::from_sse_response(response).await
    }
}

/// Wrapper around Axum HTTP response for testing
pub(crate) struct AxumTestResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl AxumTestResponse {
    /// Create from response by eagerly reading the body
    async fn from_response(response: Response<Body>) -> Self {
        use axum::body::to_bytes;
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("Failed to read response body")
            .to_vec();
        Self {
            status,
            headers,
            body,
        }
    }

    /// Create from SSE response - only extracts headers, doesn't read streaming body
    ///
    /// SSE streams are infinite, so we can't read the full body. This method
    /// validates the connection was established by checking the status code.
    #[allow(dead_code)]
    async fn from_sse_response(response: Response<Body>) -> Self {
        use axum::body::to_bytes;

        let status = response.status();
        let headers = response.headers().clone();

        // For SSE endpoints, try to read first chunk with 1 second timeout
        // If timeout occurs, that's OK - it means the SSE stream is waiting for events
        let body_result = timeout(
            Duration::from_secs(1),
            to_bytes(response.into_body(), 1024), // Read up to 1KB
        )
        .await;

        let body = match body_result {
            Ok(Ok(bytes)) => bytes.to_vec(),
            Ok(Err(_)) | Err(_) => Vec::new(), // Body read error or timeout (OK for SSE)
        };

        Self {
            status,
            headers,
            body,
        }
    }

    /// Get the response status code as u16 for easy assertion
    pub(crate) const fn status(&self) -> u16 {
        self.status.as_u16()
    }

    /// Get the response status code as `StatusCode`
    pub(crate) const fn status_code(&self) -> StatusCode {
        self.status
    }

    /// Get a response header value as a string slice, if present and valid UTF-8.
    #[allow(dead_code)]
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// Every value of a response header, in order — a response may carry
    /// several `Set-Cookie` headers.
    #[allow(dead_code)]
    pub(crate) fn header_all(&self, name: &str) -> Vec<&str> {
        self.headers
            .get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect()
    }

    /// The response body as text, leaving the response readable — for a test
    /// that asserts on the page and on the headers of one response.
    #[allow(dead_code)]
    pub(crate) fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Get the response body as bytes
    pub(crate) fn bytes(self) -> Vec<u8> {
        self.body
    }

    /// Get the response body as a JSON value
    pub(crate) fn json<T: DeserializeOwned>(self) -> T {
        serde_json::from_slice(&self.body).expect("Failed to deserialize JSON response")
    }

    /// Get the response body as a string
    pub(crate) fn text(self) -> String {
        String::from_utf8(self.body).expect("Failed to decode response as UTF-8")
    }

    /// Assert that the status code matches
    pub(crate) fn assert_status(self, expected: StatusCode) -> Self {
        assert_eq!(
            self.status, expected,
            "Expected status {}, got {}",
            expected, self.status
        );
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Json};

    #[tokio::test]
    async fn test_axum_test_request_get() {
        let app = Router::new().route("/test", get(|| async { "Hello" }));
        let response = AxumTestRequest::get("/test").send(app).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.text(), "Hello");
    }

    #[tokio::test]
    async fn test_axum_test_request_post_with_json() {
        let app = Router::new().route(
            "/test",
            post(|Json(body): Json<serde_json::Value>| async move {
                Json(serde_json::json!({"received": body}))
            }),
        );
        let response = AxumTestRequest::post("/test")
            .json(&serde_json::json!({"key": "value"}))
            .send(app)
            .await;
        assert_eq!(response.status(), 200);
        let json: serde_json::Value = response.json();
        assert_eq!(json["received"]["key"], "value");
    }

    #[tokio::test]
    async fn test_axum_test_request_with_header() {
        let app = Router::new().route(
            "/test",
            get(|headers: HeaderMap| async move {
                headers
                    .get("x-custom")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("missing")
                    .to_owned()
            }),
        );
        let response = AxumTestRequest::get("/test")
            .header("x-custom", "test-value")
            .send(app)
            .await;
        assert_eq!(response.text(), "test-value");
    }

    #[tokio::test]
    async fn test_axum_test_response_methods() {
        let app = Router::new().route("/test", get(|| async { "test response" }));
        let response = AxumTestRequest::get("/test").send(app).await;

        assert_eq!(response.status(), 200);
        assert_eq!(response.status_code(), StatusCode::OK);
        let bytes = response.bytes();
        assert_eq!(bytes, b"test response");
    }

    #[tokio::test]
    async fn test_axum_test_response_assert_status() {
        let app = Router::new().route("/test", get(|| async { "ok" }));
        let response = AxumTestRequest::get("/test").send(app).await;
        let response = response.assert_status(StatusCode::OK);
        assert_eq!(response.text(), "ok");
    }

    #[tokio::test]
    async fn test_axum_test_request_post_with_form() {
        let app = Router::new().route("/test", post(|body: String| async move { body }));
        let form_data = [
            ("grant_type", "authorization_code"),
            ("redirect_uri", "dravr://auth/callback"),
        ];
        let response = AxumTestRequest::post("/test")
            .form(&form_data)
            .send(app)
            .await;
        assert_eq!(response.status(), 200);
        let text = response.text();
        assert!(text.contains("grant_type=authorization_code"));
        assert!(text.contains("redirect_uri=dravr%3A%2F%2Fauth%2Fcallback"));
    }
}
