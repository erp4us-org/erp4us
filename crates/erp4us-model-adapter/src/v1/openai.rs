use std::{net::SocketAddr, num::NonZeroU32, time::Duration};

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::{
    Request, StatusCode,
    body::{Body, Bytes},
    client::conn::http1,
    header::{self, HeaderValue},
    rt::{Read, Write},
};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde_json::Value;
use tokio::{net::TcpStream, time::timeout};

use super::{
    CallBudget, ModelDescriptor, ModelProvider, ModelRequest, ProviderError, ProviderOutput,
    ProviderResponse, TokenUsage,
};

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(30);

mod https;
pub use https::TrustedHttps;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAiConfigError {
    InvalidEndpoint,
    InvalidModel,
    InvalidCredential,
    InvalidTrustAnchor,
}

/// One operator-approved Chat Completions profile.
/// Credentials and endpoint configuration are private and deliberately not Debug.
pub struct OpenAiProvider {
    endpoint: Endpoint,
    profile_id: String,
    model: String,
    endpoint_max_input_tokens: NonZeroU32,
    authorization: Option<HeaderValue>,
}

enum Endpoint {
    Loopback(SocketAddr),
    Https(TrustedHttps),
}

impl OpenAiProvider {
    /// Accept only trusted operator configuration. The operator must verify that
    /// the endpoint enforces the declared maximum input token count (including
    /// templating) and honors `max_completion_tokens`. Compatibility with the
    /// JSON protocol alone does not establish either guarantee.
    pub fn new(
        endpoint: SocketAddr,
        profile_id: String,
        model: String,
        endpoint_max_input_tokens: NonZeroU32,
        bearer_token: Option<&str>,
    ) -> Result<Self, OpenAiConfigError> {
        if !endpoint.ip().is_loopback() || endpoint.port() == 0 {
            return Err(OpenAiConfigError::InvalidEndpoint);
        }
        Self::profile(
            Endpoint::Loopback(endpoint),
            profile_id,
            model,
            endpoint_max_input_tokens,
            bearer_token,
        )
    }

    /// The same verified input and completion limits apply to the HTTPS profile.
    pub fn new_https(
        endpoint: TrustedHttps,
        profile_id: String,
        model: String,
        endpoint_max_input_tokens: NonZeroU32,
        bearer_token: &str,
    ) -> Result<Self, OpenAiConfigError> {
        Self::profile(
            Endpoint::Https(endpoint),
            profile_id,
            model,
            endpoint_max_input_tokens,
            Some(bearer_token),
        )
    }

    fn profile(
        endpoint: Endpoint,
        profile_id: String,
        model: String,
        endpoint_max_input_tokens: NonZeroU32,
        bearer_token: Option<&str>,
    ) -> Result<Self, OpenAiConfigError> {
        if [&profile_id, &model]
            .into_iter()
            .any(|value| value.trim().is_empty() || value.len() > 256)
        {
            return Err(OpenAiConfigError::InvalidModel);
        }
        let authorization = bearer_token.map(bearer_header).transpose()?;
        Ok(Self {
            endpoint,
            profile_id,
            model,
            endpoint_max_input_tokens,
            authorization,
        })
    }

    fn request(
        &self,
        prompt: &str,
        budget: CallBudget,
    ) -> Result<Request<Full<Bytes>>, ProviderError> {
        // Plain Chat Completions has no preflight input count or per-call input
        // cap. The verified endpoint bound must fit before we send any data.
        if budget.max_input_tokens < self.endpoint_max_input_tokens.get()
            || budget.max_output_tokens == 0
            || budget.max_output_bytes == 0
            || prompt.len() > budget.max_input_bytes.min(MAX_REQUEST_BYTES)
        {
            return Err(ProviderError::BudgetExceeded);
        }
        let body = serde_json::to_vec(&ChatRequest {
            model: &self.model,
            messages: [Message {
                role: "user",
                content: prompt,
            }],
            max_completion_tokens: budget.max_output_tokens,
            stream: false,
        })
        .map_err(|_| ProviderError::Unavailable)?;
        if body.len() > MAX_REQUEST_BYTES {
            return Err(ProviderError::BudgetExceeded);
        }
        let host = match &self.endpoint {
            Endpoint::Loopback(socket) => socket.to_string(),
            Endpoint::Https(https) => https.authority().into(),
        };
        let mut request = Request::post("/v1/chat/completions")
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONNECTION, "close")
            .body(Full::new(Bytes::from(body)))
            .map_err(|_| ProviderError::Unavailable)?;
        if let Some(authorization) = &self.authorization {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, authorization.clone());
        }
        Ok(request)
    }

    async fn exchange(&self, request: Request<Full<Bytes>>) -> Result<Bytes, ProviderError> {
        // Both transports use a literal socket, with no DNS, proxy, redirect or retry logic.
        match &self.endpoint {
            Endpoint::Loopback(endpoint) => {
                let socket = TcpStream::connect(endpoint)
                    .await
                    .map_err(|_| ProviderError::Unavailable)?;
                exchange_http(TokioIo::new(socket), request).await
            }
            Endpoint::Https(https) => {
                exchange_http(TokioIo::new(https.connect().await?), request).await
            }
        }
    }
}

async fn exchange_http(
    socket: impl Read + Write + Unpin,
    request: Request<Full<Bytes>>,
) -> Result<Bytes, ProviderError> {
    let (mut sender, connection) = http1::Builder::new()
        .max_buf_size(16 * 1024)
        .handshake(socket)
        .await
        .map_err(transport_error)?;
    let exchange = async move {
        let response = sender
            .send_request(request)
            .await
            .map_err(transport_error)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
                return Err(ProviderError::TimedOut);
            }
            status if status.is_redirection() || status.is_success() => {
                return Err(ProviderError::MalformedResult);
            }
            _ => return Err(ProviderError::Unavailable),
        }
        let body = response.into_body();
        if body.size_hint().lower() > MAX_RESPONSE_BYTES as u64 {
            return Err(ProviderError::BudgetExceeded);
        }
        Limited::new(body, MAX_RESPONSE_BYTES)
            .collect()
            .await
            .map(|body| body.to_bytes())
            .map_err(|error| {
                if error.is::<LengthLimitError>() {
                    ProviderError::BudgetExceeded
                } else {
                    ProviderError::MalformedResult
                }
            })
    };
    // Drive the connection inside the call, so dropping the call also drops
    // the socket. When the driver completes, the exchange can drain its
    // buffered result or observe the closed channel.
    tokio::pin!(exchange);
    tokio::select! {
        result = &mut exchange => result,
        _ = connection => exchange.await,
    }
}

impl ModelProvider for OpenAiProvider {
    fn descriptor(&self) -> ModelDescriptor<'_> {
        ModelDescriptor {
            model_id: &self.profile_id,
            generation: true,
            structured_proposals: false,
            embedding_dimensions: None,
        }
    }

    async fn invoke(
        &self,
        request: ModelRequest<'_>,
        budget: CallBudget,
    ) -> Result<ProviderResponse, ProviderError> {
        let ModelRequest::Generate { prompt } = request else {
            return Err(ProviderError::UnsupportedCapability);
        };
        let request = self.request(prompt, budget)?;
        let body = timeout(TRANSPORT_TIMEOUT, self.exchange(request))
            .await
            .map_err(|_| ProviderError::TimedOut)??;
        let response = decode(&body, self.endpoint_max_input_tokens.get(), budget)?;
        if matches!(self.endpoint, Endpoint::Https(_)) && response.usage.is_none() {
            return Err(ProviderError::MalformedResult);
        }
        Ok(response)
    }
}

fn bearer_header(token: &str) -> Result<HeaderValue, OpenAiConfigError> {
    if token.is_empty()
        || token.len() > 4096
        || !token.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
        })
    {
        return Err(OpenAiConfigError::InvalidCredential);
    }
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| OpenAiConfigError::InvalidCredential)?;
    value.set_sensitive(true);
    Ok(value)
}

fn transport_error(error: hyper::Error) -> ProviderError {
    if error.is_timeout() {
        ProviderError::TimedOut
    } else if error.is_parse() {
        ProviderError::MalformedResult
    } else {
        ProviderError::Unavailable
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [Message<'a>; 1],
    max_completion_tokens: u32,
    stream: bool,
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'static str,
    content: &'a str,
}

fn decode(
    body: &[u8],
    endpoint_max_input_tokens: u32,
    budget: CallBudget,
) -> Result<ProviderResponse, ProviderError> {
    let response: Value =
        serde_json::from_slice(body).map_err(|_| ProviderError::MalformedResult)?;
    let Some([choice]) = response
        .get("choices")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return Err(ProviderError::MalformedResult);
    };
    let message = choice
        .get("message")
        .ok_or(ProviderError::MalformedResult)?;
    if message.get("role").and_then(Value::as_str) != Some("assistant")
        || !absent_or_null(message.get("tool_calls"))
        || !absent_or_null(message.get("function_call"))
    {
        return Err(ProviderError::MalformedResult);
    }
    match (
        choice.get("finish_reason").and_then(Value::as_str),
        message.get("refusal"),
    ) {
        (Some("content_filter"), _) | (_, Some(Value::String(_))) => {
            return Err(ProviderError::Refused);
        }
        (Some("length"), _) => return Err(ProviderError::BudgetExceeded),
        (Some("stop"), None | Some(Value::Null)) => {}
        _ => return Err(ProviderError::MalformedResult),
    }
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or(ProviderError::MalformedResult)?;
    let usage = match response.get("usage") {
        None | Some(Value::Null) => None,
        Some(usage) => Some(TokenUsage {
            input_tokens: token_count(usage, "prompt_tokens")?,
            output_tokens: token_count(usage, "completion_tokens")?,
        }),
    };
    if content.len() > budget.max_output_bytes
        || usage.is_some_and(|usage| {
            usage.input_tokens > endpoint_max_input_tokens
                || usage.output_tokens > budget.max_output_tokens
        })
    {
        return Err(ProviderError::BudgetExceeded);
    }
    Ok(ProviderResponse {
        output: ProviderOutput::Generation(content.to_owned()),
        usage,
    })
}

fn absent_or_null(value: Option<&Value>) -> bool {
    value.is_none_or(Value::is_null)
}

fn token_count(usage: &Value, key: &str) -> Result<u32, ProviderError> {
    usage
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
        .ok_or(ProviderError::MalformedResult)
}

#[cfg(test)]
mod tests;
