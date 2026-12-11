//! Endpoints this crate has no typed call for (the fork's own, or parts read as a whole): any method on any path, the
//! answer as JSON (`Null` for an empty answer). Callers keep to the server's API description.

use reqwest::Method;

use crate::client::Client;
use crate::error::{ApiError, RequestShape};
use crate::retry::Resend;

impl Client {
    /// `method` on `/api/<segments...>` with an optional JSON body and query; the answer as JSON.
    pub async fn raw_json(&self, method: &str, segments: &[&str], query: &[(&str, &str)], body: Option<&serde_json::Value>) -> Result<serde_json::Value, ApiError> {
        let method = Method::from_bytes(method.as_bytes()).map_err(|error| ApiError::Protocol(format!("internal: method {method}: {error}")))?;
        let resend = Resend::by_method(&method);
        let mut builder = self.checked_request(method, segments)?.timeout(crate::client::REQUEST_TIMEOUT).query(query);
        if let Some(body) = body {
            builder = builder.json(body);
        }
        let response = crate::client::check(self.execute_resending(builder, resend).await?, RequestShape::Plain).await?;
        let bytes = response.bytes().await.map_err(|error| crate::error::from_transport(&error))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|error| ApiError::Protocol(format!("decoding the answer of {}: {error}", segments.join("/"))))
    }
}
