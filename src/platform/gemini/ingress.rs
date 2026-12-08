use axum::http::{HeaderMap, Method, StatusCode, Uri, header};

use crate::common::contracts::ingress::{IngressAction, IngressError};
use crate::common::public_error::{
    PUBLIC_INVALID_REQUEST_MESSAGE, PUBLIC_MODEL_UNAVAILABLE_MESSAGE,
};

use super::GeminiIngress;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GeminiVersion {
    V1,
    V1Beta,
}

impl GeminiVersion {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V1Beta => "v1beta",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct GeminiEndpoint {
    pub(crate) action: IngressAction,
    pub(crate) requested_model: Option<String>,
    pub(crate) stream: bool,
    pub(crate) endpoint_label: String,
    pub(crate) route_prefix: String,
    pub(crate) version: GeminiVersion,
    pub(crate) downstream_sse: bool,
}

pub(crate) struct GeminiIngressRoute {
    pub(crate) method: Method,
    pub(crate) path: &'static str,
    // POST 的同一 model_action 路径可能为 Generate 或 CountTokens，必须动态解析。
    pub(crate) action: Option<IngressAction>,
}

static ROUTES: [GeminiIngressRoute; 6] = [
    GeminiIngressRoute {
        method: Method::POST,
        path: "/v1beta/models/{model_action}",
        action: None,
    },
    GeminiIngressRoute {
        method: Method::POST,
        path: "/v1/models/{model_action}",
        action: None,
    },
    GeminiIngressRoute {
        method: Method::GET,
        path: "/v1beta/models",
        action: Some(IngressAction::ListModels),
    },
    GeminiIngressRoute {
        method: Method::GET,
        path: "/v1beta/models/{model_action}",
        action: Some(IngressAction::GetModel),
    },
    GeminiIngressRoute {
        method: Method::GET,
        path: "/v1/models",
        action: Some(IngressAction::ListModels),
    },
    GeminiIngressRoute {
        method: Method::GET,
        path: "/v1/models/{model_action}",
        action: Some(IngressAction::GetModel),
    },
];

impl GeminiIngress {
    pub(crate) fn routes(&self) -> &'static [GeminiIngressRoute] {
        &ROUTES
    }

    pub(crate) fn resolve_endpoint(
        &self,
        method: &Method,
        uri: &Uri,
    ) -> Result<GeminiEndpoint, IngressError> {
        resolve_endpoint(method, uri)
    }

    pub(crate) fn extract_downstream_key(&self, headers: &HeaderMap, uri: &Uri) -> Option<String> {
        extract_downstream_key(headers, uri)
    }
}

pub(crate) fn resolve_endpoint(
    method: &Method,
    original_uri: &Uri,
) -> Result<GeminiEndpoint, IngressError> {
    let (prefix, path) = split_route_prefix(original_uri.path()).ok_or_else(not_found)?;
    let (version, rest) = path
        .strip_prefix("/v1beta/")
        .map(|rest| (GeminiVersion::V1Beta, rest))
        .or_else(|| {
            path.strip_prefix("/v1/")
                .map(|rest| (GeminiVersion::V1, rest))
        })
        .ok_or_else(not_found)?;
    let base = format!("{prefix}/{}/models", version.as_str());
    let mut endpoint = GeminiEndpoint {
        action: IngressAction::ListModels,
        requested_model: None,
        stream: false,
        endpoint_label: base.clone(),
        route_prefix: prefix.to_string(),
        version,
        downstream_sse: false,
    };
    if method == Method::GET && rest == "models" {
        return Ok(endpoint);
    }
    let segment = rest.strip_prefix("models/").ok_or_else(not_found)?;
    if segment.contains('/') {
        return Err(not_found());
    }
    if method == Method::GET {
        endpoint.action = IngressAction::GetModel;
        endpoint.requested_model = Some(decode_model(segment)?);
        endpoint.endpoint_label = format!("{base}/{{model}}");
        return Ok(endpoint);
    }
    if method != Method::POST {
        return Err(not_found());
    }
    let (raw_model, action) = segment.rsplit_once(':').ok_or_else(not_found)?;
    let (action_kind, stream) = match action {
        "generateContent" => (IngressAction::Generate, false),
        "streamGenerateContent" => (IngressAction::Generate, true),
        "countTokens" => (IngressAction::CountTokens, false),
        _ => return Err(not_found()),
    };
    endpoint.action = action_kind;
    endpoint.requested_model = Some(decode_model(raw_model)?);
    endpoint.stream = stream;
    endpoint.endpoint_label = format!("{base}/{{model}}:{action}");
    endpoint.downstream_sse = stream && query_value(original_uri, "alt").as_deref() == Some("sse");
    Ok(endpoint)
}

/// Gemini 路由的前缀命名空间：`/gemini`（默认路由）或 `/gemini/{name}`。
/// 与 `config::routes::platform_route_namespace(Platform::Gemini)` 一致，有测试锁定。
pub(crate) const ROUTE_NAMESPACE: &str = "/gemini";

/// 把路径拆成（路由前缀，接口路径）。Gemini 路由只在自己的命名空间里；其余前缀形态是 Claude 路由，
/// 仍然识别是为了让发错地址的 Gemini 协议请求按 Gemini 的格式得到 404。
fn split_route_prefix(path: &str) -> Option<(&str, &str)> {
    if let Some(rest) = path.strip_prefix(ROUTE_NAMESPACE)
        && rest.starts_with('/')
    {
        if rest.starts_with("/v1/") || rest.starts_with("/v1beta/") {
            return Some((ROUTE_NAMESPACE, rest));
        }
        let (name, tail) = rest[1..].split_once('/')?;
        if name.is_empty() || matches!(name, "." | "..") {
            return None;
        }
        let prefix_len = ROUTE_NAMESPACE.len() + 1 + name.len();
        return Some((&path[..prefix_len], &path[prefix_len..])).filter(|_| !tail.is_empty());
    }
    if path.starts_with("/v1/") || path.starts_with("/v1beta/") {
        return Some(("", path));
    }
    for prefix in ["/cc", "/ha", "/na"] {
        if let Some(rest) = path.strip_prefix(prefix)
            && rest.starts_with('/')
        {
            return Some((prefix, rest));
        }
    }
    let route = path.strip_prefix("/dfcache/")?;
    let (name, rest) = route.split_once('/')?;
    if name.is_empty() || matches!(name, "." | "..") {
        return None;
    }
    let prefix_len = "/dfcache/".len() + name.len();
    Some((&path[..prefix_len], &path[prefix_len..])).filter(|_| !rest.is_empty())
}

fn decode_model(raw: &str) -> Result<String, IngressError> {
    let decoded = decode_component(raw, false).ok_or_else(invalid_model)?;
    let model = decoded.strip_prefix("models/").unwrap_or(&decoded);
    if model.trim().is_empty() || model.chars().any(char::is_control) {
        return Err(invalid_model());
    }
    if model.starts_with("tunedModels/") || model.contains('/') {
        return Err(not_found());
    }
    Ok(model.to_string())
}

/// `/v1beta/...` 与 `POST /v1/models/{model}:action` 只有 Gemini 协议使用；
/// `GET /v1/models` 与 `GET /v1/models/{model}` 两个协议都用，由路由绑定的平台决定归属。
pub(crate) fn owns_request(method: &Method, uri: &Uri, route_is_gemini: bool) -> bool {
    let Some((_, relative)) = split_route_prefix(uri.path()) else {
        return false;
    };
    relative.starts_with("/v1beta/")
        || (method == Method::POST && relative.starts_with("/v1/models/"))
        || (method == Method::GET
            && (relative == "/v1/models" || relative.starts_with("/v1/models/"))
            && route_is_gemini)
}

pub(crate) fn extract_downstream_key(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    if let Some(value) = headers.get("x-goog-api-key") {
        return Some(value.to_str().unwrap_or_default().to_string());
    }
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        let Ok(value) = value.to_str() else {
            return Some(String::new());
        };
        let (scheme, key) = value
            .split_once(' ')
            .map_or((value, ""), |(scheme, key)| (scheme, key.trim()));
        if scheme.eq_ignore_ascii_case("bearer") {
            return Some(if key.bytes().any(|byte| byte.is_ascii_whitespace()) {
                String::new()
            } else {
                key.to_string()
            });
        }
    }
    query_value(uri, "key")
}

fn query_value(uri: &Uri, wanted: &str) -> Option<String> {
    for pair in uri.query()?.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode_component(name, true).as_deref() == Some(wanted) {
            // 存在但无法解码的首值同样阻止回退，留给统一鉴权拒绝。
            return Some(decode_component(value, true).unwrap_or_default());
        }
    }
    None
}

fn decode_component(value: &str, form: bool) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hi = hex(*bytes.get(index + 1)?)?;
                let lo = hex(*bytes.get(index + 2)?)?;
                decoded.push(hi << 4 | lo);
                index += 3;
            }
            b'+' if form => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn not_found() -> IngressError {
    IngressError {
        status: StatusCode::NOT_FOUND,
        error_type: "not_found_error",
        message: PUBLIC_MODEL_UNAVAILABLE_MESSAGE.into(),
        reason: "gemini_endpoint_not_found",
        original_effort: None,
    }
}

fn invalid_model() -> IngressError {
    IngressError {
        status: StatusCode::BAD_REQUEST,
        error_type: "invalid_request_error",
        message: PUBLIC_INVALID_REQUEST_MESSAGE.into(),
        reason: "gemini_invalid_model",
        original_effort: None,
    }
}

impl crate::platform::ingress::RequestIngress for super::GeminiIngress {
    fn ingress_routes(&self) -> &'static [crate::platform::ingress::IngressRoute] {
        &[]
    }
    fn extract_downstream_key(&self, headers: &HeaderMap) -> Option<String> {
        extract_downstream_key(headers, &Uri::from_static("/"))
    }
    fn probe(&self, body: &bytes::Bytes, endpoint: &str) -> crate::platform::ingress::IngressProbe {
        self.probe_with_context(body, endpoint, None)
    }
    fn probe_with_context(
        &self,
        body: &bytes::Bytes,
        endpoint: &str,
        context: Option<&(dyn std::any::Any + Send + Sync)>,
    ) -> crate::platform::ingress::IngressProbe {
        use crate::common::contracts::facts::{RequestAction, RequestFacts};
        use crate::common::contracts::platform::{IngressProtocol, Platform};
        let context = context.and_then(|value| value.downcast_ref::<super::GeminiRequestContext>());
        let parsed = context
            .map(|context| {
                super::request_cache::from_body_and_endpoint(body, context.endpoint.clone())
                    .map(|cache| cache.with_query(context.query.clone()))
                    .map_err(|_| invalid_body())
            })
            .unwrap_or_else(|| {
                let uri = endpoint.parse::<Uri>().map_err(|_| invalid_body())?;
                super::request_cache::from_body_and_uri(body, &Method::POST, &uri)
            });
        match parsed {
            Ok(cache) => crate::platform::ingress::IngressProbe {
                facts: std::sync::Arc::new(cache).facts(),
                rejection: None,
                complete_top_level_object: true,
                max_tokens_present: false,
            },
            Err(error) => crate::platform::ingress::IngressProbe {
                facts: RequestFacts {
                    ingress: IngressProtocol::GeminiGenerateContent,
                    platform: Platform::Gemini,
                    action: RequestAction::Generate,
                    requested_model: context
                        .and_then(|context| context.endpoint.requested_model.clone()),
                    stream: context.is_some_and(|context| context.endpoint.stream),
                    max_output_tokens: None,
                    top_level_cache_marker: false,
                    metadata_conversation_id: None,
                    endpoint_label: context.map_or_else(
                        || endpoint.to_string(),
                        |context| context.endpoint.endpoint_label.clone(),
                    ),
                    platform_cache: std::sync::Arc::new(()),
                },
                rejection: Some(error),
                complete_top_level_object: false,
                max_tokens_present: false,
            },
        }
    }
    fn prepare_dispatch(
        &self,
        facts: &crate::common::contracts::facts::RequestFacts,
        _body: &bytes::Bytes,
    ) -> crate::common::contracts::facts::RequestFacts {
        let mut prepared = facts.clone();
        prepared.requested_model = prepared
            .requested_model
            .as_deref()
            .map(super::models::normalize);
        prepared
    }
    fn hello(&self, request_id: &str) -> axum::response::Response {
        super::errors::render_error(
            &crate::common::contracts::errors::PublicError {
                status: StatusCode::NOT_FOUND,
                error_type: "not_found_error".into(),
                message: "Not Found".into(),
                headers: Vec::new(),
            },
            request_id,
        )
    }
}

fn invalid_body() -> IngressError {
    IngressError {
        status: StatusCode::BAD_REQUEST,
        error_type: "invalid_request_error",
        message: crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE.into(),
        reason: "invalid_json_body",
        original_effort: None,
    }
}
