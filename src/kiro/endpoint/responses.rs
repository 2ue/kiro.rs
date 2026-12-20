//! Kiro `/v1/responses` endpoint.
//!
//! The official Kiro CLI 3.8.x / IDE 1.6.x clients stopped calling
//! `generateAssistantResponse` and send an OpenAI Responses-shaped body to
//! `runtime.{region}.kiro.dev/v1/responses` instead. This endpoint implements
//! that wire format while keeping the legacy `conversationState` model as the
//! crate's internal representation; [`kiro_request_to_responses_body`] performs
//! the translation at send time.
//!
//! Only inference uses the new wire. Models and MCP operations delegate to the
//! existing runtime-domain compatibility route so an account pinned to this
//! endpoint keeps its quota/model/MCP calls working.

use reqwest::{Method, RequestBuilder};
use serde_json::json;
use uuid::Uuid;

use super::compat::{CompatEndpoint, CompatRoute};
use super::{
    EndpointAuthKind, EndpointOperation, KiroEndpoint, RequestContext, configured_upstream_url,
};
use crate::kiro::model::requests::responses::kiro_request_to_responses_body;
use crate::kiro::protocol::is_external_idp_credentials;

pub const RESPONSES_ENDPOINT_NAME: &str = "responses";

/// Build hash reported by the official Kiro IDE 1.6.8 client.
const IDE_BUILD_HASH: &str = "50df6fd8fd5f4e68fa4f42143000fd78b475f3860cbee57550029727b68af23b";
/// Kiro CLI version observed in the captured `/v1/responses` traffic.
const CLI_CLIENT_VERSION: &str = "3.8.2";
/// IDE version observed in the captured `/v1/responses` traffic. The legacy
/// default (1.4.154) is only used when the configured version was never
/// upgraded; the new wire is validated against 1.6.8.
const IDE_CLIENT_VERSION: &str = "1.6.8";
const KAS_IDE_VERSION: &str = "0.66.146";
const KAS_CLI_VERSION: &str = "0.66.145";

pub struct ResponsesEndpoint {
    compat: CompatEndpoint,
}

impl ResponsesEndpoint {
    pub fn new() -> Self {
        Self {
            compat: CompatEndpoint::new(CompatRoute::Runtime),
        }
    }

    fn runtime_base_url(&self, ctx: &RequestContext<'_>) -> String {
        configured_upstream_url(ctx.config, "")
            .map(|base| base.trim_end_matches('/').to_string())
            .unwrap_or_else(|| format!("https://runtime.{}.kiro.dev", ctx.effective_api_region()))
    }

    /// API-key credentials keep the CLI identity; OAuth credentials keep the IDE one.
    fn cli_identity(ctx: &RequestContext<'_>) -> bool {
        ctx.credentials.is_api_key_credential()
    }

    fn origin(ctx: &RequestContext<'_>) -> &'static str {
        if Self::cli_identity(ctx) {
            "KIRO_CLI"
        } else {
            "AI_EDITOR"
        }
    }

    fn user_agent(&self, ctx: &RequestContext<'_>) -> String {
        if Self::cli_identity(ctx) {
            format!(
                "KiroCLI/{CLI_CLIENT_VERSION} KAS/{KAS_CLI_VERSION} os/windows md/appVersion-{CLI_CLIENT_VERSION} app/AmazonQ-For-CLI acp-client/kiro-cli-non-interactive"
            )
        } else {
            let configured = ctx.config.effective_kiro_version();
            let version = if configured == crate::kiro::kiro_version::VERIFIED_IDE_CLIENT_VERSION {
                IDE_CLIENT_VERSION
            } else {
                configured.as_str()
            };
            format!("KiroIDE {version} {IDE_BUILD_HASH} KAS/{KAS_IDE_VERSION} acp-client/kiro-ide")
        }
    }

    fn decorate_token_headers(
        &self,
        mut req: RequestBuilder,
        ctx: &RequestContext<'_>,
    ) -> RequestBuilder {
        if ctx.credentials.is_api_key_credential() {
            req = req.header("tokentype", "API_KEY");
        }
        if is_external_idp_credentials(ctx.credentials) {
            req = req.header("TokenType", "EXTERNAL_IDP");
        }
        req
    }
}

impl Default for ResponsesEndpoint {
    fn default() -> Self {
        Self::new()
    }
}

impl KiroEndpoint for ResponsesEndpoint {
    fn name(&self) -> &'static str {
        RESPONSES_ENDPOINT_NAME
    }

    fn supports_auth_kind(&self, auth_kind: EndpointAuthKind) -> bool {
        matches!(
            auth_kind,
            EndpointAuthKind::Social | EndpointAuthKind::Idc | EndpointAuthKind::ExternalIdp
        )
    }

    fn supports_operation(&self, operation: EndpointOperation) -> bool {
        operation == EndpointOperation::Inference
    }

    fn api_url(&self, ctx: &RequestContext<'_>) -> String {
        format!("{}/v1/responses", self.runtime_base_url(ctx))
    }

    fn content_type(&self) -> &'static str {
        "application/json"
    }

    fn mcp_url(&self, ctx: &RequestContext<'_>) -> String {
        self.compat.mcp_url(ctx)
    }

    /// Official clients read the catalog from the control plane
    /// (`KiroControlPlaneBearerService.ListAvailableModels`), not the legacy
    /// REST route. Unlike the legacy route it returns `rateMultiplier`,
    /// `supportedInputTypes`, `tokenLimits` and the per-model
    /// `additionalModelRequestFieldsSchema`.
    fn models_url(&self, ctx: &RequestContext<'_>, _next_token: Option<&str>) -> String {
        format!(
            "https://management.{}.kiro.dev/",
            ctx.effective_api_region()
        )
    }

    fn models_method(&self, _ctx: &RequestContext<'_>) -> Method {
        Method::POST
    }

    fn models_body(
        &self,
        ctx: &RequestContext<'_>,
        next_token: Option<&str>,
    ) -> Option<serde_json::Value> {
        let mut body = serde_json::Map::new();
        body.insert("origin".to_string(), json!(Self::origin(ctx)));
        if let Some(arn) =
            crate::kiro::protocol::resolve_models_profile_arn(ctx.credentials, ctx.config)
        {
            body.insert("profileArn".to_string(), json!(arn));
        }
        if let Some(next_token) = next_token {
            body.insert("nextToken".to_string(), json!(next_token));
        }
        Some(serde_json::Value::Object(body))
    }

    fn decorate_api(&self, req: RequestBuilder, ctx: &RequestContext<'_>) -> RequestBuilder {
        let mut req = req
            .header("x-amzn-kiro-origin", Self::origin(ctx))
            .header("x-amzn-codewhisperer-optout", "false")
            .header("x-amzn-kiro-fallback", "0;max=0")
            .header("x-amzn-kiro-attempt", "1;max=4")
            .header("user-agent", self.user_agent(ctx))
            .header(
                "host",
                format!("runtime.{}.kiro.dev", ctx.effective_api_region()),
            )
            .header("Authorization", format!("Bearer {}", ctx.token));
        if let Some(arn) =
            crate::kiro::protocol::resolve_streaming_profile_arn(ctx.credentials, ctx.config)
        {
            req = req.header("x-amzn-kiro-profile", arn);
        }
        self.decorate_token_headers(req, ctx)
    }

    fn decorate_mcp(&self, req: RequestBuilder, ctx: &RequestContext<'_>) -> RequestBuilder {
        self.compat.decorate_mcp(req, ctx)
    }

    /// Official clients call `KiroControlPlaneBearerService.ListAvailableModels` with the
    /// AWS SDK wire shape: `x-amz-target`, `x-amz-user-agent`, `amz-sdk-request`, and the
    /// profile ARN inside the body rather than an `x-amzn-kiro-profile` header.
    fn decorate_models(&self, req: RequestBuilder, ctx: &RequestContext<'_>) -> RequestBuilder {
        let host = format!("management.{}.kiro.dev", ctx.effective_api_region());
        let user_agent = self.user_agent(ctx);
        let req = req
            .header(
                "x-amz-target",
                "KiroControlPlaneBearerService.ListAvailableModels",
            )
            .header("content-type", "application/x-amz-json-1.0")
            .header("x-amz-user-agent", user_agent.clone())
            .header("user-agent", user_agent)
            .header("host", &host)
            .header("amz-sdk-invocation-id", Uuid::new_v4().to_string())
            .header("amz-sdk-request", "attempt=1; max=3")
            .header("Authorization", format!("Bearer {}", ctx.token));
        self.decorate_token_headers(req, ctx)
    }

    fn transform_api_body(&self, body: &str, ctx: &RequestContext<'_>) -> String {
        let profile_arn =
            crate::kiro::protocol::resolve_streaming_profile_arn(ctx.credentials, ctx.config);
        kiro_request_to_responses_body(body, profile_arn.as_deref(), Self::origin(ctx))
    }
}
