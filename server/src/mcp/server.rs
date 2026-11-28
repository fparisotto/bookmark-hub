use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, Implementation, ProtocolVersion, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{tool, tool_handler, tool_router, ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::Value;
use shared::{RagHistoryRequest, RagQueryRequest};
use tracing::warn;

use super::tools::{RagHistoryParams, RagQueryParams};
use crate::db::rag as rag_db;
use crate::endpoints::Claim;
use crate::error::Error as AppError;
use crate::rag::RagEngine;
use crate::tools::params::{
    AppendTagsParams, CreateBookmarkParams, DeleteBookmarkParams, GetBookmarkParams,
    GetBookmarksByTagParams, ListTasksParams, ReadBookmarkParams, SearchBookmarksParams,
    SemanticSearchParams, SetTagsParams,
};
use crate::tools::{self, ToolCtx, ToolError, ToolResult};
use crate::AppContext;

#[derive(Clone)]
pub struct BookmarkMcpServer {
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
}

fn map_err(error: AppError) -> McpError {
    match error {
        AppError::NotFound => McpError::resource_not_found("not_found", None),
        AppError::InvalidToken | AppError::WrongCredentials => {
            McpError::invalid_params("unauthorized", None)
        }
        AppError::BadRequest { .. } | AppError::UnprocessableEntity { .. } => {
            McpError::invalid_params(error.to_string(), None)
        }
        ref other => McpError::internal_error(other.to_string(), None),
    }
}

/// Pull the validated Claim and AppContext from the request extensions
/// carried by `RequestContext`.
fn auth_ctx(ctx: &RequestContext<RoleServer>) -> Result<(&Claim, &AppContext), McpError> {
    let parts = ctx
        .extensions
        .get::<axum::http::request::Parts>()
        .ok_or_else(|| McpError::internal_error("no http request parts on context", None))?;
    let claim = parts
        .extensions
        .get::<Claim>()
        .ok_or_else(|| McpError::internal_error("no authenticated claim on request", None))?;
    let app_ctx = parts
        .extensions
        .get::<AppContext>()
        .ok_or_else(|| McpError::internal_error("no app context on request", None))?;
    Ok((claim, app_ctx))
}

fn ok_json<T: serde::Serialize>(value: &T) -> Result<CallToolResult, McpError> {
    let body = serde_json::to_string_pretty(value)
        .map_err(|e| McpError::internal_error(format!("serialization failed: {e}"), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(body)]))
}

fn tool_ctx(ctx: &RequestContext<RoleServer>) -> Result<ToolCtx<'_>, McpError> {
    let (claim, app) = auth_ctx(ctx)?;
    Ok(ToolCtx {
        app,
        user_id: claim.user_id,
    })
}

/// A JSON string result goes out as plain text, any other value as JSON.
fn ok_value(result: ToolResult) -> Result<CallToolResult, McpError> {
    match result {
        Ok(Value::String(text)) => Ok(CallToolResult::success(vec![ContentBlock::text(text)])),
        Ok(value) => ok_json(&value),
        Err(ToolError::InvalidParams(message)) => Err(McpError::invalid_params(message, None)),
        Err(ToolError::NotFound(message)) => Err(McpError::resource_not_found(message, None)),
        Err(ToolError::App(error)) => Err(map_err(error)),
    }
}

#[tool_router]
impl BookmarkMcpServer {
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "List all bookmarks for the authenticated user, ordered by creation time."
    )]
    async fn list_bookmarks(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::list_bookmarks(&tool_ctx(&ctx)?).await)
    }

    #[tool(description = tools::GET_BOOKMARK_DESCRIPTION)]
    async fn get_bookmark(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<GetBookmarkParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::get_bookmark(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(description = tools::READ_BOOKMARK_DESCRIPTION)]
    async fn read_bookmark(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<ReadBookmarkParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::read_bookmark(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(
        description = "Queue a new URL for ingestion. A background daemon fetches and indexes the page content, then attaches AI-generated tags and summary."
    )]
    async fn create_bookmark(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<CreateBookmarkParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::create_bookmark(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(
        description = "Delete a bookmark by its identifier. Returns success even if the bookmark's static files could not be removed."
    )]
    async fn delete_bookmark(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<DeleteBookmarkParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::delete_bookmark(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(description = tools::LIST_TAGS_DESCRIPTION)]
    async fn list_tags(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, McpError> {
        ok_value(tools::list_tags(&tool_ctx(&ctx)?).await)
    }

    #[tool(description = "List all bookmarks carrying a given tag (case-insensitive).")]
    async fn get_bookmarks_by_tag(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<GetBookmarksByTagParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::get_bookmarks_by_tag(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(description = "Replace the tags on a bookmark with the provided list.")]
    async fn set_tags(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<SetTagsParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::set_tags(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(
        description = "Append tags to a bookmark. Existing tags are preserved; duplicates are removed."
    )]
    async fn append_tags(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<AppendTagsParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::append_tags(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(description = tools::SEARCH_BOOKMARKS_DESCRIPTION)]
    async fn search_bookmarks(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<SearchBookmarksParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::search_bookmarks(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(description = tools::SEMANTIC_SEARCH_DESCRIPTION)]
    async fn semantic_search(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<SemanticSearchParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::semantic_search(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(
        description = "Paginated search of bookmark ingestion tasks (pending/done/fail) for the authenticated user."
    )]
    async fn list_tasks(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<ListTasksParams>,
    ) -> Result<CallToolResult, McpError> {
        ok_value(tools::list_tasks(&tool_ctx(&ctx)?, params).await)
    }

    #[tool(
        description = "Ask a question and answer it using the content of your saved bookmarks (RAG). Requires an LLM provider to be configured on the server."
    )]
    async fn rag_query(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<RagQueryParams>,
    ) -> Result<CallToolResult, McpError> {
        let (claim, app_ctx) = auth_ctx(&ctx)?;
        let llm_client = match &app_ctx.llm_client {
            Some(client) => client.clone(),
            None => {
                warn!("rag_query called via mcp but llm is not configured");
                return Err(McpError::invalid_params(tools::AI_NOT_AVAILABLE, None));
            }
        };
        let request = RagQueryRequest {
            question: params.question,
            max_chunks: params.max_chunks,
            similarity_threshold: params.similarity_threshold,
            max_context_tokens: params.max_context_tokens,
            hybrid_search: None,
        };
        let engine = RagEngine::new(app_ctx.pool.clone(), llm_client);
        match engine.process_query(claim.user_id, &request).await {
            Ok(response) => ok_json(&response),
            Err(err) => {
                warn!(?err, "mcp rag_query failed");
                Err(McpError::internal_error(
                    format!("failed to process rag query: {err}"),
                    None,
                ))
            }
        }
    }

    #[tool(
        description = "List past RAG question/answer sessions for the authenticated user, with the source chunks that backed each answer."
    )]
    async fn rag_history(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<RagHistoryParams>,
    ) -> Result<CallToolResult, McpError> {
        let (claim, app_ctx) = auth_ctx(&ctx)?;
        let request = RagHistoryRequest {
            limit: params.limit,
            offset: params.offset,
        };
        let response = rag_db::get_rag_history(&app_ctx.pool, claim.user_id, &request)
            .await
            .map_err(map_err)?;
        ok_json(&response)
    }
}

#[tool_handler]
impl ServerHandler for BookmarkMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
        .with_server_info(Implementation::from_build_env())
        .with_protocol_version(ProtocolVersion::V_2025_11_25)
        .with_instructions(
            "bookmark-hub MCP server. Tools manage bookmarks and tags, search saved content by keyword and by meaning, read bookmark text, and answer questions over indexed bookmarks via RAG."
                .to_string(),
        )
    }
}
