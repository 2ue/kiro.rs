//! 对外地址：平台前缀必填，`/{平台}[/{路由名}]/…`。
//!
//! 内部的路由键不变（Claude：`""`、`/cc`、`/ha`、`/na`、`/dfcache/{name}`；Gemini：`/gemini`、
//! `/gemini/{name}`）。这一层在网关入口把对外地址换成内部路径（换算规则见
//! `config::routes::internal_route_path`），之后的鉴权、路由匹配、用量记录只看到内部路径，所以已有的路由配置、
//! 密钥的允许路由、账号的路由规则和历史用量都不需要迁移。没有平台前缀的地址返回 404。

use axum::{
    extract::{OriginalUri, Request},
    http::{StatusCode, Uri},
    middleware::Next,
    response::Response,
};

use crate::common::contracts::platform::Platform;
use crate::config::routes::internal_route_path;

use super::envelope;

/// 升级过渡开关：设为 `1` / `true` 时，没有平台前缀的旧地址（`/v1/…`、`/cc/…`、`/dfcache/{name}/…`）仍然可用。
/// 默认关闭。只在客户端还没换完地址的那段时间打开。
pub(crate) const LEGACY_ROUTE_PATHS_ENV: &str = "CLAUDE_POOL_LEGACY_ROUTE_PATHS";

const MISSING_PLATFORM_PREFIX_MESSAGE: &str = "Not Found: route addresses start with the platform, e.g. /claude/v1/messages or /gemini/v1beta/models";

fn with_path(uri: &Uri, path: &str) -> Option<Uri> {
    let path_and_query = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_string(),
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse().ok()?);
    Uri::from_parts(parts).ok()
}

fn missing_platform_prefix(request: &Request, uri: &Uri) -> Response {
    // 形态是 Gemini 协议专属路径的按 Gemini 的格式答，其余按 Claude 的格式。
    let gemini_shaped = crate::platform::downstream_protocol(Platform::Gemini)
        .is_some_and(|protocol| protocol.owns_request(request.method(), uri, None));
    let mut response = if gemini_shaped {
        super::protocol_router::public_error(StatusCode::NOT_FOUND, MISSING_PLATFORM_PREFIX_MESSAGE)
    } else {
        envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            MISSING_PLATFORM_PREFIX_MESSAGE,
        )
    };
    // 这一层在网关的响应中间件之外，不重试标记要自己补。
    envelope::insert_should_retry_header(response.headers_mut(), StatusCode::NOT_FOUND);
    response
}

/// 网关最外层：把对外地址换成内部路径。`legacy_unprefixed` 是升级过渡开关，打开后没有平台前缀的
/// 旧地址（本身就是内部路径）原样放行。
pub(crate) async fn public_path_middleware(
    legacy_unprefixed: bool,
    mut request: Request,
    next: Next,
) -> Response {
    let original = request
        .extensions()
        .get::<OriginalUri>()
        .map(|value| value.0.clone())
        .unwrap_or_else(|| request.uri().clone());
    let Some(path) = internal_route_path(original.path()) else {
        if legacy_unprefixed {
            return next.run(request).await;
        }
        return missing_platform_prefix(&request, &original);
    };
    if path != original.path() {
        let Some(rewritten) = with_path(&original, &path) else {
            return missing_platform_prefix(&request, &original);
        };
        *request.uri_mut() = rewritten.clone();
        request.extensions_mut().insert(OriginalUri(rewritten));
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::routes::CLAUDE_ROOT_PATH_SEGMENTS;

    #[test]
    fn root_segments_cover_every_claude_ingress_path() {
        // 新增 Claude 入口路径时，它的第一段必须在表里，否则默认路由上的该路径会被当成路由名。
        for route in crate::platform::adapter(Platform::Claude)
            .ingress()
            .ingress_routes()
        {
            let segment = route
                .path
                .trim_start_matches('/')
                .split('/')
                .next()
                .unwrap();
            assert!(
                CLAUDE_ROOT_PATH_SEGMENTS.contains(&segment),
                "{}",
                route.path
            );
        }
    }

    #[test]
    fn rewriting_keeps_the_query_string_and_authority() {
        let uri: Uri = "/claude/team/v1/models?limit=5&after_id=x".parse().unwrap();
        let path = internal_route_path(uri.path()).unwrap();
        assert_eq!(
            with_path(&uri, &path).unwrap().to_string(),
            "/dfcache/team/v1/models?limit=5&after_id=x"
        );
        let uri: Uri = "http://host.invalid/claude/v1/messages".parse().unwrap();
        let path = internal_route_path(uri.path()).unwrap();
        assert_eq!(
            with_path(&uri, &path).unwrap().to_string(),
            "http://host.invalid/v1/messages"
        );
    }
}
